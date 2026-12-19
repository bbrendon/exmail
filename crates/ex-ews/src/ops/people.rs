//! FindPeople and GetPersona over the mailbox's contacts and the directory.
//!
//! A persona is every contact that carries the same `PersonId` (the store groups the
//! contacts by `ContactSchema.PersonId`); the persona id is the conversation-style id of the 16 `PersonId` bytes
//! (`PersonaIdConverter`). `ex-owa/src/persona.rs` stores the `PersonId` in `ConversationIndex`; the same value is read here.
//! Not covered: AQS (the query is matched as word prefixes), relevance ranking, suggestion index, public folders, ABCH.

use super::misc::single;
use crate::{
    Ctx, EwsIds,
    access::need,
    error::{EwsError, R},
    ids,
    render::resolve_folder,
    xml::{NS_M, NS_T, Node, Out},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_pim::Contact;
use ex_store::{Folder, FolderRole, Item};
use uuid::Uuid;

/// `FindPeopleConfiguration.MaxQueryStringLength`; `MaxRowsDefault`.
const MAX_QUERY: usize = 255;
const MAX_ROWS_DEFAULT: usize = 20;

/// One contact of a persona.
struct Source {
    item: Item,
    contact: Contact,
    folder: Folder,
}

/// A persona: the contacts of one `PersonId`, or one directory entry.
struct Persona {
    id: [u8; 16],
    sources: Vec<Source>,
    /// A directory entry: display name, address, distribution list.
    gal: Option<(String, String, bool)>,
}

fn is_contact(it: &Item) -> bool {
    it.item_class.starts_with("IPM.Contact") || it.item_class.starts_with("IPM.DistList")
}

/// `ContactSchema.PersonId`: stored by exmail in the conversation index (22 bytes, the id at offset 6), else derived from the item.
fn person_of(ctx: &Ctx, it: &Item) -> [u8; 16] {
    it.props
        .get("ConversationIndex")
        .and_then(|v| v.as_str())
        .and_then(|s| B64.decode(s).ok())
        .filter(|b| b.len() >= 22)
        .and_then(|b| b[6..22].try_into().ok())
        .unwrap_or_else(|| ids::person_of_item(&ctx.ids.guid, it.id))
}

fn gal_person(address: &str) -> [u8; 16] {
    *Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("exmail-gal:{}", address.to_lowercase()).as_bytes()).as_bytes()
}

fn words(p: &Persona) -> Vec<String> {
    let mut text = Vec::new();
    for s in &p.sources {
        let c = &s.contact;
        text.extend([c.display(), c.display_name.clone(), c.given_name.clone(), c.middle_name.clone(), c.surname.clone(), c.nickname.clone(), c.company_name.clone(), c.file_as.clone(), s.item.subject.clone()]);
        text.extend(c.email_addresses());
    }
    if let Some((n, a, _)) = &p.gal {
        text.extend([n.clone(), a.clone()]);
    }
    let mut out: Vec<String> = Vec::new();
    for t in text {
        let t = t.to_lowercase();
        out.push(t.clone());
        out.extend(t.split(|c: char| c.is_whitespace() || "@.,;-_".contains(c)).filter(|w| !w.is_empty()).map(str::to_owned));
    }
    out
}

/// Every query token must start a word (or the whole value) of the persona.
fn matches(p: &Persona, query: &str) -> bool {
    let ws = words(p);
    query.to_lowercase().split_whitespace().all(|t| ws.iter().any(|w| w.starts_with(t)))
}

fn display_of(p: &Persona) -> String {
    match (&p.gal, p.sources.first()) {
        (Some((n, _, _)), _) => n.clone(),
        (None, Some(s)) => {
            let d = s.contact.display();
            if d.is_empty() { s.item.subject.clone() } else { d }
        }
        _ => String::new(),
    }
}

