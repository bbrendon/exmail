//! What the OWA page loads at start: `GetOwaUserConfiguration`, `sessiondata.ashx`, `userbootsettings.ashx`.
//!

use crate::{Req, service};
use axum::{
    response::IntoResponse,
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use ex_http::AppState;
use ex_store::Account;
use serde_json::{Value, json};

/// The OWA build exmail presents (`X-OWA-Version`).
pub const OWA_VERSION: &str = "15.2.2562.57";

/// The mailbox-independent `OwaUserConfiguration` of a fresh mailbox on Exchange 2016 (15.2.2562.57), as the real
/// `GetOwaUserConfiguration` answers it: the `UserOptions` defaults (`UserOptionsType`), `SegmentationSettings`,
/// `ApplicationSettings`, `AttachmentPolicy`, `PolicySettings`, `ViewStateConfiguration` and the rest. The members
/// that belong to the mailbox (`SessionSettings` user fields, folder ids, quotas) are filled in by
/// [`owa_user_configuration`].
const CONFIG_TEMPLATE: &str = include_str!("data/owa_user_configuration.json");

/// The recorded `OwaUserConfiguration` that the per-user values are filled into.
pub fn template() -> &'static Value {
    static T: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    T.get_or_init(|| serde_json::from_str(CONFIG_TEMPLATE).expect("the configuration template is valid JSON"))
}

/// The default folders exmail's mailboxes have; the other `DefaultFolderType`s (`conflicts`, `syncissues`,
/// the Yammer and OneDrive folders ...) stay `null` in `SessionSettings.DefaultFolderIds`.
const EXMAIL_DEFAULT_FOLDERS: &[&str] = &[
    "calendar", "contacts", "deleteditems", "drafts", "inbox", "junkemail", "journal", "notes", "outbox", "sentitems", "tasks", "msgfolderroot", "root",
    "recoverableitemsroot", "recoverableitemsversions", "recoverableitemsdeletions", "recoverableitemspurges", "todosearch",
    "recipientcache", "quickcontacts", "imcontactlist", "companycontacts", "peoplecentricconversationbuddies", "externalcontacts", "relevantcontacts",
    "allcontacts", "mycontacts", "favorites", "fromfavoritesenders", "allpersonmetadata", "archive",
];

/// The request that fetches the ids of the default folders named in `SessionSettings.DefaultFolderNames`.
fn default_folder_ids_request(names: &[Option<String>]) -> (String, Vec<usize>) {
    let mut idx = Vec::new();
    let mut ids = String::new();
    for (i, n) in names.iter().enumerate() {
        if let Some(n) = n.as_deref().filter(|n| EXMAIL_DEFAULT_FOLDERS.contains(n)) {
            ids.push_str(&format!("<t:DistinguishedFolderId Id=\"{n}\"/>"));
            idx.push(i);
        }
    }
    let xml = format!(
        "<m:GetFolder xmlns:m=\"{}\" xmlns:t=\"{}\"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds>{ids}</m:FolderIds></m:GetFolder>",
        crate::ewsjson::NS_M,
        crate::ewsjson::NS_T
    );
    (xml, idx)
}

/// `SessionSettingsType.DefaultFolderIds`: the id of every default folder the mailbox has, `null` for the others;
/// the index is the `DefaultFolderType` value.
async fn default_folder_ids(state: &AppState, acct: &Account, names: &[Option<String>]) -> Vec<Value> {
    let mut out = vec![Value::Null; names.len()];
    let (xml, idx) = default_folder_ids_request(names);
    let Ok(resp) = ex_ews::run_operation(state.clone(), acct.clone(), "Exchange2013", xml.as_bytes()).await else { return out };
    let Ok(dom) = crate::ewsjson::parse_xml(&resp) else { return out };
    let Some(msgs) = dom.children.iter().find(|c| c.name == "ResponseMessages") else { return out };
    for (m, &slot) in msgs.children.iter().zip(&idx) {
        let id = m.children.iter().find(|c| c.name == "Folders").and_then(|f| f.children.first()).and_then(|f| f.children.iter().find(|c| c.name == "FolderId"));
        if let Some(id) = id {
            let get = |n: &str| id.attrs.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
            out[slot] = json!({"Id": get("Id"), "ChangeKey": get("ChangeKey")});
        }
    }
    out
}

