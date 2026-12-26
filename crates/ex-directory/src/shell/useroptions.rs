//! `Get-MailboxRegionalConfiguration`, `Set-MailboxRegionalConfiguration`, `Get-MailboxMessageConfiguration` and
//! `Set-MailboxMessageConfiguration`: the user's own settings (the Options pages of the control panel and OWA).
//!
//! The store is the one OWA's options pages use
//! (`ex-owa` `regional.rs`, `owa_user_options.rs`): the account setting `owa.culture` and the dictionary
//! `userconfig.<root folder>.OWA.UserOptions`, so OWA, EWS (`GetUserConfiguration`) and the control panel see the same values.
//! Validation texts and defaults are the lab's (`analysis/112-ecp-options-trace.md` section 5).
//!
//! Not here: `Get/Set-MailboxCalendarConfiguration` (its reminder time lives in the Calendar folder's user configuration message,
//! which only the EWS layer reads and writes).

use super::args::{Bound, EnumDef, Kind, Param, p};
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::{Snapshot, Target};
use ex_store::FolderRole;
use serde_json::{Value, json};

const OPTIONS: &str = "OWA.UserOptions";
/// The account setting that stands for `msExchUserCulture` (`ex-owa` `regional.rs::CULTURE_KEY`).
const CULTURE_KEY: &str = "owa.culture";

fn mailbox_of(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str, miss: Miss) -> Result<i64, Error> {
    match lookup::find_one(ctx, snap, ident, Scope::Mailbox, miss, Many::Entries)? {
        Target::Account(id) => Ok(id),
        _ => Err(lookup::miss_error(ctx, ident, miss)),
    }
}

// ---- the OWA.UserOptions dictionary -------------------------------------------------------------------------------------------

async fn options_key(ctx: &Ctx<'_>, id: i64) -> Result<String, Error> {
    let root = ctx.store.folder_by_role(id, FolderRole::Root).await?;
    Ok(format!("userconfig.{}.{OPTIONS}", root.id))
}

/// The dictionary entries `(key, {"type", "values"})`.
async fn entries(ctx: &Ctx<'_>, id: i64) -> Result<Vec<(String, Value)>, Error> {
    let key = options_key(ctx, id).await?;
    let Some(cfg) = ctx.store.get_config(id, &key).await? else { return Ok(Vec::new()) };
    Ok(cfg["dictionary"].as_array().into_iter().flatten().filter_map(|e| Some((e["key"]["values"][0].as_str()?.to_owned(), e["value"].clone()))).collect())
}

/// `XsoDictionaryDataProvider.SaveConfigObjectToUserConfiguration`: the given entries `(key, type, value)`, in one save.
async fn save_entries(ctx: &Ctx<'_>, id: i64, set: &[(&str, &str, String)]) -> Result<(), Error> {
    let key = options_key(ctx, id).await?;
    ctx.store
        .update_config(id, &key, |current| {
    let mut cfg = current.unwrap_or_else(|| json!({"dictionary": [], "xml": null, "binary": null, "rev": 0}));
    let mut merged: Vec<(Value, Value)> = cfg["dictionary"].as_array().into_iter().flatten().map(|e| (e["key"].clone(), e["value"].clone())).collect();
    for (name, ty, value) in set {
        let (k, v) = (json!({"type": "String", "values": [name]}), json!({"type": ty, "values": [value]}));
        match merged.iter_mut().find(|(k0, _)| k0["values"][0].as_str() == Some(name)) {
            Some(slot) => slot.1 = v,
            None => merged.push((k, v)),
        }
    }
    cfg["dictionary"] = Value::Array(merged.into_iter().map(|(k, v)| json!({"key": k, "value": v})).collect());
    cfg["rev"] = json!(cfg["rev"].as_i64().unwrap_or(0) + 1);
    Ok(Some(Some(cfg)))
        })
        .await?;
    Ok(())
}

