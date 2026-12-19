//! GetMailTips, GetServiceConfiguration, CopyFolder and MarkAsJunk through SOAP.

use crate::{
    ids::{self, IdCtx, Kind},
    tests::{Env, all, call, codes, env, first},
    xml::Node,
};
use ex_pim::{Oof, OofState};
use ex_store::{Flags, FolderRole, Member, NewGroup, Source};

fn raw_msg(subject: &str, from: &str) -> Vec<u8> {
    format!("From: {from}\r\nTo: alice@example.test\r\nSubject: {subject}\r\nMessage-ID: <{subject}@x.test>\r\n\r\nbody\r\n").into_bytes()
}

async fn account(e: &Env, addr: &str) -> ex_store::Account {
    e.state.store.account_by_address(addr).await.unwrap().unwrap()
}

fn id_ctx(a: &ex_store::Account) -> IdCtx {
    IdCtx { guid: ex_core::ids::mailbox_guid(&a.primary_address), address: a.primary_address.clone(), smtp_based: false }
}

fn child_names(n: &Node) -> Vec<String> {
    n.children.iter().map(|c| c.name.clone()).collect()
}

fn oof_message(t: &Node) -> Option<&str> {
    t.t("OutOfOffice").and_then(|o| o.t("ReplyBody")).and_then(|r| r.t_text("Message"))
}