async fn mailbox_personas(ctx: &Ctx, folders: &[Folder]) -> R<Vec<Persona>> {
    let mut groups: Vec<Persona> = Vec::new();
    for f in folders {
        for it in ctx.store().items(ctx.aid(), f.id).await? {
            if !is_contact(&it) {
                continue;
            }
            let id = person_of(ctx, &it);
            let src = Source { contact: Contact::from_props(&it.props), item: it, folder: f.clone() };
            match groups.iter_mut().find(|g| g.id == id && g.gal.is_none()) {
                Some(g) => g.sources.push(src),
                None => groups.push(Persona { id, sources: vec![src], gal: None }),
            }
        }
    }
    for g in &mut groups {
        g.sources.sort_by_key(|s| s.item.id);
    }
    groups.sort_by_key(|g| g.sources.first().map_or(0, |s| s.item.id));
    Ok(groups)
}

async fn directory_personas(ctx: &Ctx) -> R<Vec<Persona>> {
    let snap = ctx.snapshot().await?;
    Ok(snap
        .gal()
        .into_iter()
        .map(|g| Persona { id: gal_person(&g.address), sources: Vec::new(), gal: Some((g.display_name, g.address, matches!(g.kind, ex_directory::GalKind::Group { .. }))) })
        .collect())
}

fn email_el(o: &mut Out, el: &str, name: &str, address: &str, routing: &str, mailbox_type: &str) {
    o.start(el, &[]);
    o.el("t:Name", name);
    if !address.is_empty() {
        o.el("t:EmailAddress", address);
    }
    o.el("t:RoutingType", routing);
    o.el("t:MailboxType", mailbox_type);
    o.end(el);
}

