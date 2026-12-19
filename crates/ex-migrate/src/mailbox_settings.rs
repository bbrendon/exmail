//! What the source says about a mailbox besides its items, as typed values (pure functions, no I/O): folder permissions
//! (`GetFolder` `folder:PermissionSet`), delegates (`GetDelegate`), the junk e-mail lists (the `Junk E-mail Rule` message in
//! the Inbox's associated items) and the `OWA.UserOptions` dictionary (signatures, compose font, formats).
//!
//! Where Exchange keeps each of them: folder permissions are the ACL of the folder (`PermissionSetProperty` /
//! `PermissionTypeConverter` render it as `Permissions` / `CalendarPermissions`); delegates are the free/busy message's
//! delegate list plus the ACLs of the six default folders (`DelegateUserCollection`); the junk lists are the restriction of
//! the extended rule `Junk E-mail Rule` of provider `JunkEmailRule` (`JunkEmailRule.SetRestrictionReferences`); the OWA
//! options are the dictionary of the user configuration `OWA.UserOptions` in the root folder (`UserOptionsType`,
//! `MailboxMessageConfigurationSchema` names every member).

use crate::xml::Node;
use ex_rules::{props::PropValue, restrict::Restriction};
use ex_store::folder_rights as fr;
use serde_json::{Value, json};

// ------------------------------------------------------------------ folder permissions

/// Whom a folder permission entry names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SrcTrustee {
    Default,
    Anonymous,
    /// A user or group by SMTP address (matched to the target by this address only).
    Address(String),
    /// Nothing to match on (a SID or a display name only): reported, never guessed.
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrcAce {
    pub trustee: SrcTrustee,
    pub rights: u32,
}

fn user_id_trustee(u: Option<&Node>) -> SrcTrustee {
    let Some(u) = u else { return SrcTrustee::Unknown("an entry without a user".into()) };
    match u.text_of("DistinguishedUser") {
        Some("Default") => return SrcTrustee::Default,
        Some("Anonymous") => return SrcTrustee::Anonymous,
        _ => {}
    }
    match u.text_of("PrimarySmtpAddress") {
        Some(a) if a.contains('@') => SrcTrustee::Address(a.to_owned()),
        _ => SrcTrustee::Unknown(u.text_of("DisplayName").or_else(|| u.text_of("SID")).unwrap_or("an unnamed user").to_owned()),
    }
}

/// The rights an entry stands for: its members (`CanCreateItems`, `EditItems`, ...), or its level when it has none. Like
/// `ex-ews`' `UpdateFolder` of `folder:PermissionSet`, but "All" is both the owned and the any bit, as in every role.
pub fn permission_rights(e: &Node) -> u32 {
    // The members say exactly which rights are set (a level name cannot tell "no rights" from the `None` role, which has the
    // folder-visible right); a server that sends only the level is read by the level.
    let members = e.c("CanCreateItems").is_some() || e.c("EditItems").is_some() || e.c("ReadItems").is_some();
    let level = e.text_of("PermissionLevel").or_else(|| e.text_of("CalendarPermissionLevel")).filter(|_| !members);
    match level {
        Some("Owner") => return fr::ROLE_OWNER,
        Some("PublishingEditor") => return fr::ROLE_PUBLISHING_EDITOR,
        Some("Editor") => return fr::ROLE_EDITOR,
        Some("PublishingAuthor") => return fr::ROLE_PUBLISHING_AUTHOR,
        Some("Author") => return fr::ROLE_AUTHOR,
        Some("NoneditingAuthor") => return fr::ROLE_NONEDITING_AUTHOR,
        Some("Reviewer") => return fr::ROLE_REVIEWER,
        Some("Contributor") => return fr::ROLE_CONTRIBUTOR,
        Some("None") => return fr::ROLE_NONE,
        Some("FreeBusyTimeOnly") => return fr::ROLE_AVAILABILITY_ONLY,
        Some("FreeBusyTimeAndSubjectAndLocation") => return fr::ROLE_LIMITED_DETAILS,
        _ => {}
    }
    let mut r = 0;
    for (n, bit) in [("CanCreateItems", fr::CREATE), ("CanCreateSubFolders", fr::CREATE_SUBFOLDER), ("IsFolderOwner", fr::OWNER), ("IsFolderVisible", fr::VISIBLE), ("IsFolderContact", fr::CONTACT)] {
        if e.bool_of(n) == Some(true) {
            r |= bit;
        }
    }
    r |= match e.text_of("EditItems") {
        Some("All") => fr::EDIT_ANY | fr::EDIT_OWNED,
        Some("Owned") => fr::EDIT_OWNED,
        _ => 0,
    };
    r |= match e.text_of("DeleteItems") {
        Some("All") => fr::DELETE_ANY | fr::DELETE_OWNED,
        Some("Owned") => fr::DELETE_OWNED,
        _ => 0,
    };
    r | match e.text_of("ReadItems") {
        Some("FullDetails") => fr::READ_ANY,
        Some("TimeAndSubjectAndLocation") => fr::FREE_BUSY_DETAILED | fr::FREE_BUSY_SIMPLE,
        Some("TimeOnly") => fr::FREE_BUSY_SIMPLE,
        _ => 0,
    }
}

