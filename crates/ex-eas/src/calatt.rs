//! Attachments of calendar items (16.0 and later): the `AirSyncBase:Attachments` of an appointment and of its
//! exceptions, their `16:E:` file references (what `ItemOperations` Fetch resolves) and the client's attachment
//! Add / Delete in a Sync Add or Change.
//!
//! Only the 16.0 and 16.1 Calendar and Exception prototype schemas list the property
//! (`AirSync16AttachmentsProperty` / `EntityAttachmentsProperty`, PrototypeSchemasV160 and V161); before 16.0 a
//! calendar item shows no attachments.

use base64::Engine as _;
use chrono::{DateTime, Utc};
use ex_pim::{CalendarItem, PimAttachment};
use ex_wbxml::{Element, tags::airsyncbase as ab};

/// `HttpUtility.UrlEncode(string)`: letters, digits and `-_.!*()` stay, a space is `+`, the rest is `%xx` (lower case).
fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'*'
            | b'('
            | b')' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02x}")),
        }
    }
    out
}

/// `HttpUtility.UrlDecode(string)`.
pub fn url_decode(s: &str) -> String {
    let raw = s.replace('+', " ");
    let raw = raw.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16);
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        match (
            raw[i],
            raw.get(i + 1).copied().and_then(hex),
            raw.get(i + 2).copied().and_then(hex),
        ) {
            (b'%', Some(h), Some(l)) => {
                bytes.push((h * 16 + l) as u8);
                i += 3;
            }
            (b, ..) => {
                bytes.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The id of an event as the reference carries it: the item, and for an occurrence of a series the original start
/// (the master has none). Exchange uses the EWS id of the event; exmail has none outside ex-ews, so the id is its own
/// base64 text.
pub fn event_id(item_id: i64, occurrence: Option<DateTime<Utc>>) -> String {
    let text = match occurrence {
        Some(o) => format!("{item_id}/{}", o.timestamp()),
        None => item_id.to_string(),
    };
    base64::engine::general_purpose::STANDARD.encode(text)
}

/// (item id, original start of the occurrence) of an [`event_id`].
fn parse_event_id(id: &str) -> Option<(i64, Option<DateTime<Utc>>)> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(id).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    match text.split_once('/') {
        Some((item, at)) => Some((
            item.parse().ok()?,
            Some(DateTime::from_timestamp(at.parse().ok()?, 0)?),
        )),
        None => Some((text.parse().ok()?, None)),
    }
}

/// `16%3aE%3a<event id>%3a<attachment id>`.
pub fn file_reference(event_id: &str, attachment_id: &str) -> String {
    url_encode(&format!("16:E:{event_id}:{attachment_id}"))
}

/// The id of an attachment: its own persistent identity, not its place in the list. Exchange's entity attachment id is
/// an `AttachmentId` of the attachment itself (`IdConverter.GetAttachmentIds`, `AttachmentCollection.Open(id)`), so a
/// delete of another attachment never moves it. `PimAttachment::id` holds it once the item has been saved by a client
/// change; an attachment that has none yet (stored before ids existed, or written by another protocol) gets one derived
/// from its content, with a suffix when an identical attachment already took it. Ids start with a letter, so they never
/// read as the list index the first `16:E:` references carried.
fn derive_id(a: &PimAttachment, taken: &std::collections::HashSet<String>) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(a.name.as_bytes());
    h.update([0]);
    h.update(a.content_type.as_bytes());
    h.update([0]);
    h.update(a.data.as_bytes());
    let digest = h.finalize();
    let base: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let base = format!("a{base}");
    let mut id = base.clone();
    let mut n = 0;
    while taken.contains(&id) {
        n += 1;
        id = format!("{base}.{n}");
    }
    id
}

