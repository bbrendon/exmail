//! Items that have no stored MIME: appointments, contacts, tasks and notes, as an IMAP client sees them.
//!
//! Exchange lists every item of a folder over IMAP, whatever its class. The message is built by content conversion
//! when it is fetched (`ImapItemConverter`). When the conversion fails, `Imap4Message.IsNotRfc822Renderable` is set and
//! `NonRenderableItemConverter` answers with a short message that says the item could not be retrieved. Live capture
//! (lab, reatest1): every appointment, contact and task fails that way (subject `Retrieval using the IMAP4 protocol
//! failed for the following message: <uid>`), a note converts to a plain text message.

use chrono::{DateTime, Utc};
use ex_store::Item;

/// `Microsoft.Exchange.PopImap.Core.ProtocolBaseStrings` (SystemFromDisplayName, NotAvailable).
const SYSTEM_FROM: &str = "Microsoft Exchange Server 2010";
const NOT_AVAILABLE: &str = "Not available";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Appointment, contact, task: the conversion fails.
    NonRenderable,
    Note,
}

fn kind(class: &str) -> Option<Kind> {
    let c = class.to_ascii_lowercase();
    let is = |p: &str| c == p || c.starts_with(&format!("{p}."));
    if is("ipm.appointment") || is("ipm.contact") || is("ipm.distlist") || is("ipm.task") {
        Some(Kind::NonRenderable)
    } else if is("ipm.stickynote") {
        Some(Kind::Note)
    } else {
        None
    }
}

/// Whether the item is one an IMAP client sees as a message.
pub fn listed(item: &Item) -> bool {
    item.blob.is_some() || kind(&item.item_class).is_some()
}

/// The conversion of an item without stored MIME failed in
pub fn is_non_renderable(item: &Item) -> bool {
    item.blob.is_none() && kind(&item.item_class) == Some(Kind::NonRenderable)
}

/// The lab reports `1 1` as size and line
/// count of the single text part of the message built by `NonRenderableItemConverter`.
pub fn non_renderable_bodystructure(data: &[u8], extended: bool) -> Vec<u8> {
    let charset = if data.windows(15).any(|w| w == b"charset=\"utf-8\"") { "utf-8" } else { "us-ascii" };
    let tail = if extended { " NIL NIL NIL NIL" } else { "" };
    format!("(\"text\" \"plain\" (\"charset\" \"{charset}\") NIL NIL \"quoted-printable\" 1 1{tail})").into_bytes()
}

/// The message an IMAP client gets for an item without stored MIME.
/// `user` and `address` are the mailbox's user name and primary SMTP address (`To` of the failure message).
pub fn render(item: &Item, user: &str, address: &str) -> Vec<u8> {
    match kind(&item.item_class) {
        Some(Kind::Note) => render_note(item),
        _ => render_non_renderable(item.uid, &item.subject, &item.from_addr, item.sent_at, item.received_at, user, address),
    }
}

/// The size of the message [`render`] makes of an item without MIME, from the fields the covering IMAP listing
/// has (`Store::imap_other_index`); notes are not listed there (their message carries the note body).
#[allow(clippy::too_many_arguments)]
pub fn non_renderable_size(class: &str, uid: i64, subject: &str, from_addr: &str, sent_at: Option<DateTime<Utc>>, received_at: DateTime<Utc>, user: &str, address: &str) -> i64 {
    if kind(class) == Some(Kind::Note) {
        return 0;
    }
    render_non_renderable(uid, subject, from_addr, sent_at, received_at, user, address).len() as i64
}

/// `ExDateTime.ToString()` in the invariant en-US pattern, as `NonRenderableMessage` shows the sent date.
fn sent_date(t: DateTime<Utc>) -> String {
    t.format("%-m/%-d/%Y %-I:%M:%S %p").to_string()
}

