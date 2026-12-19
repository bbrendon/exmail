//! ResolveNames and ExpandDL over the directory (`Directory::snapshot()`) and the contacts folder.
//!

use super::{close, error_message, message, open, require};
use crate::{
    Ctx, access,
    error::{EwsError, R},
    props, render,
    render::resolve_folder,
    xml::{Node, Out},
};
use ex_directory::{GalKind, Recipient, Snapshot};
use ex_store::{AccountKind, Member};

/// Most results one ResolveNames call returns (`ResolveNames.ResolveName`).
const MAX_RESULTS: usize = 100;

/// One directory object in the shape ResolveNames and ExpandDL answer with.
struct Entry {
    name: String,
    address: String,
    /// `MailboxTypeType` name (Mailbox, PublicDL, Contact, PublicFolder).
    mailbox_type: &'static str,
    aliases: Vec<String>,
    account: Option<ex_directory::AccountInfo>,
    /// `x500:` proxy addresses (legacyExchangeDNs of the old organisation).
    x500: Vec<String>,
}

fn entry_of(snap: &Snapshot, kind: GalKind, name: &str, address: &str) -> Entry {
    let (mailbox_type, account) = match kind {
        GalKind::Mailbox(_) => ("Mailbox", match snap.resolve(address) {
            Some(Recipient::Mailbox(a)) => Some(a),
            _ => None,
        }),
        GalKind::Group { .. } => ("PublicDL", None),
        GalKind::Contact => ("Contact", None),
        GalKind::PublicFolder => ("PublicFolder", None),
    };
    let aliases = account.as_ref().map(|a| a.aliases.clone()).unwrap_or_default();
    let x500 = match snap.resolve(address) {
        Some(Recipient::Mailbox(a)) => snap.account_x500(a.id),
        Some(Recipient::Group(g)) => snap.group_x500(g.id),
        _ => Vec::new(),
    };
    Entry { name: name.to_owned(), address: address.to_owned(), mailbox_type, aliases, account, x500 }
}

/// ANR: a prefix of the display name or one of its words, of the alias (local part) or of an SMTP address; an
/// address matches fully.
fn anr_matches(e: &Entry, q: &str) -> bool {
    let dn = e.name.to_lowercase();
    let mut addrs: Vec<String> = vec![e.address.to_lowercase()];
    addrs.extend(e.aliases.iter().map(|a| a.to_lowercase()));
    // A legacyExchangeDN (or an x500 proxy address) resolves the recipient it belongs to.
    if q.starts_with('/') {
        return ex_core::ids::legacy_dn(&e.address).eq_ignore_ascii_case(q) || e.x500.iter().any(|x| x.eq_ignore_ascii_case(q));
    }
    dn.starts_with(q)
        || dn.split_whitespace().any(|w| w.starts_with(q))
        || addrs.iter().any(|a| a == q || a.starts_with(q) || a.split('@').next().is_some_and(|l| l.starts_with(q)))
}

fn write_mailbox(o: &mut Out, name: &str, address: &str, routing: &str, mailbox_type: &str) {
    o.start("t:Mailbox", &[]);
    o.el("t:Name", name);
    if !address.is_empty() {
        o.el("t:EmailAddress", address);
        o.el("t:RoutingType", routing);
    }
    o.el("t:MailboxType", mailbox_type);
}

