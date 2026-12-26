//! The voting properties of a TNEF part (`winmail.dat`, `application/ms-tnef`) of a message.
//!
//! Exchange converts every inbound message whose MIME carries a TNEF part into item properties
//! (`InboundMimeConverter.PromoteTnef` -> `InboundTnefConverter.ParseMapiProperties`, legacy TNEF for a part inside a multipart,
//! summary TNEF for a message that is only the part), so a reply that arrives over SMTP, EAS `SendMail`, EWS `MimeContent` or any
//! other MIME carrier with `PidLidVerbResponse` and `PidTagReportTag` in its TNEF is a vote at the arbitration mailbox
//! (`DecisionHandler.IsDecision` reads `VotingInfo.Response`). This reads just those two properties, bounded by the part's size.

use crate::delivery::Vote;

/// `TNEF_SIGNATURE`, `attMAPIProps`, `ATT_LEVEL_MESSAGE`.
const SIGNATURE: u32 = 0x223E_9F78;
const ATT_MAPI_PROPS: u32 = 0x0006_9003;
const LEVEL_MESSAGE: u8 = 1;
/// The largest part read: a vote is a few hundred bytes, the rest of a TNEF is attachments.
const MAX_PART: usize = 8 << 20;
const MAX_PROPS: u32 = 4096;
/// PSETID_Common {00062008-0000-0000-C000-000000000046} in its stored byte order.
const PSETID_COMMON: [u8; 16] = [0x08, 0x20, 0x06, 0x00, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46];
const LID_VERB_RESPONSE: u32 = 0x8524;

struct Cur<'a>(&'a [u8]);

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    /// Skips `n` bytes and the padding to a multiple of four.
    fn skip_padded(&mut self, n: usize) -> Option<()> {
        self.take(n.checked_add(3)? & !3).map(|_| ())
    }
    fn padded(&mut self, n: usize) -> Option<&'a [u8]> {
        let all = self.take(n.checked_add(3)? & !3)?;
        all.get(..n)
    }
}

/// The vote in the TNEF part of the MIME message `raw`, if there is one with a non-empty response.
pub fn vote_of_mime(raw: &[u8]) -> Option<Vote> {
    // Cheap exit: no TNEF part in the message.
    if !raw.windows(15).any(|w| w.eq_ignore_ascii_case(b"application/ms-t")) && !raw.windows(11).any(|w| w.eq_ignore_ascii_case(b"winmail.dat")) {
        return None;
    }
    let msg = mail_parser::MessageParser::default().parse(raw)?;
    for part in msg.root().parts() {
        if part.is_multipart() || !(part.is_content_type("application", "ms-tnef") || part.attachment_name().is_some_and(|n| n.eq_ignore_ascii_case("winmail.dat"))) {
            continue;
        }
        if part.decoded_len() <= MAX_PART
            && let Some(v) = vote_of_tnef(&part.decoded())
        {
            return Some(v);
        }
    }
    None
}

/// The vote in a TNEF stream.
pub fn vote_of_tnef(data: &[u8]) -> Option<Vote> {
    let mut c = Cur(data);
    if c.u32()? != SIGNATURE {
        return None;
    }
    c.u16()?; // legacy key
    let mut response = None;
    let mut report_tag = Vec::new();
    while !c.0.is_empty() {
        let level = c.u8()?;
        let id = c.u32()?;
        let len = usize::try_from(c.u32()?).ok()?;
        let body = c.take(len)?;
        c.u16()?; // checksum
        if level == LEVEL_MESSAGE && id == ATT_MAPI_PROPS {
            props(body, &mut response, &mut report_tag);
        }
    }
    response.filter(|r: &String| !r.is_empty()).map(|response| Vote { response, report_tag })
}

