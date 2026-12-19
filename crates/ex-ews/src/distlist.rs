//! Private distribution lists (`IPM.DistList` items of a contacts folder) as EWS `t:DistributionList`.
//!
//! Stored format (shared with `ex-migrate`, which writes it): `item.props` is
//! `{"display_name", "file_as", "members": [{"name", "email", "routing_type", "mailbox_type", "contact_item"?}], "body"?,
//! "categories"?}`; `contact_item` is the store id of the member's contact when the member is one. The member `Key` and `Status`
//! of EWS are derived (nothing extra is stored).
//!

use crate::error::EwsError;
use crate::xml::Node;
use serde_json::{Value, json};

type R<T> = Result<T, EwsError>;

/// More members than any client builds a list with (the migration tool stops at the same number).
pub const MAX_MEMBERS: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub email: String,
    pub routing_type: String,
    pub mailbox_type: String,
    pub contact_item: Option<i64>,
}

impl Member {
    /// The key identifies the entry; exmail derives it from the address.
    pub fn key(&self) -> String {
        use base64::Engine as _;
        let id = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, format!("{}:{}", self.routing_type.to_ascii_uppercase(), self.email.to_lowercase()).as_bytes());
        base64::engine::general_purpose::STANDARD.encode(id.as_bytes())
    }

    fn to_json(&self) -> Value {
        let mut v = json!({"name": self.name, "email": self.email, "routing_type": self.routing_type, "mailbox_type": self.mailbox_type});
        if let Some(i) = self.contact_item {
            v["contact_item"] = json!(i);
        }
        v
    }

    fn from_json(v: &Value) -> Option<Member> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let email = s("email");
        (!email.is_empty() || !s("name").is_empty()).then(|| Member {
            name: s("name"),
            email,
            routing_type: if s("routing_type").is_empty() { "SMTP".into() } else { s("routing_type") },
            mailbox_type: if s("mailbox_type").is_empty() { "OneOff".into() } else { s("mailbox_type") },
            contact_item: v.get("contact_item").and_then(Value::as_i64),
        })
    }
}

/// The members stored in the props of a list.
pub fn members_of(props: &Value) -> Vec<Member> {
    props.get("members").and_then(Value::as_array).into_iter().flatten().take(MAX_MEMBERS).filter_map(Member::from_json).collect()
}

/// `t:Members` of a request: `Member/Mailbox` with `Name`, `EmailAddress`, `RoutingType`, `MailboxType` and `ItemId`.
/// `internal(domain)` says whether an SMTP address belongs to the organization; `contact(item id)` resolves an `ItemId` to a store id.
pub fn parse_members(n: &Node, internal: &dyn Fn(&str) -> bool, contact: &dyn Fn(&str) -> Option<i64>) -> R<Vec<Member>> {
    let mut out: Vec<Member> = Vec::new();
    for (i, m) in n.children.iter().filter(|c| c.name == "Member").enumerate() {
        if out.len() >= MAX_MEMBERS {
            return Err(EwsError::new("ErrorInvalidRequest"));
        }
        let Some(mb) = m.t("Mailbox") else { continue };
        let item = mb.t("ItemId").and_then(|x| x.attr("Id")).map(str::to_owned);
        let email = mb.t_text("EmailAddress").map(|s| s.trim().to_owned()).unwrap_or_default();
        let name = mb.t_text("Name").map(str::to_owned).unwrap_or_default();
        let routing = mb.t_text("RoutingType").map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty()).unwrap_or_else(|| "SMTP".into());
        let contact_item = match &item {
            Some(id) => Some(contact(id).ok_or_else(|| EwsError::msg("ErrorInvalidMailbox", format!("The mailbox of member {i} is invalid.")))?),
            None => None,
        };
        if email.is_empty() && contact_item.is_none() {
            return Err(EwsError::msg("ErrorInvalidMailbox", format!("The mailbox of member {i} is invalid.")));
        }
        let mailbox_type = match mb.t_text("MailboxType").map(str::trim).filter(|s| !s.is_empty()) {
            Some(t) => t.to_owned(),
            None if contact_item.is_some() => "Contact".into(),
            None if routing == "SMTP" && email.rsplit_once('@').is_some_and(|(_, d)| internal(d)) => "Mailbox".into(),
            None => "OneOff".into(),
        };
        let member = Member { name: if name.is_empty() { email.clone() } else { name }, email, routing_type: routing, mailbox_type, contact_item };
        // A member added twice is dropped (same key).
        if !out.iter().any(|x| x.key() == member.key()) {
            out.push(member);
        }
    }
    Ok(out)
}

/// The props of a list: `old` is kept for what the model does not touch (body, categories).
pub fn to_props(old: Option<&Value>, name: &str, members: &[Member]) -> Value {
    let mut v = old.cloned().filter(Value::is_object).unwrap_or_else(|| json!({}));
    v["display_name"] = json!(name);
    if v.get("file_as").and_then(Value::as_str).is_none_or(str::is_empty) {
        v["file_as"] = json!(name);
    }
    v["members"] = Value::Array(members.iter().take(MAX_MEMBERS).map(Member::to_json).collect());
    v
}

/// Adds `add` to `members` (a member with an existing key is not added twice).
pub fn append(members: &mut Vec<Member>, add: Vec<Member>) {
    for m in add {
        if members.len() < MAX_MEMBERS && !members.iter().any(|x| x.key() == m.key()) {
            members.push(m);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_format_round_trips() {
        let props = json!({"display_name": "Team", "file_as": "Team", "members": [
            {"name": "A", "email": "a@x.test", "routing_type": "SMTP", "mailbox_type": "OneOff"},
            {"name": "B", "email": "b@x.test", "routing_type": "SMTP", "mailbox_type": "Contact", "contact_item": 7}], "categories": ["c"]});
        let m = members_of(&props);
        assert_eq!(m.len(), 2);
        assert_eq!(m[1].contact_item, Some(7));
        let back = to_props(Some(&props), "Team", &m);
        assert_eq!(back, props);
    }

    #[test]
    fn keys_ignore_address_case_and_differ_by_address() {
        let a = Member { name: "a".into(), email: "A@x.test".into(), routing_type: "SMTP".into(), mailbox_type: "OneOff".into(), contact_item: None };
        let b = Member { email: "a@x.test".into(), ..a.clone() };
        let c = Member { email: "c@x.test".into(), ..a.clone() };
        assert_eq!(a.key(), b.key());
        assert_ne!(a.key(), c.key());
    }
}
