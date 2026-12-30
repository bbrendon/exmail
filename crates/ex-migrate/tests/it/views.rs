//! What Exchange's mailbox move keeps besides the items: the folder views (associated `IPM.Microsoft.FolderDesign.NamedView`
//! messages of the folders and of Common Views), the user photo and the journal fields of `IPM.Activity` items. The source is
//! exmail's EWS behind a layer that answers what it does not render itself: `FindItem` with `Traversal="Associated"`,
//! `FindFolder` of the root, `GET GetUserPhoto` and the `GetItem` of a journal item with its log properties.

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_core::Config;
use ex_http::AppState;
use ex_migrate::{
    ews::{EwsClient, Throttle},
    migrate::{MailboxSpec, Migrator, Options, Report},
    source::Source,
    transport::{AuthMode, Credentials, Transport, TransportConfig},
};
use ex_store::{Flags, FolderRole, NamedPropKey, NewItem, Store};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

const PW: &str = "s3cret";
const ADDR: &str = "alice@example.test";
const NS_M: &str = "http://schemas.microsoft.com/exchange/services/2006/messages";
const NS_T: &str = "http://schemas.microsoft.com/exchange/services/2006/types";

#[derive(Default)]
struct Fake {
    /// (folder id, associated items): `FindItem` with `Traversal="Associated"` of that folder.
    assoc: Vec<(String, Vec<Assoc>)>,
    /// The id of the `Common Views` folder `FindFolder` of the root lists.
    common_views: Option<String>,
    /// The sizes `GetUserPhoto` has an image for (size, bytes); every other size answers 404.
    photos: Vec<(String, Vec<u8>)>,
    /// The ETag header `GetUserPhoto` answers with.
    photo_etag: Option<String>,
    /// `GetItem` of journal items (asked with the log properties) answers with this item.
    journal: Option<String>,
}

#[derive(Clone)]
struct Assoc {
    id: String,
    class: String,
    subject: String,
    props: String,
}

type Shared = Arc<Mutex<Fake>>;

fn soap(body: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body>{body}</s:Body></s:Envelope>")
}

fn xml(body: String) -> Response {
    Response::builder().status(200).header("content-type", "text/xml; charset=utf-8").body(Body::from(body)).unwrap()
}

fn ext(tag: &str, ty: &str, v: &str) -> String {
    format!("<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag=\"{tag}\" PropertyType=\"{ty}\"/><t:Value>{v}</t:Value></t:ExtendedProperty>")
}

fn ext_id(set: &str, id: u32, ty: &str, v: &str) -> String {
    format!("<t:ExtendedProperty><t:ExtendedFieldURI PropertySetId=\"{set}\" PropertyId=\"{id}\" PropertyType=\"{ty}\"/><t:Value>{v}</t:Value></t:ExtendedProperty>")
}

fn view(id: &str, subject: &str, binary: &[u8], version: i32) -> Assoc {
    Assoc {
        id: id.into(),
        class: "IPM.Microsoft.FolderDesign.NamedView".into(),
        subject: subject.into(),
        props: [ext("0x7001", "Binary", &B64.encode(binary)), ext("0x7002", "String", "Date;From;Subject"), ext("0x7006", "String", subject), ext("0x7007", "Integer", &version.to_string())].concat(),
    }
}

