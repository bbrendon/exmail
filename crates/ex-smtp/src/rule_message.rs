//! What the delivery-time rule evaluator knows about a message that comes from the MIME headers and structure.
//!
//! The values are the ones Exchange's inbound conversion promotes (`InboundMimeHeadersParser`,
//! `PureMimeMessage.DetectMessageType`, `PureCalendarMessage.FindMapiMessageClass`) and the transport's rules agent
//! adds (`MailboxRulesAgent.SetCalculatedProperties`). They feed the restrictions of the inbox rule conditions
//! (`ex_rules::restrict`).

use crate::mime;

/// 0 low, 1 normal, 2 high; the rule context reads a missing
/// importance as normal (`MessageContext.CalculatePropertyValue`).
pub(crate) fn importance(raw: &[u8]) -> i32 {
    let eq = |v: &str, w: &str| v.trim().eq_ignore_ascii_case(w);
    let ranked = |v: Option<&str>, high: &str, low: &str| match v {
        Some(v) if eq(v, high) => Some(2),
        Some(v) if eq(v, low) => Some(0),
        Some(v) if eq(v, "normal") => Some(1),
        _ => None,
    };
    let (imp, pri, ms, x) = (mime::header_value(raw, "importance"), mime::header_value(raw, "priority"), mime::header_value(raw, "x-msmail-priority"), mime::header_value(raw, "x-priority"));
    let v = if imp.is_some() {
        ranked(imp.as_deref(), "high", "low")
    } else if pri.is_some() {
        ranked(pri.as_deref(), "urgent", "non-urgent")
    } else if ms.is_some() {
        ranked(ms.as_deref(), "high", "low")
    } else if let Some(x) = x {
        // `XPriorityToImportance`: one digit, optionally followed by a non-digit (`1 (Highest)`).
        let b = x.trim().as_bytes();
        match b.first() {
            Some(c) if b.len() == 1 || !b[1].is_ascii_digit() => match c {
                b'1' | b'2' => Some(2),
                b'3' => Some(1),
                b'4' | b'5' => Some(0),
                _ => None,
            },
            _ => None,
        }
    } else {
        None
    };
    v.unwrap_or(1)
}

pub(crate) fn sensitivity(raw: &[u8]) -> i32 {
    match mime::header_value(raw, "sensitivity").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("personal") => 1,
        Some("private") => 2,
        Some("company-confidential") => 3,
        _ => 0,
    }
}

/// `InboundMimeHeadersParser.PromoteKeywords`: the `Keywords` header, split at commas and trimmed.
pub(crate) fn keywords(raw: &[u8]) -> Vec<String> {
    mime::header_value(raw, "keywords").map(|v| v.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect()).unwrap_or_default()
}

/// `MailboxRulesAgent.IsSigned`.
pub(crate) fn is_signed(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c == "ipm.note.secure.sign" || c == "ipm.note.smime.multipartsigned" || c.ends_with("smime.signed") || c.ends_with("smime.multipartsigned") || c.ends_with("smime.signedencrypted")
}

/// `MailboxRulesAgent.IsReadReceipt`.
pub(crate) fn is_read_receipt(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c.starts_with("report") && c.ends_with("ipnrn")
}

/// The message class the inbound conversion detects (`PureMimeMessage.DetectMessageType`); shared with the store,
/// which stores the class the whole conversion gives the message (`ex_store::mime_class::import_class`).
pub(crate) use ex_store::mime_class::message_class;

#[cfg(test)]
mod tests {
    use super::*;

    fn class(raw: &str) -> String {
        let raw = raw.replace('\n', "\r\n");
        let m = mail_parser::MessageParser::default().parse(raw.as_bytes()).unwrap();
        message_class(raw.as_bytes(), &m)
    }

    #[test]
    fn importance_follows_the_header_priority_of_the_inbound_parser() {
        let imp = |h: &str| importance(format!("{h}\r\n\r\nx").as_bytes());
        assert_eq!(imp("Subject: x"), 1);
        assert_eq!(imp("Importance: High"), 2);
        assert_eq!(imp("Importance: low"), 0);
        // Importance wins over every other header, even when it does not parse.
        assert_eq!(imp("Importance: urgent\r\nX-Priority: 1"), 1);
        assert_eq!(imp("Importance: Low\r\nX-Priority: 1"), 0);
        assert_eq!(imp("Priority: urgent"), 2);
        assert_eq!(imp("Priority: non-urgent"), 0);
        assert_eq!(imp("Priority: non-urgent\r\nX-Priority: 1"), 0);
        assert_eq!(imp("X-MSMail-Priority: High"), 2);
        assert_eq!(imp("X-MSMail-Priority: Low\r\nX-Priority: 1"), 0);
        assert_eq!(imp("X-Priority: 1 (Highest)"), 2);
        assert_eq!(imp("X-Priority: 4"), 0);
        assert_eq!(imp("X-Priority: 3"), 1);
        assert_eq!(imp("X-Priority: 10"), 1, "two digits do not parse");
    }

