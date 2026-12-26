//! A disabled or removed mailbox can't be opened or found over EWS (analysis/124).

use super::*;
use ex_store::{Disconnect, Trustee, mailbox_rights};

const GET: &str = r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="inbox"><t:Mailbox><t:EmailAddress>bob@example.test</t:EmailAddress></t:Mailbox></t:DistinguishedFolderId></m:FolderIds></m:GetFolder>"#;

#[tokio::test]
async fn a_disconnected_mailbox_cannot_be_opened_or_found() {
    let e = env().await;
    let s = e.state.store.clone();
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let bob = s.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    s.grant_mailbox_rights(bob, Trustee::Account(alice), mailbox_rights::FULL_ACCESS, None).await.unwrap();
    let (d, text) = call(&e, GET).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");

    s.disconnect_mailbox(bob, Disconnect::Disable).await.unwrap();

    let (d, text) = call(&e, GET).await;
    assert_eq!(codes(&d), vec!["ErrorNonExistentMailbox"], "{text}");
    let (d, _) = call(&e, r#"<m:ResolveNames ReturnFullContactData="false" SearchScope="ActiveDirectory"><m:UnresolvedEntry>bob</m:UnresolvedEntry></m:ResolveNames>"#).await;
    assert_eq!(codes(&d), vec!["ErrorNameResolutionNoResults"]);
    let (st, ..) = send(&e, "POST", "/EWS/Exchange.asmx", Some(basic("bob@example.test", PW)), envelope(None, "<m:GetPasswordExpirationDate/>")).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}
