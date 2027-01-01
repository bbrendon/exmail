//! Modern public folders through EWS as the EWS Managed API (the CRM) uses them: `publicfoldersroot`, FindFolder with a
//! DisplayName restriction, contacts in a public folder, with and without `ExchangeImpersonation`, access denied without rights

use crate::tests::{Env, all, call_as, codes, env, envelope, first, send};
use crate::xml::{self, Node};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::{Trustee, folder_rights as fr};

const HOST: &str = "mail.example.test";

async fn cmd(e: &Env, line: &str) -> Result<String, String> {
    let env = ex_directory::shell::Env {
        hostname: HOST.into(),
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
    match ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await {
        Ok(()) => Ok(String::from_utf8_lossy(&out).into_owned()),
        Err(x) => Err(x.0),
    }
}

async fn world() -> Env {
    let e = env().await;
    let hash = ex_auth::hash_password("secret");
    for (a, n) in [("cwsync@example.test", "CW Sync"), ("carol@example.test", "Carol")] {
        e.state.store.create_account(a, n, Some(&hash)).await.unwrap();
    }
    e
}

/// What the EWS Managed API sends for `Folder.Bind` of the public folders root's children by name.
fn find_folder(name: &str) -> String {
    format!(
        r#"<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:Restriction><t:IsEqualTo><t:FieldURI FieldURI="folder:DisplayName"/><t:FieldURIOrConstant><t:Constant Value="{name}"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction><m:ParentFolderIds><t:DistinguishedFolderId Id="publicfoldersroot"/></m:ParentFolderIds></m:FindFolder>"#
    )
}

fn folder_id_of(d: &Node) -> String {
    first(d, "FolderId").attr("Id").unwrap().to_owned()
}

fn create_contact(folder: &str, name: &str) -> String {
    format!(
        r#"<m:CreateItem><m:SavedItemFolderId><t:FolderId Id="{folder}"/></m:SavedItemFolderId><m:Items><t:Contact><t:ItemClass>IPM.Contact</t:ItemClass><t:Subject>{name}</t:Subject><t:GivenName>{name}</t:GivenName><t:CompanyName>Acme</t:CompanyName></t:Contact></m:Items></m:CreateItem>"#
    )
}

fn find_items(folder: &str) -> String {
    format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:FolderId Id="{folder}"/></m:ParentFolderIds></m:FindItem>"#)
}

async fn call_imp(e: &Env, user: &str, imp: Option<&str>, body: &str) -> Node {
    let header = imp.map(|a| format!(r#"<t:ExchangeImpersonation><t:ConnectingSID><t:PrimarySmtpAddress>{a}</t:PrimarySmtpAddress></t:ConnectingSID></t:ExchangeImpersonation>"#)).unwrap_or_default();
    let env_text = envelope(Some("Exchange2013_SP1"), body).replace("</s:Header>", &format!("{header}</s:Header>"));
    let auth = format!("Basic {}", B64.encode(format!("{user}:secret")));
    let (_, _, text) = send(e, "POST", "/EWS/Exchange.asmx", Some(auth), env_text).await;
    xml::parse(text.as_bytes()).unwrap_or_else(|er| panic!("bad response xml: {er}\n{text}"))
}

#[tokio::test]
async fn public_folders_for_connectwise() {
    let e = world().await;
    // No public folder mailbox: the lab answer.
    let (_, _, d) = call_as(&e, "cwsync@example.test", &find_folder("CRM_Contacts")).await;
    assert_eq!(codes(&d), vec!["ErrorNoPublicFolderReplicaAvailable"]);

    cmd(&e, "New-Mailbox -PublicFolder -Name pub1").await.unwrap();
    cmd(&e, "New-PublicFolder -Name CRM_Contacts").await.unwrap();
    cmd(&e, "New-PublicFolder -Name Secret").await.unwrap();
    let st = &e.state.store;
    let cw = st.account_by_address("cwsync@example.test").await.unwrap().unwrap();
    let tree = st.public_root().await.unwrap();
    let folders = st.folders(st.public_account_id().await.unwrap().unwrap()).await.unwrap();
    let by = |n: &str| folders.iter().find(|f| f.display_name == n && f.parent_id == Some(tree.id)).unwrap().id;
    // The cmdlets and the store agree: cwsync is Owner of CRM_Contacts, Secret is closed to everybody else.
    cmd(&e, "Add-PublicFolderClientPermission -Identity \\CRM_Contacts -User cwsync@example.test -AccessRights Owner").await.unwrap();
    st.set_folder_ace(by("CRM_Contacts"), Trustee::Default, fr::ROLE_NONE).await.unwrap();
    st.set_folder_ace(by("Secret"), Trustee::Default, fr::ROLE_NONE).await.unwrap();
    assert!(st.folder_acl(by("CRM_Contacts")).await.unwrap().iter().any(|a| a.trustee == Trustee::Account(cw.id) && a.rights == fr::ROLE_OWNER));

    // FindFolder below publicfoldersroot with the DisplayName restriction.
    let (_, text, d) = call_as(&e, "cwsync@example.test", &find_folder("CRM_Contacts")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert_eq!(first(&d, "DisplayName").trimmed(), "CRM_Contacts");
    let fid = folder_id_of(&d);
    // Public folder ids: IdStorageType.PublicFolder, no moniker.
    assert_eq!(&B64.decode(&fid).unwrap()[..2], &[0, 1]);
    // Without a right on the root's children nothing is listed.
    let (_, _, d) = call_as(&e, "cwsync@example.test", &find_folder("Secret")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    // Role None still has FolderVisible: the folder is listed, its content is closed.
    assert_eq!(all(&d, "Folder").len(), 1);
    let secret = folder_id_of(&d);
    let (_, _, d) = call_as(&e, "carol@example.test", &find_items(&secret)).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
    // Rights 0 (no Visible right, Default entry overridden): the folder is not listed.
    st.set_folder_ace(by("Secret"), Trustee::Default, 0).await.unwrap();
    let (_, _, d) = call_as(&e, "carol@example.test", &find_folder("Secret")).await;
    assert!(all(&d, "Folder").is_empty(), "a folder without the Visible right is not listed");
    // The root itself.
    let root = r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="publicfoldersroot"/></m:FolderIds></m:GetFolder>"#;
    let (_, text, d) = call_as(&e, "carol@example.test", root).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");

    // GetFolder by id.
    let get = format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:FolderId Id="{fid}"/></m:FolderIds></m:GetFolder>"#);
    let (_, text, d) = call_as(&e, "cwsync@example.test", &get).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");

    // CreateItem Contact: as cwsync, and impersonating nobody-in-particular (carol has no right: Default None).
    let (_, text, d) = call_as(&e, "cwsync@example.test", &create_contact(&fid, "Ann")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let item = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    assert_eq!(&B64.decode(&item).unwrap()[..2], &[0, 2]);
    cmd(&e, "New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@example.test").await.unwrap();
    // cwsync impersonating cwsync itself (the role is needed for that too): the same rights.
    let d = call_imp(&e, "cwsync@example.test", Some("cwsync@example.test"), &create_contact(&fid, "Bea")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let (_, text, d) = call_as(&e, "carol@example.test", &create_contact(&fid, "Cy")).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"], "{text}");
    // ApplicationImpersonation: the request runs with the rights of the impersonated user, not cwsync's Owner.
    let d = call_imp(&e, "cwsync@example.test", Some("carol@example.test"), &create_contact(&fid, "Cy")).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"], "{d:?}");
    cmd(&e, "Add-PublicFolderClientPermission -Identity \\CRM_Contacts -User carol@example.test -AccessRights Author").await.unwrap();
    let d = call_imp(&e, "cwsync@example.test", Some("carol@example.test"), &create_contact(&fid, "Cy")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let d = call_imp(&e, "cwsync@example.test", Some("carol@example.test"), &find_folder("CRM_Contacts")).await;
    assert_eq!(first(&d, "DisplayName").trimmed(), "CRM_Contacts");
    cmd(&e, "Remove-PublicFolderClientPermission -Identity \\CRM_Contacts -User carol@example.test -Confirm:$false").await.unwrap();

    // FindItem / GetItem / UpdateItem / DeleteItem.
    let (_, text, d) = call_as(&e, "cwsync@example.test", &find_items(&fid)).await;
    assert_eq!(all(&d, "Contact").len(), 3, "{text}");
    let getitem = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{item}"/></m:ItemIds></m:GetItem>"#);
    let (_, text, d) = call_as(&e, "cwsync@example.test", &getitem).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let upd = format!(
        r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{item}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="contacts:CompanyName"/><t:Contact><t:CompanyName>NewCo</t:CompanyName></t:Contact></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
    );
    let (_, text, d) = call_as(&e, "cwsync@example.test", &upd).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let (_, text, d) = call_as(&e, "cwsync@example.test", &getitem).await;
    assert_eq!(first(&d, "CompanyName").trimmed(), "NewCo", "{text}");
    let (_, _, d) = call_as(&e, "carol@example.test", &getitem).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
    let (_, _, d) = call_as(&e, "carol@example.test", &find_items(&fid)).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
    let del = format!(r#"<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{item}"/></m:ItemIds></m:DeleteItem>"#);
    let (_, _, d) = call_as(&e, "carol@example.test", &del).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
    let (_, text, d) = call_as(&e, "cwsync@example.test", &del).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let (_, _, d) = call_as(&e, "cwsync@example.test", &find_items(&fid)).await;
    assert_eq!(all(&d, "Contact").len(), 2);
    let stats = cmd(&e, "Get-PublicFolderStatistics -Identity \\CRM_Contacts").await.unwrap();
    assert!(stats.contains("CRM_Contacts") && stats.contains('2'), "{stats}");
    // LastModificationTime is the folder's own time: an old message in it changes neither the folder's time nor the statistic.
    let account = st.public_account_id().await.unwrap().unwrap();
    let before = st.folder_ics(account, by("Secret")).await.unwrap().meta.modified_ms;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let old = chrono::DateTime::from_timestamp(978_307_200, 0);
    st.append_message(account, by("Secret"), b"Subject: old\r\n\r\nx\r\n", Default::default(), &[], old).await.unwrap();
    assert_eq!(st.folder_ics(account, by("Secret")).await.unwrap().meta.modified_ms, before);
    let stats = cmd(&e, "Get-PublicFolderStatistics -Identity \\Secret").await.unwrap();
    assert!(!stats.contains("/2001"), "{stats}");
    let mb = cmd(&e, "Get-Mailbox -PublicFolder").await.unwrap();
    assert!(mb.contains("pub1"), "{mb}");
    assert!(cmd(&e, "New-Mailbox -PublicFolder -Name pub2").await.unwrap_err().contains("already exists"));
}

/// The response codes for a public folder's limits, and PublicFolderSession.IsValidOperation: a client cannot
/// set them (ServiceCommandBase.ValidateFolderSaveResult: ErrorFolderSavePropertyError).
#[tokio::test]
async fn public_folder_limits_give_exchange_response_codes() {
    use ex_store::pflimits::{MAX_ITEM, PROHIBIT_POST};
    let e = world().await;
    cmd(&e, "New-Mailbox -PublicFolder -Name pub1").await.unwrap();
    cmd(&e, "New-PublicFolder -Name Posts").await.unwrap();
    cmd(&e, "Add-PublicFolderClientPermission -Identity \\Posts -User cwsync@example.test -AccessRights Owner").await.unwrap();
    let st = &e.state.store;
    let public = st.public_account_id().await.unwrap().unwrap();
    let posts = st.folders(public).await.unwrap().into_iter().find(|f| f.display_name == "Posts").unwrap().id;
    let user = "cwsync@example.test";
    let (_, _, d) = call_as(&e, user, &find_folder("Posts")).await;
    let fid = folder_id_of(&d);
    let (_, text, d) = call_as(&e, user, &create_contact(&fid, "Ann")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");

    let update = format!(
        r#"<m:UpdateFolder><m:FolderChanges><t:FolderChange><t:FolderId Id="{fid}"/><t:Updates><t:SetFolderField><t:ExtendedFieldURI PropertyTag="0x6699" PropertyType="Integer"/><t:Folder><t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x6699" PropertyType="Integer"/><t:Value>1</t:Value></t:ExtendedProperty></t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>"#
    );
    let (_, text, d) = call_as(&e, user, &update).await;
    assert_eq!(codes(&d), vec!["ErrorFolderSavePropertyError"], "{text}");
    assert!(st.folder_overlay(public, posts).await.unwrap().iter().all(|p| p.tag != 0x6699_0003), "{text}");
    assert_eq!(st.pf_limits(posts).await.unwrap().age_limit_secs, None);

    st.set_pf_limits(posts, &[(PROHIBIT_POST, 0)], &[]).await.unwrap();
    let (_, text, d) = call_as(&e, user, &create_contact(&fid, "Bea")).await;
    assert_eq!(codes(&d), vec!["ErrorQuotaExceeded"], "{text}");

    st.set_pf_limits(posts, &[(MAX_ITEM, 0)], &[PROHIBIT_POST]).await.unwrap();
    let big = format!(
        r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:FolderId Id="{fid}"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>big</t:Subject><t:Body BodyType="Text">{}</t:Body></t:Message></m:Items></m:CreateItem>"#,
        "0123456789".repeat(120_000)
    );
    let (_, text, d) = call_as(&e, user, &big).await;
    assert_eq!(codes(&d), vec!["ErrorMessageSizeExceeded"], "{}", &text[..text.len().min(600)]);
}

/// A new public folder has its parent's permissions, plus every right for the client that created it
/// (FolderSecurity.CreateForChildFolder); the shell adds nothing; a PermissionSet of CreateFolder replaces them.
#[tokio::test]
async fn a_new_public_folder_takes_its_parents_permissions() {
    let e = world().await;
    cmd(&e, "New-Mailbox -PublicFolder -Name pub1").await.unwrap();
    cmd(&e, "New-PublicFolder -Name Closed").await.unwrap();
    cmd(&e, "Add-PublicFolderClientPermission -Identity \\Closed -User cwsync@example.test -AccessRights Owner").await.unwrap();
    cmd(&e, "Add-PublicFolderClientPermission -Identity \\Closed -User carol@example.test -AccessRights Reviewer").await.unwrap();
    let st = &e.state.store;
    let public = st.public_account_id().await.unwrap().unwrap();
    let by = |n: &'static str| async move { st.folders(public).await.unwrap().into_iter().find(|f| f.display_name == n).unwrap().id };
    let closed = by("Closed").await;
    st.set_folder_ace(closed, Trustee::Default, 0).await.unwrap();
    let cw = st.account_by_address("cwsync@example.test").await.unwrap().unwrap().id;
    let carol = st.account_by_address("carol@example.test").await.unwrap().unwrap().id;
    let acl = |id| async move {
        let mut a: Vec<(String, u32)> = st.folder_acl(id).await.unwrap().into_iter().map(|a| (format!("{:?}", a.trustee), a.rights)).collect();
        a.sort();
        a
    };
    let parent = acl(closed).await;
    assert!(parent.contains(&("Default".into(), 0)) && parent.contains(&(format!("Account({carol})"), fr::ROLE_REVIEWER)), "{parent:?}");

    // The shell (an administrator): exactly the parent's.
    cmd(&e, "New-PublicFolder -Name FromShell -Path \\Closed").await.unwrap();
    assert_eq!(acl(by("FromShell").await).await, parent);

    // EWS CreateFolder by an owner of the parent.
    let (_, _, d) = call_as(&e, "cwsync@example.test", &find_folder("Closed")).await;
    let fid = folder_id_of(&d);
    let create = |name: &str, extra: &str| {
        format!(r#"<m:CreateFolder><m:ParentFolderId><t:FolderId Id="{fid}"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>{name}</t:DisplayName>{extra}</t:Folder></m:Folders></m:CreateFolder>"#)
    };
    let (_, text, d) = call_as(&e, "cwsync@example.test", &create("FromEws", "")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert_eq!(acl(by("FromEws").await).await, parent);
    // carol may only read the parent, so she may not create below it.
    let (_, _, d) = call_as(&e, "carol@example.test", &create("Denied", "")).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
    // With Author on the parent she may, and owns what she creates.
    st.set_folder_ace(closed, Trustee::Account(carol), fr::ROLE_PUBLISHING_AUTHOR).await.unwrap();
    let (_, text, d) = call_as(&e, "carol@example.test", &create("Hers", "")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let hers = acl(by("Hers").await).await;
    assert!(hers.contains(&(format!("Account({carol})"), fr::ROLE_OWNER)), "{hers:?}");
    assert!(hers.contains(&(format!("Account({cw})"), fr::ROLE_OWNER)) && hers.contains(&("Default".into(), 0)), "{hers:?}");

    // A PermissionSet of the request: only what it names, nothing for Default.
    let set = r#"<t:PermissionSet><t:Permissions><t:Permission><t:UserId><t:PrimarySmtpAddress>cwsync@example.test</t:PrimarySmtpAddress></t:UserId><t:PermissionLevel>Owner</t:PermissionLevel></t:Permission></t:Permissions></t:PermissionSet>"#;
    let (_, text, d) = call_as(&e, "cwsync@example.test", &create("WithSet", set)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let with_set = acl(by("WithSet").await).await;
    assert!(!with_set.iter().any(|(t, _)| *t == format!("Account({carol})")), "{with_set:?}");
    assert!(with_set.iter().filter(|(t, _)| t == "Default" || t == "Anonymous").all(|(_, r)| *r == 0), "{with_set:?}");
    // An invalid entry: no folder.
    let bad = set.replace("cwsync@example.test", "nobody@example.test");
    let (_, _, d) = call_as(&e, "cwsync@example.test", &create("Never", &bad)).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidUserSid"]);
    assert!(!st.folders(public).await.unwrap().iter().any(|f| f.display_name == "Never"));

    // What an administrator sees.
    let listing = cmd(&e, "Get-PublicFolderClientPermission -Identity \\Closed\\FromEws").await.unwrap();
    assert!(listing.contains("Default"), "{listing}");
}
