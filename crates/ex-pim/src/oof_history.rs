//! The OOF history: who was already answered by which OOF rule.
//!
//! Exchange keeps it as the binary property `PidTagOofHistory` (0x3FE30102) of the "Freebusy Data" folder in the
//! non-IPM subtree: `01 01 <entry count: i32 LE>` followed by the entries, each `<property count>` and then per
//! property `<id> <len: u16 LE> <bytes>` (id 1 the sender address as ASCII, id 2 the global id of the OOF rule).
//! The history is consulted per rule: a sender is answered once by each rule.
// Microsoft.Exchange.InfoWorker.Common.OOF.OofHistory (ClearOofHistory, RemoveOofHistoryEntriesWithProperty).

use ex_store::{PropBlob, Store};

/// `PropTag.OofHistory`.
pub const TAG: u32 = 0x3FE3_0102;
/// The special folder that holds the property.
pub const FOLDER: &str = "freebusydata";
/// `OofHistory.HistoryEntryLimit`.
pub const ENTRY_LIMIT: usize = 10_000;
/// `OofHistory.MaxPropertyValueLength`.
pub const MAX_VALUE: usize = 1000;

const INITIAL: [u8; 6] = [1, 1, 0, 0, 0, 0];
const PROP_SENDER: u8 = 1;
const PROP_RULE: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    props: Vec<(u8, Vec<u8>)>,
}

impl Entry {
    fn value(&self, id: u8) -> &[u8] {
        self.props.iter().rev().find(|(i, _)| *i == id).map_or(&[][..], |(_, v)| v.as_slice())
    }
}

/// `Encoding.ASCII.GetBytes`: characters outside ASCII become `?`.
pub fn ascii(s: &str) -> Vec<u8> {
    s.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).collect()
}

/// Parses the entries; `Err` when the data is corrupt (the history is then discarded and rebuilt).
/// `valid` holds the entries read before a corruption was found.
fn parse(bytes: &[u8]) -> (Vec<Entry>, bool) {
    if bytes.len() < 6 {
        return (Vec::new(), false);
    }
    let count = i32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
    if count < 0 {
        return (Vec::new(), false);
    }
    let count = (count as usize).min(ENTRY_LIMIT);
    let mut pos = 6;
    let mut out = Vec::new();
    for _ in 0..count {
        let Some(&n) = bytes.get(pos) else { return (out, false) };
        pos += 1;
        let mut props = Vec::new();
        for _ in 0..n {
            let (Some(&id), Some(len)) = (bytes.get(pos), bytes.get(pos + 1..pos + 3)) else { return (out, false) };
            let len = usize::from(u16::from_le_bytes([len[0], len[1]]));
            if len > MAX_VALUE {
                return (out, false);
            }
            pos += 3;
            let Some(v) = bytes.get(pos..pos + len) else { return (out, false) };
            props.push((id, v.to_vec()));
            pos += len;
        }
        out.push(Entry { props });
    }
    (out, true)
}

fn serialize(entries: &[Entry]) -> Vec<u8> {
    let mut out = INITIAL.to_vec();
    out[2..6].copy_from_slice(&(entries.len() as i32).to_le_bytes());
    for e in entries {
        out.push(e.props.len().min(255) as u8);
        for (id, v) in e.props.iter().take(255) {
            out.push(*id);
            out.extend_from_slice(&(v.len() as u16).to_le_bytes());
            out.extend_from_slice(v);
        }
    }
    out
}

/// One mailbox's OOF history, loaded into memory.
#[derive(Debug, Clone)]
pub struct OofHistory {
    bytes: Vec<u8>,
    /// The property did not exist (or was found corrupt and replaced): there is nothing to match.
    is_new: bool,
    /// The bytes differ from what the store holds.
    dirty: bool,
}

