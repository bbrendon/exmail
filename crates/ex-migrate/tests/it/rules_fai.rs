//! Inbox rules that EWS marks `IsNotSupported`, read from their rule messages (FAI of the Inbox) and imported: client-side
//! rules are kept for Outlook, rules with a folder move are mapped to the migrated folder, what the delivery cannot run is
//! imported disabled, and what cannot be read is reported with its reason. The source is exmail's EWS behind a layer that
//! answers `GetInboxRules`, `FindItem` (Associated) and `GetItem` of the rule messages the way Exchange would.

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
use ex_rules::{
    ids::StoreId,
    props::{PropTag, PropValue, pt},
    restrict::Restriction,
    rule::{self, ActionData, RuleAction, op, state},
};
use ex_store::{FolderRole, Store};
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
    /// The `t:Rule` elements `GetInboxRules` answers with.
    rules: String,
    /// (item id, class, extended properties as `t:ExtendedProperty` xml): the associated items of the Inbox.
    associated: Vec<(String, String, String)>,
    /// `FindItem` with `Traversal="Associated"` answers with no items at all.
    hide_associated: bool,
}

type Shared = Arc<Mutex<Fake>>;

fn soap(body: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body>{body}</s:Body></s:Envelope>")
}

fn xml(body: String) -> Response {
    Response::builder().status(200).header("content-type", "text/xml; charset=utf-8").body(Body::from(body)).unwrap()
}