/// `GetOwaUserConfiguration` for this mailbox (`OwaUserConfiguration`). `public` is `SessionSettings.IsPublicLogon`.
pub async fn owa_user_configuration(state: &AppState, acct: &Account, public: bool) -> Value {
    // Boxed: several actions read one member of it and the server's threads have small stacks.
    Box::pin(build_user_configuration(state, acct, public)).await
}

async fn build_user_configuration(state: &AppState, acct: &Account, public: bool) -> Value {
    let mut cfg: Value = serde_json::from_str(CONFIG_TEMPLATE).expect("the configuration template is valid JSON");
    let addr = acct.primary_address.clone();
    let mut proxies: Vec<String> = state.store.addresses(acct.id).await.unwrap_or_default();
    if !proxies.contains(&addr) {
        proxies.insert(0, addr.clone());
    }
    // `SessionSettingsType.UpdateMailboxQuotaLimits`: ProhibitSend and the warning limit in bytes; 0 when unlimited.
    let (send, warn) = match state.store.effective_quotas(acct.id).await {
        Ok(q) => (q.prohibit_send.0.unwrap_or(0), q.issue_warning.0.unwrap_or(0)),
        Err(_) => (0, 0),
    };
    let used = state.store.usage(acct.id).await.map(|u| u.size).unwrap_or(0);
    let domain = addr.rsplit_once('@').map_or("", |(_, d)| d).to_owned();
    let names: Vec<Option<String>> = cfg["SessionSettings"]["DefaultFolderNames"].as_array().map(|a| a.iter().map(|n| n.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    let folder_ids = default_folder_ids(state, acct, &names).await;
    let s = &mut cfg["SessionSettings"];
    s["DefaultFolderIds"] = Value::Array(folder_ids);
    s["UserDisplayName"] = json!(acct.display_name);
    s["UserEmailAddress"] = json!(addr);
    s["UserPrincipalName"] = json!(addr);
    s["LogonEmailAddress"] = json!(addr);
    s["UserLegacyExchangeDN"] = json!(ex_core::ids::legacy_dn(&addr));
    s["UserProxyAddresses"] = json!(proxies);
    s["MailboxGuid"] = json!(ex_core::ids::mailbox_guid(&addr).to_string());
    s["OrganizationDomain"] = json!(domain);
    s["TenantDomain"] = json!(domain);
    s["QuotaSend"] = json!(send);
    s["QuotaWarning"] = json!(warn);
    s["QuotaUsed"] = json!(used);
    s["IsPublicLogon"] = json!(public);
    cfg["MailTipsLargeAudienceThreshold"] = json!(state.store.mailtips_org().await.unwrap_or_default().large_audience_threshold);
    let s = &mut cfg["SessionSettings"];
    let has_archive = state.store.archive_of(acct.id).await.ok().flatten().is_some();
    s["HasArchive"] = json!(has_archive);
    s["ArchiveDisplayName"] = json!(if has_archive { state.store.archive_account(acct.id).await.ok().flatten().map(|a| a.display_name).unwrap_or_default() } else { String::new() });
    s["IsPublicComputerSession"] = json!(public);
    // The mailbox's own language and time zone (`UserContext.UserCulture`, `UserOptions.TimeZone`).
    let reg = crate::regional::load(state, acct).await;
    let (culture, rtl) = culture_of(state, &reg);
    s["UserCulture"] = json!(culture);
    s["UserLanguage"] = json!(culture.split('-').next().unwrap_or("en"));
    s["IsUserCultureRightToLeft"] = json!(rtl);
    apply_configuration(state, acct, "OWA.UserOptions", &mut cfg["UserOptions"]).await;
    apply_configuration(state, acct, "Safety.UserOptions", &mut cfg["SafetyUserOptions"]).await;
    if let Some(id) = names.iter().position(|n| n.as_deref() == Some("archive")).and_then(|i| cfg["SessionSettings"]["DefaultFolderIds"][i]["Id"].as_str().map(str::to_owned)) {
        cfg["UserOptions"]["ArchiveFolderId"] = json!(id);
    }
    cfg["SessionSettings"]["MaxMessageSizeInKb"] = json!(max_message_size_kb(state, acct).await);
    let tz = reg.time_zone_or_default().to_owned();
    cfg["UserOptions"]["TimeZone"] = json!(tz);
    cfg["UserOptions"]["MailboxTimeZoneOffset"] = crate::regional::time_zone_offsets(&tz, chrono::Utc::now());
    cfg["UserOptions"]["IsOptimizedForAccessibility"] = json!(reg.optimized);
    crate::options_mail::apply_to_user_options(state, acct, &mut cfg["UserOptions"]).await;
    crate::userprefs::apply_notifications(state, acct, &mut cfg["UserOptions"]).await;
    // The stored `CategoryList` configuration (seeded with the
    // six default categories on first read), not a fixed list.
    if let Some(list) = crate::categories::master_list(state, acct).await {
        cfg["MasterCategoryList"]["MasterList"] = Value::Array(list);
    }
    apply_configuration(state, acct, "OWA.ViewStateConfiguration", &mut cfg["ViewStateConfiguration"]).await;
    cfg["RetentionPolicyTags"] = Value::Array(retention_policy_tags(state, acct).await);
    cfg
}

/// `RetentionPolicyTags`, what the "Assign policy" menus and the retention hint of the reading pane list: the source of
/// `GetUserRetentionPolicyTags`, its enums as numbers (the JSON contract).
///
/// Known difference from Exchange (analysis/125): the archive tags are left out, also for a mailbox with an archive,
/// because exmail does not apply a personal archive tag yet and the menu must not offer what fails.
async fn retention_policy_tags(state: &AppState, acct: &Account) -> Vec<Value> {
    // A configuration that cannot be read costs the menu, not the sign-in (`TryInitConfiguration`).
    let tags = ex_ews::retention_policy_tags(&state.store, acct.id).await.unwrap_or_default();
    tags.iter()
        .filter(|t| !t.archive)
        .map(|t| {
            json!({"DisplayName": t.name, "RetentionId": t.id.to_string(), "RetentionPeriod": t.days,
                "Type": elc_folder_type(&t.kind), "RetentionAction": retention_action(&t.action),
                "Description": if t.description.is_empty() { Value::Null } else { json!(t.description) },
                "IsVisible": t.visible, "OptedInto": t.opted_into, "IsArchive": t.archive, "ParentLabelIdentity": null, "Priority": 0})
        })
        .collect()
}

/// `ElcFolderType`: the client compares it with the number of the folder whose menu it draws.
fn elc_folder_type(name: &str) -> u8 {
    const NAMES: [&str; 19] = [
        "Calendar", "Contacts", "DeletedItems", "Drafts", "Inbox", "JunkEmail", "Journal", "Notes", "Outbox", "SentItems", "Tasks",
        "All", "ManagedCustomFolder", "RssSubscriptions", "SyncIssues", "ConversationHistory", "Personal", "RecoverableItems",
        "NonIpmRoot",
    ];
    // An unknown name is no folder's type and no personal tag either.
    NAMES.iter().position(|n| n.eq_ignore_ascii_case(name)).map_or(0, |i| i as u8 + 1)
}

/// `RetentionActionType`.
fn retention_action(name: &str) -> u8 {
    const NAMES: [&str; 6] = ["MoveToDeletedItems", "MoveToFolder", "DeleteAndAllowRecovery", "PermanentlyDelete", "MarkAsPastRetentionLimit", "MoveToArchive"];
    NAMES.iter().position(|n| n.eq_ignore_ascii_case(name)).map_or(0, |i| i as u8 + 1)
}

/// `SessionSettings.MaxMessageSizeInKb`: the mailbox's submission limit, against which the client checks attachments.
async fn max_message_size_kb(state: &AppState, acct: &Account) -> u64 {
    let own = ex_http::directory(state).snapshot().await.ok().and_then(|s| s.mailbox_limits(acct.id).max_send);
    let limit = match own {
        Some(n) => Some(n),
        None => ex_directory::transport::config::load(&state.store).await.ok().and_then(|c| c.max_send_size),
    };
    limit.map_or(5120, |bytes| (bytes / 1024).min(i32::MAX as u64))
}

/// Puts the entries of a user configuration of the root folder over the members of the same name. The client saves its
/// settings there with `UpdateUserConfiguration`; loading creates the absent object, empty, so that those updates find it.
async fn apply_configuration(state: &AppState, acct: &Account, configuration: &str, members: &mut Value) {
    let name = json!({"__type": "UserConfigurationNameType:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "root"}, "Name": configuration});
    let get = json!({"Body": {"UserConfigurationName": name, "UserConfigurationProperties": "Dictionary"}});
    let Ok(found) = service::run_ews(state, acct, "GetUserConfiguration", &get).await else { return };
    let Some(message) = found.pointer("/Body/ResponseMessages/Items/0") else { return };
    if message["ResponseCode"] == "ErrorItemNotFound" {
        let create = json!({"Body": {"UserConfiguration": {"__type": "ServiceUserConfiguration:#Exchange", "UserConfigurationName": name, "Dictionary": []}}});
        if let Err((code, _)) = service::run_ews(state, acct, "CreateUserConfiguration", &create).await {
            tracing::warn!(account = %acct.primary_address, %code, %configuration, "the user configuration could not be created");
        }
        return;
    }
    let Some(entries) = message.pointer("/UserConfiguration/Dictionary").and_then(Value::as_array) else { return };
    let Some(members) = members.as_object_mut() else { return };
    for e in entries {
        let Some(member) = e.pointer("/DictionaryKey/Value/0").and_then(Value::as_str).and_then(|k| members.get_mut(k)) else { continue };
        let Some(stored) = e.get("DictionaryValue") else { continue };
        if let Some(v) = view_state_value(member, stored) {
            *member = v;
        }
    }
}

/// A stored dictionary value in the type of the member it replaces (`default`, the fresh mailbox's value; `null` for the
/// texts and lists); `None`, which keeps the default, when it is not of that type.
fn view_state_value(default: &Value, stored: &Value) -> Option<Value> {
    let ty = stored.get("Type")?.as_str()?;
    let all: Vec<&str> = stored.get("Value")?.as_array()?.iter().filter_map(Value::as_str).collect();
    let one = *all.first()?;
    let number = |s: &str| s.parse::<i64>().ok().map(Value::from);
    match default {
        Value::Object(_) => None,
        Value::Bool(_) => one.to_ascii_lowercase().parse::<bool>().ok().map(Value::from),
        Value::Number(_) => number(one),
        Value::Array(_) => all.into_iter().map(number).collect::<Option<Vec<_>>>().map(Value::Array),
        _ if ty == "StringArray" => Some(json!(all)),
        _ => Some(json!(one)),
    }
}

/// `UserContextUtilities.IsPublicRequest` for forms authentication: public unless the `PrivateComputer` cookie is `true`.
pub fn is_public_logon(r: &Req) -> bool {
    !r.cookie("PrivateComputer").is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// `Header.ServerVersionInfo.Version` of the members `sessiondata.ashx` writes (`X-OWA-OWSVersion`).
const SESSION_DATA_VERSION: &str = "V2017_08_18";

fn no_store(mut resp: Response, content_type: &'static str) -> Response {
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    resp
}

/// `UserBootSettingsHandler`: `BootSettings` as JSON.
pub async fn user_boot_settings(r: &Req, acct: &Account) -> Response {
    let reg = crate::regional::load(&r.state, acct).await;
    if !reg.is_complete() {
        return crate::regional::to_language_page(None);
    }
    let (culture, rtl) = culture_of(&r.state, &reg);
    let v = json!({
        "culture": culture, "language": culture.split('-').next().unwrap_or("en"), "isRtl": rtl, "theme": "base", "skipBuilds": [],
        "minSuportedOwsVersion": "V2_6", "serverOwsVersion": SESSION_DATA_VERSION
    });
    no_store(Response::new(Body::from(v.to_string())), "application/json; charset=utf-8")
}

/// The culture of a mailbox as spelled by the client's list, and whether it is right to left.
pub fn culture_of(state: &AppState, reg: &crate::regional::Regional) -> (String, bool) {
    let name = reg.culture_or_default();
    let found = state.config.owa.client_dir.as_deref().and_then(|d| crate::regional::find_culture(d, name));
    found.map_or_else(|| (name.to_owned(), false), |c| (c.name, c.rtl))
}

/// `SessionDataHandler`: `{"owaUserConfig":..., "findFolders":..., "findMailFolderItem":...}`.
pub async fn session_data(r: &Req, acct: &Account) -> Response {
    let reg = crate::regional::load(&r.state, acct).await;
    if !reg.is_complete() {
        // As recorded: the url of the page the client wanted (`/owa/?` and its query, `=` written `%3d`).
        let q = r.query.replace('=', "%3d");
        return crate::regional::to_language_page(Some(&if q.is_empty() { "/owa/".to_owned() } else { format!("/owa/?{q}") }));
    }
    let cfg = owa_user_configuration(&r.state, acct, is_public_logon(r)).await;
    let mut out = serde_json::Map::new();
    out.insert("owaUserConfig".into(), cfg);
    // The prefetched rows carry the times of the mailbox's time zone (`UserOptions.TimeZone`), as the rows the client asks for
    // later do. The client shows them as written: a UTC time that is already the next day puts the row under "Tomorrow", and that
    // header makes the list regroup itself every 20 ms (`OnTomorrowHeaderGenerated`, `MailBaseListViewModel.ForceDateRollover`).
    let header = json!({"RequestServerVersion": "Exchange2013", "TimeZoneContext": {"TimeZoneDefinition": {"Id": reg.time_zone_or_default()}}});
    // `GetFindFolderJsonRequest`: the mail folder tree under msgfolderroot, deep, with the named shape `Folder`
    // (`FindFoldersShape.txt` in the Owa2.Server assembly).
    let find_folders = json!({"Header": header, "Body": {
        "FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "Default", "AdditionalProperties": [
            {"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": "0x10f4", "PropertyType": "Boolean"},
            {"__type": "PropertyUri:#Exchange", "FieldURI": "DistinguishedFolderId"},
            {"__type": "PropertyUri:#Exchange", "FieldURI": "ParentFolderId"},
            {"__type": "PropertyUri:#Exchange", "FieldURI": "FolderClass"},
            {"__type": "PropertyUri:#Exchange", "FieldURI": "FolderEffectiveRights"},
            {"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": "0xe08", "PropertyType": "Long"},
            {"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": "0x301d", "PropertyType": "Integer"}]},
        "Traversal": "Deep", "ReturnParentFolder": true,
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}],
        "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 10000}}});
    if let Ok(mut v) = service::run_ews(&r.state, acct, "FindFolder", &find_folders).await {
        // The client keeps the order of the answer: the default mail folders lead the tree.
        if let Some(folders) = v.pointer_mut("/Body/ResponseMessages/Items/0/RootFolder/Folders").and_then(Value::as_array_mut) {
            crate::shapes::shift_default_folders_to_top(folders, &["inbox", "clutter", "drafts", "sentitems", "deleteditems"]);
        }
        v["Header"]["ServerVersionInfo"]["Version"] = json!(SESSION_DATA_VERSION);
        out.insert("findFolders".into(), v);
    }
    // `GetFindConversationJsonRequest` (the inbox in the conversation view, which is the mailbox default): the first
    // page of conversations, `rowsToFetch` = 25 with the reading pane on the right or at the bottom.
    let find_conversation = json!({"Header": header, "Body": {
        "ConversationShape": {"__type": "ConversationResponseShape:#Exchange", "BaseShape": "IdOnly"},
        "ShapeName": "ConversationListView",
        "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}},
        "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 25},
        "SortOrder": [{"__type": "SortResults:#Exchange", "Order": "Descending", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "ConversationLastDeliveryTime"}}]}});
    if let Ok(mut v) = service::run_ews(&r.state, acct, "FindConversation", &find_conversation).await {
        v["Header"]["ServerVersionInfo"]["Version"] = json!(SESSION_DATA_VERSION);
        out.insert("findConversation".into(), v);
    }
    no_store(Response::new(Body::from(Value::Object(out).to_string())), "application/x-javascript")
}

/// The last part of `/owa/<name>` when it reads as a domain (`/owa/contoso.com`; `/owa/manifest.json` does too); `path`
/// is in lower case.
// RewriteRealmParameterInURL leaves an SMTP address (another mailbox) alone.
pub(crate) fn realm_in_path(path: &str) -> Option<&str> {
    // IIS refuses these before the application sees them (applicationHost.config `requestFiltering`).
    const REFUSED: [&str; 43] = [".asax", ".ascx", ".master", ".skin", ".browser", ".sitemap", ".config", ".cs", ".csproj", ".vb", ".vbproj", ".webinfo", ".licx", ".resx", ".resources", ".mdb", ".vjsproj", ".java", ".jsl", ".ldb", ".dsdgm", ".ssdgm", ".lsad", ".ssmap", ".cd", ".dsprototype", ".lsaprototype", ".sdm", ".sdmdocument", ".mdf", ".ldf", ".ad", ".dd", ".ldd", ".sd", ".adprototype", ".lddprototype", ".exclude", ".refresh", ".compiled", ".msgx", ".vsdisco", ".rules"];
    const NOT_A_DOMAIN: [&str; 25] = [
        ".aspx", ".owa", ".gif", ".ashx", "ico", "css", "jpg", "xap", "js", "wav", "htm", "html", "png", "msi", "manifest", ".reco", ".crx", "wopi",
        ".ttf", ".eot", ".woff", ".svg", ".svc", ".owa2", ".appxbundle",
    ];
    let name = path.strip_prefix("/owa/")?;
    let name = name.strip_suffix('/').unwrap_or(name);
    let label = |l: &str| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let version = name.split('.').count() == 4 && name.split('.').all(|p| (1..=4).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()));
    let domain = name.len() <= 255 && name.contains('.') && name.split('.').all(label);
    (domain && !version && !NOT_A_DOMAIN.iter().chain(&REFUSED).any(|end| name.ends_with(end))).then_some(name)
}

/// The domain becomes the `realm` parameter of the start page; the browser is sent there by script, keeping the fragment.
pub(crate) fn realm_redirect(r: &Req, realm: &str) -> Response {
    let query = if r.query.is_empty() { String::new() } else { format!("{}&", r.query) };
    let mut url = String::new();
    for c in format!("/owa/?{query}realm={realm}").chars() {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | ' ' | ',' | '.' | '-' | '_' => url.push(c),
            c if u32::from(c) < 256 => url.push_str(&format!("\\x{:02x}", u32::from(c))),
            c => c.encode_utf16(&mut [0; 2]).iter().for_each(|u| url.push_str(&format!("\\u{u:04x}"))),
        }
    }
    let body = format!(
        "<!DOCTYPE html><html><head><script type=\"text/javascript\">window.location.replace(\"{url}\" + window.location.hash);</script></head><body></body></html>"
    );
    let headers = [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache"), (header::PRAGMA, "no-cache"), (header::EXPIRES, "-1")];
    (headers, body).into_response()
}

/// The query parameters the pages keep; `UrlUtilities.ImportantQueryParamNames`.
const KEPT_PARAMS: &[&str] = &[
    "cvero", "layout", "url", "animation", "flights", "minus", "plus", "ac", "bo", "ver", "vc", "cdn", "cver", "forcebo", "bfs", "action", "source",
    "onprem", "upgraderequestsmtp", "dl", "debugjs", "culture", "allow", "manifest", "ua", "owamanifest", "isuv", "realm", "tracelevel",
    "tracecomponents", "nojit", "suiteservicereturnurl", "apiver", "offline", "itemid", "changekey", "leanpopoutaction", "referenceitemid",
];

/// `HttpUtility.UrlEncode`.
fn url_encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'*' | b'(' | b')' => o.push(b as char),
            b' ' => o.push('+'),
            _ => o.push_str(&format!("%{b:02x}")),
        }
    }
    o
}

