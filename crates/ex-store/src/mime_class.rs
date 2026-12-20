//! The message class Exchange's inbound content conversion gives a MIME message.
//!
//! Two stages, as in
//! 1. `PureMimeMessage.DetectMessageType` (`EmailMessage.MapiMessageClass`): [`message_class`], from the MIME
//!    structure and headers alone. The delivery-time rule evaluator uses this class.
//! 2. `InboundMimeConverter.ConvertToItemInternal`: a delivery or disposition report keeps its report class only
//!    when `TryPromoteDsnMdn` can promote it (well formed report part, recipients), and the class then names the
//!    class of the original message (`REPORT.<original class>.<suffix>`). Otherwise the item is an `IPM.Note`.
//!    [`import_class`] is the class the store gives a message it imports from MIME.

use mail_parser::{Message, MessageParser, MessagePart};

const DSN_ACTIONS: [(&str, &str); 5] = [("delivered", "DR"), ("expanded", "Expanded.DR"), ("relayed", "Relayed.DR"), ("delayed", "Delayed.DR"), ("failed", "NDR")];
const MDN_DISPOSITIONS: [(&str, &str); 6] = [("displayed", "IPNRN"), ("dispatched", "IPNRN"), ("processed", "IPNRN"), ("deleted", "IPNNRN"), ("denied", "IPNNRN"), ("failed", "IPNNRN")];

/// How deep a report's attached original is converted (an NDR of an NDR of ...); the client's message is untrusted.
const MAX_DEPTH: usize = 4;
/// Recipient groups read from a delivery status.
const MAX_REPORT_RECIPIENTS: usize = 12_288;

/// The first value of a header of the top-level header block, unfolded and trimmed.
fn header_value(raw: &[u8], name: &str) -> Option<String> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").or_else(|| raw.windows(2).position(|w| w == b"\n\n")).unwrap_or(raw.len());
    let text = String::from_utf8_lossy(&raw[..end]);
    let mut found: Option<String> = None;
    let mut in_match = false;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with([' ', '\t']) {
            if in_match && let Some(v) = found.as_mut() {
                v.push(' ');
                v.push_str(line.trim());
            }
            continue;
        }
        if found.is_some() {
            break;
        }
        in_match = line.split_once(':').is_some_and(|(n, _)| n.trim().eq_ignore_ascii_case(name));
        if in_match {
            found = line.split_once(':').map(|(_, v)| v.trim().to_owned());
        }
    }
    found
}

fn ctype_of(part: &MessagePart<'_>) -> String {
    part.content_type().map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("")).to_ascii_lowercase()).unwrap_or_else(|| "text/plain".into())
}

/// Drops `( ... )` comments (nested; not inside a quoted string;
/// a backslash escapes the next character) and trims.
fn remove_comments(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let (mut depth, mut quoted, mut escaped) = (0usize, false, false);
    for c in v.chars() {
        let mut keep = true;
        if escaped {
            escaped = false;
        } else {
            match c {
                '(' if !quoted => depth += 1,
                ')' if !quoted && depth > 0 => {
                    depth -= 1;
                    keep = false;
                }
                '"' if depth == 0 => quoted = !quoted,
                '\\' => escaped = true,
                _ => {}
            }
            keep &= depth == 0;
        }
        if keep {
            out.push(c);
        }
    }
    out.trim().to_owned()
}

/// One header group of a report part (`ReadMimeHeaders` / `ReadReportHeaders`: names ignore case, a later header
/// replaces an earlier one of the same name).
struct Group(Vec<(String, String)>);

