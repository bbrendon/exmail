//! `FindMeetingTimeCandidates` of a server that is not a datacenter.

use crate::{
    Ctx,
    error::{EwsError, R},
    xml::{NS_M, NS_T, Node, Out},
};

/// `MeetingTimeCandidates.settings.ini` enables it only for `mode:Datacenter` with the
/// `MeetingTimeCandidates` flight (`Enabled=false` otherwise), so an on-premises server answers
/// `ErrorExchangeApplicationNotEnabled` (message `LocalizedString.Empty`) before it looks at the constraints. The request's own
/// validation (schema, version, caller) happens before the command runs and is the framework's.
pub async fn find_meeting_time_candidates(_ctx: &Ctx, _req: &Node) -> R<String> {
    let e = EwsError::msg("ErrorExchangeApplicationNotEnabled", "");
    let n = "m:FindMeetingTimeCandidatesResponse";
    let mut o = Out::new();
    o.start(n, &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Error")]);
    o.el("m:MessageText", &e.message);
    o.el("m:ResponseCode", e.code);
    o.el("m:DescriptiveLinkKey", "0");
    o.end(n);
    Ok(o.finish())
}