async fn layer(State(fake): State<Shared>, req: Request, next: Next) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    {
        let f = fake.lock().unwrap();
        if text.contains("<m:GetInboxRules") {
            return xml(soap(&format!(
                "<m:GetInboxRulesResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\" ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode>\
                 <m:OutlookRuleBlobExists>false</m:OutlookRuleBlobExists><m:InboxRules>{}</m:InboxRules></m:GetInboxRulesResponse>",
                f.rules
            )));
        }
        if text.contains("<m:FindItem") && text.contains("Traversal=\"Associated\"") {
            let items: String = if f.hide_associated {
                String::new()
            } else {
                f.associated.iter().map(|(id, class, _)| format!("<t:Message><t:ItemId Id=\"{id}\" ChangeKey=\"c\"/><t:ItemClass>{class}</t:ItemClass></t:Message>")).collect()
            };
            let n = if f.hide_associated { 0 } else { f.associated.len() };
            return xml(soap(&format!(
                "<m:FindItemResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"><m:ResponseMessages><m:FindItemResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode>\
                 <m:RootFolder TotalItemsInView=\"{n}\" IncludesLastItemInRange=\"true\"><t:Items>{items}</t:Items></m:RootFolder></m:FindItemResponseMessage></m:ResponseMessages></m:FindItemResponse>"
            )));
        }
        if text.contains("<m:GetItem") && f.associated.iter().any(|(id, _, _)| text.contains(&format!("Id=\"{id}\""))) {
            let msgs: String = text
                .split("<t:ItemId Id=\"")
                .skip(1)
                .filter_map(|r| r.split('"').next())
                .filter_map(|id| f.associated.iter().find(|(i, _, _)| i == id))
                .map(|(id, class, props)| {
                    format!(
                        "<m:GetItemResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode><m:Items><t:Message><t:ItemId Id=\"{id}\" ChangeKey=\"c\"/>\
                         <t:ItemClass>{class}</t:ItemClass>{props}</t:Message></m:Items></m:GetItemResponseMessage>"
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

fn spec() -> MailboxSpec {
    MailboxSpec { source: ADDR.into(), target: "alice@new.test".into(), password: Some("newpw".into()), ..Default::default() }
}

async fn migrate(src: &Source, target: &Store, state_dir: &std::path::Path) -> Report {
    let m = Migrator::new(Some(target.clone()), Options { state_dir: state_dir.to_path_buf(), quiet: true, ..Default::default() });
    let rep = m.migrate_mailbox(src, &spec()).await;
    rep.print();
    assert!(rep.ok(), "{:?}", rep.errors);
    rep
}

// ---- the blobs of an extended rule message: named property header, 32-bit counts (the lab's layout)

fn condition(r: &Restriction) -> Vec<u8> {
    ex_migrate::rules_fai::encode_extended_condition(&[], r)
}

fn actions(a: &[RuleAction]) -> Vec<u8> {
    ex_migrate::rules_fai::encode_extended_actions(&[], a)
}

fn subject_has(s: &str) -> Restriction {
    Restriction::Content { fuzzy: 0x0001_0001, tag: PropTag::new(0x0037, pt::UNICODE), value: PropValue::Unicode(s.into()) }
}

fn ext(tag: &str, ty: &str, v: &str) -> String {
    format!("<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag=\"{tag}\" PropertyType=\"{ty}\"/><t:Value>{v}</t:Value></t:ExtendedProperty>")
}

fn rule_message(name: &str, sequence: i32, cond: &Restriction, acts: &[RuleAction]) -> (String, String, String) {
    rule_message_state(name, state::ENABLED, sequence, cond, acts)
}

fn rule_message_state(name: &str, st: i32, sequence: i32, cond: &Restriction, acts: &[RuleAction]) -> (String, String, String) {
    let props = [
        ext("0x65ec", "String", name),
        ext("0x65eb", "String", "RuleOrganizer"),
        ext("0x65e9", "Integer", &st.to_string()),
        ext("0x65f3", "Integer", &sequence.to_string()),
        ext("0x0e9a", "Binary", &B64.encode(condition(cond))),
        ext("0x0e99", "Binary", &B64.encode(actions(acts))),
    ]
    .concat();
    (format!("FAI-{name}"), "IPM.ExtendedRule.Message".into(), props)
}

fn src_rule(name: &str, priority: i32) -> String {
    format!("<t:Rule><t:RuleId>R-{name}</t:RuleId><t:DisplayName>{name}</t:DisplayName><t:Priority>{priority}</t:Priority><t:IsEnabled>true</t:IsEnabled><t:IsNotSupported>true</t:IsNotSupported></t:Rule>")
}

/// A server folder id (21 bytes) whose global counter is `counter`.
fn server_eid(counter: [u8; 6]) -> Vec<u8> {
    let mut v = vec![1u8, 0, 0];
    v.extend_from_slice(&counter);
    v.extend_from_slice(&[0; 12]);
    v
}

fn move_to(folder: Vec<u8>) -> RuleAction {
    RuleAction { kind: op::MOVE, flavor: 0, flags: 0, data: ActionData::Folder { in_store: true, store_eid: vec![], folder } }
}

#[tokio::test(flavor = "multi_thread")]
async fn rules_ews_cannot_express_are_read_from_their_rule_messages() {
    let server = start_source().await;
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let root = server.store.folder_by_role(a, FolderRole::MsgFolderRoot).await.unwrap().id;
    server.store.create_folder(a, root, "Projects", "IPF.Note").await.unwrap();
    let src = source_for(&server);
    // The EWS id of the source folder: the rule's folder id has to be found inside it.
    let h = src.sync_hierarchy("").await.unwrap();
    let projects = h.created.iter().find(|f| f.name == "Projects").unwrap();
    let id_bytes = B64.decode(projects.id.as_bytes()).unwrap();
    // Six bytes of the id that no other folder's id has (the global counter of a real id).
    let others: Vec<Vec<u8>> = h.created.iter().filter(|f| f.id != projects.id).map(|f| B64.decode(f.id.as_bytes()).unwrap()).collect();
    let counter: [u8; 6] = id_bytes.windows(6).find(|w| others.iter().all(|o| !o.windows(6).any(|x| x == *w))).expect("a window only this folder has").try_into().unwrap();

    let defer = RuleAction { kind: op::DEFER, flavor: 0, flags: 0, data: ActionData::Defer(vec![0xDE, 0xAD, 0xBE, 0xEF, 1, 2, 3]) };
    let reply = RuleAction { kind: op::REPLY, flavor: 0, flags: 0, data: ActionData::Reply { folder: StoreId::new(1, 0), message: StoreId::new(2, 0), guid: uuid::Uuid::nil() } };
    let by_property = Restriction::Property { op: 4, tag: PropTag::new(0x3A11, pt::UNICODE), value: PropValue::Unicode("x".into()) };
    {
        let mut f = server.fake.lock().unwrap();
        f.rules = [src_rule("Play a sound", 1), src_rule("Projects mail", 2), src_rule("Needs a template", 3), src_rule("Somewhere else", 4), src_rule("No message", 5)].concat();
        f.associated = vec![
            ("CFG".into(), "IPM.Configuration.Foo".into(), String::new()),
            rule_message("Play a sound", 10, &subject_has("alarm"), std::slice::from_ref(&defer)),
            rule_message("Projects mail", 11, &subject_has("project"), &[move_to(server_eid(counter))]),
            rule_message("Needs a template", 12, &by_property, std::slice::from_ref(&reply)),
            rule_message("Somewhere else", 13, &subject_has("else"), &[move_to(server_eid([9, 9, 9, 9, 9, 9]))]),
        ];
    }
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();

    let rep = migrate(&src, &target, state_dir.path()).await;
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;
    let rows = target.rules(t, inbox).await.unwrap();
    let by = |n: &str| rows.iter().find(|r| r.name == n).unwrap_or_else(|| panic!("no rule {n}: {:?}", rows.iter().map(|r| &r.name).collect::<Vec<_>>()));
    assert_eq!(rows.len(), 3, "{:?}", rows.iter().map(|r| &r.name).collect::<Vec<_>>());

    // Client-side: kept as made, enabled, the opaque action data intact.
    let sound = by("Play a sound");
    assert_eq!(sound.state & state::ENABLED, state::ENABLED);
    assert_eq!(rule::parse_actions(sound.actions.as_deref().unwrap()).unwrap(), vec![defer.clone()]);
    assert!(rep.warnings.iter().any(|w| w.contains("Play a sound") && w.contains("client-side rule")), "{:?}", rep.warnings);

    // A move to a migrated folder: the target's folder row, still enabled.
    let t_projects = target.folders(t).await.unwrap().into_iter().find(|f| f.display_name == "Projects").unwrap().id;
    let mv = by("Projects mail");
    assert_eq!(mv.state & state::ENABLED, state::ENABLED);
    assert_eq!(rule::parse_actions(mv.actions.as_deref().unwrap()).unwrap()[0].folder_row(), Some(t_projects));

    // What the delivery cannot run: imported, disabled, and said why.
    let tpl = by("Needs a template");
    assert_eq!(tpl.state & state::ENABLED, 0);
    assert!(rep.warnings.iter().any(|w| w.contains("Needs a template") && w.contains("imported disabled") && w.contains("3A11")), "{:?}", rep.warnings);
    assert!(rep.warnings.iter().any(|w| w.contains("Needs a template") && w.contains("template message")), "{:?}", rep.warnings);

    // A folder nobody can identify and a rule with no message: not imported, each with its own reason.
    let w = |n: &str| rep.warnings.iter().find(|w| w.starts_with(&format!("inbox rule '{n}' not imported"))).cloned().unwrap_or_else(|| panic!("{n}: {:?}", rep.warnings));
    assert!(w("Somewhere else").contains("not among the migrated folders"), "{}", w("Somewhere else"));
    assert!(w("No message").contains("its rule message was not found") && w("No message").contains("5 associated item(s)"), "{}", w("No message"));
    // The raw properties are kept for a closer look.
    let dump = std::fs::read_to_string(ex_migrate::migrate::mailbox_dir(state_dir.path(), ADDR).join("inbox-rule-messages.json")).unwrap();
    assert!(dump.contains("\"name\": \"Play a sound\"") && dump.contains("extended_actions"), "{dump}");

    // Again: nothing is added or duplicated.
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.settings.iter().any(|s| s.contains("0 added, 0 updated, 0 removed")), "{:?}", rep.settings);
    assert_eq!(target.rules(t, inbox).await.unwrap().len(), 3);

    // The source hides its rule messages: every unsupported rule says so instead of vanishing quietly.
    server.fake.lock().unwrap().hide_associated = true;
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.warnings.iter().any(|w| w.contains("'Play a sound' not imported") && w.contains("IsNotSupported") && w.contains("0 associated item(s)")), "{:?}", rep.warnings);
}

// ---- reply templates

const TPL_GUID: uuid::Uuid = uuid::Uuid::from_u128(0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00);

fn template(id: &str, class: &str, subject: &str, body: &str, to: &str, guid: Option<uuid::Uuid>) -> (String, String, String) {
    let mut props = format!("<t:Subject>{subject}</t:Subject><t:Body BodyType=\"Text\">{body}</t:Body>");
    if !to.is_empty() {
        props.push_str(&format!("<t:ToRecipients><t:Mailbox><t:EmailAddress>{to}</t:EmailAddress></t:Mailbox></t:ToRecipients>"));
    }
    if let Some(g) = guid {
        props.push_str(&ext("0x65c2", "Binary", &B64.encode(g.to_bytes_le())));
    }
    (id.into(), class.into(), props)
}

fn reply_action(guid: uuid::Uuid) -> RuleAction {
    RuleAction { kind: op::REPLY, flavor: 0, flags: 0, data: ActionData::Reply { folder: StoreId::new(1, 0x77), message: StoreId::new(1, 0x78), guid } }
}

#[tokio::test(flavor = "multi_thread")]
async fn reply_templates_are_copied_and_the_reply_rules_point_at_the_copy() {
    let server = start_source().await;
    let src = source_for(&server);
    let by_property = subject_has("help");
    let oof_guid = uuid::Uuid::from_u128(0xaaaa);
    {
        let mut f = server.fake.lock().unwrap();
        f.rules = [
            src_rule("Away reply", 1),
            src_rule("Oof reply", 2),
            src_rule("Oof ex", 5),
            src_rule("Oof lost", 6),
            src_rule("Lost template", 3),
            "<t:Rule><t:RuleId>R-ews</t:RuleId><t:DisplayName>Ews reply</t:DisplayName><t:Priority>4</t:Priority><t:IsEnabled>true</t:IsEnabled>\
             <t:Conditions><t:ContainsSubjectStrings><t:String>help</t:String></t:ContainsSubjectStrings></t:Conditions>\
             <t:Actions><t:ServerReplyWithMessage Id=\"TPL-1\" ChangeKey=\"c\"/></t:Actions></t:Rule>"
                .to_owned(),
        ]
        .concat();
        f.associated = vec![
            template("TPL-1", "IPM.Note.Rules.ReplyTemplate.Microsoft", "Out until Monday", "I am away.\nBack soon.", "boss@example.test", Some(TPL_GUID)),
            template("TPL-2", "IPM.Note.Rules.OofTemplate.Microsoft", "Out of office", "Gone.", "", Some(oof_guid)),
            rule_message("Away reply", 10, &by_property, &[reply_action(TPL_GUID)]),
            rule_message_state("Oof reply", state::ENABLED | state::ONLY_WHEN_OOF | state::KEEP_OOF_HISTORY, 11, &by_property, &[RuleAction { kind: op::OOF_REPLY, ..reply_action(oof_guid) }]),
            rule_message_state("Oof ex", state::ONLY_WHEN_OOF_EX, 13, &by_property, &[RuleAction { kind: op::OOF_REPLY, ..reply_action(oof_guid) }]),
            rule_message_state("Oof lost", state::ENABLED | state::ONLY_WHEN_OOF_EX, 14, &by_property, &[RuleAction { kind: op::OOF_REPLY, ..reply_action(uuid::Uuid::from_u128(0xdead)) }]),
            rule_message("Lost template", 12, &by_property, &[reply_action(uuid::Uuid::from_u128(0xdead))]),
        ];
    }
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;

    // The templates are associated messages of the Inbox with their template ids; the delivery reads them as MIME.
    let fai = target.items_filtered(t, inbox, Some(true)).await.unwrap();
    let tpls: Vec<_> = fai.iter().filter(|i| i.item_class.contains("Rules.")).filter(|i| i.item_class.ends_with(".Microsoft")).collect();
    assert_eq!(tpls.len(), 2, "{:?}", fai.iter().map(|i| &i.item_class).collect::<Vec<_>>());
    let reply_tpl = tpls.iter().find(|i| i.item_class == "IPM.Note.Rules.ReplyTemplate.Microsoft").unwrap();
    let text = String::from_utf8(target.item_content(reply_tpl).await.unwrap()).unwrap();
    assert!(text.contains("Subject: Out until Monday") && text.contains("To: boss@example.test"), "{text}");
    assert_eq!(reply_tpl.subject, "Out until Monday");
    let overlay = target.item_overlay(t, reply_tpl.id).await.unwrap();
    assert!(overlay.iter().any(|p| p.tag >> 16 == 0x65C2 && p.value.ends_with(&TPL_GUID.to_bytes_le())), "{overlay:?}");

    let rows = target.rules(t, inbox).await.unwrap();
    let by = |n: &str| rows.iter().find(|r| r.name == n).unwrap_or_else(|| panic!("no rule {n}"));
    let mid = |name: &str| match &rule::parse_actions(by(name).actions.as_deref().unwrap()).unwrap()[0].data {
        ActionData::Reply { message, guid, .. } => (ex_rules::ids::item_from_mid(*message), *guid),
        d => panic!("{d:?}"),
    };
    // The extended rule: the reply action names the copy, and the rule is on.
    assert_eq!(by("Away reply").state & state::ENABLED, state::ENABLED, "{:?}", rep.warnings);
    assert_eq!(mid("Away reply"), (Some(reply_tpl.id), TPL_GUID));
    // The rule of the EWS format (`ServerReplyWithMessage`): the same copy, no longer refused.
    assert_eq!(by("Ews reply").state & state::ENABLED, state::ENABLED, "{:?}", rep.warnings);
    assert_eq!(mid("Ews reply"), (Some(reply_tpl.id), TPL_GUID));
    // The out-of-office reply is run by the delivery (RuleLoader.CanSkipRule: only while the mailbox is out of office):
    // the rule keeps the source's state flags and points at the copy of the template.
    let oof_tpl = tpls.iter().find(|i| i.item_class == "IPM.Note.Rules.OofTemplate.Microsoft").unwrap();
    let want = state::ENABLED | state::ONLY_WHEN_OOF | state::KEEP_OOF_HISTORY;
    assert_eq!(by("Oof reply").state & want, want, "{:?}", rep.warnings);
    assert_eq!(by("Oof reply").state & state::ONLY_WHEN_OOF_EX, 0);
    assert_eq!(mid("Oof reply"), (Some(oof_tpl.id), oof_guid));
    assert_eq!(rule::parse_actions(by("Oof reply").actions.as_deref().unwrap()).unwrap()[0].kind, op::OOF_REPLY);
    // OnlyWhenOOFEx needs no Enabled bit and keeps none.
    assert_eq!(by("Oof ex").state & (state::ENABLED | state::ONLY_WHEN_OOF_EX), state::ONLY_WHEN_OOF_EX);
    assert!(!rep.warnings.iter().any(|w| (w.contains("Oof reply") || w.contains("Oof ex")) && w.contains("imported disabled")), "{:?}", rep.warnings);
    // Template not found: off, with both enabling bits clear (an OnlyWhenOOFEx rule loads without Enabled).
    assert_eq!(by("Oof lost").state & (state::ENABLED | state::ONLY_WHEN_OOF_EX), 0);
    // A template that is not in the Inbox: disabled with that reason.
    assert_eq!(by("Lost template").state & state::ENABLED, 0);
    assert!(rep.warnings.iter().any(|w| w.contains("Lost template") && w.contains("template message that was not found")), "{:?}", rep.warnings);

    // Again, with a changed template: the copy is updated in place, nothing is duplicated, the rule still points at it.
    server.fake.lock().unwrap().associated[0] = template("TPL-1", "IPM.Note.Rules.ReplyTemplate.Microsoft", "Out until Friday", "Away.", "boss@example.test", Some(TPL_GUID));
    migrate(&src, &target, state_dir.path()).await;
    let fai = target.items_filtered(t, inbox, Some(true)).await.unwrap();
    assert_eq!(fai.iter().filter(|i| i.item_class.ends_with(".Microsoft")).count(), 2);
    let again = fai.iter().find(|i| i.id == reply_tpl.id).unwrap();
    assert_eq!(again.subject, "Out until Friday");
    assert!(String::from_utf8(target.item_content(again).await.unwrap()).unwrap().contains("Subject: Out until Friday"));
    let rows = target.rules(t, inbox).await.unwrap();
    assert_eq!(rows.iter().find(|r| r.name == "Away reply").unwrap().state & state::ENABLED, state::ENABLED);
    assert_eq!(rows.len(), 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_subject_template_replaces_the_bare_shell_of_an_earlier_run() {
    use ex_store::NewMessage;
    let server = start_source().await;
    let src = source_for(&server);
    {
        let mut f = server.fake.lock().unwrap();
        f.rules = src_rule("Away reply", 1);
        f.associated = vec![
            template("TPL-E", "IPM.Note.Rules.ReplyTemplate.Microsoft", "", "I am away.", "", Some(TPL_GUID)),
            rule_message("Away reply", 10, &subject_has("help"), &[reply_action(TPL_GUID)]),
        ];
    }
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    // First pass creates the account; then an earlier-run style shell without MIME and subject is planted.
    migrate(&src, &target, state_dir.path()).await;
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;
    for i in target.items_filtered(t, inbox, Some(true)).await.unwrap().into_iter().filter(|i| i.item_class.ends_with(".Microsoft")) {
        target.delete_message(t, i.id).await.unwrap();
    }
    target.create_message(t, inbox, NewMessage { item_class: "IPM.Note.Rules.ReplyTemplate.Microsoft".into(), subject: String::new(), associated: true, ..Default::default() }).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    let tpls: Vec<_> = target.items_filtered(t, inbox, Some(true)).await.unwrap().into_iter().filter(|i| i.item_class.ends_with(".Microsoft")).collect();
    assert_eq!(tpls.len(), 1);
    assert!(tpls[0].blob.is_some());
    let rows = target.rules(t, inbox).await.unwrap();
    assert_eq!(rows.iter().find(|r| r.name == "Away reply").unwrap().state & state::ENABLED, state::ENABLED, "{:?}", rep.warnings);
}