/// The contact data of a directory recipient (`ResolveNames.DirectoryRecipientToContact`).
fn write_directory_contact(o: &mut Out, e: &Entry) {
    let attr = |n: &str| e.account.as_ref().and_then(|a| a.attr(n)).unwrap_or_default().to_owned();
    let org_person = matches!(e.mailbox_type, "Mailbox" | "Contact");
    o.start("t:Contact", &[]);
    // DirectoryRecipientToContact: `Culture` is the recipient's first language; a mailbox of the lab has en-US.
    if e.account.is_some() {
        o.el("t:Culture", "en-US");
    }
    o.el("t:DisplayName", &e.name);
    if org_person {
        o.el("t:GivenName", &attr("first_name"));
        o.el("t:Initials", &attr("initials"));
        o.el("t:CompanyName", &attr("company"));
    }
    // Up to three addresses (`ProxyAddressString`: the primary one is `SMTP:`, aliases are `smtp:`).
    o.start("t:EmailAddresses", &[]);
    let mut keys = ["EmailAddress1", "EmailAddress2", "EmailAddress3"].into_iter();
    if let Some(k) = keys.next() {
        o.el_attrs("t:Entry", &[("Key", k)], &format!("SMTP:{}", e.address));
    }
    for (k, a) in keys.zip(&e.aliases) {
        o.el_attrs("t:Entry", &[("Key", k)], &format!("smtp:{a}"));
    }
    o.end("t:EmailAddresses");
    if org_person {
        o.start("t:PhysicalAddresses", &[]);
        o.start("t:Entry", &[("Key", "Business")]);
        o.el("t:Street", "");
        o.el("t:City", &attr("city"));
        o.el("t:State", "");
        o.el("t:CountryOrRegion", &attr("country"));
        o.el("t:PostalCode", "");
        o.end("t:Entry");
        o.end("t:PhysicalAddresses");
        o.start("t:PhoneNumbers", &[]);
        for (k, v) in [("AssistantPhone", String::new()), ("BusinessFax", String::new()), ("BusinessPhone", attr("phone")), ("HomePhone", String::new()), ("MobilePhone", attr("mobile")), ("Pager", String::new())] {
            o.el_attrs("t:Entry", &[("Key", k)], &v);
        }
        o.end("t:PhoneNumbers");
    }
    o.el("t:AssistantName", "");
    o.el("t:ContactSource", "ActiveDirectory");
    if org_person {
        o.el("t:Department", &attr("department"));
        o.el("t:JobTitle", &attr("title"));
        o.el("t:OfficeLocation", &attr("office"));
        o.el("t:Surname", &attr("last_name"));
    }
    o.end("t:Contact");
}

pub async fn resolve_names(ctx: &Ctx, req: &Node) -> R<String> {
    let entry_raw = require(req.m("UnresolvedEntry"), "UnresolvedEntry")?.trimmed().to_owned();
    let full = req.attr_bool("ReturnFullContactData").unwrap_or(false);
    let scope = req.attr("SearchScope").unwrap_or("ActiveDirectory").to_owned();
    if !matches!(scope.as_str(), "ActiveDirectory" | "ActiveDirectoryContacts" | "Contacts" | "ContactsActiveDirectory") {
        return Err(EwsError::new("ErrorInvalidRequest"));
    }
    let shape = req.attr("ContactDataShape").unwrap_or("Default").to_owned();
    let mut o = Out::new();
    open(&mut o, "ResolveNames");
    let r: R<String> = async {
        if entry_raw.is_empty() {
            return Err(EwsError::new("ErrorInvalidNameForNameResolution"));
        }
        let steps: &[bool] = match scope.as_str() {
            "ActiveDirectory" => &[false],
            "ActiveDirectoryContacts" => &[false, true],
            "Contacts" => &[true],
            "ContactsActiveDirectory" => &[true, false],
            _ => return Err(EwsError::new("ErrorInvalidRequest")),
        };
        let parents: Vec<&Node> = req.m("ParentFolderIds").map(|p| p.children.iter().collect()).unwrap_or_default();
        let q = entry_raw.to_lowercase();
        let q = q.strip_prefix("smtp:").unwrap_or(&q).trim().to_owned();
        let mut left = MAX_RESULTS;
        let mut last = true;
        let mut x = Out::new();
        let mut count = 0usize;
        for &contacts in steps {
            if left == 0 {
                break;
            }
            let n = if contacts {
                if parents.len() > 1 {
                    return Err(EwsError::new("ErrorResolveNamesOnlyOneContactsFolderAllowed"));
                }
                store_step(ctx, parents.first().copied(), &q, left, &mut last, &mut x).await?
            } else {
                directory_step(ctx, &q, left, full, &shape, &mut last, &mut x).await?
            };
            left -= n;
            count += n;
        }
        if count == 0 {
            return Err(EwsError::new("ErrorNameResolutionNoResults"));
        }
        let mut out = Out::new();
        out.start("m:ResolutionSet", &[("TotalItemsInView", &count.to_string()), ("IncludesLastItemInRange", if last { "true" } else { "false" })]);
        out.raw(&x.finish());
        out.end("m:ResolutionSet");
        Ok(out.finish())
    }
    .await;
    match r {
        Err(e) => error_message(&mut o, "ResolveNamesResponseMessage", &e),
        Ok(x) => message(&mut o, "ResolveNamesResponseMessage", Ok(x)),
    }
    close(&mut o, "ResolveNames");
    Ok(o.finish())
}

