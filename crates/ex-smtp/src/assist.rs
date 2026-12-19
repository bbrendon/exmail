//! Meeting processing at delivery: the glue between local delivery and `ex-assist`.
//!
//! `ex-assist` (Calendar Attendant, Resource Booking Attendant, organizer sends) reads the directory and sends
//! mail through a [`ex_assist::Host`]; this is the implementation over the directory snapshot and [`crate::submit`].

use crate::delivery;
use ex_assist::{BoxFut, Host, MailboxInfo, Standing, attendant};
use ex_directory::Snapshot;
use ex_http::AppState;
use ex_store::{AccountKind, Item, Store};
use std::sync::Arc;

/// The assistants' view of the server.
pub struct SmtpHost {
    state: AppState,
    snap: Arc<Snapshot>,
}

impl SmtpHost {
    pub fn new(state: &AppState, snap: Arc<Snapshot>) -> SmtpHost {
        SmtpHost { state: state.clone(), snap }
    }
}

impl Host for SmtpHost {
    fn store(&self) -> &Store {
        &self.state.store
    }
    fn hostname(&self) -> &str {
        &self.state.config.hostname
    }
    fn mailbox(&self, id: i64) -> Option<MailboxInfo> {
        let a = self.snap.account(id).filter(|a| a.kind != AccountKind::Public)?;
        Some(MailboxInfo { id: a.id, address: a.address.clone(), aliases: a.aliases.clone(), display_name: a.display_name.clone(), kind: a.kind })
    }
    fn mailbox_for_address(&self, address: &str) -> Option<MailboxInfo> {
        self.snap.account_for_address(address).and_then(|id| self.mailbox(id))
    }
    fn calendar_configuration(&self, id: i64) -> Option<ex_assist::CalendarConfiguration> {
        self.snap.calendar_configuration(id)
    }
    fn delegates(&self, resource: i64) -> Vec<i64> {
        self.snap.booking_delegates(resource)
    }
    fn standing(&self, requester: Option<i64>, resource: i64) -> Standing {
        let s = self.snap.booking_standing(requester, resource);
        Standing { may_book: s.may_book, may_request: s.may_request, may_request_out_of_policy: s.may_request_out_of_policy }
    }
    fn distribution_list(&self, address_or_key: &str) -> Option<ex_assist::DistributionList> {
        use ex_store::Member;
        let id = match address_or_key.strip_prefix("group:") {
            Some(n) => n.parse::<i64>().ok()?,
            None => match self.snap.resolve(address_or_key)? {
                ex_directory::Recipient::Group(g) => g.id,
                _ => return None,
            },
        };
        self.snap.group(id)?;
        let reference = |m: &Member| match *m {
            Member::Account(a) => self.snap.account(a).map(|a| a.address.clone()),
            Member::Contact(c) => self.snap.contact(c).map(|c| c.address.clone()),
            Member::Group(g) => self.snap.group(g).map(|_| format!("group:{g}")),
        };
        let mut members: Vec<String> = self.snap.direct_members(id).iter().filter_map(reference).collect();
        // A dynamic group's filter members, and what its nested groups reach, are in the expansion.
        let all = self.snap.expand_group(id);
        let mut reached: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
        let mut reached_contacts: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
        let mut reached_groups: std::collections::BTreeSet<i64> = [id].into();
        for m in self.snap.direct_members(id) {
            match *m {
                Member::Account(a) => {
                    reached.insert(a);
                }
                Member::Contact(c) => {
                    reached_contacts.insert(c);
                }
                Member::Group(g) => {
                    let e = self.snap.expand_group(g);
                    reached.extend(e.accounts.iter().copied());
                    reached_contacts.extend(e.contacts.iter().copied());
                    reached_groups.extend(e.groups.iter().copied());
                }
            }
        }
        members.extend(all.accounts.iter().filter(|a| !reached.contains(a)).filter_map(|a| self.snap.account(*a)).map(|a| a.address.clone()));
        members.extend(all.contacts.iter().filter(|c| !reached_contacts.contains(c)).filter_map(|c| self.snap.contact(*c)).map(|c| c.address.clone()));
        members.extend(all.groups.iter().filter(|g| !reached_groups.contains(g)).map(|g| format!("group:{g}")));
        // This directory has no Microsoft 365 groups.
        Some(ex_assist::DistributionList { key: format!("group:{id}"), members, unified_group: false })
    }
    fn default_domain(&self) -> Option<String> {
        self.state.config.domains.first().cloned()
    }
    fn send<'a>(&'a self, acting: i64, raw: Vec<u8>, recipients: Vec<String>) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            let account = self.state.store.account(acting).await.map_err(|e| e.to_string())?;
            delivery::submit(&self.state, &account, &raw, &recipients).await.map(|_| ()).map_err(|e| e.to_string())
        })
    }
}

/// The assistants for a request served by `state` (EWS, ActiveSync and MAPI meeting operations use this).
pub async fn host(state: &AppState) -> anyhow::Result<SmtpHost> {
    let snap = crate::route::directory(state).snapshot().await?;
    Ok(SmtpHost::new(state, snap))
}

/// Cheap test whether a message can carry a calendar object at all.
fn maybe_calendar(raw: &[u8]) -> bool {
    let lower = raw.to_ascii_lowercase();
    [&b"text/calendar"[..], b"application/ics", b"text/x-vcalendar", b".ics"].iter().any(|n| lower.windows(n.len()).any(|w| w == *n))
}

/// A message was delivered to the Inbox of `account` as `item`: the Calendar Attendant (users) or Resource
/// Booking Attendant (rooms and equipment) looks at it. Never fails the delivery.
pub(crate) async fn delivered(state: &AppState, snap: &Arc<Snapshot>, account: i64, item: Item, raw: &[u8], internal: bool) {
    let resource = snap.account(account).is_some_and(|a| a.kind.is_resource());
    if !resource && !maybe_calendar(raw) {
        return;
    }
    let host = SmtpHost::new(state, snap.clone());
    let d = attendant::Delivery { item, raw, internal };
    if let Err(e) = Box::pin(attendant::process(&host, account, d)).await {
        tracing::warn!(error = %e, account, "meeting processing failed");
    }
}