/// The ACL of a folder element (`Folder`, `CalendarFolder`, ...) of a `GetFolder` answer; `None` when the answer carries no
/// permission set (the caller must not treat that as "no permissions").
pub fn parse_permission_set(folder: &Node) -> Option<Vec<SrcAce>> {
    let set = folder.c("PermissionSet")?;
    let mut out = Vec::new();
    for list in set.children.iter().filter(|c| matches!(c.name.as_str(), "Permissions" | "CalendarPermissions")) {
        for e in &list.children {
            out.push(SrcAce { trustee: user_id_trustee(e.c("UserId")), rights: permission_rights(e) });
        }
    }
    Some(out)
}

// ------------------------------------------------------------------ delegates

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrcDelegate {
    pub address: String,
    pub display_name: String,
    pub view_private: bool,
    pub copies: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SrcDelegates {
    /// `DeliverMeetingRequests`.
    pub rule: Option<String>,
    pub users: Vec<SrcDelegate>,
    /// Entries the source could not describe (a delegate whose account is gone, or one without an address).
    pub skipped: Vec<String>,
}

/// A `GetDelegate` response. Errors of the whole request are the caller's (`check` on the response); an error on one user is
/// listed in `skipped`.
pub fn parse_delegates(resp: &Node) -> SrcDelegates {
    let mut out = SrcDelegates { rule: resp.text_of("DeliverMeetingRequests").map(str::to_owned), ..Default::default() };
    let Some(msgs) = resp.c("ResponseMessages") else { return out };
    for m in &msgs.children {
        if m.attr("ResponseClass") == Some("Error") {
            out.skipped.push(format!("{}: {}", m.text_of("ResponseCode").unwrap_or("error"), m.text_of("MessageText").unwrap_or_default()));
            continue;
        }
        let Some(u) = m.c("DelegateUser") else { continue };
        let id = u.c("UserId");
        let address = id.and_then(|i| i.text_of("PrimarySmtpAddress")).unwrap_or_default();
        let display_name = id.and_then(|i| i.text_of("DisplayName")).unwrap_or_default().to_owned();
        if !address.contains('@') {
            out.skipped.push(format!("a delegate without an SMTP address ({})", if display_name.is_empty() { "no name" } else { &display_name }));
            continue;
        }
        out.users.push(SrcDelegate {
            address: address.to_owned(),
            display_name,
            view_private: u.bool_of("ViewPrivateItems").unwrap_or(false),
            copies: u.bool_of("ReceiveCopiesOfMeetingMessages").unwrap_or(false),
        });
    }
    out
}

/// `DeliverMeetingRequestsType`.
pub fn valid_delivery_rule(s: &str) -> bool {
    matches!(s, "DelegatesOnly" | "DelegatesAndMe" | "DelegatesAndSendInformationToMe" | "NoForward")
}

// ------------------------------------------------------------------ junk e-mail lists

/// The lists of the junk e-mail rule, in the form of exmail's `junk_email` account setting
/// (`Get-MailboxJunkEmailConfiguration`): addresses first, then domains.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JunkLists {
    pub blocked: Vec<String>,
    pub trusted_senders: Vec<String>,
    pub trusted_recipients: Vec<String>,
    pub trusted_lists_only: bool,
}

