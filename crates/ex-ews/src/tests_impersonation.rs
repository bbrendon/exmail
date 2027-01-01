//! `ExchangeImpersonation` through SOAP with the role assignments the cmdlets create

use crate::tests::{Env, all, codes, env, envelope, first, send, subjects};
use crate::xml::{self, Node};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::{AccountKind, Flags, FolderRole, Member, NewGroup, Source, Trustee, mailbox_rights};

const HOST: &str = "mail.example.test";

struct World {
    e: Env,
    cw: ex_store::Account,
    alice: ex_store::Account,
    bob: ex_store::Account,
    carol: ex_store::Account,
}

async fn world() -> World {
    let e = env().await;
    let st = &e.state.store;
    let hash = ex_auth::hash_password("secret");
    let cw = st.create_account("cwsync@example.test", "CW Sync", Some(&hash)).await.unwrap();
    let carol = st.create_account("carol@example.test", "Carol", Some(&hash)).await.unwrap();
    let alice = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    let bob = st.account_by_address("bob@example.test").await.unwrap().unwrap();
    World { e, cw, alice, bob, carol }
}

/// Splits on spaces; a double-quoted part is one argument, single quotes are kept.
fn split_args(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut q, mut any) = (Vec::new(), String::new(), false, false);
    for c in s.chars() {
        match c {
            '"' => {
                q = !q;
                any = true;
            }
            ' ' if !q => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Runs a cmdlet against the world's store.
async fn cmd(w: &World, line: &str) -> Result<String, String> {
    let dir = w.e.state.config.data_dir.clone();
    let env = ex_directory::shell::Env {
        hostname: HOST.into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: dir,
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args = split_args(line);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    match ex_directory::shell::run(&w.e.state.store, &env, &args, &mut out, &mut err).await {
        Ok(()) => Ok(String::from_utf8_lossy(&out).into_owned()),
        Err(e) => Err(e.0),
    }
}

async fn grant_cw(w: &World) {
    cmd(w, "New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@example.test").await.unwrap();
}

fn imp(sid_xml: &str) -> String {
    format!(r#"<t:ExchangeImpersonation><t:ConnectingSID>{sid_xml}</t:ConnectingSID></t:ExchangeImpersonation>"#)
}

fn primary(a: &str) -> String {
    imp(&format!("<t:PrimarySmtpAddress>{a}</t:PrimarySmtpAddress>"))
}

/// POST as `user` with an extra SOAP header; the answer is the parsed document.
async fn call_imp(w: &World, user: &str, header: &str, body: &str) -> Node {
    let env_text = envelope(Some("Exchange2013_SP1"), body).replace("</s:Header>", &format!("{header}</s:Header>"));
    let auth = format!("Basic {}", B64.encode(format!("{user}:secret")));
    let (_, _, text) = send(&w.e, "POST", "/EWS/Exchange.asmx", Some(auth), env_text).await;
    xml::parse(text.as_bytes()).unwrap_or_else(|er| panic!("bad response xml: {er}\n{text}"))
}

/// The ResponseCode of a response (a fault carries it in `detail`).
fn code(d: &Node) -> String {
    if let Some(f) = all(d, "detail").first() {
        return first(f, "ResponseCode").trimmed().to_owned();
    }
    codes(d).into_iter().next().unwrap_or_default()
}

const FIND_INBOX: &str = r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#;

fn find_in(addr: &str) -> String {
    format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"><t:Mailbox><t:EmailAddress>{addr}</t:EmailAddress></t:Mailbox></t:DistinguishedFolderId></m:ParentFolderIds></m:FindItem>"#)
}

async fn put(w: &World, account: i64, subject: &str) -> ex_store::Item {
    let f = w.e.state.store.folder_by_role(account, FolderRole::Inbox).await.unwrap();
    let raw = format!("From: x@elsewhere.test\r\nTo: y@example.test\r\nSubject: {subject}\r\nMessage-ID: <{subject}@x>\r\n\r\nbody\r\n");
    w.e.state.store.append_message(account, f.id, raw.as_bytes(), Flags(0), &[], None).await.unwrap()
}

#[tokio::test]
async fn the_request_runs_as_the_target_without_any_mailbox_right() {
    let w = world().await;
    grant_cw(&w).await;
    let m = put(&w, w.bob.id, "Bob's mail").await;
    put(&w, w.carol.id, "Carol's mail").await;
    let h = primary("bob@example.test");

    let d = call_imp(&w, "cwsync@example.test", &h, FIND_INBOX).await;
    assert_eq!(code(&d), "NoError", "{d:?}");
    assert_eq!(subjects(&d), vec!["Bob's mail"]);

    // GetItem by the target's item id.
    let id = crate::ids::encode_item(&crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("bob@example.test"), address: "bob@example.test".into(), smtp_based: false }, m.id);
    let d = call_imp(&w, "cwsync@example.test", &h, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(code(&d), "NoError", "{d:?}");

    // CreateItem lands in the target's mailbox, not in cwsync's.
    let create = r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="drafts"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>Made by CW</t:Subject></t:Message></m:Items></m:CreateItem>"#;
    let d = call_imp(&w, "cwsync@example.test", &h, create).await;
    assert_eq!(code(&d), "NoError", "{d:?}");
    let st = &w.e.state.store;
    let bob_drafts = st.folder_by_role(w.bob.id, FolderRole::Drafts).await.unwrap();
    assert_eq!(st.items(w.bob.id, bob_drafts.id).await.unwrap().len(), 1);
    let cw_drafts = st.folder_by_role(w.cw.id, FolderRole::Drafts).await.unwrap();
    assert!(st.items(w.cw.id, cw_drafts.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn impersonation_gives_no_access_to_a_third_mailbox_and_the_caller_alone_sees_nothing() {
    let w = world().await;
    grant_cw(&w).await;
    put(&w, w.bob.id, "Bob's mail").await;
    put(&w, w.carol.id, "Carol's mail").await;
    // Without the header cwsync cannot read bob, ...
    let d = call_imp(&w, "cwsync@example.test", "", &find_in("bob@example.test")).await;
    assert_eq!(code(&d), "ErrorAccessDenied", "{d:?}");
    // ... with FullAccess on carol it reads carol, but while impersonating bob it is bob, and bob has no right on carol.
    w.e.state.store.grant_mailbox_rights(w.carol.id, Trustee::Account(w.cw.id), mailbox_rights::FULL_ACCESS, None).await.unwrap();
    let d = call_imp(&w, "cwsync@example.test", "", &find_in("carol@example.test")).await;
    assert_eq!(subjects(&d), vec!["Carol's mail"], "{d:?}");
    let d = call_imp(&w, "cwsync@example.test", &primary("bob@example.test"), &find_in("carol@example.test")).await;
    assert_eq!(code(&d), "ErrorAccessDenied", "{d:?}");
}

#[tokio::test]
async fn no_role_means_denied() {
    let w = world().await;
    for sid in [primary("bob@example.test"), imp("<t:SmtpAddress>bob@example.test</t:SmtpAddress>")] {
        let d = call_imp(&w, "cwsync@example.test", &sid, FIND_INBOX).await;
        assert_eq!(code(&d), "ErrorImpersonateUserDenied", "{d:?}");
    }
}

#[tokio::test]
async fn a_delegating_assignment_gives_no_right_and_removing_the_assignment_denies() {
    let w = world().await;
    let h = primary("bob@example.test");
    cmd(&w, "New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@example.test -Delegating").await.unwrap();
    let d = call_imp(&w, "cwsync@example.test", &h, FIND_INBOX).await;
    assert_eq!(code(&d), "ErrorImpersonateUserDenied", "{d:?}");
    // The same principal passes with a Regular assignment, and is denied again once it is removed.
    let out = cmd(&w, "New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@example.test").await.unwrap();
    assert!(out.contains("ApplicationImpersonation-CW Sync "), "{out}");
    let list = cmd(&w, "Get-ManagementRoleAssignment").await.unwrap();
    assert!(list.contains("ApplicationImpersonation-CW Sync-Delegating"), "{list}");
    let d = call_imp(&w, "cwsync@example.test", &h, FIND_INBOX).await;
    assert_eq!(code(&d), "NoError", "{d:?}");
    cmd(&w, "Remove-ManagementRoleAssignment \"ApplicationImpersonation-CW Sync\"").await.unwrap();
    // Only the delegating one is left.
    let d = call_imp(&w, "cwsync@example.test", &h, FIND_INBOX).await;
    assert_eq!(code(&d), "ErrorImpersonateUserDenied", "{d:?}");
}

#[tokio::test]
async fn a_group_assignment_follows_the_membership() {
    let w = world().await;
    let st = &w.e.state.store;
    let new = |name: &str, security: bool| NewGroup { name: name.into(), address: None, display_name: name.into(), filter: None, include_kinds: None, room_list: false, source: Source::Local, ad_dn: None, security, ..Default::default() };
    let sec = st.create_group(new("integrations", true)).await.unwrap();
    let dist = st.create_group(new("plain", false)).await.unwrap();
    // A distribution group cannot be an assignee.
    let e = cmd(&w, "New-ManagementRoleAssignment -Role ApplicationImpersonation -SecurityGroup plain").await.unwrap_err();
    assert!(e.contains("Couldn't find a security group"), "{e}");
    cmd(&w, "New-ManagementRoleAssignment -Role ApplicationImpersonation -SecurityGroup integrations").await.unwrap();
    let h = primary("bob@example.test");
    let d = call_imp(&w, "cwsync@example.test", &h, FIND_INBOX).await;
    assert_eq!(code(&d), "ErrorImpersonateUserDenied", "{d:?}");
    tokio::time::sleep(std::time::Duration::from_millis(2300)).await;
    st.add_group_member(sec.id, Member::Account(w.cw.id), Source::Local).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(2300)).await;
    let d = call_imp(&w, "cwsync@example.test", &h, FIND_INBOX).await;
    assert_eq!(code(&d), "NoError", "{d:?}");
    // Removed from the group: denied on the next request. A distribution group nested into the security group gives nothing.
    st.remove_group_member(sec.id, Member::Account(w.cw.id)).await.unwrap();
    st.add_group_member(dist.id, Member::Account(w.cw.id), Source::Local).await.unwrap();
    st.add_group_member(sec.id, Member::Group(dist.id), Source::Local).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(2300)).await;
    let d = call_imp(&w, "cwsync@example.test", &h, FIND_INBOX).await;
    assert_eq!(code(&d), "ErrorImpersonateUserDenied", "{d:?}");
}

#[tokio::test]
async fn custom_and_exclusive_scopes_limit_the_targets() {
    let w = world().await;
    cmd(&w, "New-ManagementScope -Name OnlyBob -RecipientRestrictionFilter \"Alias -eq 'bob'\"").await.unwrap();
    cmd(&w, "New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@example.test -CustomRecipientWriteScope OnlyBob").await.unwrap();
    let d = call_imp(&w, "cwsync@example.test", &primary("bob@example.test"), FIND_INBOX).await;
    assert_eq!(code(&d), "NoError", "{d:?}");
    let d = call_imp(&w, "cwsync@example.test", &primary("alice@example.test"), FIND_INBOX).await;
    assert_eq!(code(&d), "ErrorImpersonateUserDenied", "{d:?}");

    // An exclusive scope holding bob: only an exclusive assignment can reach him now; the custom one is ignored.
    cmd(&w, "New-ManagementScope -Name VIP -Exclusive -RecipientRestrictionFilter \"Alias -eq 'bob'\"").await.unwrap();
    let d = call_imp(&w, "cwsync@example.test", &primary("bob@example.test"), FIND_INBOX).await;
    assert_eq!(code(&d), "ErrorImpersonateUserDenied", "{d:?}");
    cmd(&w, "New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@example.test -ExclusiveRecipientWriteScope VIP").await.unwrap();
    let d = call_imp(&w, "cwsync@example.test", &primary("bob@example.test"), FIND_INBOX).await;
    assert_eq!(code(&d), "NoError", "{d:?}");
    // The exclusive assignment reaches nobody outside its scope.
    let d = call_imp(&w, "cwsync@example.test", &primary("alice@example.test"), FIND_INBOX).await;
    assert_eq!(code(&d), "ErrorImpersonateUserDenied", "{d:?}");
}

#[tokio::test]
async fn a_scope_that_cannot_be_read_grants_nothing() {
    let w = world().await;
    cmd(&w, "New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@example.test").await.unwrap();
    w.e.state.store.set_dir_meta("rbac_role_assignments", Some("not json")).await.unwrap();
    let d = call_imp(&w, "cwsync@example.test", &primary("bob@example.test"), FIND_INBOX).await;
    assert_eq!(code(&d), "ErrorImpersonateUserDenied", "{d:?}");
}

#[tokio::test]
async fn every_connecting_sid_form_and_the_fault_order() {
    let w = world().await;
    grant_cw(&w).await;
    let st = &w.e.state.store;
    let ok = |d: &Node| code(d) == "NoError";
    let go = |h: String| {
        let w = &w;
        async move { call_imp(w, "cwsync@example.test", &h, FIND_INBOX).await }
    };
    // An alias: SmtpAddress accepts it, PrimarySmtpAddress names the primary one in the fault.
    cmd(&w, "Set-Mailbox bob@example.test -EmailAddresses @{Add='smtp:robert@example.test'}").await.unwrap();
    assert!(ok(&go(imp("<t:SmtpAddress>robert@example.test</t:SmtpAddress>")).await));
    let d = go(primary("robert@example.test")).await;
    assert_eq!(code(&d), "ErrorNonPrimarySmtpAddress", "{d:?}");
    assert_eq!(first(&d, "Value").trimmed(), "bob@example.test");
    // UPN (the primary address when none is set), and SID.
    assert!(ok(&go(imp("<t:PrincipalName>bob@example.test</t:PrincipalName>")).await));
    let sid = ex_http::backend_cookie::sid(HOST, w.bob.id);
    assert!(ok(&go(imp(&format!("<t:SID>{sid}</t:SID>"))).await));
    // The first non-empty form wins: UPN before SID before PrimarySmtpAddress before SmtpAddress.
    let both = imp("<t:PrincipalName>bob@example.test</t:PrincipalName><t:SID>S-1-5-21-1-2-3-9999</t:SID><t:PrimarySmtpAddress>nobody@example.test</t:PrimarySmtpAddress>");
    assert!(ok(&go(both).await));
    // Failures by form.
    assert_eq!(code(&go(imp("<t:SID>S-1-5-21-1-2-3-9999</t:SID>")).await), "ErrorInvalidUserSid");
    assert_eq!(code(&go(imp("<t:SID>not-a-sid</t:SID>")).await), "ErrorInvalidUserSid");
    assert_eq!(code(&go(imp("<t:PrincipalName>nobody@example.test</t:PrincipalName>")).await), "ErrorInvalidUserPrincipalName");
    assert_eq!(code(&go(imp("<t:PrincipalName>nobody</t:PrincipalName>")).await), "ErrorInvalidUserPrincipalName");
    assert_eq!(code(&go(primary("nobody@example.test")).await), "ErrorNonExistentMailbox");
    assert_eq!(code(&go(primary("not an address")).await), "ErrorNonExistentMailbox");
    assert_eq!(code(&go(imp("")).await), "ErrorInvalidExchangeImpersonationHeaderData");
    assert_eq!(code(&go("<t:ExchangeImpersonation/>".into()).await), "ErrorInvalidExchangeImpersonationHeaderData");
    // Lookup failures come before the rights check: a caller without the role learns the mailbox does not exist ...
    let d = call_imp(&w, "alice@example.test", &primary("nobody@example.test"), FIND_INBOX).await;
    assert_eq!(code(&d), "ErrorNonExistentMailbox");
    // ... and the non-primary check before it too, the rights check last.
    let d = call_imp(&w, "alice@example.test", &primary("robert@example.test"), FIND_INBOX).await;
    assert_eq!(code(&d), "ErrorNonPrimarySmtpAddress");
    let d = call_imp(&w, "alice@example.test", &primary("bob@example.test"), FIND_INBOX).await;
    assert_eq!(code(&d), "ErrorImpersonateUserDenied");
    // A public-folder mailbox and groups have no mailbox to impersonate.
    st.create_account_kind("pub@example.test", "Pub", AccountKind::Public, None).await.ok();
    assert_eq!(code(&go(primary("pub@example.test")).await), "ErrorNonExistentMailbox");
}

#[tokio::test]
async fn an_ad_synced_account_is_found_by_its_real_object_sid() {
    let w = world().await;
    grant_cw(&w).await;
    let go = |h: String| {
        let w = &w;
        async move { call_imp(w, "cwsync@example.test", &h, FIND_INBOX).await }
    };
    let derived = ex_http::backend_cookie::sid(HOST, w.bob.id);
    let real = "S-1-5-21-111-222-333-1105";
    w.e.state.store.set_attr(w.bob.id, ex_store::attrs::OBJECT_SID, real, ex_store::Source::Ad).await.unwrap();
    assert_eq!(code(&go(imp(&format!("<t:SID>{real}</t:SID>"))).await), "NoError");
    // The derived SID belongs to local accounts only.
    assert_eq!(code(&go(imp(&format!("<t:SID>{derived}</t:SID>"))).await), "ErrorInvalidUserSid");
}

#[tokio::test]
async fn impersonating_oneself_needs_the_role_too() {
    let w = world().await;
    put(&w, w.alice.id, "Alice's mail").await;
    for h in [primary("alice@example.test"), imp("<t:PrincipalName>alice@example.test</t:PrincipalName>")] {
        let d = call_imp(&w, "alice@example.test", &h, FIND_INBOX).await;
        assert_eq!(code(&d), "ErrorImpersonateUserDenied", "{d:?}");
    }
    // with the role it is a request like any other
    cmd(&w, "New-ManagementRoleAssignment -Role ApplicationImpersonation -User alice@example.test").await.unwrap();
    let d = call_imp(&w, "alice@example.test", &primary("alice@example.test"), FIND_INBOX).await;
    assert_eq!(subjects(&d), vec!["Alice's mail"], "{d:?}");
}

// A mailbox with EWS disabled cannot get in by naming itself in the header.
#[tokio::test]
async fn a_mailbox_with_ews_disabled_cannot_impersonate_itself() {
    let w = world().await;
    cmd(&w, "Set-CASMailbox alice@example.test -EwsEnabled $false").await.unwrap();
    let d = call_imp(&w, "alice@example.test", &primary("alice@example.test"), FIND_INBOX).await;
    assert_eq!(code(&d), "ErrorImpersonateUserDenied", "{d:?}");
}