/// `ResolveNameFromDirectory`: the address list (hidden recipients are not in it), sorted by name.
async fn directory_step(ctx: &Ctx, q: &str, max: usize, full: bool, shape: &str, last: &mut bool, x: &mut Out) -> R<usize> {
    let snap = ctx.snapshot().await?;
    let mut n = 0;
    for g in snap.gal() {
        let e = entry_of(&snap, g.kind, &g.display_name, &g.address);
        if !anr_matches(&e, q) {
            continue;
        }
        if n == max {
            *last = false;
            break;
        }
        n += 1;
        x.start("t:Resolution", &[]);
        let mailbox_name = e.account.as_ref().map_or(e.name.as_str(), |a| a.name());
        write_mailbox(x, mailbox_name, &e.address, "SMTP", e.mailbox_type);
        x.end("t:Mailbox");
        if full {
            write_directory_contact(x, &e);
            let _ = shape; // TODO(live): the IdOnly and AllProperties contact shapes (DirectoryId, Alias, ...).
        }
        x.end("t:Resolution");
    }
    Ok(n)
}

/// `ResolveNameFromStore`: contacts and distribution lists of one contacts folder (default: the caller's).
async fn store_step(ctx: &Ctx, parent: Option<&Node>, q: &str, max: usize, last: &mut bool, x: &mut Out) -> R<usize> {
    let (tctx, folder) = match parent {
        Some(p) => resolve_folder(ctx, p, access::need::READ).await?,
        None => {
            let own = ctx.own();
            let f = own.store().folder_by_role(own.aid(), ex_store::FolderRole::Contacts).await?;
            (own, f)
        }
    };
    if !folder.folder_class.starts_with("IPF.Contact") {
        return Err(EwsError::new("ErrorResolveNamesInvalidFolderType"));
    }
    let mut n = 0;
    for it in tctx.store().items(tctx.aid(), folder.id).await? {
        let dl = it.item_class.starts_with("IPM.DistList");
        if !dl && !it.item_class.starts_with("IPM.Contact") {
            continue;
        }
        let (name, emails) = props::contact_name_and_emails(&it.props, &it.subject);
        let hit = name.to_lowercase().split_whitespace().any(|w| w.starts_with(q))
            || name.to_lowercase().starts_with(q)
            || emails.iter().any(|e| e.to_lowercase().starts_with(q));
        if !hit {
            continue;
        }
        if n == max {
            *last = false;
            break;
        }
        n += 1;
        x.start("t:Resolution", &[]);
        if dl {
            // A private distribution list has no address (routing type MAPIPDL).
            write_mailbox(x, &name, "", "MAPIPDL", "PrivateDL");
        } else {
            // The store resolution answers the matching e-mail slot's Participant; its display name is
            // the address when the contact carries no separate display name (lab: "zed@zz.example.org").
            let address = emails.first().map(String::as_str).unwrap_or_default();
            let mailbox_name = if address.is_empty() { name.as_str() } else { address };
            write_mailbox(x, mailbox_name, address, "SMTP", "Contact");
        }
        render::write_item_id(&tctx, x, "t:ItemId", &it);
        x.end("t:Mailbox");
        x.end("t:Resolution");
    }
    Ok(n)
}

// ------------------------------------------------------------------ ExpandDL