#[allow(clippy::too_many_arguments)]
fn render_non_renderable(uid: i64, subject: &str, from_addr: &str, sent_at: Option<DateTime<Utc>>, received_at: DateTime<Utc>, user: &str, address: &str) -> Vec<u8> {
    let subject_line = format!("Retrieval using the IMAP4 protocol failed for the following message: {uid}");
    let subject = if subject.is_empty() { NOT_AVAILABLE } else { subject };
    let (name, email) = match crate::mime::parse_addresses(from_addr).into_iter().next() {
        Some(a) => {
            let email = match (&a.mailbox, &a.host) {
                (Some(m), Some(h)) => format!("{m}@{h}"),
                (Some(m), None) => m.clone(),
                _ => NOT_AVAILABLE.to_owned(),
            };
            (a.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| email.clone()), email)
        }
        None => (NOT_AVAILABLE.to_owned(), NOT_AVAILABLE.to_owned()),
    };
    let date = sent_date(sent_at.unwrap_or(received_at));
    let text = format!(
        "The server couldn't retrieve the following message:\r\n\r\nSubject: \"{subject}\"\r\nFrom: \"{name}\" (\"{email}\")\r\nSent date: {date}\r\n\r\nThe message hasn't been deleted. You might be able to view it using either Outlook or Outlook Web App. You can also contact the sender to find out what the message says."
    );
    let ascii = [subject_line.as_str(), user, text.as_str()].iter().all(|s| s.is_ascii());
    let charset = if ascii { "us-ascii" } else { "utf-8" };
    let mut out = String::new();
    out.push_str("MIME-Version: 1.0\r\n");
    out.push_str(&format!("Content-Type: text/plain; charset=\"{charset}\"\r\n"));
    out.push_str(&fold(&format!("From: {SYSTEM_FROM}")));
    out.push_str(&fold(&format!("To: {user} <{address}>")));
    out.push_str(&fold(&format!("Subject: {subject_line}")));
    out.push_str("Content-Transfer-Encoding: quoted-printable\r\n\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend(quoted_printable(text.as_bytes()));
    bytes
}

/// A note converts to a plain text message (live capture: Subject, Thread-Topic, Date, Message-ID, text/plain).
fn render_note(item: &Item) -> Vec<u8> {
    let note = ex_pim::Note::from_props(&item.props);
    let body = note.body.as_ref().map(|b| b.as_plain()).unwrap_or_default();
    let when = item.sent_at.unwrap_or(item.received_at);
    let ascii = item.subject.is_ascii() && body.is_ascii();
    let mut out = String::new();
    out.push_str(&fold(&format!("Subject: {}", item.subject)));
    out.push_str(&fold(&format!("Thread-Topic: {}", item.subject)));
    out.push_str(&format!("Date: {}\r\n", when.format("%a, %-d %b %Y %H:%M:%S +0000")));
    if let Some(id) = &item.message_id {
        out.push_str(&format!("Message-ID: <{}>\r\n", id.trim_matches(['<', '>'])));
    }
    out.push_str("Content-Language: en-US\r\nX-MS-Has-Attach:\r\nX-MS-TNEF-Correlator:\r\n");
    out.push_str(&format!("Content-Type: text/plain; charset=\"{}\"\r\n", if ascii { "us-ascii" } else { "utf-8" }));
    if !ascii {
        out.push_str("Content-Transfer-Encoding: quoted-printable\r\n");
    }
    out.push_str("MIME-Version: 1.0\r\n\r\n");
    let mut bytes = out.into_bytes();
    if ascii {
        bytes.extend(body.as_bytes());
    } else {
        bytes.extend(quoted_printable(body.as_bytes()));
    }
    bytes.extend(b"\r\n");
    bytes
}

/// Folds a header line at the last blank that keeps the line within 78 characters (`MimeWriter`).
fn fold(line: &str) -> String {
    let mut out = String::new();
    let mut cur = String::new();
    for (i, word) in line.split(' ').enumerate() {
        if i > 0 && cur.chars().count() + 1 + word.chars().count() > 78 {
            out.push_str(&cur);
            out.push_str("\r\n");
            cur = format!(" {word}");
        } else if i > 0 {
            cur.push(' ');
            cur.push_str(word);
        } else {
            cur.push_str(word);
        }
    }
    out.push_str(&cur);
    out.push_str("\r\n");
    out
}

