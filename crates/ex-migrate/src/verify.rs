//! `verify`: compares per-folder counts between the source and the target and spot-checks sample items.

use crate::{
    migrate::{ARCHIVE_FOLDER, ARCHIVE_STATE_DB, MailboxSpec, mailbox_dir},
    publicfolders::PublicFolderMap,
    source::{Source, parse_dt},
    state::State,
    xml::Node,
};
use anyhow::{Context, Result, anyhow};
use ex_pim::CalendarItem;
use ex_store::{Flags, Store};
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct FolderCheck {
    pub path: String,
    pub class: String,
    pub source_total: Option<i64>,
    pub source_unread: Option<i64>,
    pub target_total: i64,
    pub target_unread: i64,
    /// Items listed as skipped or failed for this folder (they explain a count difference).
    pub known_gaps: i64,
    pub sampled: usize,
    pub problems: Vec<String>,
}

impl FolderCheck {
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
pub struct VerifyReport {
    pub source: String,
    pub target: String,
    pub folders: Vec<FolderCheck>,
    pub problems: Vec<String>,
}

impl VerifyReport {
    pub fn ok(&self) -> bool {
        self.problems.is_empty() && self.folders.iter().all(FolderCheck::ok)
    }

    pub fn print(&self) {
        println!("== verify {} -> {}", self.source, self.target);
        println!("   {:<40} {:>8} {:>8}  {:>8} {:>8}  {:>6} {:>7}", "folder", "src", "src unrd", "tgt", "tgt unrd", "gaps", "sampled");
        for f in &self.folders {
            let s = |v: Option<i64>| v.map_or("?".to_owned(), |v| v.to_string());
            println!("   {:<40} {:>8} {:>8}  {:>8} {:>8}  {:>6} {:>7}  {}", f.path, s(f.source_total), s(f.source_unread), f.target_total, f.target_unread, f.known_gaps, f.sampled, if !f.ok() { "MISMATCH" } else if f.known_gaps > 0 { "ok (gaps)" } else { "ok" });
            for p in &f.problems {
                println!("       - {p}");
            }
        }
        for p in &self.problems {
            println!("   ERROR: {p}");
        }
        let gaps: i64 = self.folders.iter().map(|f| f.known_gaps).sum();
        if gaps > 0 {
            println!("   note: {gaps} item(s) were skipped or failed during migration (see `exmail-migrate migrate` output); counts are compared net of them");
        }
        println!("   result: {}", if self.ok() { "ok" } else { "differences found" });
    }
}

fn is_mail_class(class: &str) -> bool {
    class.to_ascii_lowercase().starts_with("ipf.note")
}

pub async fn verify_mailbox(src: &Source, store: &Store, mb: &MailboxSpec, state_dir: &Path, sample: usize) -> VerifyReport {
    let mut rep = VerifyReport { source: mb.source.clone(), target: mb.target.clone(), ..Default::default() };
    if let Err(e) = run(src, store, mb, state_dir, sample, &mut rep).await {
        rep.problems.push(format!("{e:#}"));
    }
    rep
}

async fn run(src: &Source, store: &Store, mb: &MailboxSpec, state_dir: &Path, sample: usize, rep: &mut VerifyReport) -> Result<()> {
    let dir = mailbox_dir(state_dir, &mb.source);
    let db = dir.join("state.db");
    if !db.exists() {
        return Err(anyhow!("no migration state at {}: run `migrate` first", db.display()));
    }
    let acct = store.account_by_address(&mb.target).await?.ok_or_else(|| anyhow!("target account {} does not exist", mb.target))?;
    verify_tree(src, store, acct.id, &db, "", sample, rep).await?;
    // The In-Place Archive copy has its own state; its folders are listed as `Online Archive/<path>`.
    let adb = dir.join(ARCHIVE_STATE_DB);
    if adb.exists() {
        verify_tree(&src.archive_view(), store, acct.id, &adb, &format!("{ARCHIVE_FOLDER}/"), sample, rep).await?;
    }
    Ok(())
}

/// `verify` for a public folder mapping: the folders of its state (listed as `Jobs/<path>`) against the public folder tree.
pub async fn verify_public_folder(src: &Source, store: &Store, map: &PublicFolderMap, state_dir: &Path, sample: usize) -> VerifyReport {
    let mut rep = VerifyReport { source: map.display(), target: map.target.clone(), ..Default::default() };
    let res: Result<()> = async {
        let db = map.state_db(state_dir);
        if !db.exists() {
            return Err(anyhow!("no migration state at {}: run `public-folders` first", db.display()));
        }
        let acct = if map.is_public() {
            store.account(store.public_account_id().await?.ok_or_else(|| anyhow!("exmail has no public folder mailbox (New-Mailbox -PublicFolder)"))?).await?
        } else {
            store.account_by_address(&map.target).await?.ok_or_else(|| anyhow!("target account {} does not exist", map.target))?
        };
        verify_tree(&src.public_view(), store, acct.id, &db, "", sample, &mut rep).await
    }
    .await;
    if let Err(e) = res {
        rep.problems.push(format!("{e:#}"));
    }
    rep
}

async fn verify_tree(src: &Source, store: &Store, aid: i64, db: &Path, prefix: &str, sample: usize, rep: &mut VerifyReport) -> Result<()> {
    let state = State::open(Some(db)).await?;
    let folders = state.folders().await?;
    let ids: Vec<&str> = folders.iter().map(|f| f.src_id.as_str()).collect();
    let mut counts = Vec::new();
    for chunk in ids.chunks(40) {
        counts.extend(src.get_folders(chunk).await.context("GetFolder")?);
    }
    for (f, sc) in folders.iter().zip(counts) {
        let mut fc = FolderCheck { path: format!("{prefix}{}", f.path), class: f.class.clone(), ..Default::default() };
        let tc = store.folder_counts(aid, f.tgt_id).await?;
        fc.target_total = tc.total;
        fc.target_unread = tc.unread;
        fc.known_gaps = state.problems(Some(&f.src_id)).await?.len() as i64;
        match sc {
            Ok(s) => {
                fc.source_total = s.total;
                fc.source_unread = s.unread;
                if let Some(total) = s.total {
                    // Distribution lists are tracked without a target item.
                    let unmapped = state.count_unmapped(&f.src_id).await?;
                    if total != tc.total + fc.known_gaps + unmapped {
                        fc.problems.push(format!(
                            "item count differs: source {total}, target {} (+{} known skipped/failed, {unmapped} exported); if users are active, run another pass",
                            tc.total, fc.known_gaps
                        ));
                    }
                }
                if is_mail_class(&f.class)
                    && let Some(u) = s.unread
                    && u != tc.unread
                {
                    fc.problems.push(format!("unread count differs: source {u}, target {}", tc.unread));
                }
            }
            Err(e) => fc.problems.push(format!("source folder not readable: {e}")),
        }
        if sample > 0 {
            sample_folder(src, store, aid, &state, f, sample, &mut fc).await?;
        }
        rep.folders.push(fc);
    }
    Ok(())
}

async fn sample_folder(src: &Source, store: &Store, aid: i64, state: &State, f: &crate::state::FolderRow, n: usize, fc: &mut FolderCheck) -> Result<()> {
    let rows: Vec<_> = state.sample_items(&f.src_id, n as i64).await?.into_iter().filter(|r| r.tgt_id > 0).collect();
    if rows.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = rows.iter().map(|r| r.src_id.as_str()).collect();
    let mail = rows.iter().all(|r| r.kind == "mail");
    let nodes = if mail { src.get_items_mime(&ids).await? } else { src.get_items_meta(&ids).await? };
    for (row, node) in rows.iter().zip(nodes) {
        fc.sampled += 1;
        let node = match node {
            Ok(n) => n,
            Err(e) if e.is_not_found() => {
                fc.problems.push(format!("sample {}: deleted at the source since the last pass", short(&row.src_id)));
                continue;
            }
            Err(e) => {
                fc.problems.push(format!("sample {}: {e}", short(&row.src_id)));
                continue;
            }
        };
        let item = match store.item(aid, row.tgt_id).await {
            Ok(i) => i,
            Err(_) => {
                fc.problems.push(format!("sample {}: target item {} is missing", short(&row.src_id), row.tgt_id));
                continue;
            }
        };
        let subject = node.text_of("Subject").unwrap_or_default();
        let label = format!("'{subject}' ({})", short(&row.src_id));
        match row.kind.as_str() {
            "mail" => compare_mail(&node, &item, store, &label, fc).await,
            "calendar" => compare_calendar(&node, &item, &label, fc),
            _ => {
                if node.text_of("Subject").unwrap_or_default() != item.subject && !item.subject.is_empty() && row.kind != "contact" {
                    fc.problems.push(format!("{label}: subject differs (target '{}')", item.subject));
                }
            }
        }
    }
    Ok(())
}

async fn compare_mail(node: &Node, item: &ex_store::Item, store: &Store, label: &str, fc: &mut FolderCheck) {
    if node.text_of("Subject").unwrap_or_default().trim() != item.subject.trim() {
        fc.problems.push(format!("{label}: subject differs (target '{}')", item.subject));
    }
    if let (Some(r), true) = (node.text_of("DateTimeReceived").and_then(parse_dt), true)
        && (r - item.received_at).num_seconds().abs() > 1
    {
        fc.problems.push(format!("{label}: received date differs (source {r}, target {})", item.received_at));
    }
    if let Some(b64) = node.c("MimeContent") {
        use base64::{Engine, engine::general_purpose::STANDARD as B64};
        match (B64.decode(b64.trimmed().as_bytes()), store.item_content(item).await) {
            (Ok(src), Ok(tgt)) if src == tgt => {}
            (Ok(src), Ok(tgt)) => fc.problems.push(format!("{label}: message content differs ({} vs {} bytes)", src.len(), tgt.len())),
            _ => fc.problems.push(format!("{label}: could not compare the message content")),
        }
    }
    if let Some(read) = node.bool_of("IsRead")
        && read != item.flags.contains(Flags::SEEN)
    {
        fc.problems.push(format!("{label}: read state differs (source {read})"));
    }
}

fn compare_calendar(node: &Node, item: &ex_store::Item, label: &str, fc: &mut FolderCheck) {
    let c = CalendarItem::from_props(&item.props);
    if node.text_of("Subject").unwrap_or_default() != c.subject {
        fc.problems.push(format!("{label}: subject differs (target '{}')", c.subject));
    }
    for (name, tgt) in [("Start", c.start), ("End", c.end)] {
        if node.text_of(name).and_then(parse_dt) != tgt {
            fc.problems.push(format!("{label}: {name} differs (target {tgt:?})"));
        }
    }
    if node.c("Recurrence").is_some() != c.recurrence.is_some() {
        fc.problems.push(format!("{label}: recurrence differs (target has one: {})", c.recurrence.is_some()));
    }
    let n_mod = node.c("ModifiedOccurrences").map_or(0, |m| m.all("Occurrence").count());
    if n_mod != c.exceptions.len() {
        fc.problems.push(format!("{label}: {n_mod} modified occurrence(s) at the source, {} at the target", c.exceptions.len()));
    }
    let n_del = node.c("DeletedOccurrences").map_or(0, |m| m.all("DeletedOccurrence").count());
    if n_del != c.deleted_occurrences.len() {
        fc.problems.push(format!("{label}: {n_del} deleted occurrence(s) at the source, {} at the target", c.deleted_occurrences.len()));
    }
}

fn short(id: &str) -> String {
    if id.len() > 20 { format!("...{}", &id[id.len() - 14..]) } else { id.to_owned() }
}