fn entry<'a>(all: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    all.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// `StoreValueConverter.ConvertValueFromStore`: an entry of another type than the property's keeps the property's default.
fn typed(f: &F, e: &Value) -> Option<Value> {
    let (ty, raw) = (e["type"].as_str()?, e["values"][0].as_str()?);
    match f {
        F::B(_) => (ty == "Boolean").then(|| raw.eq_ignore_ascii_case("true")).filter(|_| matches!(raw.to_ascii_lowercase().as_str(), "true" | "false")).map(|b| json!(b)),
        F::I(..) | F::E(..) => (matches!(ty, "Integer32" | "UnsignedInteger32" | "Integer64" | "UnsignedInteger64" | "Byte")).then(|| raw.trim().parse::<i64>().ok()).flatten().map(|n| json!(n)),
        F::S(..) | F::C(_) => (ty == "String").then(|| json!(raw)),
    }
}

// ---- Get/Set-MailboxRegionalConfiguration ---------------------------------------------------------------------------------------

fn identity(ctx: &Ctx<'_>, snap: &Snapshot, id: i64) -> String {
    ctx.env.identity(snap.account(id).map(|a| a.name()).unwrap_or_default())
}

/// The patterns `GetAllDateTimePatterns('d')` / `('t')` give for a language, as the error text lists them.
fn formats(culture: &str) -> (String, String) {
    match crate::culture_formats::lookup(culture) {
        Some((d, t)) => (d.to_owned(), t.to_owned()),
        // the invariant culture's (lab: an unknown language lists these)
        None if culture.eq_ignore_ascii_case("en-US") => ("M/d/yyyy".to_owned(), "h:mm tt".to_owned()),
        None => ("MM/dd/yyyy, yyyy-MM-dd".to_owned(), "HH:mm:ss, HH:mm".to_owned()),
    }
}

async fn culture_of(ctx: &Ctx<'_>, id: i64) -> String {
    ctx.store.get_config(id, CULTURE_KEY).await.ok().flatten().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_else(|| "en-US".to_owned())
}

pub(crate) async fn get_regional(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity").unwrap_or_default();
    let id = mailbox_of(ctx, &snap, ident, Miss::Object).map_err(|_| Error::new(format!("The specified mailbox \"{ident}\" doesn't exist.")))?;
    let all = entries(ctx, id).await?;
    let culture = culture_of(ctx, id).await;
    let (dates, times) = formats(&culture);
    let first = |l: &str| l.split(", ").next().unwrap_or_default().to_owned();
    let text = |k: &str, d: String| entry(&all, k).and_then(|e| typed(&F::C(""), e)).and_then(|v| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned)).unwrap_or(d);
    let o = Obj::new()
        .with("DateFormat", Cell::text(text("dateformat", first(&dates))))
        .with("Language", Cell::text(&culture))
        .with("DefaultFolderNameMatchingUserLanguage", Cell::Bool(b.switch("VerifyDefaultFolderNameLanguage")))
        .with("TimeFormat", Cell::text(text("timeformat", first(&times))))
        .with("TimeZone", Cell::text(text("timezone", "UTC".to_owned())))
        .with("Identity", Cell::text(identity(ctx, &snap, id)))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("New"));
    Ok(Out::list(vec![o]))
}

fn is_culture_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.split('-').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

