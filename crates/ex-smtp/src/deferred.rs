//! Deferred send ("Schedule send", Outlook's Delay Delivery): a message submitted with `PidTagDeferredSendTime`
//! stays in its folder (the Outbox) and goes out when that time has come.
//!
//! exmail keeps the pending state on the item itself (the overlay property), so a restart loses nothing, and one
//! scan of the Outbox folders every [`SCAN_EVERY`] stands for the per-message timers.

use crate::delivery::{self, SubmitError};
use chrono::{DateTime, Utc};
use ex_http::AppState;
use ex_store::{Flags, FolderRole, MessageUpdate, PropBlob};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The item property (JSON props of the held item) that keeps what the submitting protocol knew and the MIME does not:
/// the envelope recipients (MAPI: Bcc and the other recipients are separate from the MIME) and what the submission
/// asked for after sending. Exchange keeps all of this on the message itself (recipient table, `PidTagDeleteAfterSubmit`,
/// `PidTagSentMailEntryId`, the reply/forward status), so the deferred submission sees it when the time has come.
pub const ENVELOPE_KEY: &str = "deferredEnvelope";

/// The original a held reply/forward answers: marked when the message goes out (`UpdateOriginalItemProperties`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Answers {
    pub account: i64,
    pub item: i64,
    pub verb: i32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Envelope {
    /// Envelope recipients; empty: those of the To, Cc and Bcc headers.
    #[serde(default)]
    pub recipients: Vec<String>,
    /// Keep a copy in Sent Items (`saveToSentItems`, `SendAndSaveCopy`; false with `PidTagDeleteAfterSubmit`).
    #[serde(default)]
    pub save: bool,
    /// The folder of the copy (`SavedItemFolderId`, `PidTagSentMailEntryId`); Sent Items when absent or gone.
    #[serde(default)]
    pub folder: Option<i64>,
    #[serde(default)]
    pub answers: Option<Answers>,
}

/// Holds an item in the Outbox until `t`. The item moves to the Outbox when it is elsewhere.
pub async fn hold(state: &AppState, account_id: i64, item_id: i64, t: DateTime<Utc>, envelope: &Envelope) -> Result<ex_store::Item, ex_store::Error> {
    let store = &state.store;
    let outbox = store.folder_by_role(account_id, FolderRole::Outbox).await?;
    let mut item = store.item(account_id, item_id).await?;
    if item.folder_id != outbox.id {
        item = store.move_item(account_id, item_id, outbox.id).await?;
    }
    let mut props = if item.props.is_object() { item.props.clone() } else { serde_json::json!({}) };
    props[ENVELOPE_KEY] = serde_json::to_value(envelope).unwrap_or(serde_json::Value::Null);
    let up = MessageUpdate { props: Some(props), overlay_set: vec![blob(t)], ..Default::default() };
    store.update_message(account_id, item_id, up).await
}

/// The deferred send time of an item that is still in the future at `now` (a past time goes out at once).
pub fn pending_at(overlay: &[PropBlob], now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    time_of(overlay).filter(|t| *t > now)
}

/// `PidTagDeferredSendTime` (PT_SYSTIME), as the overlay stores a time: 8 bytes, little endian FILETIME.
pub const DEFERRED_SEND_TIME: u32 = 0x3FEF_0040;

const SCAN_EVERY: Duration = Duration::from_secs(20);
const FILETIME_EPOCH_OFFSET: i64 = 11_644_473_600;

/// The overlay value for a deferred send time.
pub fn blob(t: DateTime<Utc>) -> PropBlob {
    let ft = ((t.timestamp() + FILETIME_EPOCH_OFFSET).max(0) as u64) * 10_000_000;
    PropBlob { tag: DEFERRED_SEND_TIME, value: ft.to_le_bytes().to_vec() }
}

/// The deferred send time of an item's overlay values.
pub fn time_of(overlay: &[PropBlob]) -> Option<DateTime<Utc>> {
    let b = overlay.iter().find(|b| b.tag == DEFERRED_SEND_TIME)?;
    let ft = u64::from_le_bytes(b.value.as_slice().try_into().ok()?);
    DateTime::from_timestamp((ft / 10_000_000) as i64 - FILETIME_EPOCH_OFFSET, 0)
}

/// Sends what is due, until the process ends (started with the outbound queue).
pub async fn run(state: AppState) {
    loop {
        tokio::time::sleep(SCAN_EVERY).await;
        send_due(&state, Utc::now()).await;
    }
}

