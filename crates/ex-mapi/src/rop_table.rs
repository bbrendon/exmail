//! Table ROPs (MS-OXCTABL): columns, sorting, restrictions, reading and seeking rows, bookmarks.

use crate::env::Env;
use crate::objects::Obj;
use crate::props::{PropTag, ec, read_tag_array16, write_tag_array16};
use crate::restrict::Restriction;
use crate::rop::{EC_NULL_OBJECT, EmsmdbSession, fail, ok};
use crate::ropids as id;
use crate::table::{CategorySpec, EC_INVALID_BOOKMARK, EC_NOT_SUPPORTED, EC_TOO_COMPLEX, HeaderOverride, Origin, SortKey, TableObj, valid_column_type};
use crate::wire::{Reader, WireResult, Writer};

/// TBLSTAT_COMPLETE.
const TABLE_COMPLETE: u8 = 0x00;
/// Most columns, sort keys and bookmark bytes accepted.
const MAX_COLUMNS: usize = 2048;
const MAX_SORT_KEYS: usize = 32;
/// Bytes of a QueryRows response before the rows (RopId, handle, result, origin, count).
const QUERY_HEADER: usize = 1 + 1 + 4 + 1 + 2;

impl EmsmdbSession {
    /// Takes a table object out of the handle table while an operation runs on it.
    fn take_table(&mut self, hs: &[u32], idx: u8) -> Option<(u32, Box<TableObj>)> {
        let h = self.handle_at(hs, idx)?;
        match self.objects.remove(&h)? {
            Obj::Table(t) => Some((h, t)),
            other => {
                self.objects.insert(h, other);
                None
            }
        }
    }

    fn put_table(&mut self, h: u32, t: Box<TableObj>) {
        self.objects.insert(h, Obj::Table(t));
    }