pub(crate) async fn set_regional(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity").unwrap_or_default();
    let id = mailbox_of(ctx, &snap, ident, Miss::Object).map_err(|_| Error::new(format!("The specified mailbox \"{ident}\" doesn't exist.")))?;
    // Parameter transformation: the time zone is an `ExTimeZoneValue`
    let zone = match b.str("TimeZone") {
        Some(z) => match ex_cal::Zone::resolve(z) {
            Some(_) => Some(z.to_owned()),
            None => {
                return Err(Error::new(format!(
                    "Cannot process argument transformation on parameter 'TimeZone'. Cannot convert value \"{z}\" to type \"Microsoft.Exchange.Data.Storage.Management.ExTimeZoneValue\". Error: \"The time zone specified is not valid.\""
                )));
            }
        },
        None => None,
    };
    let language = match b.str("Language") {
        Some(l) if !is_culture_name(l) => {
            return Err(Error::new(format!(
                "Cannot process argument transformation on parameter 'Language'. Cannot convert value \"{l}\" to type \"System.Globalization.CultureInfo\". Error: \"Culture is not supported.\""
            )));
        }
        Some(l) => Some(l.to_owned()),
        None => None,
    };
    let all = entries(ctx, id).await?;
    let culture = match &language {
        Some(l) => l.clone(),
        None => culture_of(ctx, id).await,
    };
    let stored = |k: &str| entry(&all, k).and_then(|e| typed(&F::C(""), e)).and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    let date = b.str("DateFormat").map(str::to_owned).unwrap_or_else(|| stored("dateformat"));
    let time = b.str("TimeFormat").map(str::to_owned).unwrap_or_else(|| stored("timeformat"));
    let (dates, times) = formats(&culture);
    let changed = language.is_some() || b.has("DateFormat") || b.has("TimeFormat");
    let ok = |list: &str, v: &str| v.is_empty() || list.split(", ").any(|x| x == v.trim());
    if changed && !ok(&dates, &date) {
        return Err(Error::new(format!("DateFormat \"{date}\" isn't valid for current language setting \"{culture}\". Valid formats include \"{dates}\".")));
    }
    if changed && !ok(&times, &time) {
        return Err(Error::new(format!("The TimeFormat \"{time}\" isn't valid for current language setting \"{culture}\". Valid formats include \"{times}\".")));
    }
    let mut set: Vec<(&str, &str, String)> = Vec::new();
    if let Some(z) = zone {
        set.push(("timezone", "String", z));
    }
    if let Some(d) = b.str("DateFormat") {
        set.push(("dateformat", "String", d.to_owned()));
    }
    if let Some(t) = b.str("TimeFormat") {
        set.push(("timeformat", "String", t.to_owned()));
    }
    if let Some(l) = language {
        ctx.store.set_config(id, CULTURE_KEY, Some(&json!(l))).await?;
    }
    if !set.is_empty() {
        save_entries(ctx, id, &set).await?;
    }
    Ok(Out::none())
}

pub fn regional_get_params() -> Vec<Param> {
    vec![p("Identity", Kind::Str).req(), p("VerifyDefaultFolderNameLanguage", Kind::Switch)]
}

pub fn regional_set_params() -> Vec<Param> {
    vec![
        p("Identity", Kind::Str).req(),
        p("Language", Kind::Str),
        p("TimeZone", Kind::Str),
        p("DateFormat", Kind::Str),
        p("TimeFormat", Kind::Str),
        p("LocalizeDefaultFolderName", Kind::Switch),
    ]
}

// ---- Get/Set-MailboxMessageConfiguration -----------------------------------------------------------------------------------------

/// A property of the schema: boolean (default), integer (min, max, default), string (max length, default), enumeration (names with
/// their values, default value) or a colour (`^\#[0-9a-fA-F]{6}$`, default).
enum F {
    B(bool),
    I(i64, i64, i64),
    S(usize, &'static str),
    E(&'static [(&'static str, i64)], i64),
    C(&'static str),
}

use F::{B, C, E, I, S};