fn strings_of(r: Option<&Restriction>) -> Option<Vec<String>> {
    let Some(Restriction::Or(list)) = r else { return None };
    let mut out = Vec::new();
    for c in list {
        if let Restriction::Content { value, .. } = c {
            match value {
                PropValue::Unicode(s) => out.push(s.clone()),
                PropValue::Str8(b) => out.push(String::from_utf8_lossy(b).into_owned()),
                _ => {}
            }
        }
    }
    Some(out)
}

fn nth(r: Option<&Restriction>, i: usize) -> Option<&Restriction> {
    match r? {
        Restriction::And(v) | Restriction::Or(v) => v.get(i),
        _ => None,
    }
}

fn inner(r: Option<&Restriction>) -> Option<&Restriction> {
    match r? {
        Restriction::Not(b) => Some(b.as_ref()),
        Restriction::Sub { inner, .. } => Some(inner.as_ref()),
        _ => None,
    }
}

/// Reads the lists out of the rule's condition by the fixed shape `JunkEmailRule.BuildJunkEmailRestrictionTemplate` builds
/// (`SetRestrictionReferences` names each path): `And( Or( Or(blocked addresses), And( Or( And(Exist, GT), Or(blocked domains) ),
/// Not(Or( Or(trusted sender domains), Recipient(Or(trusted recipient domains)) )) ) ), Not(Or( Or(trusted sender addresses),
/// Recipient(Or(trusted recipient addresses)), Or(contacts) )) )`. The contacts cache (the last `Or`) is not a list of the user's
/// and is left out. A condition of another shape is refused, never read in part.
pub fn parse_junk_condition(cond: &Restriction) -> Result<JunkLists, String> {
    let root = Some(cond);
    let first = nth(root, 0);
    let and0 = nth(first, 1);
    // resBlockedSenders, resBlockedDomains
    let blocked_emails = strings_of(nth(first, 0));
    let blocked_domains = strings_of(nth(nth(and0, 0), 1));
    // resTrustedSenderDomains, resTrustedRecipientDomains
    let not0 = inner(nth(and0, 1));
    let sender_domains = strings_of(nth(not0, 0));
    let recipient_domains = strings_of(inner(nth(not0, 1)));
    // resTrustedSendersEmails, resTrustedRecipientsEmails
    let not1 = inner(nth(root, 1));
    let sender_emails = strings_of(nth(not1, 0));
    let recipient_emails = strings_of(inner(nth(not1, 1)));
    let (Some(be), Some(bd), Some(sd), Some(rd), Some(se), Some(re)) = (blocked_emails, blocked_domains, sender_domains, recipient_domains, sender_emails, recipient_emails) else {
        return Err("the condition does not have the shape of the junk e-mail rule".into());
    };
    // resTrustedSendersOnly = [0] -> [1] -> [0] -> [0], an And(Exist(tag), ...): the tag says which filter is in force.
    let only = nth(nth(and0, 0), 0);
    let lists_only = match nth(only, 0) {
        // PidTagSenderAddressType (0x0C1E): "trusted lists only", PidTagContentFilterSpamConfidenceLevel (0x4076) otherwise.
        Some(Restriction::Exist(t)) => t.id() == 0x0C1E,
        _ => false,
    };
    let join = |a: Vec<String>, b: Vec<String>| {
        let mut v: Vec<String> = Vec::new();
        for e in a.into_iter().chain(b) {
            let e = e.trim().to_owned();
            if !e.is_empty() && !v.iter().any(|x| x.eq_ignore_ascii_case(&e)) {
                v.push(e);
            }
        }
        v
    };
    Ok(JunkLists { blocked: join(be, bd), trusted_senders: join(se, sd), trusted_recipients: join(re, rd), trusted_lists_only: lists_only })
}

/// The `junk_email` setting value for the lists (`Enabled`, `ContactsTrusted`: the rule's state and `JunkIncludeContacts`).
pub fn junk_setting(l: &JunkLists, enabled: bool, contacts_trusted: bool) -> Value {
    json!({
        "BlockedSendersAndDomains": l.blocked,
        "TrustedSendersAndDomains": l.trusted_senders,
        "TrustedRecipientsAndDomains": l.trusted_recipients,
        "TrustedListsOnly": l.trusted_lists_only,
        "ContactsTrusted": contacts_trusted,
        "Enabled": enabled,
    })
}

