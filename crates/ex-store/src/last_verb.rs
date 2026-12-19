//! `PidTagLastVerbExecuted` / `PidTagLastVerbExecutionTime` of a message: what the user last did with it (reply, reply all,
//! forward) and when. Exchange sets them on the original when the answer is sent
//! (`ReplyForwardUtils.UpdateOriginalItemProperties`: `LastVerbExecuted` = the verb, `LastVerbExecutionTime` = now, plus the
//! icon index and `MessageAnswered`). They live in the item's MAPI property overlay, so MAPI sees the same values.

use chrono::{DateTime, Utc};

use crate::error::Result;
use crate::mapi::PropBlob;
use crate::store::Store;

/// `PidTagLastVerbExecuted` (PT_LONG).
pub const LAST_VERB_EXECUTED: u32 = 0x1081_0003;
/// `PidTagLastVerbExecutionTime` (PT_SYSTIME).
pub const LAST_VERB_EXECUTION_TIME: u32 = 0x1082_0040;
/// `EXCHIVERB_REPLYTOSENDER`.
pub const VERB_REPLY: i32 = 102;
/// `EXCHIVERB_REPLYTOALL`.
pub const VERB_REPLY_ALL: i32 = 103;
/// `EXCHIVERB_FORWARD`.
pub const VERB_FORWARD: i32 = 104;

/// 100 ns ticks between 1601-01-01 and the Unix epoch.
const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

fn to_filetime(t: DateTime<Utc>) -> u64 {
    (t.timestamp() * 10_000_000 + i64::from(t.timestamp_subsec_nanos()) / 100 + FILETIME_UNIX_EPOCH)
        as u64
}

fn from_filetime(ft: u64) -> Option<DateTime<Utc>> {
    let ticks = (ft as i64).checked_sub(FILETIME_UNIX_EPOCH)?;
    DateTime::from_timestamp(
        ticks.div_euclid(10_000_000),
        (ticks.rem_euclid(10_000_000) * 100) as u32,
    )
}

impl Store {
    /// Records that `verb` was executed on the message at `at` (the original of a sent reply or forward).
    pub async fn set_last_verb(
        &self,
        account_id: i64,
        item_id: i64,
        verb: i32,
        at: DateTime<Utc>,
    ) -> Result<()> {
        let set = [
            PropBlob {
                tag: LAST_VERB_EXECUTED,
                value: verb.to_le_bytes().to_vec(),
            },
            PropBlob {
                tag: LAST_VERB_EXECUTION_TIME,
                value: to_filetime(at).to_le_bytes().to_vec(),
            },
        ];
        self.set_item_overlay(account_id, item_id, &set, &[])
            .await?;
        Ok(())
    }

    /// `ReplyForwardUtils.UpdateOriginalItemProperties` for a sent reply or forward: the verb and its time, plus the
    /// `MessageAnswered` state every other protocol reads (`\Answered`; exmail also keeps `FORWARDED` for the forward).
    pub async fn mark_answered(
        &self,
        account_id: i64,
        item_id: i64,
        verb: i32,
        at: DateTime<Utc>,
    ) -> Result<()> {
        self.set_last_verb(account_id, item_id, verb, at).await?;
        let cur = self.item(account_id, item_id).await?;
        let mut flags = cur.flags.with(crate::Flags::ANSWERED);
        if verb == VERB_FORWARD {
            flags = flags.with(crate::Flags::FORWARDED);
        }
        if flags != cur.flags {
            self.set_flags(account_id, item_id, flags, None).await?;
        }
        Ok(())
    }

    /// The recorded verb and its time; `None` when the message was never answered through a path that records it.
    pub async fn last_verb(
        &self,
        account_id: i64,
        item_id: i64,
    ) -> Result<Option<(i32, Option<DateTime<Utc>>)>> {
        let overlay = self.item_overlay(account_id, item_id).await?;
        let verb = overlay
            .iter()
            .find(|p| p.tag == LAST_VERB_EXECUTED)
            .and_then(|p| p.value.get(..4))
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let at = overlay
            .iter()
            .find(|p| p.tag == LAST_VERB_EXECUTION_TIME)
            .and_then(|p| p.value.get(..8))
            .and_then(|b| {
                from_filetime(u64::from_le_bytes([
                    b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
                ]))
            });
        Ok(verb.map(|v| (v, at)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filetime_round_trip() {
        let t = DateTime::from_timestamp(1_796_000_000, 500_000_000).unwrap();
        assert_eq!(from_filetime(to_filetime(t)), Some(t));
        assert_eq!(
            to_filetime(DateTime::from_timestamp(0, 0).unwrap()),
            116_444_736_000_000_000
        );
    }
}