/// The ids of the attachments of one list, in list order.
pub fn ids<'a>(atts: impl Iterator<Item = &'a PimAttachment> + Clone) -> Vec<String> {
    let mut taken: std::collections::HashSet<String> =
        atts.clone().filter(|a| !a.id.is_empty()).map(|a| a.id.clone()).collect();
    atts.map(|a| {
        if a.id.is_empty() {
            let id = derive_id(a, &taken);
            taken.insert(id.clone());
            id
        } else {
            a.id.clone()
        }
    })
    .collect()
}

/// A reference that names the attachment by its position, as the first `16:E:` references did.
fn legacy_index(id: &str) -> Option<usize> {
    if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
        id.parse().ok()
    } else {
        None
    }
}

/// The position of the attachment `id` names in `atts`.
fn position(atts: &[PimAttachment], id: &str) -> Option<usize> {
    match legacy_index(id) {
        Some(i) => (i < atts.len()).then_some(i),
        None => ids(atts.iter()).iter().position(|x| x == id),
    }
}

/// The attachments an occurrence shows: its own, else the series'.
pub fn effective<'a>(
    c: &'a CalendarItem,
    exception: Option<&'a ex_pim::CalendarException>,
) -> &'a [PimAttachment] {
    match exception {
        Some(x) if !x.attachments.is_empty() => &x.attachments,
        _ => &c.attachments,
    }
}

fn data_len(a: &PimAttachment) -> usize {
    if a.size > 0 {
        a.size as usize
    } else {
        decode(a).len()
    }
}

fn decode(a: &PimAttachment) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(a.data.split_whitespace().collect::<String>())
        .unwrap_or_default()
}

/// `AirSyncBase:Attachments` of the event `event_id`, none when it has no attachment.
pub fn attachments_element(atts: &[PimAttachment], event_id: &str) -> Option<Element> {
    if atts.is_empty() {
        return None;
    }
    let mut list = Element::new(ab::ATTACHMENTS);
    let ids = ids(atts.iter());
    for (a, id) in atts.iter().zip(&ids) {
        let mut e = Element::new(ab::ATTACHMENT)
            .with(Element::text(ab::DISPLAY_NAME, &a.name))
            .with(Element::text(
                ab::FILE_REFERENCE,
                file_reference(event_id, id),
            ))
            .with(Element::text(ab::METHOD, 1))
            .with(Element::text(ab::ESTIMATED_DATA_SIZE, data_len(a)));
        if let Some(cid) = a.content_id.as_deref().filter(|c| !c.is_empty()) {
            e.push(Element::text(ab::CONTENT_ID, cid));
        }
        if a.inline {
            e.push(Element::text(ab::IS_INLINE, 1));
        }
        list.push(e);
    }
    Some(list)
}

/// The Sync answer to the attachments a client added: `ClientId` and the new `FileReference` of each.
pub fn response_element(added: &[(String, String)], event_id: &str) -> Option<Element> {
    if added.is_empty() {
        return None;
    }
    let mut list = Element::new(ab::ATTACHMENTS);
    for (client_id, id) in added {
        list.push(
            Element::new(ab::ATTACHMENT)
                .with(Element::text(ab::CLIENT_ID, client_id))
                .with(Element::text(
                    ab::FILE_REFERENCE,
                    file_reference(event_id, id),
                )),
        );
    }
    Some(list)
}

/// Sync status of a client attachment node the server cannot convert.
const CONVERSION_ERROR: i64 = 6;
/// Not a status: the Delete names an attachment that is not there. Exchange's `AttachmentCollection.Remove` throws
/// `ObjectNotFoundException`, which `SyncCommand.ConvertRequestsAndApply` counts as a failed conversion and answers
/// with nothing: no `Status` for the Change, and none of its changes are saved. The caller drops the Change silently.
pub const SKIP: i64 = 0;