const AFTER_MOVE: &[(&str, i64)] = &[("OpenPreviousItem", 0), ("OpenNextItem", 1), ("ReturnToView", 2)];
const NOTIFY: &[(&str, i64)] = &[("None", 0), ("Sound", 1), ("EMailToast", 2), ("VoiceMailToast", 4), ("FaxToast", 8), ("All", 15)];
const FONT_FLAGS: &[(&str, i64)] = &[("Normal", 0), ("Bold", 1), ("Italic", 2), ("Underline", 4), ("All", 7)];
const FORMAT: &[(&str, i64)] = &[("Html", 0), ("PlainText", 1)];
const RECEIPT: &[(&str, i64)] = &[("DoNotAutomaticallySend", 0), ("AlwaysSend", 1), ("NeverSend", 2)];
const MARK_READ: &[(&str, i64)] = &[("Delayed", 0), ("OnSelectionChange", 1), ("Never", 2)];
const SORT: &[(&str, i64)] = &[("Chronological", 1), ("Tree", 2), ("NewestOnTop", 4), ("NewestOnBottom", 8), ("ChronologicalNewestOnTop", 5), ("ChronologicalNewestOnBottom", 9), ("TreeNewestOnBottom", 10)];
const COMPOSE: &[(&str, i64)] = &[("Inline", 0), ("SeparateForm", 1)];
const SHORTCUTS: &[(&str, i64)] = &[("Hotmail", 0), ("Off", 1), ("Yahoo", 2), ("Gmail", 3), ("Owa", 4)];
const PANE: &[(&str, i64)] = &[("Off", 0), ("Right", 1), ("Bottom", 2)];
const NAV_VIEW: &[(&str, i64)] = &[("Default", 0), ("MailFolders", 1), ("PeopleFolders", 2), ("Groups", 3), ("PinnedMailFolders", 4)];

/// `MailboxMessageConfigurationSchema` in the order of the object: member, `OWA.UserOptions` key, type. `settable`: a parameter of the
/// Set cmdlet.
const MESSAGE: &[(&str, &str, F, bool)] = &[
    ("AfterMoveOrDeleteBehavior", "nextselection", E(AFTER_MOVE, 1), true),
    ("NewItemNotification", "newitemnotify", E(NOTIFY, 15), true),
    ("EmptyDeletedItemsOnLogoff", "emptydeleteditemsonlogoff", B(false), true),
    ("AutoAddSignature", "autoaddsignature", B(false), true),
    ("AutoAddSignatureOnReply", "autoaddsignatureonreply", B(false), true),
    ("SignatureText", "signaturetext", S(1_048_576, ""), true),
    ("SignatureHtml", "signaturehtml", S(1_048_576, ""), true),
    ("AutoAddSignatureOnMobile", "autoaddsignatureonmobile", B(true), true),
    ("SignatureTextOnMobile", "signaturetextonmobile", S(512, ""), true),
    ("UseDefaultSignatureOnMobile", "usedesktopsignature", B(true), true),
    ("DefaultFontName", "composefontname", S(100, "Calibri"), true),
    ("DefaultFontSize", "composefontsize", I(1, 72, 3), true),
    ("DefaultFontColor", "composefontcolor", C("#000000"), true),
    ("DefaultFontFlags", "composefontflags", E(FONT_FLAGS, 0), true),
    ("AlwaysShowBcc", "alwaysshowbcc", B(false), true),
    ("AlwaysShowFrom", "alwaysshowfrom", B(false), true),
    ("DefaultFormat", "composemarkup", E(FORMAT, 0), true),
    ("ReadReceiptResponse", "readreceipt", E(RECEIPT, 0), true),
    ("PreviewMarkAsReadBehavior", "previewmarkasread", E(MARK_READ, 1), true),
    ("PreviewMarkAsReadDelaytime", "markasreaddelaytime", I(0, 30, 5), true),
    ("ConversationSortOrder", "ConversationSortOrder", E(SORT, 5), true),
    ("ShowConversationAsTree", "ShowTreeInListView", B(false), true),
    ("HideDeletedItems", "HideDeletedItems", B(false), true),
    ("SendAddressDefault", "sendaddressdefault", S(1123, ""), false),
    ("EmailComposeMode", "EmailComposeMode", E(COMPOSE, 0), true),
    ("CheckForForgottenAttachments", "CheckForForgottenAttachments", B(true), true),
    ("AreFlaggedItemsPinned", "AreFlaggedItemsPinned", B(false), false),
    ("IsReplyAllTheDefaultResponse", "IsReplyAllTheDefaultResponse", B(true), true),
    ("KeyboardShortcutsMode", "KeyboardShortcutsMode", E(SHORTCUTS, 4), false),
    ("LinkPreviewEnabled", "LinkPreviewEnabled", B(true), true),
    ("ShowPreviewTextInListView", "ShowPreviewTextInListView", B(true), true),
    ("ShowUpNext", "ShowUpNext", B(true), true),
    ("GlobalReadingPanePosition", "GlobalReadingPanePosition", E(PANE, 1), true),
    ("IsFavoritesFolderTreeCollapsed", "IsFavoritesFolderTreeCollapsed", B(false), true),
    ("IsMailRootFolderTreeCollapsed", "IsMailRootFolderTreeCollapsed", B(false), true),
    ("MailFolderPaneExpanded", "MailFolderPaneExpanded", B(true), true),
    ("IsHashtagTreeCollapsed", "IsHashtagTreeCollapsed", B(false), false),
    ("IsGroupsTreeCollapsed", "IsGroupsTreeCollapsed", B(false), false),
    ("GroupSuggestionDismissalCount", "GroupSuggestionDismissalCount", I(0, 2_147_483_647, 0), false),
    ("GroupSuggestionDismissalDate", "GroupSuggestionDismissalDate", S(64, ""), false),
    ("ShowSenderOnTopInListView", "ShowSenderOnTopInListView", B(true), true),
    ("ShowReadingPaneOnFirstLoad", "ShowReadingPaneOnFirstLoad", B(false), true),
    ("NavigationPaneViewOption", "NavigationPaneViewOption", E(NAV_VIEW, 0), true),
    ("AllOwaConfiguration", "AllOwaConfiguration", S(1_048_576, ""), false),
    ("PreferAccessibleContent", "PreferAccessibleContent", B(false), true),
];