// ------------------------------------------------------------------ OWA.UserOptions

/// Dictionary types a configuration may hold (`UserConfigurationDictionaryType`).
const DICTIONARY_TYPES: &[&str] = &["DateTime", "Boolean", "Byte", "String", "Integer32", "UnsignedInteger32", "Integer64", "UnsignedInteger64", "StringArray", "ByteArray"];
/// Entries that hold ids of the source's folders or items: they mean nothing in the target (OWA's favorite folders are a
/// `StringArray` of EWS folder ids).
pub const SOURCE_ID_ENTRIES: &[&str] = &["FavoriteFolders"];
const MAX_ENTRIES: usize = 2000;
const MAX_VALUE: usize = 1 << 20;

fn dictionary_object(n: &Node) -> Option<Value> {
    let ty = n.text_of("Type")?;
    if !DICTIONARY_TYPES.contains(&ty) {
        return None;
    }
    // The text is kept as it is (a signature's HTML has meaningful white space).
    let values: Vec<String> = n.all("Value").map(|v| v.text.clone()).collect();
    if values.iter().any(|v| v.len() > MAX_VALUE) {
        return None;
    }
    Some(json!({"type": ty, "values": values}))
}

/// The dictionary of a `GetUserConfiguration` answer as `(key, value)` objects in the shape ex-ews stores them
/// (`{"type":"String","values":[...]}`); entries that cannot be read are counted in the second value, entries that hold the
/// source's folder ids ([`SOURCE_ID_ENTRIES`]) are left out.
pub fn parse_dictionary(msg: &Node) -> (Vec<(Value, Value)>, usize) {
    let Some(d) = msg.find("Dictionary") else { return (Vec::new(), 0) };
    let mut out: Vec<(Value, Value)> = Vec::new();
    let mut bad = 0;
    for e in d.all("DictionaryEntry").take(MAX_ENTRIES) {
        match (e.c("DictionaryKey").and_then(dictionary_object), e.c("DictionaryValue").and_then(dictionary_object)) {
            (Some(k), _) if text_key(&k).is_some_and(|n| SOURCE_ID_ENTRIES.iter().any(|x| x.eq_ignore_ascii_case(n))) => {}
            (Some(k), Some(v)) if !out.iter().any(|(x, _)| *x == k) => out.push((k, v)),
            _ => bad += 1,
        }
    }
    (out, bad)
}

fn text_key(k: &Value) -> Option<&str> {
    (k["type"] == "String").then(|| k["values"][0].as_str()).flatten()
}