impl OofHistory {
    /// `None`: the property does not exist yet.
    pub fn from_stored(stored: Option<Vec<u8>>) -> Self {
        match stored {
            Some(bytes) => OofHistory { bytes, is_new: false, dirty: false },
            None => OofHistory { bytes: INITIAL.to_vec(), is_new: true, dirty: false },
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    fn replace_corrupt(&mut self) {
        self.bytes = INITIAL.to_vec();
        self.is_new = true;
        self.dirty = true;
    }

    /// `OofHistory.ShouldSendOofReply`: false when the sender was already answered by this rule. A corrupt history
    /// is thrown away and the reply is sent.
    pub fn should_send(&mut self, sender: &[u8], rule: &[u8]) -> bool {
        if self.is_new {
            return true;
        }
        let (entries, ok) = parse(&self.bytes);
        if self.bytes.len() < 6 || !ok {
            self.replace_corrupt();
            return true;
        }
        !entries.iter().any(|e| e.value(PROP_SENDER) == sender && e.value(PROP_RULE) == rule)
    }

    /// `OofHistory.AppendEntry`: false when the entry was not recorded (history full or values too long).
    pub fn append(&mut self, sender: &[u8], rule: &[u8]) -> bool {
        let count = self.header_count();
        if count >= ENTRY_LIMIT || sender.len() > MAX_VALUE || rule.len() > MAX_VALUE {
            return false;
        }
        let mut entry = vec![2u8];
        for (id, v) in [(PROP_SENDER, sender), (PROP_RULE, rule)] {
            entry.push(id);
            entry.extend_from_slice(&(v.len() as u16).to_le_bytes());
            entry.extend_from_slice(v);
        }
        if self.is_new {
            self.bytes = INITIAL.to_vec();
        }
        self.bytes.extend_from_slice(&entry);
        self.bytes[2..6].copy_from_slice(&((count + 1) as i32).to_le_bytes());
        self.is_new = false;
        self.dirty = true;
        true
    }

    /// `RemoveOofHistoryEntriesWithProperty` for the rule id: forgets whom the rule answered.
    pub fn remove_rule(&mut self, rule: &[u8]) {
        if self.is_new || self.bytes.len() < 7 {
            return;
        }
        let (entries, _) = parse(&self.bytes);
        let kept: Vec<Entry> = entries.iter().filter(|e| e.value(PROP_RULE) != rule).cloned().collect();
        if kept.len() != entries.len() {
            self.bytes = serialize(&kept);
            self.dirty = true;
        }
    }

    /// `ClearOofHistory(oofEnabled: false)`: back to the initial value.
    pub fn reset(&mut self) {
        if !self.is_new && self.bytes != INITIAL {
            self.bytes = INITIAL.to_vec();
            self.dirty = true;
        }
    }

    pub fn entry_count(&self) -> usize {
        self.header_count()
    }

    /// `OofHistoryReader.EntryCount`: the stored count, at most the limit.
    fn header_count(&self) -> usize {
        if self.is_new || self.bytes.len() < 6 {
            return 0;
        }
        let c = i32::from_le_bytes([self.bytes[2], self.bytes[3], self.bytes[4], self.bytes[5]]);
        (c.max(0) as usize).min(ENTRY_LIMIT)
    }

    /// Reads the history of a mailbox; `None` when the mailbox has no "Freebusy Data" folder (Exchange then skips the
    /// history: `OofHistoryFolderMissing`).
    pub async fn load(store: &Store, account_id: i64) -> Option<(OofHistory, i64)> {
        let folder = store.special_folder(account_id, FOLDER).await.ok()?;
        let props = store.folder_overlay(account_id, folder.id).await.ok()?;
        let stored = props.into_iter().find(|p| p.tag == TAG).map(|p| p.value);
        Some((OofHistory::from_stored(stored), folder.id))
    }

    /// Writes the history back when it changed.
    pub async fn save(&mut self, store: &Store, account_id: i64, folder_id: i64) -> ex_store::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        store.set_folder_overlay(account_id, folder_id, &[PropBlob { tag: TAG, value: self.bytes.clone() }], &[]).await?;
        self.dirty = false;
        self.is_new = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_history_answers_everyone_and_records_in_the_exchange_layout() {
        let mut h = OofHistory::from_stored(None);
        assert!(h.should_send(b"bob@x.test", b"rule1"));
        assert!(h.append(b"bob@x.test", b"rule1"));
        let mut want = vec![1, 1, 1, 0, 0, 0, 2, 1, 10, 0];
        want.extend_from_slice(b"bob@x.test");
        want.extend_from_slice(&[2, 5, 0]);
        want.extend_from_slice(b"rule1");
        assert_eq!(h.as_bytes(), want.as_slice());
        let mut again = OofHistory::from_stored(Some(want));
        assert!(!again.should_send(b"bob@x.test", b"rule1"));
        // One reply per rule and sender; the match is byte exact.
        assert!(again.should_send(b"bob@x.test", b"rule2"));
        assert!(again.should_send(b"Bob@x.test", b"rule1"));
    }

    #[test]
    fn corrupt_data_is_discarded_and_the_reply_is_sent() {
        for bad in [vec![1, 1, 5, 0, 0, 0, 2, 1, 200, 0], vec![1, 1, 1], vec![1, 1, 0xff, 0xff, 0xff, 0xff], vec![1, 1, 1, 0, 0, 0, 2, 1, 0xff, 0xff]] {
            let mut h = OofHistory::from_stored(Some(bad));
            assert!(h.should_send(b"a@x", b"r"));
            assert!(h.is_dirty());
            assert_eq!(h.as_bytes(), &INITIAL);
        }
    }

    #[test]
    fn the_limits_stop_recording_but_not_replying() {
        let mut h = OofHistory::from_stored(None);
        assert!(!h.append(&[b'a'; 1001], b"r"));
        assert!(!h.append(b"a", &[1u8; 1001]));
        for i in 0..ENTRY_LIMIT {
            assert!(h.append(format!("u{i}@x").as_bytes(), b"r"));
        }
        assert_eq!(h.entry_count(), ENTRY_LIMIT);
        assert!(!h.append(b"late@x", b"r"));
        assert!(h.should_send(b"late@x", b"r"));
    }

    #[test]
    fn removing_a_rule_keeps_the_other_rules_entries_and_reset_clears_all() {
        let mut h = OofHistory::from_stored(None);
        h.append(b"a@x", b"r1");
        h.append(b"a@x", b"r2");
        h.append(b"b@x", b"r1");
        h.remove_rule(b"r1");
        assert_eq!(h.entry_count(), 1);
        assert!(h.should_send(b"a@x", b"r1"));
        assert!(!h.should_send(b"a@x", b"r2"));
        h.reset();
        assert_eq!(h.as_bytes(), &INITIAL);
        assert!(h.should_send(b"a@x", b"r2"));
    }

    #[test]
    fn non_ascii_addresses_become_question_marks() {
        assert_eq!(ascii("jörg@x.test"), b"j?rg@x.test");
    }
}
