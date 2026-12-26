//! What a hold does to a change of an item: under a litigation hold the item as it was is copied to Recoverable
//! Items\Versions before a change of a legally tracked property is saved, and under any hold the items in
//! Recoverable Items cannot be edited.
//!

use std::collections::BTreeSet;

use chrono::Utc;
use mail_parser::{AddressList, MessageParser};
use serde_json::Value;

use crate::{Error, Flags, Item, PropBlob, Result, Store};

/// The legally tracked parts a change touches.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Dirty {
    pub subject: bool,
    pub body: bool,
    pub recipients: bool,
    pub attachments: bool,
    /// Another tracked property: sender, times, place, a task's work.
    pub other: bool,
}

impl Dirty {
    pub fn any(self) -> bool {
        self.subject || self.body || self.recipients || self.attachments || self.other
    }

    fn merge(&mut self, o: Dirty) {
        self.subject |= o.subject;
        self.body |= o.body;
        self.recipients |= o.recipients;
        self.attachments |= o.attachments;
        self.other |= o.other;
    }

    /// The property names of the refusal text, as the lab gives them.
    fn reason(self) -> String {
        let mut r = Vec::new();
        if self.subject {
            r.push("MapiSubject|NormalizedSubjectInternal|ReplyForwardStatus");
        }
        if self.body {
            r.push("TextBody");
        }
        if self.recipients {
            r.push("RecipientCollection");
        }
        if self.attachments {
            r.push("AttachmentCollection");
        }
        r.join("|")
    }
}

/// A change about to be saved. `None` and empty mean "stays".
#[derive(Default)]
pub(crate) struct Proposed<'a> {
    pub subject: Option<&'a str>,
    pub raw: Option<&'a [u8]>,
    pub props: Option<&'a Value>,
    pub overlay_set: &'a [PropBlob],
    pub overlay_delete: &'a [u16],
    pub dates: bool,
    /// Something that is not tracked but is not a read flag either (categories, flags, class).
    pub untracked: bool,
}

/// `[LegalTracking]` properties a client writes as MAPI properties: subject, subject prefix, sender and representing,
/// display recipients, the body in its three forms, submit, delivery and creation time, display name.
const TRACKED_TAGS: [u16; 19] = [
    0x0037, 0x003D, 0x1000, 0x1009, 0x1013, 0x0C1A, 0x0C1D, 0x0C1E, 0x0C1F, 0x0042, 0x0064, 0x0065, 0x0E02, 0x0E03, 0x0E04, 0x0039, 0x0E06,
    0x3007, 0x3001,
];

/// The retention properties the Managed Folder Assistant stamps, also on items in Recoverable Items
/// (`COWSettings.IsMrmAction`).
const RETENTION_TAGS: [u16; 9] = [0x3018, 0x3019, 0x301A, 0x301B, 0x301C, 0x301D, 0x301E, 0x301F, 0x348A];

fn tag_dirty(id: u16) -> Dirty {
    let mut d = Dirty::default();
    match id {
        0x0037 | 0x003D => d.subject = true,
        0x1000 | 0x1009 | 0x1013 => d.body = true,
        0x0E02..=0x0E04 => d.recipients = true,
        _ => d.other = true,
    }
    d
}

struct Mime {
    subject: String,
    from: String,
    recipients: BTreeSet<String>,
    date: Option<i64>,
    body: (Vec<String>, Vec<String>),
    attachments: Vec<(String, Vec<u8>)>,
}

fn addresses(a: Option<AddressList<'_>>) -> Vec<String> {
    a.map(|a| a.mailboxes().map(|m| m.address().unwrap_or_default().to_ascii_lowercase()).collect()).unwrap_or_default()
}

fn mime(raw: &[u8]) -> Option<Mime> {
    let m = MessageParser::default().parse(raw)?;
    let text = |t: std::borrow::Cow<'_, str>| t.trim_end().replace("\r\n", "\n");
    Some(Mime {
        subject: m.subject().unwrap_or_default().to_owned(),
        from: addresses(m.from()).join(","),
        recipients: [("to:", m.to()), ("cc:", m.cc()), ("bcc:", m.bcc())]
            .into_iter()
            .flat_map(|(k, a)| addresses(a).into_iter().map(move |a| format!("{k}{a}")))
            .collect(),
        date: m.date().map(|d| d.to_timestamp()),
        body: (m.text_bodies().map(text).collect(), m.html_bodies().map(text).collect()),
        attachments: m.attachments().map(|p| (p.attachment_name().unwrap_or_default().to_owned(), p.decoded().into_owned())).collect(),
    })
}

fn mime_dirty(old: &[u8], new: &[u8]) -> Dirty {
    let (Some(a), Some(b)) = (mime(old), mime(new)) else {
        let changed = old != new;
        return Dirty { body: changed, ..Default::default() };
    };
    Dirty {
        subject: a.subject != b.subject,
        body: a.body != b.body,
        recipients: a.recipients != b.recipients,
        attachments: a.attachments != b.attachments,
        other: a.from != b.from || a.date != b.date,
    }
}

