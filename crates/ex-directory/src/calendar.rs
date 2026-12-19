//! The stored calendar processing settings of a mailbox as `ex_cal`'s booking configuration, and back.
//!
//! The directory stores the settings (`ex_store::BookingPolicy`, with the same fields and defaults as
//! `ex_cal::booking::CalendarConfiguration`) and the policy lists (`BookInPolicy`, `RequestInPolicy`,
//! `RequestOutOfPolicy`, `ResourceDelegates`) as trustees; the booking engine wants one configuration value with the
//! lists as address strings.

use crate::snapshot::{Snapshot, Target, key};
use ex_cal::booking::{CalendarConfiguration, CalendarProcessing};
use ex_store::{BookingList, BookingPolicy, Processing, Trustee};

fn processing_to(p: Processing) -> CalendarProcessing {
    match p {
        Processing::None => CalendarProcessing::None,
        Processing::AutoUpdate => CalendarProcessing::AutoUpdate,
        Processing::AutoAccept => CalendarProcessing::AutoAccept,
    }
}

fn processing_from(p: CalendarProcessing) -> Processing {
    match p {
        CalendarProcessing::None => Processing::None,
        CalendarProcessing::AutoUpdate => Processing::AutoUpdate,
        CalendarProcessing::AutoAccept => Processing::AutoAccept,
    }
}

/// The booking configuration for the stored settings and the three policy lists (as address strings).
pub fn to_configuration(
    p: &BookingPolicy,
    book_in: Vec<String>,
    request_in: Vec<String>,
    request_out_of_policy: Vec<String>,
) -> CalendarConfiguration {
    CalendarConfiguration {
        automate_processing: processing_to(p.automate_processing),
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
        request_out_of_policy,
        all_request_out_of_policy: p.all_request_out_of_policy,
        book_in_policy: book_in,
        all_book_in_policy: p.all_book_in_policy,
        request_in_policy: request_in,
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

/// The settings to store for a configuration (the lists are not part of the stored policy).
pub fn from_configuration(c: &CalendarConfiguration) -> BookingPolicy {
    BookingPolicy {
        automate_processing: processing_from(c.automate_processing),
        allow_conflicts: c.allow_conflicts,
        booking_window_in_days: c.booking_window_in_days,
        maximum_duration_in_minutes: c.maximum_duration_in_minutes,
        allow_recurring_meetings: c.allow_recurring_meetings,
        enforce_scheduling_horizon: c.enforce_scheduling_horizon,
        schedule_only_during_work_hours: c.schedule_only_during_work_hours,
        conflict_percentage_allowed: c.conflict_percentage_allowed,
        maximum_conflict_instances: c.maximum_conflict_instances,
        forward_requests_to_delegates: c.forward_requests_to_delegates,
        delete_attachments: c.delete_attachments,
        delete_comments: c.delete_comments,
        remove_private_property: c.remove_private_property,
        delete_subject: c.delete_subject,
        disable_reminders: c.disable_reminders,
        add_organizer_to_subject: c.add_organizer_to_subject,
        delete_non_calendar_items: c.delete_non_calendar_items,
        tentative_pending_approval: c.tentative_pending_approval,
        enable_response_details: c.enable_response_details,
        organizer_info: c.organizer_info,
        all_request_out_of_policy: c.all_request_out_of_policy,
        all_book_in_policy: c.all_book_in_policy,
        all_request_in_policy: c.all_request_in_policy,
        add_additional_response: c.add_additional_response,
        additional_response: c.additional_response.clone(),
        remove_old_meeting_messages: c.remove_old_meeting_messages,
        add_new_requests_tentatively: c.add_new_requests_tentatively,
        process_external_meeting_messages: c.process_external_meeting_messages,
        default_reminder_time: c.default_reminder_time,
        remove_forwarded_meeting_notifications: c.remove_forwarded_meeting_notifications,
        skip_processing: c.skip_processing,
    }
}

impl Snapshot {
    /// The address string a policy list holds for a trustee: the mailbox's or group's primary address.
    fn list_entry(&self, t: Trustee) -> Option<String> {
        match t {
            Trustee::Account(id) => self.accounts.get(&id).map(|a| a.address.clone()),
            Trustee::Group(id) => self.groups.get(&id).map(|g| {
                g.group
                    .address
                    .clone()
                    .unwrap_or_else(|| g.group.name.clone())
            }),
            _ => None,
        }
    }

    /// The calendar configuration of a mailbox for the booking engine: the stored settings (or the defaults a room or
    /// equipment mailbox gets, `AutoUpdate` for any other mailbox. `None` only when there is no such mailbox.
    pub fn calendar_configuration(&self, mailbox: i64) -> Option<CalendarConfiguration> {
        self.accounts.get(&mailbox)?;
        let policy = self.booking_policy(mailbox).unwrap_or_default();
        let list = |l: BookingList| {
            self.booking_list(mailbox, l)
                .iter()
                .filter_map(|t| self.list_entry(*t))
                .collect::<Vec<_>>()
        };
        Some(to_configuration(
            &policy,
            list(BookingList::Book),
            list(BookingList::Request),
            list(BookingList::OutOfPolicy),
        ))
    }

    /// Is the requester one of the entries (or in a group among them) of a policy list as [`Snapshot::calendar_configuration`]
    /// returns it? This is the `is_member` of `ex_cal::booking::query_role`.
    pub fn is_listed(&self, requester: i64, entries: &[String]) -> bool {
        entries.iter().any(|e| match self.index.get(&key(e)) {
            Some(Target::Account(a)) => *a == requester,
            Some(Target::Group(g)) => self.is_member(requester, *g),
            _ => self
                .group_by_name(e)
                .is_some_and(|g| self.is_member(requester, g.id)),
        })
    }
}
