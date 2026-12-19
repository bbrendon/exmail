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
    // cwsync impersonating cwsync itself: the same rights.
    let d = call_imp(&e, "cwsync@example.test", Some("cwsync@example.test"), &create_contact(&fid, "Bea")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let (_, text, d) = call_as(&e, "carol@example.test", &create_contact(&fid, "Cy")).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"], "{text}");
    // ApplicationImpersonation: the request runs with the rights of the impersonated user, not cwsync's Owner.
    cmd(&e, "New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@example.test").await.unwrap();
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
    let mb = cmd(&e, "Get-Mailbox -PublicFolder").await.unwrap();
    assert!(mb.contains("pub1"), "{mb}");
    assert!(cmd(&e, "New-Mailbox -PublicFolder -Name pub2").await.unwrap_err().contains("already exists"));
}