/// The tracked fields of an item without MIME content (calendar entry, task, note), by class: `CalendarItemBaseSchema`,
/// `CalendarItemInstanceSchema`, `TaskSchema`, `ItemSchema`.
fn json_dirty(class: &str, old: &Value, new: &Value) -> Dirty {
    let differs = |k: &str| old.get(k).filter(|v| !v.is_null()) != new.get(k).filter(|v| !v.is_null());
    let others: &[&str] = if class.starts_with("IPM.Appointment") || class.starts_with("IPM.Schedule") {
        &["start", "end", "all_day", "location", "organizer", "timezone", "end_timezone", "recurrence", "exceptions", "deleted_occurrences"]
    } else if class.starts_with("IPM.Task") {
        &["start", "due", "actual_work", "total_work", "recurrence"]
    } else {
        &[]
    };
    let attendees = |v: &Value| {
        v.get("attendees")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|a| a.get("email").and_then(Value::as_str).map(str::to_ascii_lowercase)).collect::<BTreeSet<_>>())
            .unwrap_or_default()
    };
    Dirty {
        subject: false,
        body: differs("body"),
        recipients: attendees(old) != attendees(new),
        attachments: differs("attachments"),
        other: others.iter().any(|k| differs(k)),
    }
}

/// Classes whose items never get a version: Exchange saves contacts as unsent messages, and drafts are skipped
/// (lab: a contact's `IsDraft` is true and no change of it makes a version); RSS posts are excluded by name.
fn never_versioned(class: &str) -> bool {
    ["IPM.Contact", "IPM.DistList", "IPM.Post.RSS"].iter().any(|c| class.starts_with(c))
}

impl Store {
    /// Checks a change of `item` against the holds of its mailbox before it is saved: an error inside Recoverable
    /// Items, and elsewhere the Versions folder the item as it is now must be copied to (`None`: no version).
    pub(crate) async fn hold_change(&self, item: &Item, change: &Proposed<'_>) -> Result<Option<i64>> {
        if item.flags.contains(Flags::ASSOCIATED) {
            return Ok(None);
        }
        let hold = self.hold(item.account_id).await?;
        let dumped = hold.any() && self.is_dumpster_folder(item.folder_id).await?;
        if !hold.any() || (!dumped && (!hold.litigation || item.flags.contains(Flags::DRAFT) || never_versioned(&item.item_class))) {
            return Ok(None);
        }
        let mut dirty = Dirty::default();
        let mut rewritten = false;
        if let (Some(new), true) = (change.raw, item.blob.is_some()) {
            let old = self.item_content(item).await?;
            dirty.merge(mime_dirty(&old, new));
            rewritten = old != new;
        } else if let Some(s) = change.subject {
            dirty.subject = s != item.subject;
        }
        if let (Some(p), true) = (change.props, item.blob.is_none()) {
            dirty.merge(json_dirty(&item.item_class, &item.props, p));
        }
        let old_overlay = if change.overlay_set.is_empty() && change.overlay_delete.is_empty() { Vec::new() } else { self.item_overlay(item.account_id, item.id).await? };
        for b in change.overlay_set {
            let id = (b.tag >> 16) as u16;
            if TRACKED_TAGS.contains(&id) && old_overlay.iter().find(|o| o.tag == b.tag).is_none_or(|o| o.value != b.value) {
                dirty.merge(tag_dirty(id));
            }
        }
        for id in change.overlay_delete {
            if TRACKED_TAGS.contains(id) && old_overlay.iter().any(|o| (o.tag >> 16) as u16 == *id) {
                dirty.merge(tag_dirty(*id));
            }
        }
        dirty.other |= change.dates;
        if dumped {
            let stamps = change.overlay_set.iter().map(|b| (b.tag >> 16) as u16).chain(change.overlay_delete.iter().copied());
            let other_stamp = stamps.into_iter().any(|id| !RETENTION_TAGS.contains(&id));
            let props = change.props.is_some_and(|p| *p != item.props);
            if dirty.any() || other_stamp || props || rewritten || change.untracked {
                return Err(Error::DumpsterUpdate(dirty.reason()));
            }
            return Ok(None);
        }
        if !dirty.any() {
            return Ok(None);
        }
        Ok(self.special_folder_opt(item.account_id, "rversions").await?.map(|f| f.id))
    }

    /// Copies the item as it is into `versions`, in the transaction that is about to change it.
    pub(crate) async fn save_version_tx(tx: &mut sqlx::SqliteConnection, item: &Item, versions: i64, modseq: i64) -> Result<()> {
        let id = crate::store::duplicate_tx(tx, item.id, versions, modseq).await?;
        sqlx::query("INSERT OR REPLACE INTO item_dumpster (item_id, account_id, orig_folder_id, deleted_at) VALUES (?, ?, ?, ?)")
            .bind(id)
            .bind(item.account_id)
            .bind(item.folder_id)
            .bind(Utc::now().timestamp())
            .execute(&mut *tx)
            .await?;
        Ok(())
    }
}
