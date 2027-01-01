//! A moderator's vote sent through EWS (and so through OWA, whose `service.svc` runs the same code): `ApproveRequestItem`,
//! `RejectRequestItem`, `VotingResponseItem`, and a plain message that carries `PidLidVerbResponse` and `PidTagReportTag`.

use crate::tests::{Env, all, call_as, codes, env, first};
use ex_store::{FolderRole, Item};

async fn cmd(e: &Env, line: &str) {
    let env = ex_directory::shell::Env {
        hostname: "mail.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await.unwrap_or_else(|x| panic!("{line}: {}", x.0));
}

/// bob is moderated by carol; alice writes.
async fn world() -> Env {
    let e = env().await;
    e.state.store.create_account("carol@example.test", "Carol", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    cmd(&e, "Set-Mailbox bob -ModerationEnabled $true -ModeratedBy carol@example.test").await;
    e
}

async fn folder(e: &Env, who: &str, role: FolderRole) -> Vec<Item> {
    let a = e.state.store.account_by_address(who).await.unwrap().unwrap();
    let f = e.state.store.folder_by_role(a.id, role).await.unwrap();
    e.state.store.items(a.id, f.id).await.unwrap()
}

fn id_of(who: &str, item: &Item) -> String {
    crate::ids::encode_item(&crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid(who), address: who.into(), smtp_based: false }, item.id)
}

async fn mail(e: &Env, subject: &str) {
    let (st, text, d) = call_as(e, "alice@example.test", &format!(
        r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>{subject}</t:Subject><t:Body BodyType="Text">please</t:Body><t:ToRecipients><t:Mailbox><t:EmailAddress>bob@example.test</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>"#)).await;
    assert_eq!(codes(&d), ["NoError"], "{st} {text}");
}

/// carol's approval request for `subject`.
async fn request(e: &Env, subject: &str) -> Item {
    let found = folder(e, "carol@example.test", FolderRole::Inbox).await;
    found.into_iter().find(|i| i.item_class.starts_with("IPM.Note.Microsoft.Approval.Request") && i.subject.contains(subject)).expect("approval request")
}

/// The vote as OWA's `service.svc` posts it: `ApproveRequestItem` and the others exist only in OWA's JSON contracts, so the
/// request runs through the in-process runner (`ex_ews::run_operation_in`); the SOAP endpoint faults (see below).
async fn respond(e: &Env, kind: &str, disposition: &str, req: &Item, inner: &str) -> (Vec<String>, String) {
    let id = id_of("carol@example.test", req);
    let saved = if disposition == "SaveOnly" { "drafts" } else { "sentitems" };
    let body = format!(
        r#"<m:CreateItem xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" MessageDisposition="{disposition}"><m:SavedItemFolderId><t:DistinguishedFolderId Id="{saved}"/></m:SavedItemFolderId><m:Items><t:{kind}>{inner}<t:ReferenceItemId Id="{id}"/></t:{kind}></m:Items></m:CreateItem>"#);
    let acct = e.state.store.account_by_address("carol@example.test").await.unwrap().unwrap();
    let text = crate::run_operation(e.state.clone(), acct, "Exchange2016", body.as_bytes()).await.unwrap_or_else(|f| panic!("{}: {}", f.code, f.message));
    let d = crate::xml::parse(text.as_bytes()).unwrap_or_else(|er| panic!("{er}\n{text}"));
    (codes(&d), text)
}

fn texts(raw: &[u8]) -> String {
    let m = mail_parser::MessageParser::default().parse(raw).unwrap();
    let mut s = String::from_utf8_lossy(raw).into_owned();
    for i in 0..m.text_body().count() {
        s.push_str(&m.body_text(i).unwrap_or_default());
    }
    s
}

#[tokio::test]
async fn approve_request_item_releases_the_message() {
    let e = world().await;
    mail(&e, "Plan").await;
    assert!(folder(&e, "bob@example.test", FolderRole::Inbox).await.is_empty(), "held until a moderator decides");
    let req = request(&e, "Plan").await;

    // The request shows the buttons: ApprovalRequestData and the voting options.
    let id = id_of("carol@example.test", &req);
    let get = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="message:ApprovalRequestData"/><t:FieldURI FieldURI="message:VotingInformation"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let (_, _, d) = call_as(&e, "carol@example.test", &get).await;
    assert_eq!(first(first(&d, "ApprovalRequestData"), "IsUndecidedApprovalRequest").trimmed(), "true");
    let names: Vec<&str> = all(first(&d, "VotingInformation"), "DisplayName").iter().map(|n| n.trimmed()).collect();
    assert_eq!(names, ["Approve", "Reject"]);

    // A voting response is not how an approval request is answered.
    let (c, _) = respond(&e, "VotingResponseItem", "SendOnly", &req, "<t:Response>Approve</t:Response>").await;
    assert_eq!(c, ["ErrorInvalidOperation"]);
    // The disposition is required.
    let acct = e.state.store.account_by_address("carol@example.test").await.unwrap().unwrap();
    let text = crate::run_operation(e.state.clone(), acct, "Exchange2016", format!(r#"<m:CreateItem xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types"><m:Items><t:ApproveRequestItem><t:ReferenceItemId Id="{id}"/></t:ApproveRequestItem></m:Items></m:CreateItem>"#).as_bytes()).await.unwrap();
    assert!(text.contains("ErrorMessageDispositionRequired"), "{text}");

    let (c, text) = respond(&e, "ApproveRequestItem", "SendAndSaveCopy", &req, "").await;
    assert_eq!(c, ["NoError"], "{text}");

    let delivered = folder(&e, "bob@example.test", FolderRole::Inbox).await;
    assert_eq!(delivered.len(), 1, "approved: the original is delivered");
    assert!(delivered[0].subject.contains("Plan"));
    // The copy in carol's Sent Items is the vote, as the lab keeps it.
    let sent = folder(&e, "carol@example.test", FolderRole::SentItems).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].item_class, "IPM.Note.Microsoft.Approval.Reply.Approve");
    assert_eq!(sent[0].subject, "Approve: Plan");
    let carol = e.state.store.account_by_address("carol@example.test").await.unwrap().unwrap();
    let vote = ex_smtp::item_vote(&e.state, carol.id, sent[0].id).await.expect("the copy keeps the vote");
    assert_eq!(vote.response, "Approve");
    assert_eq!(vote.report_tag.len(), 16);
    // The recall moved the request to Deleted Items under a new id (`ApprovalRequestUpdater`), so the id of the
    // first vote is gone (lab 2026-12-22: ErrorItemNotFound).
    let (c, text) = respond(&e, "RejectRequestItem", "SendOnly", &req, "").await;
    assert_eq!(c, ["ErrorItemNotFound"], "{text}");
    let moved = folder(&e, "carol@example.test", FolderRole::DeletedItems).await;
    assert_eq!(moved.len(), 1);
    let id = id_of("carol@example.test", &moved[0]);
    let get = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="message:ApprovalRequestData"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let (_, _, d) = call_as(&e, "carol@example.test", &get).await;
    let data = first(&d, "ApprovalRequestData");
    assert_eq!(first(data, "IsUndecidedApprovalRequest").trimmed(), "false");
    assert_eq!(first(data, "ApprovalDecision").trimmed(), "1");
    assert_eq!(first(data, "ApprovalDecisionMaker").trimmed(), "Carol");
    assert!(first(data, "ApprovalDecisionTime").trimmed().ends_with('Z'));
    assert_eq!(folder(&e, "bob@example.test", FolderRole::Inbox).await.len(), 1);
}

#[tokio::test]
async fn reject_request_item_with_a_comment_notifies_the_sender() {
    let e = world().await;
    mail(&e, "Budget").await;
    let req = request(&e, "Budget").await;
    let (c, text) = respond(&e, "RejectRequestItem", "SendOnly", &req, r#"<t:Body BodyType="Text">too expensive</t:Body>"#).await;
    assert_eq!(c, ["NoError"], "{text}");
    assert!(folder(&e, "bob@example.test", FolderRole::Inbox).await.is_empty(), "rejected: nothing is delivered");
    let inbox = folder(&e, "alice@example.test", FolderRole::Inbox).await;
    let notice = inbox.iter().find(|i| i.item_class == "IPM.Note.Microsoft.Approval.Reply.Reject").expect("reject notice");
    let raw = e.state.store.item_content(notice).await.unwrap();
    assert!(texts(&raw).contains("too expensive"), "the comment reaches the sender");
    // SendOnly keeps no copy.
    assert!(folder(&e, "carol@example.test", FolderRole::SentItems).await.is_empty());
}

#[tokio::test]
async fn a_saved_vote_carries_its_properties_when_sent_later() {
    let e = world().await;
    mail(&e, "Draft vote").await;
    let req = request(&e, "Draft vote").await;
    let (c, text) = respond(&e, "ApproveRequestItem", "SaveOnly", &req, "").await;
    assert_eq!(c, ["NoError"], "{text}");
    assert!(folder(&e, "bob@example.test", FolderRole::Inbox).await.is_empty());
    let drafts = folder(&e, "carol@example.test", FolderRole::Drafts).await;
    assert_eq!(drafts.len(), 1);
    let id = id_of("carol@example.test", &drafts[0]);
    let ck = text.split("ChangeKey=\"").nth(1).and_then(|r| r.split('"').next()).unwrap().to_owned();
    let (_, _, d) = call_as(&e, "carol@example.test", &format!(r#"<m:SendItem SaveItemToFolder="false"><m:ItemIds><t:ItemId Id="{id}" ChangeKey="{ck}"/></m:ItemIds></m:SendItem>"#)).await;
    assert_eq!(codes(&d), ["NoError"], "{d:?}");
    assert_eq!(folder(&e, "bob@example.test", FolderRole::Inbox).await.len(), 1, "the draft was the vote");
}

#[tokio::test]
async fn a_message_with_the_voting_properties_is_a_vote() {
    let e = world().await;
    mail(&e, "Props").await;
    let req = request(&e, "Props").await;
    let pend = ex_smtp::moderation::load_all(&e.state).into_iter().find(|p| p.subject.contains("Props")).unwrap();
    let tag = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pend.correlation);
    let arb = ex_smtp::moderation::arbitration_address(&e.state);
    let _ = req;
    let (_, text, d) = call_as(&e, "carol@example.test", &format!(
        r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>whatever</t:Subject>
<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x31" PropertyType="Binary"/><t:Value>{tag}</t:Value></t:ExtendedProperty>
<t:ExtendedProperty><t:ExtendedFieldURI DistinguishedPropertySetId="Common" PropertyId="34084" PropertyType="String"/><t:Value>Approve</t:Value></t:ExtendedProperty>
<t:ToRecipients><t:Mailbox><t:EmailAddress>{arb}</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>"#)).await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
    assert_eq!(folder(&e, "bob@example.test", FolderRole::Inbox).await.len(), 1, "the properties made it a decision");
}

#[tokio::test]
async fn a_plain_reply_to_a_request_is_not_a_vote() {
    let e = world().await;
    mail(&e, "Chat").await;
    let req = request(&e, "Chat").await;
    let id = id_of("carol@example.test", &req);
    let (_, text, d) = call_as(&e, "carol@example.test", &format!(
        r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:ReplyToItem><t:ReferenceItemId Id="{id}"/><t:NewBodyContent BodyType="Text">Approve</t:NewBodyContent></t:ReplyToItem></m:Items></m:CreateItem>"#)).await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
    assert!(folder(&e, "bob@example.test", FolderRole::Inbox).await.is_empty(), "no TNEF vote, no decision (Exchange: no subject or body fallback)");
}

#[tokio::test]
async fn soap_cannot_carry_the_json_only_response_objects() {
    let e = world().await;
    for kind in ["ApproveRequestItem", "RejectRequestItem", "VotingResponseItem"] {
        let (st, text, _) = call_as(&e, "carol@example.test", &format!(r#"<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:Items><t:{kind}><t:ReferenceItemId Id="AAMkAD" ChangeKey="CQAA"/></t:{kind}></m:Items></m:CreateItem>"#)).await;
        assert_eq!(st, axum::http::StatusCode::INTERNAL_SERVER_ERROR, "{kind}: {text}");
        assert!(text.contains("<s:Fault>") && text.contains("a:ErrorInvalidRequest") && text.contains("<faultstring xml:lang=\"en-US\">Id must be non-empty.</faultstring>"), "{kind}: {text}");
        assert!(!text.contains("ServerVersionInfo"), "{text}");
    }
}
