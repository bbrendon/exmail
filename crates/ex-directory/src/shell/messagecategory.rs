//! `Get-MessageCategory`: the master category list of a mailbox (the end user's `MyBaseOptions`, recipient scope `Self`), the cmdlet
//! the Inbox rule editor's `ApplyCategory` picker (`MessageCategories.svc`) runs.
//! The list is the user configuration `CategoryList` of the Calendar folder that OWA keeps (`ex_owa::categories`), read through
//! `ex_store::userconfig`: unlike OWA's `GetMasterCategoryList` the cmdlet does not seed the six default categories.
//! Lab: `ZZr12dcat1` through remote PowerShell (analysis/112-ecp-options-trace.md section 17).

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::inboxrule::self_only;
use super::lookup::{self, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::Target;
use ex_store::FolderRole;
use quick_xml::{Reader, events::Event};
use uuid::Uuid;

/// `MasterCategoryList.MaxMclXmlSize`.
const MAX_MCL_XML: usize = 524_288;
/// `Category.MinColor` / `Category.MaxColor`.
const MIN_COLOR: i32 = -1;
const MAX_COLOR: i32 = 24;
const CONFIG: &str = "CategoryList";

struct Category {
    name: String,
    color: i32,
    guid: Uuid,
}

/// What `MessageCategoryIdParameter(string)` makes of the input.
struct Ident {
    mailbox: Option<String>,
    name: Option<String>,
    guid: Option<Uuid>,
}

fn parse_identity(raw: &str) -> Result<Ident, Error> {
    if raw.is_empty() {
        return Err(Error::new(
            "Cannot process argument transformation on parameter 'Identity'. Cannot convert value \"\" to type \"Microsoft.Exchange.Configuration.Tasks.MessageCategoryIdParameter\". Error: \"Value cannot be null.\r\nParameter name: input\"",
        ));
    }
    let (mailbox, rest) = match raw.char_indices().find(|(_, c)| *c == '\\') {
        Some((i, _)) if raw[..i].chars().count() > 1 => (Some(raw[..i].to_owned()), &raw[i + 1..]),
        _ => (None, raw),
    };
    let (mut name, mut guid) = (None, None);
    if !rest.is_empty() {
        match Uuid::parse_str(rest.trim()) {
            Ok(g) => guid = Some(g),
            Err(_) => name = Some(rest.to_owned()),
        }
    }
    Ok(Ident { mailbox, name, guid })
}

fn decode_text(bytes: &[u8]) -> Option<String> {
    // The original reads the stream with an XML reader (BOM and UTF-16 aware).
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..].as_chunks::<2>().0.iter().map(|p| if le { u16::from_le_bytes(*p) } else { u16::from_be_bytes(*p) }).collect();
        return String::from_utf16(&units).ok();
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

/// `MasterCategoryListSerializer.Deserialize` as far as the cmdlet shows it: a document that is not `<categories>` is corrupt (an empty
/// list), a category without a valid name, colour or GUID is skipped (lab: a name with a comma), a duplicate name or GUID is dropped.
fn parse_list(xml: &[u8]) -> Vec<Category> {
    let Some(text) = (xml.len() <= MAX_MCL_XML).then(|| decode_text(xml)).flatten() else { return Vec::new() };
    let mut reader = Reader::from_str(&text);
    let mut out: Vec<Category> = Vec::new();
    let (mut depth, mut root_ok) = (0usize, false);
    loop {
        let ev = match reader.read_event() {
            Ok(e) => e,
            Err(_) => return if root_ok { out } else { Vec::new() },
        };
        let (e, start) = match &ev {
            Event::Start(e) => (Some(e), true),
            Event::Empty(e) => (Some(e), false),
            Event::Eof => break,
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                continue;
            }
            _ => continue,
        };
        let Some(e) = e else { continue };
        let local = e.local_name();
        if depth == 0 {
            if local.as_ref() != "categories" {
                return Vec::new();
            }
            root_ok = true;
        } else if depth == 1 && local.as_ref() == "category" {
            let attr = |n: &str| {
                e.attributes().flatten().find(|a| a.key.local_name().as_ref() == n).and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok().map(|v| v.into_owned()))
            };
            let name = attr("name").unwrap_or_default();
            let guid = attr("guid").and_then(|g| Uuid::parse_str(g.trim().trim_matches(['{', '}'])).ok());
            // `CategorySchema.Color` defaults to -1
            let color = attr("color").and_then(|c| c.trim().parse::<i32>().ok()).unwrap_or(-1);
            let n = name.chars().count();
            let valid = (1..=255).contains(&n) && !name.contains(',') && (MIN_COLOR..=MAX_COLOR).contains(&color);
            if let (true, Some(guid)) = (valid, guid)
                && !out.iter().any(|c| c.guid == guid || c.name.to_lowercase() == name.to_lowercase())
                && out.len() < 100_000
            {
                out.push(Category { name, color, guid });
            }
        }
        if start {
            depth += 1;
        }
        if depth > 200 {
            break;
        }
    }
    if root_ok { out } else { Vec::new() }
}