macro_rules! enum_def {
    ($name:ident, $ty:literal, $names:expr) => {
        static $name: EnumDef = EnumDef { ty: concat!("Microsoft.Exchange.Data.Storage.Management.", $ty), names: $names };
    };
}
enum_def!(E_AFTER_MOVE, "AfterMoveOrDeleteBehavior", &["OpenPreviousItem", "OpenNextItem", "ReturnToView"]);
enum_def!(E_NOTIFY, "NewItemNotification", &["None", "Sound", "EMailToast", "VoiceMailToast", "FaxToast", "All"]);
enum_def!(E_FONT_FLAGS, "FontFlags", &["Normal", "Bold", "Italic", "Underline", "All"]);
enum_def!(E_FORMAT, "MailFormat", &["Html", "PlainText"]);
enum_def!(E_RECEIPT, "ReadReceiptResponse", &["DoNotAutomaticallySend", "AlwaysSend", "NeverSend"]);
enum_def!(E_MARK_READ, "PreviewMarkAsReadBehavior", &["Delayed", "OnSelectionChange", "Never"]);
enum_def!(E_SORT, "ConversationSortOrder", &["Chronological", "Tree", "NewestOnTop", "ChronologicalNewestOnTop", "NewestOnBottom", "ChronologicalNewestOnBottom", "TreeNewestOnBottom"]);
enum_def!(E_COMPOSE, "EmailComposeMode", &["Inline", "SeparateForm"]);
enum_def!(E_SHORTCUTS, "KeyboardShortcutsMode", &["Hotmail", "Off", "Yahoo", "Gmail", "Owa"]);
enum_def!(E_PANE, "MailReadingPanePosition", &["Off", "Right", "Bottom"]);
enum_def!(E_NAV_VIEW, "NavigationPaneView", &["Default", "MailFolders", "PeopleFolders", "Groups", "PinnedMailFolders"]);

fn enum_of(table: &'static [(&'static str, i64)]) -> &'static EnumDef {
    match table.as_ptr() {
        t if t == AFTER_MOVE.as_ptr() => &E_AFTER_MOVE,
        t if t == NOTIFY.as_ptr() => &E_NOTIFY,
        t if t == FONT_FLAGS.as_ptr() => &E_FONT_FLAGS,
        t if t == FORMAT.as_ptr() => &E_FORMAT,
        t if t == RECEIPT.as_ptr() => &E_RECEIPT,
        t if t == MARK_READ.as_ptr() => &E_MARK_READ,
        t if t == SORT.as_ptr() => &E_SORT,
        t if t == COMPOSE.as_ptr() => &E_COMPOSE,
        t if t == SHORTCUTS.as_ptr() => &E_SHORTCUTS,
        t if t == PANE.as_ptr() => &E_PANE,
        _ => &E_NAV_VIEW,
    }
}