async fn layer(State(fake): State<Shared>, req: Request, next: Next) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    {
        let f = fake.lock().unwrap();
        if parts.method == hyper::Method::GET && parts.uri.path().ends_with("/s/GetUserPhoto") {
            let q = parts.uri.query().unwrap_or_default();
            let size = q.split('&').find_map(|p| p.strip_prefix("size=")).unwrap_or_default();
            assert!(q.contains("email=alice%40example.test"), "{q}");
            return match f.photos.iter().find(|(s, _)| s == size) {
                Some((_, b)) => {
                    let mut r = Response::builder().status(200).header("content-type", "image/jpeg");
                    if let Some(e) = &f.photo_etag {
                        r = r.header("etag", e.as_str());
                    }
                    r.body(Body::from(b.clone())).unwrap()
                }
                None => Response::builder().status(404).body(Body::empty()).unwrap(),
            };
        }
        if text.contains("<m:FindFolder") && text.contains("DistinguishedFolderId Id=\"root\"") {
            let folders = f.common_views.as_ref().map(|id| format!("<t:Folder><t:FolderId Id=\"{id}\"/><t:DisplayName>Common Views</t:DisplayName></t:Folder>")).unwrap_or_default();
            return xml(soap(&format!(
                "<m:FindFolderResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"><m:ResponseMessages><m:FindFolderResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode>\
                 <m:RootFolder TotalItemsInView=\"1\" IncludesLastItemInRange=\"true\"><t:Folders>{folders}</t:Folders></m:RootFolder></m:FindFolderResponseMessage></m:ResponseMessages></m:FindFolderResponse>"
            )));
        }
        if text.contains("<m:FindItem") && text.contains("Traversal=\"Associated\"") {
            let items: Vec<Assoc> = f.assoc.iter().find(|(id, _)| text.contains(&format!("FolderId Id=\"{id}\""))).map(|(_, v)| v.clone()).unwrap_or_default();
            let list: String = items.iter().map(|a| format!("<t:Message><t:ItemId Id=\"{}\" ChangeKey=\"c\"/><t:ItemClass>{}</t:ItemClass></t:Message>", a.id, a.class)).collect();
            return xml(soap(&format!(
                "<m:FindItemResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"><m:ResponseMessages><m:FindItemResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode>\
                 <m:RootFolder TotalItemsInView=\"{}\" IncludesLastItemInRange=\"true\"><t:Items>{list}</t:Items></m:RootFolder></m:FindItemResponseMessage></m:ResponseMessages></m:FindItemResponse>",
                items.len()
            )));
        }
        if text.contains("<m:GetItem") && text.contains("PropertyId=\"34560\"") {
            let item = f.journal.clone().expect("a journal item");
            let ids: Vec<&str> = text.split("<t:ItemId Id=\"").skip(1).filter_map(|r| r.split('"').next()).collect();
            let msgs: String = ids
                .iter()
                .map(|id| format!("<m:GetItemResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode><m:Items><t:Item><t:ItemId Id=\"{id}\" ChangeKey=\"c\"/>{item}</t:Item></m:Items></m:GetItemResponseMessage>"))
                .collect();
            return xml(soap(&format!("<m:GetItemResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"><m:ResponseMessages>{msgs}</m:ResponseMessages></m:GetItemResponse>")));
        }
        if text.contains("<m:GetItem") && f.assoc.iter().flat_map(|(_, v)| v).any(|a| text.contains(&format!("Id=\"{}\"", a.id))) {
            let msgs: String = text
                .split("<t:ItemId Id=\"")
                .skip(1)
                .filter_map(|r| r.split('"').next())
                .filter_map(|id| f.assoc.iter().flat_map(|(_, v)| v).find(|a| a.id == id))
                .map(|a| {
                    format!(
                        "<m:GetItemResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode><m:Items><t:Message><t:ItemId Id=\"{}\" ChangeKey=\"c\"/>\
                         <t:ItemClass>{}</t:ItemClass><t:Subject>{}</t:Subject>{}</t:Message></m:Items></m:GetItemResponseMessage>",
                        a.id, a.class, a.subject, a.props
                    )
                })
                .collect();
            return xml(soap(&format!("<m:GetItemResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"><m:ResponseMessages>{msgs}</m:ResponseMessages></m:GetItemResponse>")));
        }
    }
    next.run(Request::from_parts(parts, Body::from(bytes))).await
}

struct Server {
    store: Store,
    fake: Shared,
    url: String,
    _dir: tempfile::TempDir,
}

async fn start_source() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir.path())).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account(ADDR, "Alice Example", Some(&ex_auth::hash_password(PW))).await.unwrap();
    crate::grant_impersonation(&store, ADDR).await;
    let fake: Shared = Default::default();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let app = Router::new()
        .fallback(|State(st): State<AppState>, req: axum::extract::Request| async move { ex_ews::handle(st, req).await })
        .layer(axum::middleware::from_fn_with_state(fake.clone(), layer))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/EWS/Exchange.asmx", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { store, fake, url, _dir: dir }
}

fn source_for(server: &Server) -> Source {
    let t = Transport::new(TransportConfig {
        url: server.url.clone(),
        auth: AuthMode::Basic,
        creds: Credentials { user: ADDR.into(), password: PW.into() },
        insecure: false,
        ca_file: None,
        timeout: Duration::from_secs(60),
    })
    .unwrap();
    Source::new(EwsClient::new(Arc::new(t), Some(ADDR.into()), Throttle::default()))
}

async fn migrate(src: &Source, target: &Store, state_dir: &std::path::Path) -> Report {
    let spec = MailboxSpec { source: ADDR.into(), target: "alice@new.test".into(), password: Some("newpw".into()), ..Default::default() };
    let m = Migrator::new(Some(target.clone()), Options { state_dir: state_dir.to_path_buf(), quiet: true, ..Default::default() });
    let rep = m.migrate_mailbox(src, &spec).await;
    rep.print();
    assert!(rep.ok(), "{:?}", rep.errors);
    rep
}

fn has(overlay: &[ex_store::PropBlob], tag: u32, tail: &[u8]) -> bool {
    overlay.iter().any(|p| p.tag == tag && p.value.ends_with(tail))
}

#[tokio::test(flavor = "multi_thread")]
async fn folder_views_are_copied_as_associated_messages_and_not_duplicated() {
    let server = start_source().await;
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let root = server.store.folder_by_role(a, FolderRole::MsgFolderRoot).await.unwrap().id;
    server.store.create_folder(a, root, "Projects", "IPF.Note").await.unwrap();
    let src = source_for(&server);
    let h = src.sync_hierarchy("").await.unwrap();
    let id_of = |n: &str| h.created.iter().find(|f| f.name == n).unwrap().id.clone();
    {
        let mut f = server.fake.lock().unwrap();
        let rule = Assoc { id: "RULE".into(), class: "IPM.ExtendedRule.Message".into(), subject: "r".into(), props: String::new() };
        // PidTagRoamingXmlStream, RoamingDictionary, RoamingDatatypes.
        let cfg = Assoc {
            id: "CFG".into(),
            class: "IPM.Configuration.Foo".into(),
            subject: "c".into(),
            props: [ext("0x7C08", "Binary", &B64.encode(b"<xml/>")), ext("0x7C07", "Binary", &B64.encode(b"dict")), ext("0x7C06", "Integer", "2")].concat(),
        };
        // Nothing EWS can read: copied as a shell and reported.
        let bare = Assoc { id: "BARE".into(), class: "IPM.Microsoft.Bare".into(), subject: "b".into(), props: String::new() };
        f.assoc = vec![
            (id_of("Inbox"), vec![view("V1", "Compact", &[1, 2, 3, 4], 8), rule, cfg]),
            (id_of("Projects"), vec![view("V2", "By Sender", &[9, 8, 7], 8)]),
            ("CV-ID".into(), vec![view("V3", "Calendar Day", &[5, 5], 9)]),
            ("root".into(), vec![bare]),
        ];
        f.common_views = Some("CV-ID".into());
    }
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.settings.iter().any(|s| s.contains("folder views: 3 view(s) in 3 folder(s) copied")), "{:?}", rep.settings);
    assert!(rep.settings.iter().any(|s| s.contains("other associated messages: 2 message(s) in 2 folder(s) copied")), "{:?}", rep.settings);
    // Only the message without readable properties is reported; the rule message has its own path.
    assert!(rep.warnings.iter().any(|w| w.contains("1 associated message(s) were copied with class and subject only") && w.contains("IPM.Microsoft.Bare x1") && !w.contains("Rule")), "{:?}", rep.warnings);

    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;
    let fai = target.items_filtered(t, inbox, Some(true)).await.unwrap();
    assert_eq!(fai.len(), 2);
    let cfg = fai.iter().find(|i| i.item_class == "IPM.Configuration.Foo").expect("the configuration message");
    let co = target.item_overlay(t, cfg.id).await.unwrap();
    assert!(has(&co, 0x7C08_0102, b"<xml/>") && has(&co, 0x7C07_0102, b"dict") && has(&co, 0x7C06_0003, &2i32.to_le_bytes()), "{co:?}");
    let fai: Vec<_> = fai.into_iter().filter(|i| i.item_class != "IPM.Configuration.Foo").collect();
    assert_eq!(fai[0].item_class, "IPM.Microsoft.FolderDesign.NamedView");
    assert_eq!(fai[0].subject, "Compact");
    // PidTagViewDescriptorBinary / Strings / Name / Version.
    let o = target.item_overlay(t, fai[0].id).await.unwrap();
    assert!(has(&o, 0x7001_0102, &[1, 2, 3, 4]), "{o:?}");
    assert!(has(&o, 0x7007_0003, &8i32.to_le_bytes()), "{o:?}");
    assert!(o.iter().any(|p| p.tag == 0x7002_001F) && o.iter().any(|p| p.tag == 0x7006_001F));
    // It is hidden from the normal contents.
    assert!(target.items(t, inbox).await.unwrap().iter().all(|i| i.item_class != "IPM.Microsoft.FolderDesign.NamedView"));
    let projects = target.folders(t).await.unwrap().into_iter().find(|f| f.display_name == "Projects").unwrap().id;
    assert_eq!(target.items_filtered(t, projects, Some(true)).await.unwrap()[0].subject, "By Sender");
    let cv = target.special_folder(t, "commonviews").await.unwrap().id;
    let cvi = target.items_filtered(t, cv, Some(true)).await.unwrap();
    assert_eq!(cvi.len(), 1);
    assert!(has(&target.item_overlay(t, cvi[0].id).await.unwrap(), 0x7001_0102, &[5, 5]));

    let root = target.folder_by_role(t, FolderRole::Root).await.unwrap().id;
    assert!(target.items_filtered(t, root, Some(true)).await.unwrap().iter().any(|i| i.item_class == "IPM.Microsoft.Bare"));

    // Again, with a view changed on the source: updated in place, nothing duplicated.
    server.fake.lock().unwrap().assoc[0].1[0] = view("V1", "Compact", &[4, 3, 2, 1], 8);
    migrate(&src, &target, state_dir.path()).await;
    let fai = target.items_filtered(t, inbox, Some(true)).await.unwrap();
    assert_eq!(fai.len(), 2);
    let v = fai.iter().find(|i| i.item_class == "IPM.Microsoft.FolderDesign.NamedView").unwrap();
    assert!(has(&target.item_overlay(t, v.id).await.unwrap(), 0x7001_0102, &[4, 3, 2, 1]));
    assert_eq!(target.items_filtered(t, cv, Some(true)).await.unwrap().len(), 1);

    // A view and a configuration message deleted on the source are removed from the target; the others stay.
    {
        let mut f = server.fake.lock().unwrap();
        f.assoc[0].1.retain(|a| a.id != "V1" && a.id != "CFG");
        f.assoc[2].1.clear();
    }
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.settings.iter().any(|s| s.contains("removed from the target: 3")), "{:?}", rep.settings);
    assert!(target.items_filtered(t, inbox, Some(true)).await.unwrap().is_empty());
    assert!(target.items_filtered(t, cv, Some(true)).await.unwrap().is_empty());
    assert_eq!(target.items_filtered(t, projects, Some(true)).await.unwrap().len(), 1);
    assert_eq!(target.items_filtered(t, root, Some(true)).await.unwrap().iter().filter(|i| i.item_class == "IPM.Microsoft.Bare").count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_photo_is_kept_as_the_photo_message_of_the_root() {
    let server = start_source().await;
    {
        let mut f = server.fake.lock().unwrap();
        f.photos = vec![("HR648x648".into(), b"\xFF\xD8big".to_vec()), ("HR96x96".into(), b"\xFF\xD8small".to_vec())];
        f.photo_etag = Some("\"A1B2C3D4\"".into());
    }
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.settings.iter().any(|s| s.contains("user photo (2 size(s)) copied")), "{:?}", rep.settings);
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let root = target.folder_by_role(t, FolderRole::Root).await.unwrap().id;
    let fai = target.items_filtered(t, root, Some(true)).await.unwrap();
    let photo: Vec<_> = fai.iter().filter(|i| i.item_class == "IPM.UserPhoto").collect();
    assert_eq!(photo.len(), 1);
    let guid = uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
    let id = |size: &str| NamedPropKey::Name { guid, name: format!("UserPhoto{size}") };
    let ids = target.named_property_ids(t, &[id("HR648x648"), id("HR96x96"), id("HR48x48")], false).await.unwrap();
    let o = target.item_overlay(t, photo[0].id).await.unwrap();
    assert!(has(&o, (u32::from(ids[0].unwrap()) << 16) | 0x0102, b"\xFF\xD8big"), "{o:?}");
    assert!(has(&o, (u32::from(ids[1].unwrap()) << 16) | 0x0102, b"\xFF\xD8small"), "{o:?}");
    assert!(ids[2].is_none_or(|i| !o.iter().any(|p| (p.tag >> 16) as u16 == i)));

    // The mailbox property UserPhotoCacheId: the thumbprint of the source's ETag (a negative int here).
    assert_eq!(target.get_config(t, "user_photo_cache_id").await.unwrap(), Some(json!(0xA1B2C3D4u32 as i32)));

    // Again: the same message, not a second one.
    migrate(&src, &target, state_dir.path()).await;
    assert_eq!(target.items_filtered(t, root, Some(true)).await.unwrap().iter().filter(|i| i.item_class == "IPM.UserPhoto").count(), 1);

    // A source without a photo says so.
    server.fake.lock().unwrap().photos.clear();
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.settings.iter().any(|s| s == "no user photo on the source"), "{:?}", rep.settings);
}