/// Submits every message in an Outbox whose deferred send time is `now` or earlier; returns how many went out.
pub async fn send_due(state: &AppState, now: DateTime<Utc>) -> usize {
    let Ok(accounts) = state.store.accounts().await else { return 0 };
    let mut sent = 0;
    for account in accounts {
        let Ok(outbox) = state.store.folder_by_role(account.id, FolderRole::Outbox).await else { continue };
        let Ok(overlays) = state.store.folder_item_overlays(account.id, outbox.id).await else { continue };
        for (item_id, overlay) in overlays {
            if time_of(&overlay).is_some_and(|t| t <= now) && send_one(state, &account, item_id, now).await {
                sent += 1;
            }
        }
    }
    sent
}

async fn send_one(state: &AppState, account: &ex_store::Account, item_id: i64, now: DateTime<Utc>) -> bool {
    // Opened again: a time that moved on (the message was changed) is not due yet (`DeferredSendHandler`).
    let Ok(overlay) = state.store.item_overlay(account.id, item_id).await else { return false };
    if time_of(&overlay).is_none_or(|t| t > now) {
        return false;
    }
    let (Ok(item), Ok(_)) = (state.store.item(account.id, item_id).await, state.store.check_send_quota(account.id).await) else { return false };
    // Moved out of the Outbox since the scan: the client cancelled it.
    if state.store.folder_by_role(account.id, FolderRole::Outbox).await.is_ok_and(|o| o.id != item.folder_id) {
        return false;
    }
    let envelope: Envelope = item.props.get(ENVELOPE_KEY).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or(Envelope { save: true, ..Default::default() });
    let Ok(raw) = state.store.item_content(&item).await else { return false };
    // Dated when it goes out (Exchange stamps the client submit time at submission): `submit` adds the Date.
    let raw = crate::mime::remove_header(&raw, "date");
    // A held vote still carries its properties when it goes out (`SubmissionItemBase.CopyContentTo`).
    let vote = crate::moderation::item_vote(state, account.id, item_id).await;
    match delivery::submit_with_history(state, account, &raw, &envelope.recipients, Vec::new(), delivery::Forwarding { vote, ..Default::default() }).await {
        Ok(copy) => {
            if envelope.save
                && let Some(kept) = sent_copy(state, account, &envelope, &copy).await
            {
                // The properties the item was written with (delivery receipt request, categories...) go with the copy.
                let keep: Vec<PropBlob> = overlay.iter().filter(|b| !matches!((b.tag >> 16) as u16, 0x3FEF | 0x0E07 | 0x0E01)).cloned().collect();
                if !keep.is_empty() {
                    let _ = state.store.set_item_overlay(account.id, kept.id, &keep, &[]).await;
                }
            }
            if let Some(a) = &envelope.answers
                && let Ok(o) = state.store.item(a.account, a.item).await
                && !o.flags.contains(Flags::ASSOCIATED)
            {
                let _ = state.store.mark_answered(a.account, o.id, a.verb, now).await;
            }
            if state.store.purge_item(account.id, item_id).await.is_err() {
                let _ = state.store.set_item_overlay(account.id, item_id, &[], &[0x3FEF]).await;
            }
            true
        }
        // Worth another try at the next scan.
        Err(SubmitError::Temporary(e)) => {
            tracing::warn!(account = account.id, item = item_id, error = %e, "deferred send postponed");
            false
        }
        // The message can never go out: it stays in the Outbox as an ordinary unsent message.
        Err(e) => {
            tracing::warn!(account = account.id, item = item_id, error = %e, "deferred send refused");
            let _ = state.store.set_item_overlay(account.id, item_id, &[], &[0x3FEF]).await;
            false
        }
    }
}

async fn sent_copy(state: &AppState, account: &ex_store::Account, envelope: &Envelope, copy: &[u8]) -> Option<ex_store::Item> {
    let folder = match envelope.folder {
        Some(f) => state.store.folder(account.id, f).await.ok(),
        None => None,
    };
    let folder = match folder {
        Some(f) => f,
        None => state.store.folder_by_role(account.id, FolderRole::SentItems).await.ok()?,
    };
    state.store.append_message(account.id, folder.id, copy, Flags::SEEN, &[], None).await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_round_trips() {
        let t = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        assert_eq!(time_of(&[blob(t)]), Some(t));
        assert_eq!(time_of(&[]), None);
    }
}