/// The other query parameters are moved to the fragment, where the client's scripts read them: the address to redirect
/// to, when there is one.
fn params_as_hashes(r: &Req) -> Option<String> {
    let ua = r.header("user-agent").unwrap_or("");
    if !["Chrome", "Safari", "Trident/", "Firefox"].iter().any(|b| ua.contains(b)) {
        return None;
    }
    let (mut kept, mut moved) = (Vec::new(), Vec::new());
    for (k, v) in form_urlencoded::parse(r.query.as_bytes()) {
        if k.trim().is_empty() {
            continue;
        }
        match KEPT_PARAMS.contains(&k.to_ascii_lowercase().as_str()) {
            true => kept.push(format!("{}={}", url_encode(&k), url_encode(&v))),
            false => moved.push(format!("{}={}", url_encode(&k), url_encode(&v))),
        }
    }
    if moved.is_empty() {
        return None;
    }
    let path = match r.path.to_ascii_lowercase().ends_with("default.aspx") {
        true => &r.path[..r.path.len() - "default.aspx".len()],
        false => &r.path,
    };
    let query = if kept.is_empty() { String::new() } else { format!("?{}", kept.join("&")) };
    Some(format!("{}://{}{path}{query}#{}", r.scheme, r.host, moved.join("&")))
}