#[tokio::test(flavor = "multi_thread")]
async fn journal_entries_keep_their_log_fields() {
    let server = start_source().await;
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let journal = server.store.folder_by_role(a, FolderRole::Journal).await.unwrap().id;
    server.store.create_item(a, journal, NewItem { item_class: "IPM.Activity".into(), subject: "Call with Bob".into(), props: json!({}), flags: Flags::SEEN, keywords: vec![] }).await.unwrap();
    let log = "0006200a-0000-0000-c000-000000000046";
    let common = "00062008-0000-0000-c000-000000000046";
    let companies = format!(
        "<t:ExtendedProperty><t:ExtendedFieldURI PropertySetId=\"{common}\" PropertyId=\"34105\" PropertyType=\"StringArray\"/><t:Values><t:Value>Contoso</t:Value><t:Value>Fabrikam</t:Value></t:Values></t:ExtendedProperty>{}",
        ext_id(common, 0x8535, "String", "Project X")
    );
    let values = format!(
        "<t:ItemClass>IPM.Activity</t:ItemClass><t:Subject>Call with Bob</t:Subject><t:Body BodyType=\"Text\">Discussed the offer</t:Body>{}{}{}{}{}{}{}",
        ext_id(log, 0x8700, "String", "Phone call"),
        ext_id(log, 0x8706, "SystemTime", "2026-12-01T10:00:00Z"),
        ext_id(log, 0x8707, "Integer", "15"),
        ext_id(log, 0x8708, "SystemTime", "2026-12-01T10:15:00Z"),
        ext_id(log, 0x870C, "Integer", "1"),
        ext_id(log, 0x870E, "Boolean", "true"),
        companies,
    );
    server.fake.lock().unwrap().journal = Some(values);
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    migrate(&src, &target, state_dir.path()).await;

    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let jf = target.folder_by_role(t, FolderRole::Journal).await.unwrap().id;
    let items = target.items(t, jf).await.unwrap();
    assert_eq!(items.len(), 1, "{items:?}");
    let it = &items[0];
    assert_eq!(it.item_class, "IPM.Activity");
    assert_eq!(it.subject, "Call with Bob");
    assert!(it.blob.is_none(), "a property item, not a MIME note");
    assert_eq!(it.props["journal"]["type"], "Phone call");
    assert_eq!(it.props["journal"]["duration_minutes"], 15);
    assert_eq!(it.props["journal"]["companies"], json!(["Contoso", "Fabrikam"]));
    let guid = |v: u128| uuid::Uuid::from_u128(v);
    let (log_set, common_set) = (guid(0x0006_200a_0000_0000_c000_0000_0000_0046), guid(0x0006_2008_0000_0000_c000_0000_0000_0046));
    let lid = |guid, lid| NamedPropKey::Lid { guid, lid };
    let ids = target.named_property_ids(t, &[lid(log_set, 0x8700), lid(log_set, 0x8707), lid(log_set, 0x8706), lid(common_set, 0x8539), lid(common_set, 0x8535)], false).await.unwrap();
    let o = target.item_overlay(t, it.id).await.unwrap();
    let tag = |i: Option<u16>, ty: u32| (u32::from(i.expect("a registered name")) << 16) | ty;
    assert!(o.iter().any(|p| p.tag == tag(ids[0], 0x001F) && p.value.ends_with(&"Phone call\0".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>())), "{o:?}");
    assert!(has(&o, tag(ids[1], 0x0003), &15i32.to_le_bytes()), "{o:?}");
    assert!(o.iter().any(|p| p.tag == tag(ids[2], 0x0040)));
    assert!(o.iter().any(|p| p.tag == tag(ids[3], 0x101F)));
    assert!(o.iter().any(|p| p.tag == tag(ids[4], 0x001F)));

    // Again: the same entry, the same properties.
    migrate(&src, &target, state_dir.path()).await;
    assert_eq!(target.items(t, jf).await.unwrap().len(), 1);
}