    #[test]
    fn sensitivity_and_keywords_come_from_their_headers() {
        let h = |s: &str| format!("{s}\r\n\r\nx").into_bytes();
        assert_eq!(sensitivity(&h("Sensitivity: Company-Confidential")), 3);
        assert_eq!(sensitivity(&h("Sensitivity: private")), 2);
        assert_eq!(sensitivity(&h("Sensitivity: weird")), 0);
        assert_eq!(keywords(&h("Keywords: Red, Blue ,,Green")), vec!["Red", "Blue", "Green"]);
    }

    #[test]
    fn signed_and_read_receipt_classes() {
        assert!(is_signed("IPM.Note.SMIME.MultipartSigned") && is_signed("ipm.note.secure.sign") && is_signed("IPM.Note.SMIME.SignedEncrypted"));
        assert!(!is_signed("IPM.Note.SMIME") && !is_signed("IPM.Note"));
        assert!(is_read_receipt("REPORT.IPM.Note.IPNRN") && !is_read_receipt("REPORT.IPM.Note.IPNNRN") && !is_read_receipt("IPM.Note.IPNRN"));
    }

    #[test]
    fn classes_of_mime_structures() {
        assert_eq!(class("From: a@b.c\nContent-Type: text/plain\n\nhi"), "IPM.Note");
        assert_eq!(class("Content-Type: application/pkcs7-mime; smime-type=enveloped-data\n\nxx"), "IPM.Note.SMIME");
        let signed = "Content-Type: multipart/signed; protocol=\"application/pkcs7-signature\"; boundary=b\n\n--b\nContent-Type: text/plain\n\nhi\n--b\nContent-Type: application/pkcs7-signature\n\nxx\n--b--\n";
        assert_eq!(class(signed), "IPM.Note.SMIME.MultipartSigned");
        let ndr = "Content-Type: multipart/report; report-type=delivery-status; boundary=b\n\n--b\nContent-Type: text/plain\n\nfailed\n--b\nContent-Type: message/delivery-status\n\nReporting-MTA: dns; x\n\nFinal-Recipient: rfc822; y@z\nAction: failed\nStatus: 5.1.1\n\n--b--\n";
        assert_eq!(class(ndr), "REPORT.IPM.Note.NDR");
        assert_eq!(class(&ndr.replace("Action: failed", "Action: delayed")), "REPORT.IPM.Note.Delayed.DR");
        let mdn = "Content-Type: multipart/report; report-type=disposition-notification; boundary=b\n\n--b\nContent-Type: text/plain\n\nread\n--b\nContent-Type: message/disposition-notification\n\nFinal-Recipient: rfc822; y@z\nDisposition: manual-action/MDN-sent-manually; displayed\n\n--b--\n";
        assert_eq!(class(mdn), "REPORT.IPM.Note.IPNRN");
        assert_eq!(class(&mdn.replace("displayed", "deleted")), "REPORT.IPM.Note.IPNNRN");
        assert_eq!(class("Content-Class: sharing\nContent-Type: text/plain\n\nx"), "IPM.Sharing");
        assert_eq!(class("X-MS-Exchange-Organization-StorageQuota: Warning\n\nx"), "IPM.Note.StorageQuotaWarning.Warning");
    }

    #[test]
    fn meeting_classes_come_from_the_icalendar_method_and_partstat() {
        let ical = |method: &str, extra: &str| format!("Content-Type: text/calendar; charset=utf-8\n\nBEGIN:VCALENDAR\nMETHOD:{method}\nBEGIN:VEVENT\n{extra}END:VEVENT\nEND:VCALENDAR\n");
        assert_eq!(class(&ical("REQUEST", "")), "IPM.Schedule.Meeting.Request");
        assert_eq!(class(&ical("PUBLISH", "")), "IPM.Schedule.Meeting.Request");
        assert_eq!(class(&ical("CANCEL", "")), "IPM.Schedule.Meeting.Canceled");
        assert_eq!(class(&ical("REPLY", "ATTENDEE;PARTSTAT=ACCEPTED:mailto:a@b.c\n")), "IPM.Schedule.Meeting.Resp.Pos");
        assert_eq!(class(&ical("REPLY", "ATTENDEE;CN=A;PARTSTAT=DECLINED:mailto:a@b.c\n")), "IPM.Schedule.Meeting.Resp.Neg");
        assert_eq!(class(&ical("REPLY", "ATTENDEE;PARTSTAT=TENTATIVE:mailto:a@b.c\n")), "IPM.Schedule.Meeting.Resp.Tent");
        assert_eq!(class(&ical("COUNTER", "")), "IPM.Note");
    }
}