/// One `attMAPIProps` block. Stops at the first property it cannot size.
fn props(body: &[u8], response: &mut Option<String>, report_tag: &mut Vec<u8>) {
    let mut c = Cur(body);
    let Some(count) = c.u32() else { return };
    for _ in 0..count.min(MAX_PROPS) {
        let Some(tag) = c.u32() else { return };
        let (id, ptype) = ((tag >> 16) as u16, (tag & 0xFFFF) as u16);
        let mut common_lid = None;
        if id >= 0x8000 {
            let Some(guid) = c.take(16) else { return };
            let Some(kind) = c.u32() else { return };
            let Some(n) = c.u32() else { return };
            if kind == 1 {
                // A name: its byte length, then the UTF-16 name padded to four.
                if c.skip_padded(n as usize).is_none() {
                    return;
                }
            } else if guid == PSETID_COMMON {
                common_lid = Some(n);
            }
        }
        let multi = ptype & 0x1000 != 0;
        let base = ptype & 0x0FFF;
        let fixed = match base {
            0x0002 | 0x000B => Some(2usize),
            0x0003 | 0x0004 | 0x000A => Some(4),
            0x0005 | 0x0006 | 0x0007 | 0x0014 | 0x0040 => Some(8),
            0x0048 => Some(16),
            _ => None,
        };
        let wants_string = !multi && (base == 0x001F || base == 0x001E) && common_lid == Some(LID_VERB_RESPONSE);
        let wants_binary = !multi && base == 0x0102 && id == 0x0031;
        let values = if multi || fixed.is_none() {
            match c.u32() {
                Some(n) if n <= MAX_PROPS => n,
                _ => return,
            }
        } else {
            1
        };
        for _ in 0..values {
            match fixed {
                Some(n) => {
                    if c.skip_padded(n).is_none() {
                        return;
                    }
                }
                None => {
                    let Some(len) = c.u32().and_then(|l| usize::try_from(l).ok()) else { return };
                    let Some(v) = c.padded(len) else { return };
                    if wants_string {
                        *response = Some(if base == 0x001F {
                            let units: Vec<u16> = v.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
                            String::from_utf16_lossy(&units)
                        } else {
                            String::from_utf8_lossy(v).into_owned()
                        }
                        .trim_end_matches('\0')
                        .to_owned());
                    } else if wants_binary {
                        *report_tag = v.to_vec();
                    }
                }
            }
        }
    }
}

/// A TNEF stream (the content of a `winmail.dat`) carrying the two voting properties: what Outlook's TNEF writer makes of a
/// voting reply for the part this reads. For clients, tests and tools that have to send a vote as MIME.
pub fn encode_vote(response: &str, tag: &[u8]) -> Vec<u8> {
    let pad = |v: &mut Vec<u8>| while !v.len().is_multiple_of(4) { v.push(0) };
    let mut p = Vec::new();
    p.extend_from_slice(&2u32.to_le_bytes());
    // PidTagReportTag
    p.extend_from_slice(&0x0031_0102u32.to_le_bytes());
    p.extend_from_slice(&1u32.to_le_bytes());
    p.extend_from_slice(&(tag.len() as u32).to_le_bytes());
    p.extend_from_slice(tag);
    pad(&mut p);
    // PidLidVerbResponse
    p.extend_from_slice(&0x8000_001Fu32.to_le_bytes());
    p.extend_from_slice(&PSETID_COMMON);
    p.extend_from_slice(&0u32.to_le_bytes());
    p.extend_from_slice(&LID_VERB_RESPONSE.to_le_bytes());
    let units: Vec<u8> = response.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    p.extend_from_slice(&1u32.to_le_bytes());
    p.extend_from_slice(&(units.len() as u32).to_le_bytes());
    p.extend_from_slice(&units);
    pad(&mut p);
    let mut out = SIGNATURE.to_le_bytes().to_vec();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.push(LEVEL_MESSAGE);
    out.extend_from_slice(&ATT_MAPI_PROPS.to_le_bytes());
    out.extend_from_slice(&(p.len() as u32).to_le_bytes());
    out.extend_from_slice(&p);
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_response_and_the_report_tag() {
        let v = vote_of_tnef(&encode_vote("Approve", &[1, 2, 3, 4, 5])).unwrap();
        assert_eq!((v.response.as_str(), v.report_tag.as_slice()), ("Approve", &[1u8, 2, 3, 4, 5][..]));
    }

    #[test]
    fn truncated_or_foreign_data_is_no_vote() {
        let t = encode_vote("Reject", &[9; 16]);
        for cut in 0..t.len() {
            let _ = vote_of_tnef(&t[..cut]);
        }
        assert!(vote_of_tnef(&t[..t.len() - 20]).is_none());
        assert!(vote_of_tnef(b"not tnef at all").is_none());
    }
}