/// Quoted-printable with lines of at most 76 characters including the soft break `=`; the text's own CRLF stay.
/// The last line of data without a line end is closed by a soft break (live capture).
fn quoted_printable(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut line = 0usize;
    let mut i = 0;
    while i < data.len() {
        let c = data[i];
        if c == b'\r' && data.get(i + 1) == Some(&b'\n') {
            out.extend(b"\r\n");
            line = 0;
            i += 2;
            continue;
        }
        let token: Vec<u8> = if c == b'=' || !(c == b' ' || (33..=126).contains(&c)) {
            format!("={c:02X}").into_bytes()
        } else {
            vec![c]
        };
        if line + token.len() > 75 {
            out.extend(b"=\r\n");
            line = 0;
        }
        line += token.len();
        out.extend(token);
        i += 1;
    }
    if line > 0 {
        out.extend(b"=\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(class: &str, subject: &str, uid: i64) -> Item {
        Item {
            id: uid,
            account_id: 1,
            folder_id: 1,
            uid,
            item_class: class.into(),
            subject: subject.into(),
            from_addr: String::new(),
            to_addrs: String::new(),
            message_id: None,
            sent_at: None,
            received_at: "2026-12-05T06:27:37Z".parse().unwrap(),
            size: 0,
            flags: Default::default(),
            keywords: vec![],
            blob: None,
            props: serde_json::json!({}),
            modseq: 1,
            created_modseq: 1,
            conv_id: None,
            conv_index: None,
        }
    }

    /// The message the lab Exchange returned for a contact (live capture, reatest1 Contacts UID 1).
    #[test]
    fn a_contact_renders_as_the_lab_does() {
        let got = render(&item("IPM.Contact", "Seed: Test team", 1), "reatest1", "reatest1@contoso.com");
        let want = "MIME-Version: 1.0\r\nContent-Type: text/plain; charset=\"us-ascii\"\r\nFrom: Microsoft Exchange Server 2010\r\nTo: reatest1 <reatest1@contoso.com>\r\nSubject: Retrieval using the IMAP4 protocol failed for the following message:\r\n 1\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nThe server couldn't retrieve the following message:\r\n\r\nSubject: \"Seed: Test team\"\r\nFrom: \"Not available\" (\"Not available\")\r\nSent date: 12/5/2026 6:27:37 AM\r\n\r\nThe message hasn't been deleted. You might be able to view it using either =\r\nOutlook or Outlook Web App. You can also contact the sender to find out wha=\r\nt the message says.=\r\n";
        assert_eq!(String::from_utf8(got).unwrap(), want);
    }

    /// A legacy DN is wrapped at 76 characters with `=3D` (live capture, reatest1 Calendar UID 1).
    #[test]
    fn long_lines_wrap_like_the_lab() {
        let src = "From: \"REA Test reatest1\" (\"/O=FIRST ORGANIZATION/OU=EXCHANGE ADMINISTRATIVE GROUP (FYDIBOHF23SPDLT)/CN=RECIPIENTS/CN=29A0CF0C9E8047BAABE79DE0B32C1D98-REATE\")";
        let got = String::from_utf8(quoted_printable(src.as_bytes())).unwrap();
        assert_eq!(
            got,
            "From: \"REA Test reatest1\" (\"/O=3DFIRST ORGANIZATION/OU=3DEXCHANGE ADMINISTR=\r\nATIVE GROUP (FYDIBOHF23SPDLT)/CN=3DRECIPIENTS/CN=3D29A0CF0C9E8047BAABE79DE0=\r\nB32C1D98-REATE\")=\r\n"
        );
    }

    #[test]
    fn classes() {
        assert!(listed(&item("IPM.Appointment.Occurrence", "a", 1)));
        assert!(listed(&item("IPM.StickyNote", "a", 1)));
        assert!(!listed(&item("IPM.Configuration.Foo", "a", 1)));
        assert!(is_non_renderable(&item("IPM.Task", "a", 1)));
        assert!(!is_non_renderable(&item("IPM.StickyNote", "a", 1)));
    }

    /// The size computed from the covering listing's fields is the size of the message IMAP serves.
    #[test]
    fn covering_fields_give_the_rendered_size() {
        let (user, address) = ("alice", "alice@example.test");
        for class in ["IPM.Appointment", "IPM.Appointment.Occurrence", "IPM.Contact", "IPM.Task", "IPM.DistList"] {
            let it = item(class, "Subject ünïcode", 17);
            let want = render(&it, user, address).len() as i64;
            let got = non_renderable_size(&it.item_class, it.uid, &it.subject, &it.from_addr, it.sent_at, it.received_at, user, address);
            assert_eq!(got, want, "{class}");
        }
    }
}
