//! "Connect a mailbox" (`DisconnectedMailbox.ascx`, `ConnectMailboxWizard.aspx`) and the whole-mailbox Delete and Disable of
//! the recipient lists, through the real `/ecp` handler (analysis/117, analysis/124).

use super::walk_writes::{Env, answer, cmdlet_ok, env, get, ident, param};
use ex_store::{Flags, FolderRole};

async fn mail(e: &Env, address: &str) {
    let store = &e.state.store;
    let a = store.account_by_address(address).await.unwrap().unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
    store.append_message(a.id, inbox, b"Subject: kept\r\n\r\nx\r\n", Flags::default(), &[], None).await.unwrap();
}

/// The rows of the page's list.
async fn listed(e: &Env) -> Vec<serde_json::Value> {
    let body = format!("{{\"filter\":{},\"sort\":{{\"Direction\":0,\"PropertyName\":\"DisplayName\"}}}}", param(serde_json::json!({"SelectedView": "MAIL"})));
    let r = answer(e, "GetList", "schema=DisconnectedMailbox", &body).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    r["Output"].as_array().unwrap().clone()
}

fn row<'a>(rows: &'a [serde_json::Value], name: &str) -> &'a serde_json::Value {
    rows.iter().find(|r| r["DisplayName"] == name).unwrap_or_else(|| panic!("{name} in {rows:?}"))
}

/// The row's Connect command; `force` is the answer "connect with the user shown".
async fn try_connect(e: &Env, row: &serde_json::Value, force: bool) -> serde_json::Value {
    let mut p = serde_json::json!({"Database": row["Database"]});
    if force {
        p["ShouldContinue"] = true.into();
        p["LastErrorContext"] = serde_json::json!({"__type": "ShouldContinueContext:ECP", "CmdletsPrompted": ["Connect-Mailbox"]});
    }
    let body = format!("{{\"identities\":[{}],\"parameters\":{}}}", row["Identity"], param(p));
    answer(e, "MultiObjectExecute", "workflow=TryConnectMailbox&schema=DisconnectedMailbox", &body).await
}

/// The wizard's Finish.
async fn connect(e: &Env, row: &serde_json::Value, kind: &str, user: serde_json::Value) -> serde_json::Value {
    let props = param(serde_json::json!({"Database": row["Database"], "TargetMailboxType": kind, "UserID": user}));
    answer(e, "SetObject", "schema=ConnectMailboxWizard", &format!("{{\"identity\":{},\"properties\":{props}}}", row["Identity"])).await
}

async fn matched(e: &Env, row: &serde_json::Value) -> Vec<serde_json::Value> {
    let body = format!("{{\"filter\":{},\"sort\":null}}", param(serde_json::json!({"LegacyDN": row["LegacyDN"], "DisplayName": row["DisplayName"]})));
    let r = answer(e, "GetList", "schema=ConnectMailboxWizard&workflow=FindMatchedUser", &body).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    r["Output"].as_array().unwrap().clone()
}