#[tokio::test]
async fn service_configuration_of_an_organization_without_um_and_irm() {
    let e = env().await;
    let acting = r#"<m:ActingAs><t:EmailAddress>alice@example.test</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></m:ActingAs>"#;
    let (d, text) = call(&e, &format!(r#"<m:GetServiceConfiguration>{acting}<m:RequestedConfiguration><m:ConfigurationName>MailTips</m:ConfigurationName><m:ConfigurationName>ProtectionRules</m:ConfigurationName></m:RequestedConfiguration></m:GetServiceConfiguration>"#)).await;
    assert_eq!(codes(&d), ["NoError", "NoError"], "{text}");
    assert!(text.contains("<m:GetServiceConfigurationResponse") && text.contains(r#"<m:ServiceConfigurationResponseMessageType ResponseClass="Success">"#), "{text}");
    let mt = first(&d, "MailTipsConfiguration");
    assert_eq!(
        child_names(mt),
        ["MailTipsEnabled", "MaxRecipientsPerGetMailTipsRequest", "MaxMessageSize", "LargeAudienceThreshold", "ShowExternalRecipientCount", "InternalDomains", "PolicyTipsEnabled", "LargeAudienceCap"]
    );
    assert_eq!(mt.t_text("MaxRecipientsPerGetMailTipsRequest"), Some("50"));
    assert_eq!(mt.t_text("LargeAudienceThreshold"), Some("25"));
    assert_eq!(first(mt, "Domain").attr("Name"), Some("example.test"));
    assert_eq!(first(mt, "Domain").attr("IncludeSubdomains"), Some("false"));
    let pr = first(&d, "ProtectionRulesConfiguration");
    assert_eq!(pr.attr("RefreshInterval"), Some("24"));
    assert!(first(pr, "Rules").children.is_empty());
    // MailTips come before the protection rules, as `InternalExecute` collects them.
    assert!(text.find("<m:MailTipsConfiguration").unwrap() < text.find("<m:ProtectionRulesConfiguration").unwrap());

    let (d, text) = call(&e, r#"<m:GetServiceConfiguration><m:RequestedConfiguration><m:ConfigurationName>UnifiedMessagingConfiguration</m:ConfigurationName></m:RequestedConfiguration></m:GetServiceConfiguration>"#).await;
    assert_eq!(codes(&d), ["NoError", "NoError"], "{text}");
    let um = first(&d, "UnifiedMessagingConfiguration");
    assert_eq!(um.t_text("UmEnabled"), Some("false"));
    assert_eq!(um.t_text("PlayOnPhoneDialString"), Some(""));
    assert_eq!(um.t_text("PlayOnPhoneEnabled"), Some("false"));
}

#[tokio::test]
async fn service_configuration_argument_errors() {
    let e = env().await;
    let acting = |a: &str| format!(r#"<m:ActingAs><t:EmailAddress>{a}</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></m:ActingAs>"#);
    let req = |acting: &str, name: &str| format!(r#"<m:GetServiceConfiguration>{acting}<m:RequestedConfiguration><m:ConfigurationName>{name}</m:ConfigurationName></m:RequestedConfiguration></m:GetServiceConfiguration>"#);
    // MailTips need ActingAs.
    let (d, _) = call(&e, &req("", "MailTips")).await;
    assert_eq!(codes(&d), ["ErrorInvalidArgument"]);
    // UM refuses ActingAs.
    let (d, _) = call(&e, &req(&acting("alice@example.test"), "UnifiedMessagingConfiguration")).await;
    assert_eq!(codes(&d), ["ErrorInvalidArgument"]);
    // Unknown actor.
    let (d, text) = call(&e, &req(&acting("nobody@example.test"), "MailTips")).await;
    assert_eq!(codes(&d), ["ErrorInvalidArgument"]);
    assert!(text.contains("does not match a user in the directory"), "{text}");
    // A name outside the enumeration.
    let (d, _) = call(&e, &req("", "Bogus")).await;
    assert_eq!(codes(&d), ["ErrorInvalidArgument"]);
}

fn mail_tips_request(recipients: &[&str], requested: &str) -> String {
    let r: String = recipients.iter().map(|a| format!("<t:Mailbox><t:EmailAddress>{a}</t:EmailAddress></t:Mailbox>")).collect();
    format!(r#"<m:GetMailTips><m:SendingAs><t:EmailAddress>alice@example.test</t:EmailAddress></m:SendingAs><m:Recipients>{r}</m:Recipients><m:MailTipsRequested>{requested}</m:MailTipsRequested></m:GetMailTips>"#)
}

#[tokio::test]
async fn mail_tips_for_mailboxes_groups_and_strangers() {
    let e = env().await;
    let st = &e.state.store;
    let bob = account(&e, "bob@example.test").await;
    let alice = account(&e, "alice@example.test").await;
    let mut oof = Oof { state: OofState::Enabled, internal_reply: "Away until Monday".into(), external_reply: "Away".into(), ..Default::default() };
    oof.save(st, bob.id).await.unwrap();
    let g = st.create_group(NewGroup { name: "team".into(), address: Some("team@example.test".into()), display_name: "Team".into(), ..Default::default() }).await.unwrap();
    st.add_group_member(g.id, Member::Account(bob.id), Source::Local).await.unwrap();
    st.add_group_member(g.id, Member::Account(alice.id), Source::Local).await.unwrap();

    let (d, text) = call(&e, &mail_tips_request(&["bob@example.test", "team@example.test", "ghost@example.test", "x@remote.test"], "All")).await;
    assert!(text.contains("<m:GetMailTipsResponse") && text.contains(r#"ResponseClass="Success""#), "{text}");
    let msgs = all(&d, "MailTipsResponseMessageType");
    assert_eq!(msgs.len(), 4, "{text}");
    // A mailbox with an out-of-office message.
    let bobt = first(msgs[0], "MailTips");
    assert_eq!(oof_message(bobt), Some("<div>Away until Monday</div>"));
    assert_eq!(bobt.t_text("MailboxFull"), Some("false"));
    assert_eq!(bobt.t_text("Scope"), Some("2"));
    assert_eq!(bobt.t_text("InvalidRecipient"), Some("false"));
    assert_eq!(child_names(bobt)[..2], ["RecipientAddress", "PendingMailTips"]);
    // A group counts its members and has no mailbox tips.
    let gt = first(msgs[1], "MailTips");
    assert_eq!(gt.t_text("TotalMemberCount"), Some("2"));
    assert_eq!(gt.t_text("ExternalMemberCount"), Some("0"));
    assert!(gt.t("OutOfOffice").is_none() && gt.t("MailboxFull").is_none());
    // An address of an accepted domain without a recipient, and an external one.
    assert_eq!(first(msgs[2], "MailTips").t_text("InvalidRecipient"), Some("true"));
    let ext = first(msgs[3], "MailTips");
    assert_eq!(ext.t_text("Scope"), Some("20"));
    assert_eq!(ext.t_text("InvalidRecipient"), Some("false"));
    assert!(ext.t("OutOfOffice").is_none() && ext.t("MailboxFull").is_none() && ext.t("CustomMailTip").is_none());
    assert!(first(msgs[2], "MailTips").t("OutOfOffice").is_none());

    // Only what is asked for.
    let (d, _) = call(&e, &mail_tips_request(&["bob@example.test"], "OutOfOfficeMessage Scope")).await;
    assert_eq!(child_names(first(&d, "MailTips")), ["RecipientAddress", "PendingMailTips", "OutOfOffice", "Scope"]);
}

#[tokio::test]
async fn mail_tips_scheduled_oof_and_argument_checks() {
    let e = env().await;
    let bob = account(&e, "bob@example.test").await;
    let now = chrono::Utc::now();
    let mut oof = Oof {
        state: OofState::Scheduled,
        start: Some(now + chrono::Duration::days(1)),
        end: Some(now + chrono::Duration::days(2)),
        internal_reply: "later".into(),
        ..Default::default()
    };
    oof.save(&e.state.store, bob.id).await.unwrap();
    let (d, _) = call(&e, &mail_tips_request(&["bob@example.test"], "OutOfOfficeMessage")).await;
    let t = first(&d, "MailTips");
    // Outside the period: an empty message and no duration (`ParseUserOofSettings`).
    assert_eq!(oof_message(t), Some(""));
    assert!(t.t("OutOfOffice").and_then(|o| o.t("Duration")).is_none());
    oof.start = Some(now - chrono::Duration::days(1));
    oof.save(&e.state.store, bob.id).await.unwrap();
    let (d, _) = call(&e, &mail_tips_request(&["bob@example.test"], "OutOfOfficeMessage")).await;
    let t = first(&d, "MailTips");
    assert_eq!(oof_message(t), Some("<div>later</div>"));
    assert!(t.t("OutOfOffice").and_then(|o| o.t("Duration")).and_then(|x| x.t_text("StartTime")).is_some_and(|s| s.ends_with('Z')));

    // Too many recipients, none, and an unknown tip name.
    let many: Vec<String> = (0..51).map(|i| format!("u{i}@example.test")).collect();
    let refs: Vec<&str> = many.iter().map(String::as_str).collect();
    let (d, text) = call(&e, &mail_tips_request(&refs, "All")).await;
    assert_eq!(codes(&d), ["ErrorInvalidArgument"]);
    assert!(text.contains("There are too many recipients."), "{text}");
    let (d, _) = call(&e, r#"<m:GetMailTips><m:SendingAs><t:EmailAddress>alice@example.test</t:EmailAddress></m:SendingAs><m:Recipients/><m:MailTipsRequested>All</m:MailTipsRequested></m:GetMailTips>"#).await;
    assert_eq!(codes(&d), ["ErrorInvalidArgument"]);
    let (st, text, _) = crate::tests::call_as(&e, "alice@example.test", &mail_tips_request(&["bob@example.test"], "Nonsense")).await;
    assert_eq!(st, axum::http::StatusCode::INTERNAL_SERVER_ERROR, "{text}");
    assert!(text.contains("ErrorSchemaValidation"), "{text}");
}

#[tokio::test]
async fn copy_folder_copies_items_and_subfolders() {
    let e = env().await;
    let a = account(&e, "alice@example.test").await;
    let st = &e.state.store;
    let inbox = st.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let projects = st.create_folder(a.id, inbox.id, "Projects", "IPF.Note").await.unwrap();
    let sub = st.create_folder(a.id, projects.id, "Old", "IPF.Note").await.unwrap();
    st.append_message(a.id, projects.id, &raw_msg("p1", "carol@remote.test"), Flags(0), &[], None).await.unwrap();
    st.append_message(a.id, sub.id, &raw_msg("o1", "carol@remote.test"), Flags(0), &[], None).await.unwrap();
    let archive = st.create_folder(a.id, inbox.id, "Archive", "IPF.Note").await.unwrap();
    let ids = id_ctx(&a);
    let enc = |f: &ex_store::Folder| ids::encode(&ids, Kind::Folder, f.id, &[]);
    let req = |to: &ex_store::Folder, f: &ex_store::Folder| {
        format!(r#"<m:CopyFolder><m:ToFolderId><t:FolderId Id="{}"/></m:ToFolderId><m:FolderIds><t:FolderId Id="{}"/></m:FolderIds></m:CopyFolder>"#, enc(to), enc(f))
    };
    let (d, text) = call(&e, &req(&archive, &projects)).await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
    assert!(text.contains("<m:CopyFolderResponseMessage ResponseClass=\"Success\">"), "{text}");
    let folders = st.folders(a.id).await.unwrap();
    let copy = folders.iter().find(|f| f.parent_id == Some(archive.id) && f.display_name == "Projects").expect("copied folder");
    assert_eq!(first(&d, "FolderId").attr("Id"), Some(enc(copy).as_str()));
    assert_eq!(st.items(a.id, copy.id).await.unwrap().len(), 1);
    let sub_copy = folders.iter().find(|f| f.parent_id == Some(copy.id) && f.display_name == "Old").expect("copied subfolder");
    assert_eq!(st.items(a.id, sub_copy.id).await.unwrap().len(), 1);
    // The original stays.
    assert_eq!(st.items(a.id, projects.id).await.unwrap().len(), 1);
    // A second copy collides with the first; a folder cannot go below itself.
    let (d, _) = call(&e, &req(&archive, &projects)).await;
    assert_eq!(codes(&d), ["ErrorMoveCopyFailed"]);
    let (d, _) = call(&e, &req(&sub, &projects)).await;
    assert_eq!(codes(&d), ["ErrorMoveCopyFailed"]);
}

#[tokio::test]
async fn mark_as_junk_moves_the_item_and_updates_the_lists() {
    let e = env().await;
    let a = account(&e, "alice@example.test").await;
    let st = &e.state.store;
    let inbox = st.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let junk = st.folder_by_role(a.id, FolderRole::JunkEmail).await.unwrap();
    let it = st.append_message(a.id, inbox.id, &raw_msg("spam", "spammer@remote.test"), Flags(0), &[], None).await.unwrap();
    let ids = id_ctx(&a);
    let req = |junk: bool, mv: bool, i: &ex_store::Item| {
        let id = ids::encode(&ids, Kind::Item, i.id, &[]);
        format!(r#"<m:MarkAsJunk IsJunk="{junk}" MoveItem="{mv}"><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:MarkAsJunk>"#)
    };
    let (d, text) = call(&e, &req(true, true, &it)).await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
    assert!(text.contains("<m:MarkAsJunkResponseMessage ResponseClass=\"Success\">"), "{text}");
    assert!(first(&d, "MovedItemId").attr("Id").is_some(), "{text}");
    assert_eq!(st.items(a.id, junk.id).await.unwrap().len(), 1);
    assert!(st.items(a.id, inbox.id).await.unwrap().is_empty());
    let cfg = st.get_config(a.id, "junk_email").await.unwrap().unwrap();
    assert_eq!(cfg["BlockedSendersAndDomains"], serde_json::json!(["spammer@remote.test"]));

    // Not junk: back to the Inbox, off the blocked list and on the trusted one.
    let moved = st.items(a.id, junk.id).await.unwrap().remove(0);
    let (d, text) = call(&e, &req(false, true, &moved)).await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
    assert_eq!(st.items(a.id, inbox.id).await.unwrap().len(), 1);
    let cfg = st.get_config(a.id, "junk_email").await.unwrap().unwrap();
    assert_eq!(cfg["BlockedSendersAndDomains"], serde_json::json!([]));
    assert_eq!(cfg["TrustedSendersAndDomains"], serde_json::json!(["spammer@remote.test"]));

    // MoveItem=false leaves the item where it is; a sender of the organization is not listed.
    let own = st.append_message(a.id, inbox.id, &raw_msg("internal", "bob@example.test"), Flags(0), &[], None).await.unwrap();
    let (d, text) = call(&e, &req(true, false, &own)).await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
    assert!(all(&d, "MovedItemId").is_empty());
    assert_eq!(st.items(a.id, inbox.id).await.unwrap().len(), 2);
    let cfg = st.get_config(a.id, "junk_email").await.unwrap().unwrap();
    assert_eq!(cfg["BlockedSendersAndDomains"], serde_json::json!([]));
}