/// The persona element. `shape`: "IdOnly", "Default" or "Full" (GetPersona: the attributions and attributed values too).
fn write_persona(ctx: &Ctx, o: &mut Out, p: &Persona, shape: &str) {
    o.start("t:Persona", &[]);
    o.empty("t:PersonaId", &[("Id", &ids::encode_conversation(&ctx.ids, &p.id))]);
    if shape == "IdOnly" {
        o.end("t:Persona");
        return;
    }
    let first = p.sources.first();
    let is_dl = p.gal.as_ref().is_some_and(|g| g.2) || first.is_some_and(|s| s.item.item_class.starts_with("IPM.DistList"));
    o.el("t:PersonaType", if is_dl { "DistributionList" } else { "Person" });
    if let Some(s) = first {
        o.el("t:CreationTime", &ctx.tz.xsd(s.item.received_at));
    }
    let name = display_of(p);
    o.el("t:DisplayName", &name);
    let c = first.map(|s| &s.contact);
    let join = |v: &[&str]| v.iter().filter(|s| !s.trim().is_empty()).copied().collect::<Vec<_>>().join(" ");
    let (fl, lf) = match c {
        Some(c) if [&c.given_name, &c.middle_name, &c.surname].iter().any(|s| !s.trim().is_empty()) => (join(&[&c.given_name, &c.middle_name, &c.surname]), join(&[&c.surname, &c.given_name, &c.middle_name])),
        _ => (name.clone(), name.clone()),
    };
    o.el("t:DisplayNameFirstLast", &fl);
    o.el("t:DisplayNameLastFirst", &lf);
    o.el("t:FileAs", c.map_or(name.as_str(), |c| if c.file_as.is_empty() { name.as_str() } else { c.file_as.as_str() }));
    if let Some(c) = c {
        for (k, v) in [("GivenName", &c.given_name), ("MiddleName", &c.middle_name), ("Surname", &c.surname), ("Nickname", &c.nickname), ("Title", &c.job_title), ("Department", &c.department), ("CompanyName", &c.company_name)] {
            if !v.is_empty() {
                o.el(&format!("t:{k}"), v);
            }
        }
    }
    // Addresses: every distinct address of the persona's contacts, in order.
    let mut addrs: Vec<(String, String, &'static str)> = Vec::new();
    if let Some((n, a, dl)) = &p.gal {
        addrs.push((n.clone(), a.clone(), if *dl { "PublicDL" } else { "Mailbox" }));
    }
    for s in &p.sources {
        if s.item.item_class.starts_with("IPM.DistList") {
            addrs.push((s.item.subject.clone(), String::new(), "PrivateDL"));
            continue;
        }
        for e in s.contact.email_addresses() {
            if !addrs.iter().any(|(_, a, _)| a.eq_ignore_ascii_case(&e)) {
                addrs.push((display_of(p), e, "Contact"));
            }
        }
    }
    if let Some((n, a, t)) = addrs.first() {
        email_el(o, "t:EmailAddress", n, a, if a.is_empty() { "MAPIPDL" } else { "SMTP" }, t);
        o.start("t:EmailAddresses", &[]);
        for (n, a, t) in &addrs {
            email_el(o, "t:Address", n, a, if a.is_empty() { "MAPIPDL" } else { "SMTP" }, t);
        }
        o.end("t:EmailAddresses");
    }
    if let Some(c) = c {
        let city = |k: &str| c.addresses.get(k).map(|a| a.city.clone()).unwrap_or_default();
        if let Some(im) = c.im.values().find(|v| !v.is_empty()) {
            o.el("t:ImAddress", im);
        }
        for (k, v) in [("HomeCity", city("Home")), ("WorkCity", city("Business"))] {
            if !v.is_empty() {
                o.el(&format!("t:{k}"), &v);
            }
        }
    }
    if shape == "Full" && !p.sources.is_empty() {
        o.start("t:Attributions", &[]);
        for (i, s) in p.sources.iter().enumerate() {
            o.start("t:Attribution", &[]);
            o.el("t:Id", &i.to_string());
            o.empty("t:SourceId", &[("Id", &ids::item_id(&ctx.ids, &s.item)), ("ChangeKey", &ids::change_key(&ctx.ids.guid, ids::Kind::Item, s.item.modseq))]);
            o.el("t:DisplayName", "Outlook");
            o.bool_el("t:IsWritable", true);
            o.bool_el("t:IsQuickContact", false);
            o.bool_el("t:IsHidden", false);
            o.empty("t:FolderId", &[("Id", &ids::encode_folder(&ctx.ids, s.folder.id))]);
            o.end("t:Attribution");
        }
        o.end("t:Attributions");
        let attributed = |o: &mut Out, el: &str, f: &dyn Fn(&Contact) -> String| {
            let vals: Vec<(usize, String)> = p.sources.iter().enumerate().map(|(i, s)| (i, f(&s.contact))).filter(|(_, v)| !v.is_empty()).collect();
            if vals.is_empty() {
                return;
            }
            o.start(&format!("t:{el}"), &[]);
            for (i, v) in vals {
                o.start("t:StringAttributedValue", &[]);
                o.el("t:Value", &v);
                o.start("t:Attributions", &[]);
                o.el("t:Attribution", &i.to_string());
                o.end("t:Attributions");
                o.end("t:StringAttributedValue");
            }
            o.end(&format!("t:{el}"));
        };
        attributed(o, "DisplayNames", &|c| c.display());
        attributed(o, "FileAses", &|c| c.file_as.clone());
        attributed(o, "GivenNames", &|c| c.given_name.clone());
        attributed(o, "Surnames", &|c| c.surname.clone());
    }
    o.end("t:Persona");
}

fn shape_of(req: &Node) -> R<&'static str> {
    // `ValidatePersonaShape`: AllProperties is not accepted by FindPeople.
    match req.m("PersonaShape").and_then(|s| s.t_text("BaseShape")) {
        Some("IdOnly") => Ok("IdOnly"),
        Some("AllProperties") => Err(EwsError::msg("ErrorInvalidRequest", "The shape is invalid.")),
        _ => Ok("Default"),
    }
}

pub async fn find_people(ctx: &Ctx, req: &Node) -> R<String> {
    Ok(single("FindPeople", find_people_inner(ctx, req).await))
}

