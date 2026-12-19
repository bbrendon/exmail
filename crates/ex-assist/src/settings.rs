//! The one place that turns the stored calendar processing settings into what the assistants read.
//!
//! Everything in this crate reads settings through [`load`], that is through [`Host::calendar_configuration`]: the
//! server answers it from the directory (`ex_directory::Snapshot::calendar_configuration`, with the policy lists
//! and the Exchange defaults). [`configuration`] adapts the older stored `BookingPolicy` for hosts that keep that.

use crate::Host;
use ex_cal::booking::{CalendarConfiguration, CalendarProcessing};
use ex_store::{BookingPolicy, Processing};

pub fn load(host: &dyn Host, account: i64) -> CalendarConfiguration {
    host.calendar_configuration(account).unwrap_or_default()
}

/// The adapter: stored policy to `ex_cal::booking::CalendarConfiguration`. The policy lists
/// (`BookInPolicy`, ...) are not part of it: who may book comes from [`Host::standing`].
pub fn configuration(p: &BookingPolicy) -> CalendarConfiguration {
    CalendarConfiguration {
        automate_processing: match p.automate_processing {
            Processing::None => CalendarProcessing::None,
            Processing::AutoUpdate => CalendarProcessing::AutoUpdate,
            Processing::AutoAccept => CalendarProcessing::AutoAccept,
        },
        allow_conflicts: p.allow_conflicts,
        booking_window_in_days: p.booking_window_in_days,
        maximum_duration_in_minutes: p.maximum_duration_in_minutes,
        allow_recurring_meetings: p.allow_recurring_meetings,
        enforce_scheduling_horizon: p.enforce_scheduling_horizon,
        schedule_only_during_work_hours: p.schedule_only_during_work_hours,
        conflict_percentage_allowed: p.conflict_percentage_allowed,
        maximum_conflict_instances: p.maximum_conflict_instances,
        forward_requests_to_delegates: p.forward_requests_to_delegates,
        delete_attachments: p.delete_attachments,
        delete_comments: p.delete_comments,
        remove_private_property: p.remove_private_property,
        delete_subject: p.delete_subject,
        disable_reminders: p.disable_reminders,
        add_organizer_to_subject: p.add_organizer_to_subject,
        delete_non_calendar_items: p.delete_non_calendar_items,
        tentative_pending_approval: p.tentative_pending_approval,
        enable_response_details: p.enable_response_details,
        organizer_info: p.organizer_info,
        request_out_of_policy: vec![],
        all_request_out_of_policy: p.all_request_out_of_policy,
        book_in_policy: vec![],
        all_book_in_policy: p.all_book_in_policy,
        request_in_policy: vec![],
        all_request_in_policy: p.all_request_in_policy,
        add_additional_response: p.add_additional_response,
        additional_response: p.additional_response.clone(),
        remove_old_meeting_messages: p.remove_old_meeting_messages,
        add_new_requests_tentatively: p.add_new_requests_tentatively,
        process_external_meeting_messages: p.process_external_meeting_messages,
        default_reminder_time: p.default_reminder_time,
        remove_forwarded_meeting_notifications: p.remove_forwarded_meeting_notifications,
        skip_processing: p.skip_processing,
    }
}
