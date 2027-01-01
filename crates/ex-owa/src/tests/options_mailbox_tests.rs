//! The options commands Exchange serves through ECP: `GetMailboxByIdentity`, `SetMailbox`, `SetUser`, `GetMailboxPermission`
//! and `GetCASMailbox2`, through `service.svc`.

use super::*;

fn hdr() -> Value {
    json!({"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "V2016_06_15"})
}

fn ident(raw: &str) -> Value {
    json!({"__type": "Identity:#Exchange", "RawIdentity": raw})
}

fn set_mailbox(mailbox: Value) -> Value {
    json!({"__type": "SetMailboxRequest:#Exchange", "Header": hdr(), "Mailbox": mailbox})
}

fn set_user(user: Value) -> Value {
    json!({"__type": "SetUserRequest:#Exchange", "Header": hdr(), "User": user})
}

async fn alice(e: &Env) -> (String, String) {
    let a = logon(e, "alice@example.test", PW, "4").await;
    get_canary(e, &a).await
}

fn guid(addr: &str) -> String {
    ex_core::ids::mailbox_guid(addr).to_string()
}

#[tokio::test]
async fn forwarding_is_read_and_set_on_the_own_mailbox_only() {
    let e = env().await;
    let (a, ac) = alice(&e).await;
    let get = |raw: &str| json!({"__type": "IdentityRequest:#Exchange", "Header": hdr(), "Identity": ident(raw)});
    // The options page names the mailbox by its GUID (SessionSettings.MailboxGuid).
    let v = service(&e, &a, &ac, "GetMailboxByIdentity", &get(&guid("alice@example.test"))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    assert_eq!(
        v["MailboxOptions"],
        json!({"AddressString": null, "DeliverToMailboxAndForward": false, "Identity": {"DisplayName": "Alice", "RawIdentity": "example.test/Users/Alice"}, "NewPassword": null, "OldPassword": null})
    );
    // Another mailbox is outside the user's scope: not found.
    let v = service(&e, &a, &ac, "GetMailboxByIdentity", &get("bob@example.test")).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone()), (json!(false), json!(2)), "{v}");
    assert_eq!(v["ErrorMessage"], "The operation couldn't be performed because object 'bob@example.test' couldn't be found on 'mail.example.test'.");
    // `Identity` is a required member.
    let r = service(&e, &a, &ac, "GetMailboxByIdentity", &json!({"Header": hdr()})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);

    // Forwarding with a copy kept in the mailbox.
    let set = set_mailbox(json!({"Identity": ident(&guid("alice@example.test")), "AddressString": "fwd@other.test", "DeliverToMailboxAndForward": true}));
    let v = service(&e, &a, &ac, "SetMailbox", &set).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let v = service(&e, &a, &ac, "GetMailboxByIdentity", &get(&guid("alice@example.test"))).await.json();
    assert_eq!((v["MailboxOptions"]["AddressString"].clone(), v["MailboxOptions"]["DeliverToMailboxAndForward"].clone()), (json!("fwd@other.test"), json!(true)));
    // Get-Mailbox shows the same (a ProxyAddress).
    let env = shell_env(&e);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let args: Vec<String> = ["Get-Mailbox", "alice", "--fl", "ForwardingSmtpAddress,DeliverToMailboxAndForward"].map(String::from).to_vec();
    ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await.unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("smtp:fwd@other.test") && out.contains("True"), "{out}");
    // An invalid address is the cmdlet's error; an empty one clears the forwarding.
    let v = service(&e, &a, &ac, "SetMailbox", &set_mailbox(json!({"AddressString": "not an address"}))).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone()), (json!(false), json!(2)), "{v}");
    let v = service(&e, &a, &ac, "SetMailbox", &set_mailbox(json!({"AddressString": ""}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let v = service(&e, &a, &ac, "GetMailboxByIdentity", &get(&guid("alice@example.test"))).await.json();
    assert_eq!(v["MailboxOptions"]["AddressString"], Value::Null);
    // Another mailbox cannot be changed.
    let v = service(&e, &a, &ac, "SetMailbox", &set_mailbox(json!({"Identity": ident("bob@example.test"), "AddressString": "x@other.test"}))).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone()), (json!(false), json!(2)), "{v}");
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let m = ex_directory::shell::own_mailbox(&e.state.store, &env, bob.id, None).await.unwrap();
    assert_eq!(m.forwarding_smtp_address, None);
    // `Mailbox` is required.
    let r = service(&e, &a, &ac, "SetMailbox", &json!({"Header": hdr()})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}

fn shell_env(e: &Env) -> ex_directory::shell::Env {
    let c = &e.state.config;
    ex_directory::shell::Env {
        hostname: c.hostname.clone(),
        domains: c.domains.clone(),
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: c.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    }
}

async fn alice_id(e: &Env) -> i64 {
    e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap().id
}

#[tokio::test]
async fn the_owner_changes_his_password_with_the_old_one() {
    let e = env().await;
    let (a, ac) = alice(&e).await;
    let id = alice_id(&e).await;
    let pw = |p: &str| {
        let store = e.state.store.clone();
        let p = p.to_owned();
        async move { ex_auth::verify_password(&p, &store.account(id).await.unwrap().password_hash.unwrap()) }
    };
    let v = service(&e, &a, &ac, "SetMailbox", &set_mailbox(json!({"NewPassword": "n3w-Secret"}))).await.json();
    assert_eq!((v["ErrorCode"].clone(), v["ErrorMessage"].clone()), (json!(2), json!("In order to change a password both the OldPassword and NewPassword parameters are required.")), "{v}");
    let v = service(&e, &a, &ac, "SetMailbox", &set_mailbox(json!({"OldPassword": "wrong", "NewPassword": "n3w-Secret"}))).await.json();
    assert_eq!(
        (v["ErrorCode"].clone(), v["ErrorMessage"].clone()),
        (json!(2), json!("The old password isn't correct. Please retype it. You have to type letters in passwords using the correct case.")),
        "{v}"
    );
    assert!(pw(PW).await);
    let v = service(&e, &a, &ac, "SetMailbox", &set_mailbox(json!({"Identity": ident(&guid("alice@example.test")), "OldPassword": PW, "NewPassword": "n3w-Secret"}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    assert!(pw("n3w-Secret").await && !pw(PW).await);
    // The forms session carries the old credentials (FBA): the user signs in again with the new password.
    assert_eq!(service(&e, &a, &ac, "GetCASMailbox", &json!({})).await.status.as_u16(), 440);
    let a = logon(&e, "alice@example.test", "n3w-Secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    // A blank password the client marks as changed reaches the SecureString parameter as a string: a fault.
    let r = service(&e, &a, &ac, "SetMailbox", &set_mailbox(json!({"OldPassword": "", "NewPassword": ""}))).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
    // Null members are not a password change.
    let v = service(&e, &a, &ac, "SetMailbox", &set_mailbox(json!({"OldPassword": null, "NewPassword": null}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
}

#[tokio::test]
async fn set_user_writes_the_contact_information_of_my_account() {
    let e = env().await;
    let (a, ac) = alice(&e).await;
    let v = service(&e, &a, &ac, "SetUser", &set_user(json!({"City": "Berlin", "Phone": "+49 30 1234", "CountryOrRegion": "DE", "StreetAddress": "Main St 1"}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let info = service(&e, &a, &ac, "GetAccountInformation", &json!({"__type": "GetAccountInformationRequest:#Exchange", "Header": hdr()})).await.json();
    let i = &info["AccountInfo"];
    assert_eq!((i["City"].clone(), i["Phone"].clone(), i["CountryOrRegion"].clone(), i["StreetAddress"].clone()), (json!("Berlin"), json!("+49 30 1234"), json!("DE"), json!("Main St 1")));
    assert_eq!(i["Fax"], "");
    // The friendly name is accepted (CountryInfo.Parse); an empty value clears a property.
    let v = service(&e, &a, &ac, "SetUser", &set_user(json!({"CountryOrRegion": "Germany", "City": ""}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let i = service(&e, &a, &ac, "GetAccountInformation", &json!({"Header": hdr()})).await.json()["AccountInfo"].clone();
    assert_eq!((i["City"].clone(), i["CountryOrRegion"].clone()), (json!(""), json!("DE")));
    // The name is not the user's to change under the default role assignment policy: nothing is written.
    let v = service(&e, &a, &ac, "SetUser", &set_user(json!({"DisplayName": "Mallory", "City": "Paris"}))).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone(), v["ErrorMessage"].clone()), (json!(false), json!(3), json!("Insufficient permissions.")), "{v}");
    let i = service(&e, &a, &ac, "GetAccountInformation", &json!({"Header": hdr()})).await.json()["AccountInfo"].clone();
    assert_eq!((i["DisplayName"].clone(), i["City"].clone()), (json!("Alice"), json!("")));
    // An unknown country is thrown while the parameters are built: a fault.
    let r = service(&e, &a, &ac, "SetUser", &set_user(json!({"CountryOrRegion": "Atlantis"}))).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
    assert!(r.body.contains("does not represent a country/region"), "{}", r.body);
    // The schema's length limits.
    let v = service(&e, &a, &ac, "SetUser", &set_user(json!({"PostalCode": "1".repeat(41)}))).await.json();
    assert_eq!(
        (v["ErrorCode"].clone(), v["ErrorMessage"].clone()),
        (json!(2), json!("The property is too long. The maximum length is 40 and the length of the value provided is 41.")),
        "{v}"
    );
    let r = service(&e, &a, &ac, "SetUser", &json!({"Header": hdr()})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}

#[tokio::test]
async fn mailbox_permission_lists_the_rights_of_the_user() {
    let e = env().await;
    let (a, ac) = alice(&e).await;
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    e.state.store.grant_mailbox_rights(alice_id(&e).await, ex_store::Trustee::Account(bob.id), ex_store::mailbox_rights::FULL_ACCESS, None).await.unwrap();
    let req = |user: Value| json!({"__type": "GetMailboxPermissionRequest:#Exchange", "Header": hdr(), "User": user});
    let v = service(&e, &a, &ac, "GetMailboxPermission", &req(json!("bob@example.test"))).await.json();
    assert_eq!(v, json!({"Permission": {"AccessRights": ["FullAccess"], "RecipientTypeDetails": 1}}));
    // The user himself (only NT AUTHORITY\SELF holds rights on his mailbox) and an unknown user: no rights.
    for user in [Value::Null, json!("alice@example.test"), json!("nobody@example.test")] {
        let v = service(&e, &a, &ac, "GetMailboxPermission", &req(user)).await.json();
        assert_eq!(v["Permission"]["AccessRights"], json!([]), "{v}");
    }
}

#[tokio::test]
async fn cas_mailbox2_is_get_cas_mailbox_with_options() {
    let e = env().await;
    let (a, ac) = alice(&e).await;
    let one = service(&e, &a, &ac, "GetCASMailbox", &json!({})).await.json();
    let two = service(&e, &a, &ac, "GetCASMailbox2", &json!({"__type": "GetCASMailboxRequest:#Exchange", "Header": hdr(), "Options": {"ActiveSyncDebugLogging": false}})).await.json();
    assert_eq!(one, two);
    let r = service(&e, &a, &ac, "GetCASMailbox2", &json!({"Header": hdr()})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}