async fn find_people_inner(ctx: &Ctx, req: &Node) -> R<String> {
    let paging = req.m("IndexedPageItemView").ok_or_else(|| EwsError::msg("ErrorInvalidRequest", "The request failed schema validation."))?;
    let query = req.m("QueryString").map(|q| q.text.chars().take(MAX_QUERY).collect::<String>());
    let max = match paging.attr("MaxEntriesReturned") {
        None => None,
        Some(v) => match v.trim().parse::<i64>() {
            Ok(n) if n > 0 => Some(n as usize),
            _ => return Err(EwsError::new("ErrorInvalidPagingMaxRows")),
        },
    };
    let offset: i64 = paging.attr("Offset").and_then(|v| v.trim().parse().ok()).ok_or_else(|| EwsError::msg("ErrorInvalidRequest", "The request failed schema validation."))?;
    let from_end = match paging.attr("BasePoint") {
        Some("Beginning") => false,
        Some("End") => true,
        _ => return Err(EwsError::msg("ErrorInvalidRequest", "The request failed schema validation.")),
    };
    let shape = shape_of(req)?;
    // The scope (`CreateFindPeopleImplementation`): a QueryString searches, otherwise the folder is browsed.
    let parent = req.m("ParentFolderId").and_then(|p| p.children.first());
    enum Scope {
        Mailbox(Vec<Folder>),
        Directory,
        Both(Vec<Folder>),
    }
    let contacts = |c: &Ctx| {
        let c = c.clone();
        async move { c.store().folder_by_role(c.aid(), FolderRole::Contacts).await }
    };
    let (tctx, scope) = match (parent, query.is_some()) {
        (None, true) => (ctx.clone(), Scope::Both(vec![contacts(ctx).await?])),
        (None, false) => return Err(EwsError::new("ErrorInvalidRequest")),
        (Some(p), _) if p.name == "AddressListId" => {
            if Uuid::parse_str(p.attr("Id").unwrap_or_default()).is_err() {
                return Err(EwsError::new("ErrorInvalidRequest"));
            }
            (ctx.clone(), Scope::Directory)
        }
        (Some(p), true) if p.name == "DistinguishedFolderId" && p.attr("Id") == Some("directory") => (ctx.clone(), Scope::Directory),
        (Some(p), _) if matches!(p.name.as_str(), "FolderId" | "DistinguishedFolderId") => {
            let (t, f) = resolve_folder(ctx, p, need::READ).await?;
            (t, Scope::Mailbox(vec![f]))
        }
        _ => return Err(EwsError::new("ErrorInvalidRequest")),
    };
    let searching = query.is_some();
    // ValidatePaging: browsing needs MaxEntriesReturned; searching takes no offset.
    if !searching && max.is_none() || searching && offset != 0 {
        return Err(EwsError::new("ErrorInvalidIndexedPagingParameters"));
    }
    let max = max.unwrap_or(MAX_ROWS_DEFAULT);
    let mut all: Vec<Persona> = match &scope {
        Scope::Mailbox(f) => mailbox_personas(&tctx, f).await?,
        Scope::Directory => directory_personas(&tctx).await?,
        Scope::Both(f) => {
            let mut v = mailbox_personas(&tctx, f).await?;
            let mut gal = directory_personas(&tctx).await?;
            // The directory entry of a contact's address is that contact's persona, not a second one.
            gal.retain(|g| !v.iter().any(|p| p.sources.iter().any(|s| s.contact.email_addresses().iter().any(|e| g.gal.as_ref().is_some_and(|x| x.1.eq_ignore_ascii_case(e))))));
            v.extend(gal);
            v
        }
    };
    if let Some(q) = &query {
        all.retain(|p| matches(p, q));
    }
    if searching {
        // Search*: ordered by persona:DisplayName.
        all.sort_by_key(|p| display_of(p).to_lowercase());
    }
    let total = all.len();
    let (start, rows) = if searching {
        (0, all.into_iter().take(max).collect::<Vec<_>>())
    } else if from_end {
        let off = (offset.max(0) as usize).min(total);
        let end = total - off;
        let start = end.saturating_sub(max);
        (start, all.into_iter().skip(start).take(end - start).collect())
    } else {
        let start = offset.max(0) as usize;
        (start, all.into_iter().skip(start).take(max).collect())
    };
    let mut rows = rows;
    // ShouldResolveOneOffEmailAddress: a query that is an address and found nothing answers a one-off persona.
    if searching && rows.is_empty() && req.m("ShouldResolveOneOffEmailAddress").and_then(|n| crate::xml::parse_bool(n.trimmed())) == Some(true) {
        let q = query.as_deref().unwrap_or_default().trim().to_owned();
        if q.contains('@') && !q.contains(char::is_whitespace) {
            rows.push(Persona { id: *Uuid::new_v4().as_bytes(), sources: Vec::new(), gal: Some((q.clone(), q, false)) });
        }
    }
    let mut x = Out::new();
    x.start("m:People", &[]);
    for p in &rows {
        write_persona(&tctx, &mut x, p, shape);
    }
    x.end("m:People");
    let (t, fl, fm) = if searching {
        (0, 0, 0)
    } else if matches!(scope, Scope::Directory) {
        (total, start, 0)
    } else {
        (total, start, -1)
    };
    x.el("m:TotalNumberOfPeopleInView", &t.to_string());
    x.el("m:FirstMatchingRowIndex", &fm.to_string());
    x.el("m:FirstLoadedRowIndex", &fl.to_string());
    Ok(x.finish())
}

