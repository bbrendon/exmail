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
    "allcontacts", "mycontacts", "favorites", "fromfavoritesenders", "allpersonmetadata",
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
    s["IsPublicComputerSession"] = json!(public);
    // The mailbox's own language and time zone (`UserContext.UserCulture`, `UserOptions.TimeZone`).
    let reg = crate::regional::load(state, acct).await;
    let (culture, rtl) = culture_of(state, &reg);
    s["UserCulture"] = json!(culture);
    s["UserLanguage"] = json!(culture.split('-').next().unwrap_or("en"));
    s["IsUserCultureRightToLeft"] = json!(rtl);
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
    cfg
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

/// `/owa/` after logon: default.aspx of the client directory, filled in by [`crate::defaultpage`] (Exchange's page,
/// exmail's values). Without a client directory the logon flow can still be followed to a stub page.
pub async fn default_page(r: &Req, acct: &Account) -> Response {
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
    let page = tokio::task::spawn_blocking(move || crate::defaultpage::render(ctx)).await;
    match page {
        Ok(Ok(html)) => {
            let mut resp = no_store(Response::new(Body::from(html)), "text/html; charset=utf-8");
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