pub fn message_get_params() -> Vec<Param> {
    vec![p("Identity", Kind::Str).req(), p("ReadFromDomainController", Kind::Switch), p("Credential", Kind::Str), p("ResultSize", Kind::Unlimited)]
}

pub fn message_set_params() -> Vec<Param> {
    let mut v = vec![p("Identity", Kind::Str).req(), p("IgnoreDefaultScope", Kind::Switch)];
    for (name, _, f, settable) in MESSAGE {
        if !*settable {
            continue;
        }
        v.push(match f {
            B(_) => p(name, Kind::Bool),
            I(..) => p(name, Kind::Int),
            S(..) | C(_) => p(name, Kind::Str),
            // `[Flags]` enumerations take a list of names (`-NewItemNotification EMailToast,FaxToast`)
            E(table, _) if is_flags(name) => p(name, Kind::EnumList(enum_of(table))),
            E(table, _) => p(name, Kind::Enum(enum_of(table))),
        });
    }
    v
}

/// The `[Flags]` enumerations of the schema (`NewItemNotification`, `FontFlags`).
fn is_flags(member: &str) -> bool {
    matches!(member, "NewItemNotification" | "DefaultFontFlags")
}

/// `Enum.ToString()` of a flags value: an exact name (`None`, `All`...) else the single bits, lowest first (`Sound, VoiceMailToast`).
fn flags_text(table: &[(&str, i64)], n: i64) -> String {
    if let Some((name, _)) = table.iter().find(|(_, v)| *v == n) {
        return (*name).to_owned();
    }
    let parts: Vec<&str> = table.iter().filter(|(_, v)| v.count_ones() == 1 && n & v != 0).map(|(name, _)| *name).collect();
    if parts.is_empty() { n.to_string() } else { parts.join(", ") }
}

/// The names of a flags value the control panel sends as a number (`NewItemNotification` 5, `DefaultFontFlags`), as PowerShell converts an
/// integer to the enumeration: a value with undefined bits is refused with the converter's text (the message the control panel shows). `Err` is the error text.
pub fn flags_names(member: &str, n: i64) -> Option<Result<Vec<String>, String>> {
    let (_, _, f, _) = MESSAGE.iter().find(|(name, ..)| *name == member)?;
    let E(table, _) = f else { return None };
    if !is_flags(member) {
        return None;
    }
    let mask = table.iter().fold(0, |m, (_, v)| m | v);
    if n < 0 || n & !mask != 0 {
        let def = enum_of(table);
        return Some(Err(format!(
            "Cannot convert value \"{n}\" to type \"{}\" due to enumeration values that are not valid. Specify one of the following enumeration values and try again. The possible enumeration values are \"{}\".",
            def.ty,
            def.names.join(",")
        )));
    }
    Some(Ok(flags_text(table, n).split(", ").map(str::to_owned).collect()))
}

fn bind_error(param: &'static str, why: &str) -> Error {
    Error::new(format!("Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"{why}\"")).with_param(param)
}