impl Group {
    fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// The header groups of a `message/delivery-status` or `message/disposition-notification` part, separated by a
/// blank line (each further blank line is an empty group). Trailing empty groups are dropped.
fn report_groups(body: &str) -> Vec<Group> {
    let mut groups = vec![];
    let mut cur: Vec<(String, String)> = vec![];
    for line in body.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.trim().is_empty() {
            groups.push(Group(std::mem::take(&mut cur)));
        } else if line.starts_with([' ', '\t']) {
            if let Some((_, v)) = cur.last_mut() {
                v.push(' ');
                v.push_str(line.trim());
            }
        } else if let Some((n, v)) = line.split_once(':') {
            cur.push((n.trim().to_owned(), v.trim().to_owned()));
        }
    }
    groups.push(Group(cur));
    while groups.last().is_some_and(|g| g.0.is_empty()) {
        groups.pop();
    }
    groups
}

/// A later entry of the map replaces the suffix, an earlier one does not.
fn class_suffix(map: &[(&str, &'static str)], key: &str, suffix: &mut Option<&'static str>) {
    let mut open = suffix.is_none();
    for (k, v) in map {
        if !open && *suffix == Some(*v) {
            open = true;
        }
        if open && key.contains(k) {
            *suffix = Some(v);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReportKind {
    Dsn,
    Mdn,
}

/// A `multipart/report` whose second part is a delivery status or a
/// disposition notification; the `Action` (DSN, per-recipient groups after the per-message one) or `Disposition`
/// (MDN) values pick the class suffix.
fn detect_report(m: &Message<'_>) -> Option<(ReportKind, &'static str)> {
    let root = m.root_part();
    if ctype_of(&root) != "multipart/report" {
        return None;
    }
    let report = root.content_type().and_then(|c| c.attribute("report-type")).filter(|v| !v.is_empty())?.to_ascii_lowercase();
    let second = root.children().nth(1)?;
    let sc = ctype_of(&second);
    if sc != "message/delivery-status" && sc != "message/disposition-notification" {
        return None;
    }
    let body = String::from_utf8_lossy(&second.decoded()).into_owned();
    let groups = report_groups(&body);
    let (kind, field, map, skip): (_, _, &[(&str, &'static str)], _) = match report.as_str() {
        "delivery-status" => (ReportKind::Dsn, "action", &DSN_ACTIONS, 1),
        "disposition-notification" => (ReportKind::Mdn, "disposition", &MDN_DISPOSITIONS, 0),
        _ => return None,
    };
    let mut suffix = None;
    // `while (val != null && val.Count > 0)`: an empty group ends the scan.
    for g in groups.iter().skip(skip).take_while(|g| !g.0.is_empty()) {
        if let Some(v) = g.get(field) {
            class_suffix(map, &remove_comments(v).to_ascii_lowercase(), &mut suffix);
        }
    }
    suffix.map(|s| (kind, s))
}

fn type_value(v: &str) -> Option<(&str, &str)> {
    let (t, rest) = v.split_once(';')?;
    let t = t.trim();
    (!t.is_empty()).then(|| (t, rest.trim()))
}

fn is_of_class(class: &str, base: &str) -> bool {
    (class.len() == base.len() || (class.len() > base.len() && class.as_bytes()[base.len()] == b'.'))
        && class.get(..base.len()).is_some_and(|p| p.eq_ignore_ascii_case(base))
}

/// The `Original-Recipient`, else
/// the (required) `Final-Recipient`, as `type; address` with an address.
fn report_participant(g: &Group) -> Option<()> {
    let v = g.get("original-recipient").or_else(|| g.get("final-recipient"))?;
    let (_, addr) = type_value(v)?;
    (!addr.is_empty()).then_some(())
}

fn promote_dsn(groups: &[Group], class: &str) -> Option<()> {
    let first = groups.first()?;
    type_value(first.get("reporting-mta")?)?;
    let mut recipients = 0;
    for g in groups.iter().skip(1).take(MAX_REPORT_RECIPIENTS).filter(|g| !g.0.is_empty()) {
        g.get("status")?;
        let action = remove_comments(g.get("action")?);
        let (_, suffix) = DSN_ACTIONS.iter().find(|(k, _)| k.eq_ignore_ascii_case(&action))?;
        if !is_of_class(class, &format!("REPORT.IPM.Note.{suffix}")) {
            continue;
        }
        report_participant(g)?;
        if let Some(mta) = g.get("remote-mta") {
            type_value(mta)?;
        }
        recipients += 1;
    }
    (recipients > 0).then_some(())
}

/// Exactly one header group, with the participant and a
/// `Disposition`.
fn promote_mdn(groups: &[Group]) -> Option<()> {
    let [g] = groups else { return None };
    report_participant(g)?;
    g.get("disposition").map(|_| ())
}

/// The root's attachments (its parts after the body) are the
/// report part and optionally the original (`message/rfc822`, or `text/rfc822-headers` converted headers only);
/// the class becomes `ObjectClass.MakeReportClassName(original class, longest report suffix of the class)`.
/// `None`: the report is not well formed and the message is converted as an `IPM.Note`.
fn promote_report(m: &Message<'_>, kind: ReportKind, suffix: &str, depth: usize) -> Option<String> {
    let root = m.root_part();
    let attachments: Vec<_> = root.children().skip(1).collect();
    let expected = match kind {
        ReportKind::Dsn => "message/delivery-status",
        ReportKind::Mdn => "message/disposition-notification",
    };
    if attachments.is_empty() || attachments.len() > 2 || ctype_of(&attachments[0]) != expected {
        return None;
    }
    let body = String::from_utf8_lossy(&attachments[0].decoded()).into_owned();
    let groups = report_groups(&body);
    // The class `PureMimeMessage` gave the message.
    let class = format!("Report.IPM.Note.{suffix}");
    match kind {
        ReportKind::Dsn => promote_dsn(&groups, &class)?,
        ReportKind::Mdn => promote_mdn(&groups)?,
    }
    let mut original = "IPM.Note".to_owned();
    if let Some(o) = attachments.get(1) {
        let ct = ctype_of(o);
        let headers_only = ct == "text/rfc822-headers";
        if ct == "message/rfc822" || headers_only {
            let raw = o.decoded();
            if let Some(om) = MessageParser::default().parse(&raw) {
                // `PromoteAttachedMessage`: headers only are promoted with `PromoteHeadersOnly` (the detected class).
                original = if headers_only { message_class(&raw, &om) } else { converted_class(&raw, &om, depth + 1) };
            }
        }
    }
    // The longest of the DSN and MDN suffixes the class ends with (`ObjectClass.ReportClasses` special cases none here).
    let mut text: Option<&str> = None;
    for (_, v) in DSN_ACTIONS.iter().chain(MDN_DISPOSITIONS.iter()) {
        let ends = class.len() >= v.len() && class[class.len() - v.len()..].eq_ignore_ascii_case(v);
        if ends && text.is_none_or(|t| t.len() <= v.len()) {
            text = Some(v);
        }
    }
    text.map(|t| format!("REPORT.{original}.{t}"))
}

/// The class of a message after the whole inbound conversion: the detected class, with a report promoted
/// (`TryPromoteDsnMdn`) or else an `IPM.Note`.
fn converted_class(raw: &[u8], m: &Message<'_>, depth: usize) -> String {
    if depth <= MAX_DEPTH
        && let Some((kind, suffix)) = detect_report(m)
    {
        return promote_report(m, kind, suffix, depth).unwrap_or_else(|| "IPM.Note".into());
    }
    let class = message_class(raw, m);
    // A report that did not promote (only reachable past the depth bound) is converted as a note.
    if class.to_ascii_uppercase().starts_with("REPORT.") { "IPM.Note".into() } else { class }
}

/// The class the store gives a message it imports from MIME (delivery, IMAP APPEND, EWS `MimeContent`): a delivery
/// or disposition report gets its report class (`REPORT.IPM.Note.NDR`, `REPORT.IPM.Note.IPNRN`, ...), everything
/// else but S/MIME `IPM.Note`.
/// A signed or encrypted message gets `IPM.Note.SMIME` / `IPM.Note.SMIME.MultipartSigned` (`DetectSmime`).
// The other detected classes (quota, ...) are not stored from here yet; meeting messages get
// theirs from the Calendar Attendant.
pub fn import_class(raw: &[u8]) -> String {
    let ctype = header_value(raw, "content-type").unwrap_or_default().to_ascii_lowercase();
    // Outlook verifies and decrypts by the class (lab: tests/live/smime_probe.py).
    if ctype.contains("multipart/signed") || ctype.contains("pkcs7-mime") {
        return MessageParser::default().parse(raw).map(|m| message_class(raw, &m)).filter(|c| c.starts_with("IPM.Note.SMIME")).unwrap_or_else(|| "IPM.Note".into());
    }
    // DetectSharingMessage: the content class "Sharing" is a sharing invitation (what a calendar sharing message carries).
    if header_value(raw, "content-class").is_some_and(|v| v.trim().eq_ignore_ascii_case("sharing")) {
        return "IPM.Sharing".into();
    }
    if !ctype.contains("multipart/report") {
        return "IPM.Note".into();
    }
    match MessageParser::default().parse(raw) {
        Some(m) => match detect_report(&m) {
            Some((kind, suffix)) => promote_report(&m, kind, suffix, 0).unwrap_or_else(|| "IPM.Note".into()),
            None => "IPM.Note".into(),
        },
        None => "IPM.Note".into(),
    }
}

/// The message class the inbound conversion gives the message (`EmailMessage.MapiMessageClass`, which
/// `InboundMimeConverter.ConvertToItemInternal` writes to the item first). Detection order of `PureMimeMessage.DetectMessageType`:
/// voice mail, delivery and disposition reports, rights protected voice mail, UM partner, storage quota, approval
/// initiation, S/MIME, then (a normal message) the calendar part, sharing, the custom content classes and series meetings.
/// Report classes are written upper case here (`REPORT.IPM.Note.NDR`; object classes compare ignoring case).
pub fn message_class(raw: &[u8], m: &Message<'_>) -> String {
    let root = m.root_part();
    let ctype = ctype_of(&root);
    let content_class = header_value(raw, "content-class").map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let cc = |s: &str| content_class.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(s));
    // DetectVoiceMessage: a content class of voice mail and only audio attachments.
    let audio = |c: &str| matches!(c, "audio/wav" | "audio/wma" | "audio/mp3" | "audio/gsm");
    if content_class.is_some() && m.attachments().all(|a| audio(&ctype_of(&a))) {
        for (value, class) in [("voice", "IPM.Note.Microsoft.Voicemail.UM"), ("voice-ca", "IPM.Note.Microsoft.Voicemail.UM.CA"), ("voice-uc", "IPM.Note.Microsoft.Conversation.Voice"), ("missedcall", "IPM.Note.Microsoft.Missed.Voice")] {
            if cc(value) {
                return class.into();
            }
        }
    }
    // DetectDsnOrMdn: the second part of a multipart/report tells what happened.
    if let Some((_, s)) = detect_report(m) {
        return format!("REPORT.IPM.Note.{s}");
    }
    // DetectRightsProtectedMessage: multipart/mixed of exactly two parts, the second a rights protected message.
    if ctype == "multipart/mixed" && root.children().len() == 2 && root.children().nth(1).is_some_and(|p| ctype_of(&p) == "application/x-microsoft-rpmsg-message") {
        for class in ["IPM.Note.rpmsg.Microsoft.Voicemail.UM.CA", "IPM.Note.rpmsg.Microsoft.Voicemail.UM"] {
            if cc(class) {
                return class.into();
            }
        }
    }
    if cc("MS-Exchange-UM-Partner") {
        return "IPM.Note.Microsoft.Partner.UM".into();
    }
    if let Some(q) = header_value(raw, "x-ms-exchange-organization-storagequota") {
        for (value, class) in [("warning", "IPM.Note.StorageQuotaWarning.Warning"), ("send", "IPM.Note.StorageQuotaWarning.Send"), ("sendreceive", "IPM.Note.StorageQuotaWarning.SendReceive")] {
            if q.trim().eq_ignore_ascii_case(value) {
                return class.into();
            }
        }
    }
    if header_value(raw, "x-ms-exchange-organization-approval-initiator").is_some() {
        return "IPM.Microsoft.Approval.Initiation".into();
    }
    // DetectSmime.
    match ctype.as_str() {
        "application/pkcs7-mime" | "application/x-pkcs7-mime" => {
            let t = root.content_type().and_then(|c| c.attribute("smime-type")).map(str::to_ascii_lowercase);
            if matches!(t.as_deref(), None | Some("signed-data" | "enveloped-data" | "certs-only")) {
                return "IPM.Note.SMIME".into();
            }
        }
        "multipart/signed" if root.children().len() == 2 => {
            let kids: Vec<_> = root.children().collect();
            if matches!(ctype_of(&kids[1]).as_str(), "application/pkcs7-signature" | "application/x-pkcs7-signature" | "application/pgp-signature") {
                return if matches!(ctype_of(&kids[0]).as_str(), "application/pkcs7-mime" | "application/x-pkcs7-mime") { "IPM.Note.SMIME".into() } else { "IPM.Note.SMIME.MultipartSigned".into() };
            }
        }
        _ => {}
    }
    // The calendar part (`PureCalendarMessage.FindMapiMessageClass`).
    if let Some(cal) = m.parts().find(|p| ctype_of(p) == "text/calendar") {
        let body = cal.text().map(|t| t.into_owned()).unwrap_or_default();
        return calendar_class(&body, cal.content_type().and_then(|c| c.attribute("method")));
    }
    // DetectSharingMessage, DetectCustomClassMessage, DetectSeriesMeetingMessage.
    if let Some(v) = &content_class {
        let lower = v.to_ascii_lowercase();
        if lower == "sharing" {
            return "IPM.Sharing".into();
        }
        if let Some(s) = lower.strip_prefix("seriesmeeting.") {
            return match s {
                "request" => "IPM.MeetingMessageSeries.Request",
                "cancellation" => "IPM.MeetingMessageSeries.Canceled",
                "response.pos" | "response.neg" => "IPM.MeetingMessageSeries.Resp.Pos",
                "response.ten" => "IPM.MeetingMessageSeries.Resp.Tent",
                _ => "IPM.Note",
            }
            .into();
        }
        match lower.as_str() {
            "rss" => return "IPM.Post.RSS".into(),
            "ms-oms-sms" => return "IPM.Note.Mobile.SMS".into(),
            "ms-oms-mms" => return "IPM.Note.Mobile.MMS".into(),
            _ => {}
        }
        if let Some(rest) = lower.strip_prefix("urn:content-class:custom.") {
            // The original spelling is kept (`headerValue.Substring`).
            return format!("IPM.Note.Custom.{}", &v[v.len() - rest.len()..]);
        }
    }
    "IPM.Note".into()
}

/// `PureCalendarMessage.FindMapiMessageClass`: the iCalendar METHOD (the `method` parameter of the content type when the
/// body has none) picks the class; a reply's PARTSTAT picks the response.
fn calendar_class(body: &str, ctype_method: Option<&str>) -> String {
    let line = |name: &str| {
        body.replace("\r\n ", "").lines().find_map(|l| {
            let (n, v) = l.split_once(':')?;
            (n.trim().eq_ignore_ascii_case(name)).then(|| v.trim().to_owned())
        })
    };
    let method = line("METHOD").or_else(|| ctype_method.map(str::to_owned)).unwrap_or_default();
    let method = method.trim().to_ascii_uppercase();
    match method.as_str() {
        "PUBLISH" | "REQUEST" => "IPM.Schedule.Meeting.Request".into(),
        "CANCEL" => "IPM.Schedule.Meeting.Canceled".into(),
        "REPLY" => {
            let status = body
                .replace("\r\n ", "")
                .lines()
                .filter(|l| l.to_ascii_uppercase().starts_with("ATTENDEE"))
                .find_map(|l| l.to_ascii_uppercase().split(';').find_map(|p| p.strip_prefix("PARTSTAT=").map(|s| s.split(':').next().unwrap_or("").to_owned())));
            match status.as_deref() {
                Some("ACCEPTED") => "IPM.Schedule.Meeting.Resp.Pos",
                Some("DECLINED") => "IPM.Schedule.Meeting.Resp.Neg",
                _ => "IPM.Schedule.Meeting.Resp.Tent",
            }
            .into()
        }
        _ => "IPM.Note".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crlf(s: &str) -> Vec<u8> {
        s.replace('\n', "\r\n").into_bytes()
    }

    const NDR: &str = "From: postmaster@x.test\nContent-Type: multipart/report; report-type=delivery-status; boundary=b\n\n--b\nContent-Type: text/plain\n\nfailed\n--b\nContent-Type: message/delivery-status\n\nReporting-MTA: dns; x.test\n\nFinal-Recipient: rfc822; y@z.test\nAction: failed\nStatus: 5.1.1\n\n--b\nContent-Type: text/rfc822-headers\n\nFrom: a@x.test\nSubject: hi\n\n--b--\n";
    const MDN: &str = "Content-Type: multipart/report; report-type=disposition-notification; boundary=b\n\n--b\nContent-Type: text/plain\n\nread\n--b\nContent-Type: message/disposition-notification\n\nFinal-Recipient: rfc822; y@z.test\nDisposition: manual-action/MDN-sent-manually; displayed\n\n--b--\n";

    #[test]
    fn reports_get_their_report_class() {
        assert_eq!(import_class(&crlf(NDR)), "REPORT.IPM.Note.NDR");
        assert_eq!(import_class(&crlf(&NDR.replace("Action: failed", "Action: delivered"))), "REPORT.IPM.Note.DR");
        assert_eq!(import_class(&crlf(&NDR.replace("Action: failed", "Action: delayed (retrying)"))), "REPORT.IPM.Note.Delayed.DR");
        assert_eq!(import_class(&crlf(&NDR.replace("Action: failed", "Action: relayed"))), "REPORT.IPM.Note.Relayed.DR");
        assert_eq!(import_class(&crlf(&NDR.replace("Action: failed", "Action: expanded"))), "REPORT.IPM.Note.Expanded.DR");
        assert_eq!(import_class(&crlf(MDN)), "REPORT.IPM.Note.IPNRN");
        assert_eq!(import_class(&crlf(&MDN.replace("displayed", "deleted"))), "REPORT.IPM.Note.IPNNRN");
        // A failed and a delivered recipient: "failed" comes later in the map, so the report is an NDR.
        let mixed = NDR.replace("Status: 5.1.1\n", "Status: 5.1.1\n\nFinal-Recipient: rfc822; w@z.test\nAction: delivered\nStatus: 2.0.0\n");
        assert_eq!(import_class(&crlf(&mixed)), "REPORT.IPM.Note.NDR");
    }

    #[test]
    fn the_original_message_class_is_part_of_the_report_class() {
        let signed = "From: a@x.test\nContent-Type: multipart/signed; protocol=\"application/pkcs7-signature\"; boundary=s\n\n--s\nContent-Type: text/plain\n\nhi\n--s\nContent-Type: application/pkcs7-signature\n\nxx\n--s--\n";
        let ndr = NDR.replace("Content-Type: text/rfc822-headers\n\nFrom: a@x.test\nSubject: hi\n", &format!("Content-Type: message/rfc822\n\n{signed}"));
        assert_eq!(import_class(&crlf(&ndr)), "REPORT.IPM.Note.SMIME.MultipartSigned.NDR");
        assert_eq!(import_class(&crlf(signed)), "IPM.Note.SMIME.MultipartSigned");
        assert_eq!(import_class(b"Content-Type: application/pkcs7-mime; smime-type=enveloped-data\r\n\r\nxx"), "IPM.Note.SMIME");
        for ordinary in ["multipart/signed; boundary=s", "application/pkcs7-mime; smime-type=other", "text/plain"] {
            assert_eq!(import_class(format!("Content-Type: {ordinary}\r\n\r\nhi").as_bytes()), "IPM.Note");
        }
        let invite = "From: a@x.test\nContent-Type: text/calendar; method=REQUEST\n\nBEGIN:VCALENDAR\nMETHOD:REQUEST\nEND:VCALENDAR\n";
        let ndr = NDR.replace("Content-Type: text/rfc822-headers\n\nFrom: a@x.test\nSubject: hi\n", &format!("Content-Type: message/rfc822\n\n{invite}"));
        assert_eq!(import_class(&crlf(&ndr)), "REPORT.IPM.Schedule.Meeting.Request.NDR");
    }

    #[test]
    fn malformed_reports_are_notes() {
        // Another report type.
        assert_eq!(import_class(&crlf(&NDR.replace("report-type=delivery-status", "report-type=feedback-report"))), "IPM.Note");
        // A recipient without Status, an unknown action, no Reporting-MTA, no recipient address.
        assert_eq!(import_class(&crlf(&NDR.replace("Status: 5.1.1\n", ""))), "IPM.Note");
        assert_eq!(import_class(&crlf(&NDR.replace("Action: failed", "Action: failed-ish"))), "IPM.Note");
        assert_eq!(import_class(&crlf(&NDR.replace("Reporting-MTA: dns; x.test\n", "X-Other: 1\n"))), "IPM.Note");
        assert_eq!(import_class(&crlf(&NDR.replace("Final-Recipient: rfc822; y@z.test", "Final-Recipient: y@z.test"))), "IPM.Note");
        // Three attachments.
        let three = NDR.replace("--b--", "--b\nContent-Type: text/plain\n\nmore\n--b--");
        assert_eq!(import_class(&crlf(&three)), "IPM.Note");
        // The report part does not match the report type.
        assert_eq!(import_class(&crlf(&MDN.replace("report-type=disposition-notification", "report-type=delivery-status"))), "IPM.Note");
        // An MDN with two groups.
        assert_eq!(import_class(&crlf(&MDN.replace("displayed\n", "displayed\n\nX-Extra: 1\n"))), "IPM.Note");
        assert_eq!(import_class(b"Subject: x\r\n\r\nbody"), "IPM.Note");
    }

    #[test]
    fn comments_are_removed() {
        assert_eq!(remove_comments("failed (bad (nested)) "), "failed");
        assert_eq!(remove_comments("\"a (b)\" c"), "\"a (b)\" c");
    }
}

const INLINE_IMAGE_TYPES: [&str; 7] = ["image/jpeg", "image/jpg", "image/pjpeg", "image/gif", "image/bmp", "image/png", "image/x-png"];

/// Does this attachment part of a stored message carry `ATT_MHTML_REF` (PidTagAttachFlags 0x3714 bit 4, `Attachment.IsInline`)?
///
/// Whether the HTML refers to the image does not matter.
/// Not ported: the generated Content-ID of parts of a mixed-content body (`mixedBodyPart`).
pub fn is_inline_attachment(msg: &Message<'_>, part: &MessagePart<'_>) -> bool {
    if !msg.html_body().any(|p| matches!(p.kind(), mail_parser::PartKind::Html)) {
        return false;
    }
    let disposition = part.content_disposition().map(|d| d.ctype().to_ascii_lowercase());
    if disposition.as_deref() == Some("attachment") {
        return false;
    }
    let ct = part.content_type().map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("")).to_ascii_lowercase()).unwrap_or_default();
    if !INLINE_IMAGE_TYPES.contains(&ct.as_str()) {
        return false;
    }
    let ext_ok = part
        .attachment_name()
        .and_then(|n| n.rsplit_once('.'))
        .is_some_and(|(_, e)| matches!(e.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "jpe" | "gif" | "bmp" | "png"));
    if ct == "image/jpg" && !ext_ok {
        return false; // DefaultHtmlCallbacks.IsInlineImage knows image/jpeg, not image/jpg: only the extension can qualify it
    }
    let cid = part.content_id().is_some_and(|c| !c.trim_matches(['<', '>', ' ']).is_empty());
    let loc = part.content_location().is_some_and(|l| !l.trim().is_empty());
    let related = part.parent().and_then(|p| p.content_type().map(|c| c.ctype().eq_ignore_ascii_case("multipart") && c.subtype().is_some_and(|s| s.eq_ignore_ascii_case("related")))).unwrap_or(false);
    let mhtml = related || (disposition.as_deref() == Some("inline") && (cid || loc));
    mhtml && (cid || loc)
}

#[cfg(test)]
mod inline_tests {
    use super::*;

    fn inline_of(raw: &str) -> Vec<(String, bool)> {
        let msg = MessageParser::default().parse(raw.as_bytes()).unwrap();
        msg.parts().filter(|p| p.content_type().is_some_and(|c| c.ctype() == "image" || c.ctype() == "application")).map(|p| (p.attachment_name().unwrap_or_default().to_owned(), is_inline_attachment(&msg, &p))).collect()
    }

    const HEAD: &str = "From: a@example.net\r\nTo: b@example.net\r\nSubject: s\r\nMIME-Version: 1.0\r\n";

    #[test]
    fn cid_image_in_multipart_related_is_inline() {
        let raw = format!("{HEAD}Content-Type: multipart/related; boundary=R\r\n\r\n--R\r\nContent-Type: text/html\r\n\r\n<img src=\"cid:img1\">\r\n--R\r\nContent-Type: image/png; name=\"pic.png\"\r\nContent-ID: <img1>\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0K\r\n--R--\r\n");
        assert_eq!(inline_of(&raw), vec![("pic.png".into(), true)]);
    }

    #[test]
    fn inline_disposition_with_a_content_id_is_inline_without_a_reference_in_the_html() {
        let raw = format!("{HEAD}Content-Type: multipart/mixed; boundary=M\r\n\r\n--M\r\nContent-Type: text/html\r\n\r\n<p>no image here</p>\r\n--M\r\nContent-Type: image/gif; name=\"a.gif\"\r\nContent-Disposition: inline; filename=\"a.gif\"\r\nContent-ID: <x@y>\r\nContent-Transfer-Encoding: base64\r\n\r\nR0lGODlh\r\n--M\r\nContent-Type: image/png; name=\"b.png\"\r\nContent-Disposition: inline; filename=\"b.png\"\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0K\r\n--M--\r\n");
        // b.png is inline by disposition but has neither Content-ID nor Content-Location: a regular attachment.
        assert_eq!(inline_of(&raw), vec![("a.gif".into(), true), ("b.png".into(), false)]);
    }

    #[test]
    fn a_normal_attachment_and_non_images_and_plain_bodies_are_not_inline() {
        let raw = format!("{HEAD}Content-Type: multipart/mixed; boundary=M\r\n\r\n--M\r\nContent-Type: text/html\r\n\r\n<p>x</p>\r\n--M\r\nContent-Type: image/png; name=\"p.png\"\r\nContent-Disposition: attachment; filename=\"p.png\"\r\nContent-ID: <p1>\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0K\r\n--M\r\nContent-Type: application/pdf; name=\"d.pdf\"\r\nContent-Disposition: inline; filename=\"d.pdf\"\r\nContent-ID: <d1>\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0x\r\n--M--\r\n");
        assert_eq!(inline_of(&raw), vec![("p.png".into(), false), ("d.pdf".into(), false)]);
        let plain = format!("{HEAD}Content-Type: multipart/related; boundary=R\r\n\r\n--R\r\nContent-Type: text/plain\r\n\r\nhi\r\n--R\r\nContent-Type: image/png; name=\"pic.png\"\r\nContent-ID: <img1>\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0K\r\n--R--\r\n");
        assert_eq!(inline_of(&plain), vec![("pic.png".into(), false)], "a text body: no MHTML flag");
    }
}