fn error(r: &serde_json::Value) -> &str {
    r["ErrorRecords"][0]["Message"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn a_disabled_and_a_removed_mailbox_are_listed_and_connected() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["New-Mailbox", "-Name", "Team", "-Shared", "-PrimarySmtpAddress", "team@example.test"]).await;
    cmdlet_ok(&e, &["New-Mailbox", "-Name", "Carl", "-UserPrincipalName", "carl@example.test", "-Password", "secret"]).await;
    for who in ["bob@example.test", "team@example.test", "carl@example.test"] {
        mail(&e, who).await;
    }
    cmdlet_ok(&e, &["Disable-Mailbox", "bob@example.test"]).await;
    cmdlet_ok(&e, &["Disable-Mailbox", "team@example.test"]).await;
    cmdlet_ok(&e, &["Remove-Mailbox", "carl@example.test"]).await;

    for page in ["/ecp/UsersGroups/DisconnectedMailbox.slab?showhelp=false", "/ecp/UsersGroups/ConnectMailboxWizard.aspx?pwmcid=1&ReturnObjectType=1"] {
        let r = get(&e, page).await;
        assert_eq!(r.status.as_u16(), 200, "{page}: {}", r.body());
    }
    let rows = listed(&e).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    let (bob, team, carl) = (row(&rows, "Bob"), row(&rows, "Team"), row(&rows, "Carl"));

    // Connect on a removed mailbox finds no user; on a disabled one it asks first.
    let r = try_connect(&e, carl, false).await;
    assert!(error(&r).starts_with("Couldn't find any matching users."), "{r}");
    let r = try_connect(&e, bob, false).await;
    assert_eq!(error(&r), "Do you want to connect this mailbox to the user account \"example.test/Users/Bob\" and use the alias \"bob\"?", "{r}");
    assert_eq!(r["ErrorRecords"][0]["Type"], "Microsoft.Exchange.Management.ControlPanel.ShouldContinueException", "{r}");
    // A shared mailbox's account is disabled: the command of the list matches enabled ones only.
    assert!(error(&try_connect(&e, team, false).await).starts_with("Couldn't find any matching users."));

    // The wizard's suggestion: the mailbox's own user, a disabled one for a shared mailbox, none for a removed one.
    let m = matched(&e, team).await;
    assert_eq!((m.len(), &m[0]["RecipientTypeDetails"]), (1, &serde_json::json!("DisabledUser")), "{m:?}");
    assert!(matched(&e, carl).await.is_empty());
    let own = matched(&e, bob).await;
    assert_eq!(own[0]["RecipientTypeDetails"], "User", "{own:?}");

    let r = try_connect(&e, bob, true).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    let shown = cmdlet_ok(&e, &["Get-Mailbox", "bob@example.test"]).await;
    assert!(shown.to_ascii_lowercase().contains("bob"), "{shown}");

    let r = connect(&e, team, "UserMailbox", m[0]["UserID"].clone()).await;
    assert!(error(&r).contains("must be logon-enabled"), "{r}");
    let r = connect(&e, team, "SharedMailbox", m[0]["UserID"].clone()).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    let shown = cmdlet_ok(&e, &["Get-Mailbox", "team@example.test", "--fl", "RecipientTypeDetails"]).await;
    assert!(shown.contains("SharedMailbox"), "{shown}");

    // A removed mailbox goes to the address typed, here another than it had.
    let r = connect(&e, carl, "UserMailbox", serde_json::json!("alice@example.test")).await;
    assert!(error(&r).starts_with("This task expects mail-disabled recipients of type User."), "{r}");
    let r = connect(&e, carl, "UserMailbox", serde_json::json!("karl@example.test")).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    let shown = cmdlet_ok(&e, &["Get-Mailbox", "karl@example.test", "--fl", "DisplayName"]).await;
    assert!(shown.contains("Carl"), "{shown}");
    assert!(listed(&e).await.is_empty());
}

/// Delete and Disable of the recipient lists keep the mailbox: it leaves its list and is one of the page's.
#[tokio::test]
async fn delete_and_disable_of_the_lists_leave_a_disconnected_mailbox() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["New-Mailbox", "-Name", "ZZshared", "-Shared", "-PrimarySmtpAddress", "zzshared@example.test"]).await;
    cmdlet_ok(&e, &["New-Mailbox", "-Name", "ZZroom", "-Room", "-PrimarySmtpAddress", "zzroom@example.test"]).await;
    cmdlet_ok(&e, &["New-Mailbox", "-Name", "ZZuser", "-UserPrincipalName", "zzuser@example.test", "-Password", "secret"]).await;
    let cases = [
        ("MailboxService", "MultiObjectExecute", "workflow=RemoveMailboxOnPremise&", "zzuser@example.test", "ZZuser"),
        ("SharedMailboxService", "MultiObjectExecute", "workflow=DisableMailbox&", "zzshared@example.test", "ZZshared"),
        ("ResourceMailboxService", "RemoveObjects", "", "zzroom@example.test", "ZZroom"),
    ];
    for (schema, method, workflow, address, name) in cases {
        mail(&e, address).await;
        let list = async || answer(&e, "GetList", &format!("schema={schema}"), r#"{"filter":{"Parameters":{}},"sort":null}"#).await["Output"].to_string();
        assert!(list().await.contains(name), "{schema}: {name} listed");
        let body = format!("{{\"identities\":[{}],\"parameters\":null}}", ident(address));
        let r = answer(&e, method, &format!("{workflow}schema={schema}"), &body).await;
        assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{schema}: {r}");
        assert!(!list().await.contains(name), "{schema}: {name} gone");
    }
    let rows = listed(&e).await;
    for name in ["ZZuser", "ZZshared", "ZZroom"] {
        row(&rows, name);
    }
}

/// A connector that nothing stamped has the server's date, not 1970 (the details pane's "Last modified").
#[tokio::test]
async fn a_connector_without_a_stored_date_shows_the_servers() {
    let Some(e) = env().await else { return };
    let shown = cmdlet_ok(&e, &["Get-ReceiveConnector", "--fl", "WhenChanged"]).await;
    assert!(shown.contains("/20") && !shown.contains("/1969") && !shown.contains("/1970"), "{shown}");
}