pub(crate) async fn get_message(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default(), Miss::Object)?;
    let all = entries(ctx, id).await?;
    let mut o = Obj::new();
    for (name, key, f, _) in MESSAGE {
        let stored = entry(&all, key).and_then(|e| typed(f, e));
        let cell = match f {
            B(d) => Cell::Bool(stored.and_then(|v| v.as_bool()).unwrap_or(*d)),
            I(_, _, d) => Cell::Int(stored.and_then(|v| v.as_i64()).unwrap_or(*d)),
            S(_, d) | C(d) => Cell::text(stored.and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_else(|| (*d).to_owned())),
            E(table, d) => {
                let n = stored.and_then(|v| v.as_i64()).unwrap_or(*d);
                if is_flags(name) {
                    Cell::text(flags_text(table, n))
                } else {
                    Cell::text(table.iter().find(|(_, v)| *v == n).map_or_else(|| n.to_string(), |(name, _)| (*name).to_owned()))
                }
            }
        };
        o = o.with(name, cell);
    }
    let identity = identity(ctx, &snap, id);
    let o = o.with("MailboxOwnerId", Cell::text(&identity)).with("Identity", Cell::text(&identity)).with("IsValid", Cell::Bool(true)).with("ObjectState", Cell::text("Unchanged"));
    Ok(Out::list(vec![o]))
}

pub(crate) async fn set_message(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default(), Miss::Object)?;
    // The property setters validate in parameter order (`Cannot bind parameter 'X' to the target...`)
    let mut set: Vec<(&str, &str, String)> = Vec::new();
    for (name, key, f, settable) in MESSAGE {
        if !*settable || !b.has(name) {
            continue;
        }
        match f {
            B(_) => {
                if let Some(v) = b.bool(name) {
                    set.push((key, "Boolean", if v { "True" } else { "False" }.to_owned()));
                }
            }
            I(lo, hi, _) => {
                if let Some(v) = b.int(name) {
                    if !(*lo..=*hi).contains(&v) {
                        return Err(bind_error(name, &format!("The property, ({v}), is out of range. The valid range is from {lo} to {hi}.")));
                    }
                    set.push((key, "Integer32", v.to_string()));
                }
            }
            S(..) if b.is_null(name) => {
                // `$null` clears the text
                set.push((key, "String", String::new()));
            }
            S(max, _) => {
                if let Some(v) = b.str(name) {
                    let len = v.chars().count();
                    if len > *max {
                        return Err(bind_error(name, &format!("The length of the property is too long. The maximum length is {max} and the length of the value provided is {len}.")));
                    }
                    set.push((key, "String", v.to_owned()));
                }
            }
            C(_) => {
                if let Some(v) = b.str(name) {
                    let ok = v.len() == 7 && v.starts_with('#') && v[1..].chars().all(|c| c.is_ascii_hexdigit());
                    if !ok {
                        return Err(bind_error(name, &format!("Property expression \"{v}\" isn't valid. Valid values are: Strings formed in format \"#xxxxxx\", where 'x' is a hexadecimal digit")));
                    }
                    set.push((key, "String", v.to_owned()));
                }
            }
            E(table, _) if is_flags(name) => {
                // the names are canonical (the binder checked them); the value is their union
                let names = b.list(name);
                if !names.is_empty() {
                    let n = names.iter().filter_map(|x| table.iter().find(|(e, _)| e.eq_ignore_ascii_case(x.trim()))).fold(0, |m, (_, v)| m | v);
                    set.push((key, "Integer32", n.to_string()));
                }
            }
            E(table, _) => {
                if let Some(v) = b.str(name)
                    && let Some((_, n)) = table.iter().find(|(e, _)| *e == v)
                {
                    set.push((key, "Integer32", n.to_string()));
                }
            }
        }
    }
    // The signature HTML is sanitized, its text derived when no text
    // came with it; a text alone gives the HTML.
    let given = |set: &[(&str, &str, String)], key: &str| set.iter().find(|(k, ..)| *k == key).map(|(_, _, v)| v.clone());
    let (html, text) = (given(&set, "signaturehtml"), given(&set, "signaturetext"));
    let (new_html, new_text) = crate::texthtml::stamp_signature(html.as_deref(), text.as_deref());
    for (key, value) in [("signaturehtml", new_html), ("signaturetext", new_text)] {
        if let Some(value) = value {
            match set.iter_mut().find(|(k, ..)| *k == key) {
                Some(e) => e.2 = value,
                None => set.push((key, "String", value)),
            }
        }
    }
    if !set.is_empty() {
        save_entries(ctx, id, &set).await?;
    }
    Ok(Out::none())
}