pub async fn get_persona(ctx: &Ctx, req: &Node) -> R<String> {
    let r = get_persona_inner(ctx, req).await;
    let mut o = Out::new();
    match r {
        Ok(x) => {
            o.start("m:GetPersonaResponseMessage", &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Success")]);
            o.el("m:ResponseCode", "NoError");
            o.raw(&x);
            o.end("m:GetPersonaResponseMessage");
        }
        Err(e) => {
            o.start("m:GetPersonaResponseMessage", &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Error")]);
            o.el("m:MessageText", &e.message);
            o.el("m:ResponseCode", e.code);
            o.el("m:DescriptiveLinkKey", "0");
            o.end("m:GetPersonaResponseMessage");
        }
    }
    Ok(o.finish())
}

async fn get_persona_inner(ctx: &Ctx, req: &Node) -> R<String> {
    let persona_id = req.m("PersonaId").and_then(|n| n.attr("Id")).filter(|s| !s.is_empty());
    let address = req.m("EmailAddress").and_then(|e| e.t_text("EmailAddress")).map(str::trim).filter(|s| !s.is_empty());
    let link = req.m("ItemLinkId");
    if persona_id.is_none() && address.is_none() && link.is_none() {
        return Err(EwsError::msg("ErrorInvalidOperation", "The request is invalid."));
    }
    let (tctx, folders) = match req.m("ParentFolderId").and_then(|p| p.children.first()) {
        Some(p) if matches!(p.name.as_str(), "FolderId" | "DistinguishedFolderId") => {
            let (t, f) = resolve_folder(ctx, p, need::READ).await?;
            (t, vec![f])
        }
        Some(_) => return Err(EwsError::new("ErrorInvalidRequest")),
        None => (ctx.clone(), ctx.store().folders_all(ctx.aid()).await?.into_iter().filter(|f| f.folder_class.starts_with("IPF.Contact")).collect()),
    };
    let not_found = || EwsError::new("ErrorItemNotFound");
    let mailbox = mailbox_personas(&tctx, &folders).await?;
    let found = if let Some(a) = address {
        // The directory first, then the contacts that hold the address in any slot.
        let gal = directory_personas(&tctx).await?.into_iter().find(|g| g.gal.as_ref().is_some_and(|x| x.1.eq_ignore_ascii_case(a)));
        match gal {
            Some(mut g) => {
                if let Some(m) = mailbox.into_iter().find(|p| p.sources.iter().any(|s| s.contact.email_addresses().iter().any(|e| e.eq_ignore_ascii_case(a)))) {
                    g.sources = m.sources;
                    g.id = m.id;
                }
                Some(g)
            }
            None => mailbox.into_iter().find(|p| p.sources.iter().any(|s| s.contact.email_addresses().iter().any(|e| e.eq_ignore_ascii_case(a)))),
        }
    } else if let Some(id) = persona_id {
        let person = EwsIds::person_of_persona(id).map_err(EwsError::new)?;
        match mailbox.into_iter().find(|p| p.id == person) {
            Some(p) => Some(p),
            None => directory_personas(&tctx).await?.into_iter().find(|g| g.id == person),
        }
    } else {
        None
    };
    let p = found.ok_or_else(not_found)?;
    let mut x = Out::new();
    x.start("m:Persona", &[]);
    // The element content is the persona members; reuse the persona writer and rename the wrapper.
    let mut inner = Out::new();
    write_persona(&tctx, &mut inner, &p, "Full");
    let s = inner.finish();
    let body = s.strip_prefix("<t:Persona>").and_then(|b| b.strip_suffix("</t:Persona>")).unwrap_or(&s);
    x.raw(body);
    x.end("m:Persona");
    Ok(x.finish())
}