/// Applies the client's `Attachments` (Add / Delete, in the order sent) to `atts`. `own_event` is the id of the event
/// being changed (a Delete may only name an attachment of it); `None` for an Add of a new item. Returns the added
/// attachments as (ClientId, attachment id), or the Sync status of the failure ([`SKIP`] for none); `atts` is untouched
/// on failure. Every attachment of the result has its persistent id.
pub fn apply_client(
    atts: &mut Vec<PimAttachment>,
    node: &Element,
    own_event: Option<&str>,
) -> Result<Vec<(String, String)>, i64> {
    let mut work: Vec<(Option<String>, PimAttachment)> =
        atts.iter().cloned().map(|a| (None, a)).collect();
    // Ids the list had before the change, so a reference the client cached names the same attachment throughout.
    for (a, id) in work.iter_mut().zip(ids(atts.iter())) {
        a.1.id = id;
    }
    for cmd in &node.children {
        if cmd.tag == ab::ADD {
            let mut a = PimAttachment::default();
            let (mut method, mut client_id, mut content) = (None, None, Vec::new());
            for f in &cmd.children {
                let text = f.as_str().unwrap_or_default();
                match f.tag {
                    t if t == ab::FILE_REFERENCE => {}
                    t if t == ab::CONTENT_ID => a.content_id = Some(text.to_owned()),
                    t if t == ab::CONTENT_LOCATION => {}
                    t if t == ab::METHOD => {
                        method = Some(text.trim().parse::<u8>().map_err(|_| CONVERSION_ERROR)?)
                    }
                    t if t == ab::DISPLAY_NAME => a.name = text.to_owned(),
                    t if t == ab::IS_INLINE => {
                        a.inline = match text {
                            "" | "1" => true,
                            "0" => false,
                            _ => return Err(CONVERSION_ERROR),
                        }
                    }
                    t if t == ab::CONTENT => {
                        content = f.bytes().map(<[u8]>::to_vec).unwrap_or_default()
                    }
                    t if t == ab::CONTENT_TYPE => a.content_type = text.to_owned(),
                    t if t == ab::CLIENT_ID => client_id = Some(text.to_owned()),
                    _ => return Err(CONVERSION_ERROR),
                }
            }
            // Throw new ConversionException("The attachment method ... is not suported.")`.
            if method != Some(1) {
                return Err(CONVERSION_ERROR);
            }
            a.size = content.len() as u64;
            a.data = base64::engine::general_purpose::STANDARD.encode(&content);
            work.push((Some(client_id.unwrap_or_default()), a));
        } else if cmd.tag == ab::DELETE {
            let mut reference = None;
            for f in &cmd.children {
                if f.tag == ab::FILE_REFERENCE {
                    reference = Some(url_decode(f.as_str().unwrap_or_default()));
                } else {
                    return Err(CONVERSION_ERROR);
                }
            }
            let reference = reference.ok_or(CONVERSION_ERROR)?;
            let parts: Vec<&str> = reference.split(':').collect();
            if !reference.starts_with("16:E:") || parts.len() != 4 || Some(parts[2]) != own_event {
                return Err(CONVERSION_ERROR);
            }
            if parts[3].is_empty() {
                return Err(CONVERSION_ERROR);
            }
            let current: Vec<PimAttachment> = work.iter().map(|w| w.1.clone()).collect();
            let Some(pos) = position(&current, parts[3]) else {
                return Err(SKIP);
            };
            work.remove(pos);
        } else {
            return Err(CONVERSION_ERROR);
        }
    }
    let all = ids(work.iter().map(|w| &w.1));
    for (w, id) in work.iter_mut().zip(&all) {
        w.1.id = id.clone();
    }
    let added = work
        .iter()
        .filter_map(|(c, a)| c.clone().map(|c| (c, a.id.clone())))
        .collect();
    *atts = work.into_iter().map(|(_, a)| a).collect();
    Ok(added)
}

