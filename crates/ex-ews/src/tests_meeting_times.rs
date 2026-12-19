//! `FindMeetingTimeCandidates` through real SOAP requests (`FindMeetingTimeCandidatesBase.Execute` feature gate).

use crate::tests::{call, env, first};

#[tokio::test]
async fn find_meeting_time_candidates_is_not_enabled_on_premises() {
    let e = env().await;
    let (d, text) = call(&e, r#"<m:FindMeetingTimeCandidates><m:AttendeeConstraints><t:IsOrganizerOptional>false</t:IsOrganizerOptional></m:AttendeeConstraints></m:FindMeetingTimeCandidates>"#).await;
    let r = first(&d, "FindMeetingTimeCandidatesResponse");
    assert_eq!(r.attr("ResponseClass"), Some("Error"), "{text}");
    assert_eq!(first(r, "ResponseCode").trimmed(), "ErrorExchangeApplicationNotEnabled", "{text}");
    assert_eq!(first(r, "MessageText").trimmed(), "", "{text}");
    let (d, text) = call(&e, "<m:FindMeetingTimeCandidates/>").await;
    assert_eq!(first(first(&d, "FindMeetingTimeCandidatesResponse"), "ResponseCode").trimmed(), "ErrorExchangeApplicationNotEnabled", "{text}");
}