/// The configuration object the target stores for `OWA.UserOptions`: the source's entries replace the target's of the same
/// name, the others stay (`UpdateUserConfiguration` semantics).
pub fn merge_dictionary(existing: Option<Value>, given: &[(Value, Value)]) -> Value {
    let mut cfg = existing.filter(Value::is_object).unwrap_or_else(|| json!({"dictionary": [], "xml": null, "binary": null, "rev": 0}));
    let mut merged: Vec<(Value, Value)> = cfg["dictionary"].as_array().into_iter().flatten().map(|e| (e["key"].clone(), e["value"].clone())).collect();
    for (k, v) in given {
        match merged.iter_mut().find(|(k0, _)| k0 == k) {
            Some(slot) => slot.1 = v.clone(),
            None => merged.push((k.clone(), v.clone())),
        }
    }
    let dictionary = Value::Array(merged.into_iter().map(|(k, v)| json!({"key": k, "value": v})).collect());
    // A pass that finds nothing new leaves the object (and its revision) alone.
    if cfg["dictionary"] == dictionary && cfg["rev"].as_i64().unwrap_or(0) > 0 {
        return cfg;
    }
    cfg["dictionary"] = dictionary;
    cfg["rev"] = json!(cfg["rev"].as_i64().unwrap_or(0) + 1);
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml;
    use ex_rules::props::{PropTag, pt};

    fn p(s: &str) -> Node {
        xml::parse(s.as_bytes()).unwrap()
    }

    fn entry(who: &str, body: &str) -> String {
        format!("<t:Permission><t:UserId>{who}</t:UserId>{body}</t:Permission>")
    }

    #[test]
    fn a_permission_set_is_read_by_level_or_by_members() {
        let n = p(&format!(
            "<t:Folder xmlns:t=\"t\"><t:PermissionSet><t:Permissions>{}{}{}{}{}{}</t:Permissions></t:PermissionSet></t:Folder>",
            entry("<t:DistinguishedUser>Default</t:DistinguishedUser>", "<t:PermissionLevel>None</t:PermissionLevel>"),
            entry("<t:DistinguishedUser>Anonymous</t:DistinguishedUser>", "<t:PermissionLevel>None</t:PermissionLevel>"),
            entry("<t:PrimarySmtpAddress>bob@old.test</t:PrimarySmtpAddress><t:DisplayName>Bob</t:DisplayName>", "<t:PermissionLevel>Editor</t:PermissionLevel>"),
            entry(
                "<t:PrimarySmtpAddress>dan@old.test</t:PrimarySmtpAddress>",
                "<t:CanCreateItems>true</t:CanCreateItems><t:CanCreateSubFolders>false</t:CanCreateSubFolders><t:IsFolderOwner>false</t:IsFolderOwner><t:IsFolderVisible>true</t:IsFolderVisible>\
                 <t:IsFolderContact>false</t:IsFolderContact><t:EditItems>All</t:EditItems><t:DeleteItems>All</t:DeleteItems><t:ReadItems>FullDetails</t:ReadItems><t:PermissionLevel>Editor</t:PermissionLevel>"
            ),
            entry(
                "<t:DistinguishedUser>Anonymous</t:DistinguishedUser>",
                "<t:CanCreateItems>false</t:CanCreateItems><t:IsFolderVisible>false</t:IsFolderVisible><t:EditItems>None</t:EditItems><t:DeleteItems>None</t:DeleteItems><t:ReadItems>None</t:ReadItems><t:PermissionLevel>None</t:PermissionLevel>"
            ),
            entry(
                "<t:SID>S-1-5-21-1</t:SID><t:DisplayName>Carol</t:DisplayName>",
                "<t:CanCreateItems>true</t:CanCreateItems><t:CanCreateSubFolders>false</t:CanCreateSubFolders><t:IsFolderOwner>false</t:IsFolderOwner><t:IsFolderVisible>true</t:IsFolderVisible>\
                 <t:IsFolderContact>false</t:IsFolderContact><t:EditItems>Owned</t:EditItems><t:DeleteItems>All</t:DeleteItems><t:ReadItems>FullDetails</t:ReadItems><t:PermissionLevel>Custom</t:PermissionLevel>"
            ),
        ));
        let acl = parse_permission_set(&n).unwrap();
        assert_eq!(acl[0], SrcAce { trustee: SrcTrustee::Default, rights: fr::ROLE_NONE });
        assert_eq!(acl[1].trustee, SrcTrustee::Anonymous);
        assert_eq!(acl[2], SrcAce { trustee: SrcTrustee::Address("bob@old.test".into()), rights: fr::ROLE_EDITOR });
        assert_eq!(acl[3].rights, fr::ROLE_EDITOR, "the members give the Editor role exactly");
        // `None` with no member set is no rights at all (not the folder-visible `None` role).
        assert_eq!(acl[4], SrcAce { trustee: SrcTrustee::Anonymous, rights: 0 });
        assert_eq!(acl[5].trustee, SrcTrustee::Unknown("Carol".into()));
        assert_eq!(acl[5].rights, fr::CREATE | fr::VISIBLE | fr::EDIT_OWNED | fr::DELETE_ANY | fr::DELETE_OWNED | fr::READ_ANY);
        // No permission set in the answer is not "no permissions".
        assert!(parse_permission_set(&p("<t:Folder xmlns:t=\"t\"/>")).is_none());
    }

    /// The lab's answers (Exchange SE 15.2.2562.57, `GetFolder` with `folder:PermissionSet`, an untouched mailbox).
    #[test]
    fn the_labs_default_permissions_are_no_rights_and_free_busy_time() {
        const NONE: &str = "<t:CanCreateItems>false</t:CanCreateItems><t:CanCreateSubFolders>false</t:CanCreateSubFolders><t:IsFolderOwner>false</t:IsFolderOwner><t:IsFolderVisible>false</t:IsFolderVisible><t:IsFolderContact>false</t:IsFolderContact><t:EditItems>None</t:EditItems><t:DeleteItems>None</t:DeleteItems>";
        let inbox = p(&format!("<t:Folder xmlns:t=\"t\"><t:PermissionSet><t:Permissions><t:Permission><t:UserId><t:DistinguishedUser>Default</t:DistinguishedUser></t:UserId>{NONE}<t:ReadItems>None</t:ReadItems><t:PermissionLevel>None</t:PermissionLevel></t:Permission><t:Permission><t:UserId><t:DistinguishedUser>Anonymous</t:DistinguishedUser></t:UserId>{NONE}<t:ReadItems>None</t:ReadItems><t:PermissionLevel>None</t:PermissionLevel></t:Permission></t:Permissions></t:PermissionSet></t:Folder>"));
        let acl = parse_permission_set(&inbox).unwrap();
        assert_eq!(acl, vec![SrcAce { trustee: SrcTrustee::Default, rights: 0 }, SrcAce { trustee: SrcTrustee::Anonymous, rights: 0 }]);
        let cal = p(&format!("<t:CalendarFolder xmlns:t=\"t\"><t:PermissionSet><t:CalendarPermissions><t:CalendarPermission><t:UserId><t:DistinguishedUser>Default</t:DistinguishedUser></t:UserId>{NONE}<t:ReadItems>TimeOnly</t:ReadItems><t:CalendarPermissionLevel>FreeBusyTimeOnly</t:CalendarPermissionLevel></t:CalendarPermission></t:CalendarPermissions></t:PermissionSet></t:CalendarFolder>"));
        assert_eq!(parse_permission_set(&cal).unwrap()[0].rights, fr::FREE_BUSY_SIMPLE);
    }

    #[test]
    fn calendar_levels_and_free_busy_members() {
        let n = p("<t:CalendarFolder xmlns:t=\"t\"><t:PermissionSet><t:CalendarPermissions>\
             <t:CalendarPermission><t:UserId><t:DistinguishedUser>Default</t:DistinguishedUser></t:UserId><t:CalendarPermissionLevel>FreeBusyTimeOnly</t:CalendarPermissionLevel></t:CalendarPermission>\
             <t:CalendarPermission><t:UserId><t:PrimarySmtpAddress>a@x.test</t:PrimarySmtpAddress></t:UserId><t:ReadItems>TimeAndSubjectAndLocation</t:ReadItems><t:CalendarPermissionLevel>Custom</t:CalendarPermissionLevel></t:CalendarPermission>\
             </t:CalendarPermissions></t:PermissionSet></t:CalendarFolder>");
        let acl = parse_permission_set(&n).unwrap();
        assert_eq!(acl[0].rights, fr::FREE_BUSY_SIMPLE);
        assert_eq!(acl[1].rights, fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED);
    }

    #[test]
    fn delegates_are_read_with_their_flags() {
        let n = p("<m:GetDelegateResponse xmlns:m=\"m\" xmlns:t=\"t\" ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode><m:ResponseMessages>\
             <m:DelegateUserResponseMessageType ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode><m:DelegateUser><t:UserId><t:PrimarySmtpAddress>bob@old.test</t:PrimarySmtpAddress><t:DisplayName>Bob</t:DisplayName></t:UserId>\
             <t:ReceiveCopiesOfMeetingMessages>true</t:ReceiveCopiesOfMeetingMessages><t:ViewPrivateItems>false</t:ViewPrivateItems></m:DelegateUser></m:DelegateUserResponseMessageType>\
             <m:DelegateUserResponseMessageType ResponseClass=\"Error\"><m:MessageText>gone</m:MessageText><m:ResponseCode>ErrorDelegateNoUser</m:ResponseCode></m:DelegateUserResponseMessageType>\
             </m:ResponseMessages><m:DeliverMeetingRequests>DelegatesAndSendInformationToMe</m:DeliverMeetingRequests></m:GetDelegateResponse>");
        let d = parse_delegates(&n);
        assert_eq!(d.rule.as_deref(), Some("DelegatesAndSendInformationToMe"));
        assert_eq!(d.users, vec![SrcDelegate { address: "bob@old.test".into(), display_name: "Bob".into(), view_private: false, copies: true }]);
        assert_eq!(d.skipped.len(), 1);
        assert!(d.skipped[0].contains("ErrorDelegateNoUser"));
    }

    fn content(tag: u16, v: &str) -> Restriction {
        Restriction::Content { fuzzy: 0x0001_0001, tag: PropTag::new(tag, pt::UNICODE), value: PropValue::Unicode(v.into()) }
    }

    /// The template `JunkEmailRule.BuildJunkEmailRestrictionTemplate` builds, with lists in it.
    pub fn junk_condition(blocked: &[&str], blocked_dom: &[&str], ts: &[&str], ts_dom: &[&str], tr: &[&str], tr_dom: &[&str], lists_only: bool) -> Restriction {
        let list = |tag: u16, v: &[&str]| Restriction::Or(v.iter().map(|s| content(tag, s)).collect());
        let exist = if lists_only { PropTag::new(0x0C1E, pt::UNICODE) } else { PropTag::new(0x4076, pt::LONG) };
        Restriction::And(vec![
            Restriction::Or(vec![
                list(0x0C1F, blocked),
                Restriction::And(vec![
                    Restriction::Or(vec![Restriction::And(vec![Restriction::Exist(exist), Restriction::Exist(exist)]), list(0x0C1F, blocked_dom)]),
                    Restriction::Not(Box::new(Restriction::Or(vec![list(0x0C1F, ts_dom), Restriction::Sub { object: 0x0E12, inner: Box::new(list(0x3003, tr_dom)) }]))),
                ]),
            ]),
            Restriction::Not(Box::new(Restriction::Or(vec![list(0x0C1F, ts), Restriction::Sub { object: 0x0E12, inner: Box::new(list(0x3003, tr)) }, list(0x0C1F, &["contacts-cache@x.test"])]))),
        ])
    }

    #[test]
    fn the_junk_lists_are_read_from_the_template_shape() {
        let c = junk_condition(&["spam@bad.test"], &["evil.test"], &["friend@good.test"], &["good.test"], &["list@good.test"], &["lists.test"], false);
        let l = parse_junk_condition(&c).unwrap();
        assert_eq!(l.blocked, vec!["spam@bad.test", "evil.test"]);
        assert_eq!(l.trusted_senders, vec!["friend@good.test", "good.test"]);
        assert_eq!(l.trusted_recipients, vec!["list@good.test", "lists.test"]);
        assert!(!l.trusted_lists_only);
        let only = parse_junk_condition(&junk_condition(&[], &[], &[], &[], &[], &[], true)).unwrap();
        assert!(only.trusted_lists_only && only.blocked.is_empty());
        // A condition of another shape is refused, not read in part.
        assert!(parse_junk_condition(&content(0x37, "x")).is_err());
        assert!(parse_junk_condition(&Restriction::And(vec![Restriction::Or(vec![])])).is_err());
    }

    #[test]
    fn the_labs_own_junk_rule_condition_is_read() {
        use base64::{Engine, engine::general_purpose::STANDARD as B64};
        let b = B64.decode(crate::rules_fai::LAB_JUNK_CONDITION).unwrap();
        let c = crate::rules_fai::read_extended_condition(&b).unwrap();
        let l = parse_junk_condition(&c).unwrap();
        assert_eq!(l, JunkLists::default());
        // Filled lists go where the template has them: rebuild the lab's shape with entries and read them back.
        let mut filled = c.clone();
        if let Restriction::And(top) = &mut filled
            && let Restriction::Or(first) = &mut top[0]
        {
            first[0] = Restriction::Or(vec![content(0x0C1F, "x@y.test")]);
        }
        assert_eq!(parse_junk_condition(&filled).unwrap().blocked, vec!["x@y.test"]);
        // Anything cut short or with something left over is refused.
        assert!(crate::rules_fai::read_extended_condition(&b[..b.len() - 1]).is_err());
        let mut extra = b.clone();
        extra.push(0);
        assert!(crate::rules_fai::read_extended_condition(&extra).is_err());
        assert!(crate::rules_fai::read_extended_condition(&[]).is_err());
    }

    /// What the lab's `GetUserConfiguration OWA.UserOptions` answered (an untouched mailbox; ids shortened).
    #[test]
    fn the_labs_user_options_and_work_hours_are_read() {
        use base64::{Engine, engine::general_purpose::STANDARD as B64};
        let n = p("<m:GetUserConfigurationResponseMessage xmlns:m=\"m\" xmlns:t=\"t\" ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode><m:UserConfiguration>\
            <t:UserConfigurationName Name=\"OWA.UserOptions\"><t:DistinguishedFolderId Id=\"root\"/></t:UserConfigurationName><t:Dictionary>\
            <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>FavoriteFolders</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>StringArray</t:Type><t:Value>AQMk1</t:Value><t:Value>AQMk2</t:Value></t:DictionaryValue></t:DictionaryEntry>\
            <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>composefontname</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>String</t:Type><t:Value>Calibri</t:Value></t:DictionaryValue></t:DictionaryEntry>\
            <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>DefaultMeetingDuration</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Integer32</t:Type><t:Value>30</t:Value></t:DictionaryValue></t:DictionaryEntry>\
            <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>signaturehtml</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>String</t:Type><t:Value/></t:DictionaryValue></t:DictionaryEntry>\
            <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>autoaddsignature</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Boolean</t:Type><t:Value>false</t:Value></t:DictionaryValue></t:DictionaryEntry>\
            </t:Dictionary></m:UserConfiguration></m:GetUserConfigurationResponseMessage>");
        let (d, bad) = parse_dictionary(&n);
        assert_eq!((d.len(), bad), (4, 0), "FavoriteFolders holds the source's ids and stays behind");
        assert_eq!(d[0], (json!({"type": "String", "values": ["composefontname"]}), json!({"type": "String", "values": ["Calibri"]})));
        // The lab's WorkHours configuration (XmlData) is a document the store reads.
        let xml = B64.decode(include_str!("../tests/fixtures/lab-workhours.b64").trim()).unwrap();
        let w = ex_store::WorkingHours::parse_xml(&xml).expect("working hours");
        assert!(!w.to_xml().is_empty());
    }

    #[test]
    fn the_dictionary_keeps_every_entry() {
        let n = p("<m:GetUserConfigurationResponseMessage xmlns:m=\"m\" xmlns:t=\"t\" ResponseClass=\"Success\"><m:UserConfiguration><t:Dictionary>\
             <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>signaturehtml</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>String</t:Type><t:Value>&lt;div&gt; Bye &lt;/div&gt;</t:Value></t:DictionaryValue></t:DictionaryEntry>\
             <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>autoaddsignature</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Boolean</t:Type><t:Value>true</t:Value></t:DictionaryValue></t:DictionaryEntry>\
             <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>composefontsize</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Integer32</t:Type><t:Value>4</t:Value></t:DictionaryValue></t:DictionaryEntry>\
             <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>nextselection</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Integer32</t:Type><t:Value>1</t:Value></t:DictionaryValue></t:DictionaryEntry>\
             <t:DictionaryEntry><t:DictionaryKey><t:Type>Bogus</t:Type><t:Value>x</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>String</t:Type><t:Value>y</t:Value></t:DictionaryValue></t:DictionaryEntry>\
             </t:Dictionary></m:UserConfiguration></m:GetUserConfigurationResponseMessage>");
        let (d, bad) = parse_dictionary(&n);
        assert_eq!((d.len(), bad), (4, 1));
        assert_eq!(d[0].1, json!({"type": "String", "values": ["<div> Bye </div>"]}));
        assert_eq!(d[2].1, json!({"type": "Integer32", "values": ["4"]}));
        // Merging replaces by key and keeps the rest; a pass with nothing new leaves the revision alone, a change counts one.
        let first = merge_dictionary(None, &d);
        assert_eq!(first["rev"], json!(1));
        assert_eq!(merge_dictionary(Some(first.clone()), &d), first);
        let changed = [(d[0].0.clone(), json!({"type": "String", "values": ["<div>New</div>"]}))];
        let again = merge_dictionary(Some(first), &changed);
        assert_eq!(again["dictionary"].as_array().unwrap().len(), 4);
        assert_eq!(again["dictionary"][0]["value"]["values"][0], json!("<div>New</div>"));
        assert_eq!(again["rev"], json!(2));
    }
}