fn missing_mailbox(m: &str) -> Error {
    Error::new(format!("The specified mailbox \"{m}\" doesn't exist."))
}

fn not_found(what: &str) -> Error {
    Error::new(format!("The operation couldn't be performed because '{what}' couldn't be found."))
}

pub(crate) async fn get_message_category(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ident = match b.str("Identity") {
        Some(i) => Some(parse_identity(i)?),
        None => None,
    };
    let typed_mailbox = ident.as_ref().and_then(|i| i.mailbox.clone());
    if typed_mailbox.is_some() && b.str("Mailbox").is_some() {
        return Err(Error::new("You can't use both the Identity and Mailbox parameters to specify a mailbox."));
    }
    let named = typed_mailbox.or_else(|| b.str("Mailbox").map(str::to_owned));
    let me = ctx.caller.map(|c| c.account);
    let account = match &named {
        Some(m) => match lookup::find_all(ctx, &snap, m, Scope::Mailbox).as_slice() {
            [Target::Account(id)] => *id,
            _ => return Err(missing_mailbox(m)),
        },
        None => me.ok_or_else(|| Error::new("The mailbox of the user running the command can't be determined."))?,
    };
    let acct = snap.account(account).ok_or_else(|| missing_mailbox(named.as_deref().unwrap_or_default()))?;
    let owner = ctx.env.identity(acct.name());
    // `MessageCategoryIdParameter.ToString`: the typed name, else the id (`<owner>\<guid or name>`)
    let shown = || match &ident {
        Some(i) => i.name.clone().unwrap_or_else(|| format!("{owner}\\{}", i.guid.map(|g| g.to_string()).unwrap_or_default())),
        None => String::new(),
    };
    // A caller whose role is scoped to `Self` reads her own list only; another mailbox shows no category (lab: not found).
    if self_only(ctx, "Get-MessageCategory", &[], true).is_some_and(|o| o != account) {
        return Err(not_found(&shown()));
    }
    let folder = ctx.store.folder_by_role(account, FolderRole::Calendar).await?;
    let stored = ex_store::userconfig::load(ctx.store, account, &folder, CONFIG).await.map_err(|e| Error::new(format!("{e:?}")))?;
    let list = stored.map(|s| parse_list(&s.xml)).unwrap_or_default();
    let rows: Vec<&Category> = match &ident {
        Some(Ident { guid: Some(g), .. }) => match list.iter().find(|c| c.guid == *g) {
            Some(c) => vec![c],
            // `ConvertCategoryToPresentationObject(null)` of the original: the lab answers a `NullReferenceException`
            None => return Err(Error::new("Object reference not set to an instance of an object.")),
        },
        Some(Ident { name: Some(n), .. }) => list.iter().filter(|c| c.name.to_lowercase() == n.to_lowercase()).collect(),
        _ => list.iter().collect(),
    };
    if rows.is_empty() && ident.is_some() {
        return Err(not_found(&shown()));
    }
    let objs = rows
        .into_iter()
        .map(|c| {
            let g = c.guid.hyphenated().to_string();
            Obj::new()
                .with("Identity", Cell::text(format!("{owner}\\{g}")))
                .with("Name", Cell::text(&c.name))
                .with("Color", Cell::Int(i64::from(c.color)))
                .with("Guid", Cell::text(g))
                .with("MailboxOwnerId", Cell::text(owner.clone()))
                .with("IsValid", Cell::Bool(true))
                .with("ObjectState", Cell::text("Unchanged"))
        })
        .collect();
    Ok(Out::list(objs))
}