    pub(crate) async fn dispatch_table(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        // Everything starts with LogonId and InputHandleIndex.
        let _logon = r.u8()?;
        let idx = r.u8()?;
        // The request is parsed before the table is looked up so a bad handle never desynchronises the buffer.
        match rop {
            id::SET_COLUMNS => {
                let _flags = r.u8()?;
                let n = r.u16()? as usize;
                r.check_count(n, 4)?;
                let mut cols = Vec::with_capacity(n.min(MAX_COLUMNS));
                for _ in 0..n {
                    cols.push(PropTag(r.u32()?));
                }
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                // Lab: an empty column set is ecInvalidParam.
                if n == 0 || n > MAX_COLUMNS || cols.iter().any(|c| !valid_column_type(*c)) {
                    fail(w, rop, idx, ec::INVALID_PARAMETER);
                } else {
                    t.columns = cols;
                    t.columns_set = true;
                    ok(w, rop, idx);
                    w.u8(TABLE_COMPLETE);
                }
                self.put_table(h, t);
            }
            id::SORT_TABLE => {
                let _flags = r.u8()?;
                let n = r.u16()? as usize;
                let categories = r.u16()?;
                let expanded = r.u16()?;
                r.check_count(n, 5)?;
                let mut raw = Vec::with_capacity(n.min(MAX_SORT_KEYS * 4));
                for _ in 0..n {
                    let tag = PropTag(r.u32()?);
                    let order = r.u8()?;
                    raw.push((tag, order));
                }
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                if t.is_attachments() && !raw.is_empty() {
                    // Attachment tables keep attach-number order.
                    raw.clear();
                }
                match parse_sort(&t, &raw, usize::from(categories), usize::from(expanded)) {
                    Ok(None) => {
                        ok(w, rop, idx);
                        w.u8(TABLE_COMPLETE);
                    }
                    Ok(Some((keys, spec))) => {
                        t.set_sort(env, keys, spec).await;
                        ok(w, rop, idx);
                        w.u8(TABLE_COMPLETE);
                    }
                    Err(code) => fail(w, rop, idx, code),
                }
                self.put_table(h, t);
            }
            id::EXPAND_ROW => {
                let max_rows = r.u16()?;
                let category = r.u64()? as i64;
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                let res = if max_rows != 0 { Err(EC_NOT_SUPPORTED) } else { t.expand_row(env, category).await };
                match res {
                    Ok(count) => {
                        ok(w, rop, idx);
                        w.u32(count).u16(0);
                    }
                    Err(code) => fail(w, rop, idx, code),
                }
                self.put_table(h, t);
            }
            id::COLLAPSE_ROW => {
                let category = r.u64()? as i64;
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                match t.collapse_row(env, category).await {
                    Ok(count) => {
                        ok(w, rop, idx);
                        w.u32(count);
                    }
                    Err(code) => fail(w, rop, idx, code),
                }
                self.put_table(h, t);
            }
            id::GET_COLLAPSE_STATE => {
                let row = r.u64()? as i64;
                let instance = r.u32()?;
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                match t.collapse_state(env, row, instance).await {
                    Ok(state) => {
                        ok(w, rop, idx);
                        w.u16(state.len().min(0xFFFF) as u16).bytes(&state[..state.len().min(0xFFFF)]);
                    }
                    Err(code) => fail(w, rop, idx, code),
                }
                self.put_table(h, t);
            }
            id::SET_COLLAPSE_STATE => {
                let n = r.u16()? as usize;
                let state = r.bytes(n)?;
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                match t.set_collapse_state(env, state).await {
                    Ok(bm) => {
                        ok(w, rop, idx);
                        w.u16(4).u32(bm);
                    }
                    Err(code) => fail(w, rop, idx, code),
                }
                self.put_table(h, t);
            }
            id::RESTRICT => {
                let _flags = r.u8()?;
                let parsed = Restriction::read_sized(r);
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                match parsed {
                    Ok(res) => match restriction_error(env, &t, res.as_ref()) {
                        Some(code) => fail(w, rop, idx, code),
                        None => {
                            t.set_restriction(env, res).await;
                            ok(w, rop, idx);
                            w.u8(TABLE_COMPLETE);
                        }
                    },
                    Err(e) => {
                        tracing::debug!(error = %e, "unparsable restriction");
                        fail(w, rop, idx, ec::INVALID_PARAMETER);
                    }
                }
                self.put_table(h, t);
            }
            id::QUERY_ROWS => {
                let flags = r.u8()?;
                let forward = r.u8()? != 0;
                let count = r.u16()? as usize;
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                if let Err(code) = t.check_readable() {
                    fail(w, rop, idx, code);
                    self.put_table(h, t);
                    return Ok(());
                }
                if !t.columns_set {
                    // Lab: QueryRows before SetColumns is ecNotInitialized.
                    fail(w, rop, idx, 0x0000_04B9);
                    self.put_table(h, t);
                    return Ok(());
                }
                let budget = self.room_after(r).saturating_sub(QUERY_HEADER);
                let res = t.query_rows(env, count, forward, flags & 0x01 == 0, budget).await;
                ok(w, rop, idx);
                w.u8(res.origin).u16(res.rows.len() as u16);
                for row in &res.rows {
                    w.bytes(row);
                }
                self.put_table(h, t);
            }
            id::GET_STATUS | id::ABORT => {
                let Some((h, t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                if rop == id::ABORT {
                    // Nothing runs asynchronously: the table is always complete, so there is nothing to abort.
                    fail(w, rop, idx, 0x8004_0114);
                } else {
                    ok(w, rop, idx);
                    w.u8(TABLE_COMPLETE);
                }
                self.put_table(h, t);
            }
            id::QUERY_POSITION => {
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                if let Err(code) = t.check_readable() {
                    fail(w, rop, idx, code);
                } else {
                    let (num, den) = t.position(env).await;
                    ok(w, rop, idx);
                    w.u32(num).u32(den);
                }
                self.put_table(h, t);
            }
            id::SEEK_ROW => {
                let origin = r.u8()?;
                let offset = r.i32()?;
                let _want_moved = r.u8()?;
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                if let Err(code) = t.check_readable() {
                    fail(w, rop, idx, code);
                    self.put_table(h, t);
                    return Ok(());
                }
                match t.seek(env, origin, offset).await {
                    Some((moved, less)) => {
                        ok(w, rop, idx);
                        w.u8(u8::from(less)).i32(moved);
                    }
                    None => fail(w, rop, idx, ec::INVALID_PARAMETER),
                }
                self.put_table(h, t);
            }
            id::SEEK_ROW_BOOKMARK => {
                let n = r.u16()? as usize;
                let bm = r.bytes(n)?;
                let offset = r.i32()?;
                let _want_moved = r.u8()?;
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                if let Err(code) = t.check_readable() {
                    fail(w, rop, idx, code);
                    self.put_table(h, t);
                    return Ok(());
                }
                match parse_bookmark(bm) {
                    Some(b) => match t.seek_bookmark(env, b, offset).await {
                        Some((invisible, less, moved)) => {
                            ok(w, rop, idx);
                            w.u8(u8::from(invisible)).u8(u8::from(less)).i32(moved);
                        }
                        None => fail(w, rop, idx, EC_INVALID_BOOKMARK),
                    },
                    None => fail(w, rop, idx, EC_INVALID_BOOKMARK),
                }
                self.put_table(h, t);
            }
            id::SEEK_ROW_FRACTIONAL => {
                let num = r.u32()?;
                let den = r.u32()?;
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                if let Err(code) = t.check_readable() {
                    fail(w, rop, idx, code);
                } else if den == 0 {
                    fail(w, rop, idx, ec::INVALID_PARAMETER);
                } else {
                    t.seek_fraction(env, num, den).await;
                    ok(w, rop, idx);
                }
                self.put_table(h, t);
            }
            id::CREATE_BOOKMARK => {
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                if let Err(code) = t.check_readable() {
                    fail(w, rop, idx, code);
                    self.put_table(h, t);
                    return Ok(());
                }
                match t.create_bookmark(env).await {
                    Some(b) => {
                        ok(w, rop, idx);
                        w.u16(4).u32(b);
                    }
                    None => fail(w, rop, idx, ec::OUT_OF_MEMORY),
                }
                self.put_table(h, t);
            }
            id::FREE_BOOKMARK => {
                let n = r.u16()? as usize;
                let bm = r.bytes(n)?;
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                if let Some(b) = parse_bookmark(bm) {
                    t.free_bookmark(b);
                }
                ok(w, rop, idx);
                self.put_table(h, t);
            }
            id::FIND_ROW => {
                let flags = r.u8()?;
                let parsed = Restriction::read_sized(r);
                let origin = r.u8()?;
                let n = r.u16()? as usize;
                let bm = r.bytes(n)?;
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                let res = match parsed {
                    Ok(Some(res)) => {
                        let from = if origin == 0xFF || (origin > 2 && !bm.is_empty()) { parse_bookmark(bm).map(Origin::Bookmark) } else { Some(Origin::Predefined(origin)) };
                        match from {
                            Some(o) => t.find_row(env, &res, flags & 0x01 != 0, o).await,
                            None => Err(EC_INVALID_BOOKMARK),
                        }
                    }
                    Ok(None) => Err(ec::INVALID_PARAMETER),
                    Err(_) => Err(ec::INVALID_PARAMETER),
                };
                match res {
                    Ok((invisible, row)) => {
                        ok(w, rop, idx);
                        w.u8(u8::from(invisible)).u8(1).bytes(&row);
                    }
                    Err(code) => fail(w, rop, idx, code),
                }
                self.put_table(h, t);
            }
            id::RESET_TABLE => {
                let Some((h, mut t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                t.reset();
                ok(w, rop, idx);
                self.put_table(h, t);
            }
            id::QUERY_COLUMNS_ALL => {
                let Some((h, t)) = self.take_table(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                ok(w, rop, idx);
                write_tag_array16(w, &t.all_columns());
                self.put_table(h, t);
            }
            _ => {
                // Unreachable: the dispatcher only sends the ROPs above. Keep the buffer walkable regardless.
                let _ = read_tag_array16;
                fail(w, rop, idx, ec::NOT_SUPPORTED);
            }
        }
        Ok(())
    }
}

/// Bookmarks handed out by this server are 4-byte table-local ids.
fn parse_bookmark(b: &[u8]) -> Option<u32> {
    <[u8; 4]>::try_from(b).ok().map(u32::from_le_bytes)
}

/// The sort order of a RopSortTable request. `Ok(None)`: nothing to sort by (the table is left as it is).
type ParsedSort = Option<(Vec<SortKey>, Option<CategorySpec>)>;

fn parse_sort(t: &TableObj, raw: &[(PropTag, u8)], categories: usize, expanded: usize) -> Result<ParsedSort, u32> {
    const MAX_KEYS: usize = 6;
    const MAX_HEADERS: usize = 4;
    if raw.len() > MAX_KEYS {
        return Err(EC_TOO_COMPLEX);
    }
    let categorized = categories != 0 || expanded != 0;
    if categorized {
        // Lab: only contents tables categorize, the others answer ecNotSupported.
        if !matches!(t.source, crate::table::Source::Contents { .. }) {
            return Err(EC_NOT_SUPPORTED);
        }
        if expanded > categories {
            return Err(ec::INVALID_PARAMETER);
        }
        if categories > raw.len() {
            return Err(EC_TOO_COMPLEX);
        }
    }
    let mut keys: Vec<SortKey> = Vec::new();
    let mut overrides: Vec<Option<HeaderOverride>> = vec![None; categories];
    let mut headers = 0usize;
    let mut last_is_header = false;
    let mut last_desc = false;
    for &(tag, order) in raw {
        let base = tag.ptype() & !(crate::props::pt::MV | crate::props::pt::MVI);
        if matches!(base, crate::props::pt::UNSPECIFIED | crate::props::pt::ERROR | crate::props::pt::NULL) || !valid_column_type(tag) {
            return Err(ec::INVALID_PARAMETER);
        }
        let mv = tag.ptype() & crate::props::pt::MV != 0;
        let mvi = tag.ptype() & crate::props::pt::MVI != 0;
        if mv && !mvi {
            return Err(EC_TOO_COMPLEX);
        }
        if mvi && !mv {
            return Err(ec::INVALID_PARAMETER);
        }
        if mvi {
            // Sorting by one value of a multi-valued property (exploding the rows) is not implemented.
            return Err(EC_NOT_SUPPORTED);
        }
        // Ascending, descending, and the category header overrides.
        if order > 7 {
            return Err(EC_TOO_COMPLEX);
        }
        if order & 6 == 6 {
            return Err(EC_NOT_SUPPORTED);
        }
        let descending = order & 1 != 0;
        if order & 6 != 0 {
            if !last_is_header {
                return Err(EC_TOO_COMPLEX);
            }
            if keys.iter().any(|k| k.tag.id() == tag.id()) || overrides.iter().flatten().any(|o| o.tag.id() == tag.id()) {
                return Err(EC_TOO_COMPLEX);
            }
            let level = headers - 1;
            overrides[level] = Some(HeaderOverride { tag, ascending: !descending, maximum: order & 4 != 0 });
            last_is_header = false;
            let _ = last_desc;
            continue;
        }
        let is_header = categorized && headers < categories;
        if !is_header && keys.iter().any(|k| k.tag == tag) {
            // A column twice in the sort order counts once.
            last_is_header = false;
            continue;
        }
        keys.push(SortKey { tag, descending });
        last_desc = descending;
        if is_header {
            headers += 1;
        }
        last_is_header = is_header;
    }
    if headers + overrides.iter().flatten().count() > MAX_HEADERS {
        return Err(EC_TOO_COMPLEX);
    }
    if headers < categories {
        return Err(EC_TOO_COMPLEX);
    }
    if keys.is_empty() {
        return Ok(None);
    }
    let spec = categorized.then_some(CategorySpec { count: headers, expanded, overrides });
    Ok(Some((keys, spec)))
}

/// Does the store refuse this restriction?
fn restriction_error(env: &Env, t: &TableObj, res: Option<&Restriction>) -> Option<u32> {
    let res = res?;
    if matches!(res, Restriction::Unsupported(_)) {
        return Some(EC_NOT_SUPPORTED);
    }
    if !matches!(t.source, crate::table::Source::Contents { .. }) {
        return None;
    }
    let mut tags = Vec::new();
    res.tags_with_column_use(&mut tags);
    for (tag, needs_column) in tags {
        if crate::named::is_named_id(tag.id()) && env.named.key_of(tag.id()).is_none() {
            return Some(EC_NOT_SUPPORTED);
        }
        if let Some(code) = crate::schema::message_restriction_error_for(tag.0, needs_column) {
            return Some(code);
        }
    }
    None
}

#[cfg(test)]
pub(crate) fn parse_sort_for_test(t: &TableObj, raw: &[(PropTag, u8)], categories: usize, expanded: usize) -> Result<ParsedSort, u32> {
    parse_sort(t, raw, categories, expanded)
}