pub async fn expand_dl(ctx: &Ctx, req: &Node) -> R<String> {
    // Lab: ExpandDL without a Mailbox element fails (a null reference in the service) as an ErrorInternalServerError fault.
    if req.m("Mailbox").is_none() {
        return Err(EwsError::new("ErrorInternalServerError"));
    }
    let mut o = Out::new();
    open(&mut o, "ExpandDL");
    let r: R<String> = async {
        let mb = require(req.m("Mailbox"), "Mailbox")?;
        let addr = mb.t_text("EmailAddress").map(str::trim).filter(|s| !s.is_empty());
        let Some(addr) = addr else {
            // A private distribution list (ItemId): its members as stored (`distlist`).
            if let Some(idn) = mb.t("ItemId") {
                let id = idn.attr("Id").and_then(|i| crate::ids::decode_item(i).ok()).filter(|d| d.guid == ctx.ids.guid).map(|d| d.id);
                let item = match id {
                    Some(id) => ctx.store().item(ctx.aid(), id).await.map_err(|_| EwsError::new("ErrorItemNotFound"))?,
                    None => return Err(EwsError::new("ErrorInvalidIdMalformed")),
                };
                if !render::is_distlist(&item.item_class) {
                    return Err(EwsError::new("ErrorInvalidItemForOperationExpandDL"));
                }
                let members = crate::distlist::members_of(&item.props);
                let mut x = Out::new();
                x.start("m:DLExpansion", &[("TotalItemsInView", &members.len().to_string()), ("IncludesLastItemInRange", "true")]);
                for m in &members {
                    write_mailbox(&mut x, &m.name, &m.email, &m.routing_type, &m.mailbox_type);
                    x.end("t:Mailbox");
                }
                x.end("m:DLExpansion");
                return Ok(x.finish());
            }
            return Err(EwsError::new("ErrorMissingInformationEmailAddress"));
        };
        let snap = ctx.snapshot().await?;
        let g = find_group(&snap, addr)?;
        if g.hidden {
            return Err(EwsError::new("ErrorNameResolutionNoResults"));
        }
        let mut members: Vec<Entry> = Vec::new();
        // One level: direct members and what a dynamic filter selects (`IADDistributionList.Expand`).
        let exp = snap.expand_group(g.id);
        let mut accounts: std::collections::BTreeSet<i64> = Default::default();
        let mut contacts: std::collections::BTreeSet<i64> = Default::default();
        let mut groups: std::collections::BTreeSet<i64> = Default::default();
        for m in snap.direct_members(g.id) {
            match *m {
                Member::Account(a) => {
                    accounts.insert(a);
                }
                Member::Contact(c) => {
                    contacts.insert(c);
                }
                Member::Group(n) => {
                    groups.insert(n);
                }
            }
        }
        if g.is_dynamic() {
            // The accounts the filter selects are those of the expansion that no nested group adds.
            let mut nested: std::collections::BTreeSet<i64> = Default::default();
            for n in &groups {
                nested.extend(snap.expand_group(*n).accounts.iter().copied());
            }
            accounts.extend(exp.accounts.iter().copied().filter(|a| !nested.contains(a)));
        }
        for a in accounts {
            if let Some(a) = snap.account(a).filter(|a| !a.hidden && a.kind != AccountKind::Public) {
                members.push(entry_of(&snap, GalKind::Mailbox(a.kind), &a.display_name, &a.address));
            }
        }
        for n in groups {
            if let Some(g) = snap.group(n).filter(|g| !g.hidden)
                && let Some(addr) = &g.address
            {
                members.push(entry_of(&snap, GalKind::Group { room_list: g.room_list, dynamic: g.is_dynamic() }, &g.display_name, addr));
            }
        }
        for c in contacts {
            if let Some(c) = snap.contact(c).filter(|c| !c.hidden) {
                members.push(entry_of(&snap, GalKind::Contact, &c.display_name, &c.address));
            }
        }
        members.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.address.cmp(&b.address)));
        let mut x = Out::new();
        x.start("m:DLExpansion", &[("TotalItemsInView", &members.len().to_string()), ("IncludesLastItemInRange", "true")]);
        for m in &members {
            write_mailbox(&mut x, &m.name, &m.address, "SMTP", m.mailbox_type);
            x.end("t:Mailbox");
        }
        x.end("m:DLExpansion");
        Ok(x.finish())
    }
    .await;
    message(&mut o, "ExpandDLResponseMessage", r);
    close(&mut o, "ExpandDL");
    Ok(o.finish())
}

/// The group an ExpandDL name stands for: by address, else by alias (the group handle), else by name.
fn find_group(snap: &Snapshot, name: &str) -> R<ex_store::Group> {
    if let Some(r) = snap.resolve(name) {
        return match r {
            Recipient::Group(g) => Ok(g),
            _ => Err(EwsError::new("ErrorNameResolutionNoResults")),
        };
    }
    if let Some(g) = snap.group_by_name(name) {
        return Ok(g.clone());
    }
    let n = name.trim().to_lowercase();
    let hits: Vec<&ex_store::Group> = snap.groups().filter(|g| g.display_name.to_lowercase() == n).collect();
    match hits.len() {
        0 => Err(EwsError::new("ErrorNameResolutionNoResults")),
        1 => Ok(hits[0].clone()),
        _ => Err(EwsError::new("ErrorNameResolutionMultipleResults")),
    }
}