/// `/owa/` after logon: default.aspx of the client directory, filled in by [`crate::defaultpage`] (Exchange's page,
/// exmail's values). Without a client directory the logon flow can still be followed to a stub page.
pub async fn default_page(r: &Req, acct: &Account) -> Response {
    page(r, acct, "default.aspx").await
}

/// `/owa/projection.aspx`, the empty page of a pop-out window: the client of the opening window draws into it. The same
/// page class as the start page fills it.
pub async fn projection_page(r: &Req, acct: &Account) -> Response {
    if r.state.config.owa.client_dir.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    page(r, acct, "projection.aspx").await
}

/// `/owa/deeplink.aspx`, the start page that opens straight into a compose form.
pub async fn deeplink_page(r: &Req, acct: &Account) -> Response {
    if r.state.config.owa.client_dir.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    page(r, acct, "deeplink.aspx").await
}

async fn page(r: &Req, acct: &Account, template: &'static str) -> Response {
    let Some(dir) = r.state.config.owa.client_dir.clone() else {
        let body = format!(
            "<!DOCTYPE html><html><head><title>Outlook</title></head><body><p>Signed in as {}. The OWA client files are not configured on this server ([owa] client_dir).</p></body></html>",
            crate::html_escape(&acct.primary_address)
        );
        return no_store(Response::new(Body::from(body)), "text/html; charset=utf-8");
    };
    let reg = crate::regional::load(&r.state, acct).await;
    if !reg.is_complete() {
        return crate::regional::to_language_page(None);
    }
    if let Some(to) = params_as_hashes(r) {
        let mut resp = no_store(Response::new(Body::empty()), "text/html; charset=utf-8");
        let Ok(v) = HeaderValue::from_str(&to) else { return StatusCode::BAD_REQUEST.into_response() };
        *resp.status_mut() = StatusCode::FOUND;
        resp.headers_mut().insert(header::LOCATION, v);
        resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        resp.headers_mut().insert(header::EXPIRES, HeaderValue::from_static("-1"));
        return resp;
    }
    let (culture, rtl) = culture_of(&r.state, &reg);
    let addr = acct.primary_address.clone();
    let (client_id, new_client_id) = match r.cookie("ClientId").filter(|c| c.len() == 32 && c.chars().all(|ch| ch.is_ascii_hexdigit())) {
        Some(c) => (c, false),
        None => {
            let mut b = [0u8; 16];
            if getrandom::fill(&mut b).is_err() {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            (b.iter().map(|x| format!("{x:02X}")).collect::<String>(), true)
        }
    };
    let host = r.host.clone();
    let ctx = crate::defaultpage::Context {
        client_dir: dir,
        client_id: client_id.clone(),
        query_keys: form_urlencoded::parse(r.query.as_bytes()).map(|(k, _)| k.into_owned()).collect(),
        user_agent: r.header("user-agent").unwrap_or("").to_owned(),
        mailbox_guid: ex_core::ids::mailbox_guid(&addr).to_string(),
        database_guid: ex_core::ids::deployment_id(host.split(':').next().unwrap_or("")).to_string(),
        forest: addr.rsplit_once('@').map_or("", |(_, d)| d).to_owned(),
        backend: r.state.config.hostname.split('.').next().unwrap_or("").to_uppercase(),
        frontend: r.state.config.hostname.to_uppercase(),
        vdir: "/owa".to_owned(),
        culture,
        rtl,
    };
    let page = tokio::task::spawn_blocking(move || crate::defaultpage::render(ctx, template)).await;
    match page {
        Ok(Ok(html)) => {
            let mut resp = no_store(Response::new(Body::from(html)), "text/html; charset=utf-8");
            // Lab (`Response.Cache`: NoCache, expired): `no-cache` without `no-store`.
            resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            resp.headers_mut().insert(header::EXPIRES, HeaderValue::from_static("-1"));
            resp.headers_mut().insert("X-Frame-Options", HeaderValue::from_static("SAMEORIGIN"));
            if new_client_id {
                crate::logon::add_cookie(&mut resp, &format!("ClientId={client_id}; path=/; secure; expires=Fri, 01 Jan 2100 00:00:00 GMT"));
            }
            resp
        }
        Ok(Err(e)) => {
            tracing::error!(error = %e, "the OWA start page cannot be built from the client files");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
