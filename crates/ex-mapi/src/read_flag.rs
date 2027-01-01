//! The read flag of a message and its pending receipts.
// SetReadFlagsOperation.GetFilterRestriction.

use ex_store::Flags;

use crate::env::Env;
use crate::props::ec;

/// `SetReadFlagFlags` (rfSuppressReceipt 0x01, FolderMessageDialog 0x02, rfClearReadFlag 0x04, DeferredErrors 0x08,
/// rfGenerateReceiptOnly 0x10, rfClearNotifyRead 0x20, rfClearNotifyUnread 0x40).
const SUPPRESS_RECEIPT: u8 = 0x01;
const CLEAR_READ: u8 = 0x04;
const GENERATE_RECEIPT_ONLY: u8 = 0x10;
const CLEAR_READ_PENDING: u8 = 0x20;
const CLEAR_NOT_READ_PENDING: u8 = 0x40;
const CLEAR_PENDING: u8 = CLEAR_READ_PENDING | CLEAR_NOT_READ_PENDING;
/// What RopSetMessageReadFlag takes.
pub(crate) const MESSAGE_FLAGS_SUPPORTED: u8 = 0x7D;
/// What RopSetReadFlags takes (FolderMessageDialog too).
pub(crate) const FOLDER_FLAGS_SUPPORTED: u8 = 0x7F;

/// `MailFlags` NeedsReadNotification | NeedsNotReadNotification.
const PENDING: Flags = Flags(Flags::READ_RECEIPT_PENDING.0 | Flags::NOT_READ_RECEIPT_PENDING.0);

/// What `MapiMessage.SetReadFlag` does for one set of flags.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Plan {
    /// `SendReadReportIfNeeded`.
    send: bool,
    /// The read state to set; `None`: it is left alone.
    pub(crate) read: Option<bool>,
    /// The pending receipts `ClearNeedReceipts` drops.
    clear: Flags,
}

/// `Err`: InvalidParameter (rfGenerateReceiptOnly with 0x01, 0x20 or 0x40).
pub(crate) fn plan(rop: u8) -> Result<Plan, u32> {
    let quiet = rop & (SUPPRESS_RECEIPT | CLEAR_PENDING) == 0;
    let marks_read = rop & (CLEAR_READ | CLEAR_PENDING) == 0;
    let named = |bit: u8, flag: Flags| if rop & bit != 0 { flag } else { Flags(0) };
    if rop & GENERATE_RECEIPT_ONLY != 0 {
        if !quiet {
            return Err(ec::INVALID_PARAMETER);
        }
        return Ok(Plan { send: true, read: None, clear: Flags(0) });
    }
    if rop & CLEAR_PENDING != 0 {
        let clear = named(CLEAR_READ_PENDING, Flags::READ_RECEIPT_PENDING).with(named(CLEAR_NOT_READ_PENDING, Flags::NOT_READ_RECEIPT_PENDING));
        return Ok(Plan { send: false, read: None, clear });
    }
    // Exchange clears for the client types User, RpcHttp and MoMT only: every MAPI client.
    let clear = if rop & SUPPRESS_RECEIPT != 0 { PENDING } else { Flags(0) };
    Ok(Plan { send: quiet && marks_read, read: Some(rop & CLEAR_READ == 0), clear })
}

/// Which messages of a folder RopSetReadFlags with no ids takes.
pub(crate) fn selects(rop: u8, flags: Flags) -> bool {
    let has = |f: Flags| flags.0 & f.0 != 0;
    if rop & GENERATE_RECEIPT_ONLY != 0 {
        return true;
    }
    if rop & CLEAR_PENDING != 0 {
        return (rop & CLEAR_READ_PENDING != 0 && has(Flags::READ_RECEIPT_PENDING)) || (rop & CLEAR_NOT_READ_PENDING != 0 && has(Flags::NOT_READ_RECEIPT_PENDING));
    }
    let state = if rop & CLEAR_READ != 0 { has(Flags::SEEN) } else { !has(Flags::SEEN) || (rop & SUPPRESS_RECEIPT == 0 && has(PENDING)) };
    state || (rop & SUPPRESS_RECEIPT != 0 && has(PENDING))
}

/// The receipt half of `SetReadFlag` for a stored message: sends or drops what is pending, before the read state is
/// touched (so that nothing else answers the receipt once the message is read). Only `MailFlags` change: no change
/// number. Returns the flags afterwards. In a public folder (per-user read tracking) nothing is pending.
pub(crate) async fn receipts(env: &Env, item: i64, flags: Flags, plan: &Plan) -> Result<Flags, u32> {
    if env.public || flags.0 & PENDING.0 == 0 {
        return Ok(flags);
    }
    let mut clear = plan.clear;
    if plan.send {
        if flags.contains(Flags::READ_RECEIPT_PENDING) {
            let it = env.store().item(env.account(), item).await.map_err(|_| crate::rop::EC_ERROR)?;
            ex_smtp::receipts::send_read_receipt(&env.state, env.account(), &it).await.map_err(|_| crate::rop::EC_ERROR)?;
            return Ok(flags.without(PENDING));
        }
        // Only a not-read notification is pending: it counts as sent.
        clear = PENDING;
    }
    if flags.0 & clear.0 != 0 {
        env.store().clear_receipt_flags(env.account(), item, clear).await.map_err(|_| crate::rop::EC_ERROR)?;
    }
    Ok(Flags(flags.0 & !clear.0))
}