/// Applies the `Attachments` of the client's ApplicationData to the appointment in `props` (16.0 and later); the stored
/// props and the added attachments (ClientId, index) come back.
pub fn apply_to_props(
    props: &serde_json::Value,
    data: &Element,
    own_event: Option<&str>,
) -> Result<(serde_json::Value, Vec<(String, String)>), i64> {
    let Some(node) = data.find(ab::ATTACHMENTS) else {
        return Ok((props.clone(), Vec::new()));
    };
    let mut c = CalendarItem::from_props(props);
    let added = apply_client(&mut c.attachments, node, own_event)?;
    Ok((c.to_props(), added))
}

/// A decoded `16:E:` reference: the appointment (item id) and the occurrence, and the attachment id.
pub struct Reference {
    pub item_id: i64,
    pub occurrence: Option<DateTime<Utc>>,
    pub attachment: String,
}

/// Parses a FileReference as the client sent it. `Err(true)` is a reference that does not decode at all, `Err(false)` one that decodes but names nothing of ours.
pub fn parse_reference(file_ref: &str) -> Result<Reference, bool> {
    let dec = url_decode(file_ref);
    let parts: Vec<&str> = dec.split(':').collect();
    if parts.len() != 4
        || parts[0] != "16"
        || parts[1] != "E"
        || parts[2].is_empty()
        || parts[3].is_empty()
    {
        return Err(true);
    }
    if !matches!(base64::engine::general_purpose::STANDARD.decode(parts[2]), Ok(b) if !b.is_empty())
    {
        return Err(true);
    }
    let Some((item_id, occurrence)) = parse_event_id(parts[2]) else {
        return Err(false);
    };
    Ok(Reference {
        item_id,
        occurrence,
        attachment: parts[3].to_owned(),
    })
}

/// The attachment a reference names in the appointment `c`: (name, content type, bytes).
pub fn attachment_of(c: &CalendarItem, r: &Reference) -> Option<(String, String, Vec<u8>)> {
    let exception = match r.occurrence {
        Some(at) => Some(c.exceptions.iter().find(|x| x.original_start == Some(at))?),
        None => None,
    };
    let list = effective(c, exception);
    let a = &list[position(list, &r.attachment)?];
    let ctype = if a.content_type.is_empty() {
        "application/octet-stream".to_owned()
    } else {
        a.content_type.clone()
    };
    Some((a.name.clone(), ctype, decode(a)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_round_trips() {
        let ev = event_id(42, None);
        let fr = file_reference(&ev, "a0123");
        assert!(fr.starts_with("16%3aE%3a"));
        let r = parse_reference(&fr).unwrap();
        assert_eq!((r.item_id, r.occurrence, r.attachment.as_str()), (42, None, "a0123"));
        let at = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let r = parse_reference(&file_reference(&event_id(7, Some(at)), "0")).unwrap();
        assert_eq!((r.item_id, r.occurrence), (7, Some(at)));
        assert_eq!(parse_reference("16%3aE%3a%21%3a1").err(), Some(true));
        assert_eq!(parse_reference("16%3aE%3aAAAA%3a1").err(), Some(false));
    }

    fn att(name: &str, data: &str) -> PimAttachment {
        PimAttachment { name: name.into(), data: data.into(), ..Default::default() }
    }

    #[test]
    fn ids_follow_the_attachment_not_its_position() {
        let mut atts = vec![att("a", "QQ=="), att("b", "Qg=="), att("b", "Qg==")];
        let before = ids(atts.iter());
        assert_eq!(before.iter().collect::<std::collections::HashSet<_>>().len(), 3, "identical attachments differ");
        for (a, id) in atts.iter_mut().zip(&before) {
            a.id = id.clone();
        }
        atts.remove(0);
        assert_eq!(ids(atts.iter()), before[1..]);
        // A list that stored no ids derives the same ones every time.
        assert_eq!(ids([att("a", "QQ==")].iter()), ids([att("a", "QQ==")].iter()));
        // A reference by position still resolves (references issued before ids existed).
        assert_eq!(position(&atts, "1"), Some(1));
        assert_eq!(position(&atts, "2"), None);
        assert_eq!(position(&atts, &before[2]), Some(1));
    }
}
