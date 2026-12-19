//! Sharing, add-in, `ReportMessage`, `ArchiveItem` and `PolicyNudges` through real SOAP requests
//! (`Services.Core.GetSharingMetadata` / `GetSharingFolder` / `RefreshSharingFolder`, `CreateItem.PerformAcceptSharingInvitation`,
//! `GetAppManifests` / `GetClientExtension` / `SetClientExtension` / `UninstallApp` / `DisableApp` / `GetAppMarketplaceUrl`,
//! `ReportMessage`, `ArchiveItem`, `GetServiceConfiguration` PolicyNudges).

use crate::tests::{all, call, call_as, env, first};
use base64::Engine;

const ID: &str = "11111111-2222-3333-4444-555555555555";

fn code(d: &crate::xml::Node, msg: &str) -> String {
    first(first(d, msg), "ResponseCode").trimmed().to_owned()
}

/// An operation as a system caller (the in-process runner that `ex-owa` uses; the EWS endpoint refuses the non-public web methods).
async fn call_system(e: &crate::tests::Env, body: &str) -> (crate::xml::Node, String) {
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let end = body.find('>').unwrap();
    let at = if body[..end].ends_with('/') { end - 1 } else { end };
    let ns = r#" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types""#;
    let req = format!("{}{ns}{}", &body[..at], &body[at..]);
    let text = crate::run_operation(e.state.clone(), acct, "Exchange2016", req.as_bytes()).await.unwrap_or_else(|f| panic!("{}: {}", f.code, f.message));
    (crate::xml::parse(text.as_bytes()).unwrap_or_else(|er| panic!("{er}\n{text}")), text)
}

#[tokio::test]
async fn non_public_web_methods_are_refused_for_a_mailbox_user() {
    let e = env().await;
    for body in ["<m:GetClientExtension/>", "<m:SetClientExtension><m:Actions/></m:SetClientExtension>", "<m:GetClientIntent/>", "<m:GetOMEConfiguration/>"] {
        let (st, text, doc) = call_as(&e, "alice@example.test", body).await;
        assert_eq!(st, axum::http::StatusCode::INTERNAL_SERVER_ERROR, "{text}");
        assert_eq!(first(&doc, "faultcode").trimmed(), "a:ErrorTokenSerializationDenied", "{text}");
        assert_eq!(first(&doc, "faultstring").trimmed(), "The requesting account does not have permission to serialize tokens.", "{text}");
        assert_eq!(first(first(&doc, "detail"), "ResponseCode").trimmed(), "ErrorTokenSerializationDenied", "{text}");
    }
}

#[tokio::test]
async fn app_manifests_of_a_server_without_add_ins_is_an_empty_list() {
    let e = env().await;
    let (d, text) = call(&e, "<m:GetAppManifests/>").await;
    let r = first(&d, "GetAppManifestsResponse");
    assert_eq!(r.attr("ResponseClass"), Some("Success"), "{text}");
    // Exchange2013_SP1 and later: `Apps`.
    assert!(first(r, "Apps").children.is_empty(), "{text}");
    let (d, text) = call(&e, "<m:GetAppManifests><m:ApiVersionSupported>1.1</m:ApiVersionSupported><m:SchemaVersionSupported>1.1</m:SchemaVersionSupported></m:GetAppManifests>").await;
    assert_eq!(first(&d, "GetAppManifestsResponse").attr("ResponseClass"), Some("Success"), "{text}");
    // A version that is no Version.
    let (d, text) = call(&e, "<m:GetAppManifests><m:ApiVersionSupported>x</m:ApiVersionSupported></m:GetAppManifests>").await;
    assert_eq!(first(first(&d, "GetAppManifestsResponse"), "ResponseCode").trimmed(), "ErrorInvalidRequest", "{text}");
    // The private catalog is off on premises.
    let (d, text) = call(&e, "<m:GetAppManifests><m:ExtensionIds>a b</m:ExtensionIds></m:GetAppManifests>").await;
    assert_eq!(first(first(&d, "GetAppManifestsResponse"), "ResponseCode").trimmed(), "ErrorPrivateCatalogDisabled", "{text}");
}

#[tokio::test]
async fn client_extensions_are_empty_and_changes_of_missing_extensions_fail() {
    let e = env().await;
    let (d, text) = call_system(&e, "<m:GetClientExtension/>").await;
    let r = first(&d, "GetClientExtensionResponse");
    assert_eq!(r.attr("ResponseClass"), Some("Success"), "{text}");
    assert!(first(r, "ClientExtensions").children.is_empty(), "{text}");

    let set = |action: &str, id: &str| format!(r#"<m:SetClientExtension><m:Actions><t:Action ActionId="{action}" ExtensionId="{id}"/></m:Actions></m:SetClientExtension>"#);
    let (d, text) = call_system(&e, &set("Uninstall", ID)).await;
    assert_eq!(code(&d, "SetClientExtensionResponseMessage"), "ErrorExtensionNotFound", "{text}");
    let (d, text) = call_system(&e, &set("Configure", "not-a-guid")).await;
    assert_eq!(code(&d, "SetClientExtensionResponseMessage"), "ErrorInvalidExtensionId", "{text}");
}

#[tokio::test]
async fn uninstall_and_disable_app_follow_the_extension_table() {
    let e = env().await;
    let (d, text) = call(&e, &format!("<m:UninstallApp><m:ID>{{{}}}</m:ID></m:UninstallApp>", ID.to_uppercase())).await;
    let r = first(&d, "UninstallAppResponse");
    assert_eq!(r.attr("ResponseClass"), Some("Error"), "{text}");
    assert_eq!(first(r, "ResponseCode").trimmed(), "ErrorExtensionNotFound", "{text}");
    assert!(first(r, "MessageText").trimmed().contains(ID), "{text}");
    let (d, text) = call(&e, "<m:UninstallApp><m:ID>x</m:ID></m:UninstallApp>").await;
    assert_eq!(first(first(&d, "UninstallAppResponse"), "ResponseCode").trimmed(), "ErrorInvalidExtensionId", "{text}");

    let disable = |id: &str| format!("<m:DisableApp><m:ID>{id}</m:ID><m:DisableReason>NoReason</m:DisableReason></m:DisableApp>");
    let (d, text) = call(&e, &disable(ID)).await;
    let r = first(&d, "DisableAppResponse");
    assert_eq!(first(r, "ResponseCode").trimmed(), "ErrorExtensionNotFound", "{text}");
    assert_eq!(first(r, "MessageText").trimmed(), format!("Extension ID {ID} can't be found."), "{text}");
    let (d, text) = call(&e, &disable("x")).await;
    assert_eq!(first(first(&d, "DisableAppResponse"), "ResponseCode").trimmed(), "ErrorInternalServerError", "{text}");
}

#[tokio::test]
async fn app_marketplace_url_carries_the_office_store_parameters() {
    let e = env().await;
    let (d, text) = call(&e, "<m:GetAppMarketplaceUrl/>").await;
    let r = first(&d, "GetAppMarketplaceUrlResponse");
    assert_eq!(r.attr("ResponseClass"), Some("Success"), "{text}");
    let url = first(r, "AppMarketplaceUrl").trimmed();
    assert!(url.starts_with("https://o15.officeredir.microsoft.com/r/rlidMktplcExchRedirect?app=outlook.exe&ver=15&clid=1033&p1=15d00d0516d032&p2=4&p3=business&p4=HP&p5=0&Scope=3&CallBackURL="), "{url}");
    assert!(url.contains("DeployId=example.test") && url.ends_with("&OutlookMetaDataCache=true"), "{url}");
    // The callback is the encoded OWA url with the path, realm and deployId.
    assert!(url.contains("https%3a%2f%2fmail.example.test%2fowa%2f%3fpath%3d%252foptions%252fmanageapps%252faction%252finstallFromURL.slab"), "{url}");
    let (d, text) = call(&e, "<m:GetAppMarketplaceUrl><m:ApiVersionSupported>1.3</m:ApiVersionSupported><m:SchemaVersionSupported>1.3</m:SchemaVersionSupported></m:GetAppMarketplaceUrl>").await;
    assert!(first(&d, "AppMarketplaceUrl").trimmed().contains("p1=15d01d0225d000&"), "{text}");
}

#[tokio::test]
async fn report_message_answers_the_item_id_when_reporting_is_off() {
    let e = env().await;
    let item = r#"<t:ItemId Id="abc" ChangeKey="ck"/>"#;
    let (d, text) = call(&e, &format!(r#"<m:ReportMessage ReportAction="Junk"><m:ItemIds>{item}</m:ItemIds></m:ReportMessage>"#)).await;
    let m = first(&d, "ReportMessageResponseMessage");
    assert_eq!(m.attr("ResponseClass"), Some("Success"), "{text}");
    let moved = first(m, "MovedItemId");
    assert_eq!((moved.attr("Id"), moved.attr("ChangeKey")), (Some("abc"), Some("ck")), "{text}");
    // `ReportMessageRequest.Validate` runs in `InternalPreExecute`: the request fails as a whole (a SOAP fault).
    let (st, text, _) = call_as(&e, "alice@example.test", r#"<m:ReportMessage ReportAction="Junk"><m:ItemIds/></m:ReportMessage>"#).await;
    assert!(st.is_server_error() && text.contains("ErrorInvalidIdEmpty"), "{text}");
    let (st, text, _) = call_as(&e, "alice@example.test", &format!(r#"<m:ReportMessage ReportAction="Bogus"><m:ItemIds>{item}</m:ItemIds></m:ReportMessage>"#)).await;
    assert!(st.is_server_error() && text.contains("ErrorInvalidRequest"), "{text}");
}

async fn drafted(e: &crate::tests::Env, class: &str) -> (String, String) {
    let (d, text) = call(e, &format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:ItemClass>{class}</t:ItemClass><t:Subject>shared</t:Subject></t:Message></m:Items></m:CreateItem>"#)).await;
    let i = first(&d, "ItemId");
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
    (i.attr("Id").unwrap().to_owned(), i.attr("ChangeKey").unwrap().to_owned())
}

#[tokio::test]
async fn archive_item_without_an_archive_mailbox() {
    let e = env().await;
    let (id, _) = drafted(&e, "IPM.Note").await;
    let archive = |folder: &str, id: &str| format!(r#"<m:ArchiveItem><m:ArchiveSourceFolderId><t:DistinguishedFolderId Id="{folder}"/></m:ArchiveSourceFolderId><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:ArchiveItem>"#);
    let (d, text) = call(&e, &archive("inbox", &id)).await;
    let m = first(&d, "ArchiveItemResponseMessage");
    assert_eq!(m.attr("ResponseClass"), Some("Error"), "{text}");
    assert_eq!(first(m, "ResponseCode").trimmed(), "ErrorInvalidOperation", "{text}");
    assert_eq!(first(m, "MessageText").trimmed(), "Archive mailbox is not enabled for this user.", "{text}");
    assert_eq!(all(&d, "ArchiveItemResponseMessage").len(), 1, "{text}");
    // Calendar, Contacts, Tasks and Junk Email cannot be archived at all.
    let (d, text) = call(&e, &archive("calendar", &id)).await;
    assert_eq!(first(first(&d, "ArchiveItemResponseMessage"), "MessageText").trimmed(), "Items in the Calendar, Contacts, Tasks, Junk Email, or non-IPM tree folder can't be archived.", "{text}");
    // Items of another mailbox / malformed ids.
    let (d, text) = call(&e, &archive("inbox", "bogus")).await;
    assert_eq!(code(&d, "ArchiveItemResponseMessage"), "ErrorInvalidItemForOperationArchiveItem", "{text}");
}

#[tokio::test]
async fn sharing_metadata_needs_a_shareable_folder_and_a_federation() {
    let e = env().await;
    let req = |folder: &str, sender: &str, rcpt: &str| {
        format!(r#"<m:GetSharingMetadata><m:IdOfFolderToShare><t:DistinguishedFolderId Id="{folder}"/></m:IdOfFolderToShare><m:SenderSmtpAddress>{sender}</m:SenderSmtpAddress><m:Recipients><t:SmtpAddress>{rcpt}</t:SmtpAddress></m:Recipients></m:GetSharingMetadata>"#)
    };
    let (d, text) = call(&e, &req("calendar", "alice@example.test", "bob@example.test")).await;
    let r = first(&d, "GetSharingMetadataResponse");
    assert_eq!(first(r, "ResponseCode").trimmed(), "ErrorOrganizationNotFederated", "{text}");
    let (d, text) = call(&e, &req("inbox", "alice@example.test", "bob@example.test")).await;
    assert_eq!(first(first(&d, "GetSharingMetadataResponse"), "ResponseCode").trimmed(), "ErrorInvalidFolderTypeForOperation", "{text}");
    let (d, text) = call(&e, &req("calendar", "alice", "bob@example.test")).await;
    assert_eq!(first(first(&d, "GetSharingMetadataResponse"), "ResponseCode").trimmed(), "ErrorInvalidSmtpAddress", "{text}");
    let (d, text) = call(&e, &req("calendar", "alice@example.test", "nobody")).await;
    assert_eq!(first(first(&d, "GetSharingMetadataResponse"), "ResponseCode").trimmed(), "ErrorInvalidSmtpAddress", "{text}");
}

#[tokio::test]
async fn sharing_folder_lookups_find_no_subscription() {
    let e = env().await;
    let get = |inner: &str| format!(r#"<m:GetSharingFolder><m:SmtpAddress>bob@example.test</m:SmtpAddress>{inner}</m:GetSharingFolder>"#);
    let (d, text) = call(&e, &get("<m:DataType>calendar</m:DataType>")).await;
    let r = first(&d, "GetSharingFolderResponse");
    assert_eq!(r.attr("ResponseClass"), Some("Success"), "{text}");
    assert!(all(r, "SharingFolderId").is_empty(), "{text}");
    for inner in ["", "<m:DataType>calendar</m:DataType><m:SharedFolderId>x</m:SharedFolderId>"] {
        let (d, text) = call(&e, &get(inner)).await;
        assert_eq!(first(first(&d, "GetSharingFolderResponse"), "ResponseCode").trimmed(), "ErrorInvalidGetSharingFolderRequest", "{text}");
    }
    let (d, _) = call(&e, "<m:GetSharingFolder><m:SmtpAddress>bad</m:SmtpAddress><m:DataType>calendar</m:DataType></m:GetSharingFolder>").await;
    assert_eq!(first(first(&d, "GetSharingFolderResponse"), "ResponseCode").trimmed(), "ErrorInvalidSmtpAddress");

    // RefreshSharingFolder: no subscription for the folder.
    let (d, text) = call(&e, r#"<m:RefreshSharingFolder><m:SharingFolderId><t:DistinguishedFolderId Id="calendar"/></m:SharingFolderId></m:RefreshSharingFolder>"#).await;
    assert_eq!(first(first(&d, "RefreshSharingFolderResponse"), "ResponseCode").trimmed(), "ErrorSubscriptionNotFound", "{text}");
}

fn metadata(provider: &str) -> String {
    format!(
        r#"<SharingMessage xmlns="http://schemas.microsoft.com/sharing/2008"><DataType>calendar</DataType><Initiator><Name>Bob</Name><SmtpAddress>bob@example.test</SmtpAddress><EntryId>00</EntryId></Initiator><Invitation><Providers><Provider Type="{provider}"/></Providers></Invitation></SharingMessage>"#
    )
}

/// A message of class IPM.Sharing in the Inbox with a `sharing_metadata.xml` attachment, as Outlook stores one.
async fn sharing_message(e: &crate::tests::Env, xml: &str) -> String {
    let store = &e.state.store;
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = store.folder_by_role(alice.id, ex_store::FolderRole::Inbox).await.unwrap();
    let content = base64::engine::general_purpose::STANDARD.encode(xml);
    let mime = format!(
        "From: bob@example.test\r\nTo: alice@example.test\r\nSubject: Sharing invitation\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nhello\r\n--b\r\nContent-Type: application/x-sharing-metadata-xml; name=\"sharing_metadata.xml\"\r\nContent-Disposition: attachment; filename=\"sharing_metadata.xml\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{content}\r\n--b--\r\n"
    );
    let item = store
        .create_message(alice.id, inbox.id, ex_store::NewMessage { item_class: "IPM.Sharing".into(), raw: Some(mime.into_bytes()), ..Default::default() })
        .await
        .unwrap();
    crate::EwsIds::new(&alice).item_of(&item)
}

#[tokio::test]
async fn accepting_an_internal_sharing_invitation_creates_nothing() {
    let e = env().await;
    let accept = |id: &str| format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:AcceptSharingInvitation><t:ReferenceItemId Id="{id}"/></t:AcceptSharingInvitation></m:Items></m:CreateItem>"#);
    let id = sharing_message(&e, &metadata("ms-exchange-internal")).await;
    let (d, text) = call(&e, &accept(&id)).await;
    assert_eq!(first(first(&d, "CreateItemResponseMessage"), "ResponseCode").trimmed(), "NoError", "{text}");
    // A federation is needed for an external provider.
    let id = sharing_message(&e, &metadata("ms-exchange-external")).await;
    let (d, text) = call(&e, &accept(&id)).await;
    assert_eq!(first(first(&d, "CreateItemResponseMessage"), "ResponseCode").trimmed(), "ErrorOrganizationNotFederated", "{text}");
    // Metadata that is no sharing message.
    let id = sharing_message(&e, "<x/>").await;
    let (d, text) = call(&e, &accept(&id)).await;
    assert_eq!(first(first(&d, "CreateItemResponseMessage"), "ResponseCode").trimmed(), "ErrorInvalidSharingMessage", "{text}");
    // A message that is not a sharing message.
    let (plain, _) = drafted(&e, "IPM.Note").await;
    let (d, text) = call(&e, &accept(&plain)).await;
    assert_eq!(first(first(&d, "CreateItemResponseMessage"), "ResponseCode").trimmed(), "ErrorInvalidReferenceItem", "{text}");
}

#[tokio::test]
async fn policy_nudges_configuration_is_applied_and_empty() {
    let e = env().await;
    let body = |details: &str| format!(r#"<m:GetServiceConfiguration><m:ActingAs><t:EmailAddress>alice@example.test</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></m:ActingAs><m:RequestedConfiguration><m:ConfigurationName>PolicyNudges</m:ConfigurationName></m:RequestedConfiguration>{details}</m:GetServiceConfiguration>"#);
    let details = r#"<m:ConfigurationRequestDetails><t:PolicyNudges OutlookVersion="16.0.1" OutlookLocale="en-US"><t:PolicyNudgeRules/><t:ClassificationItems EngineVersion="15.1.0.0"><t:ClassificationDefinitions/></t:ClassificationItems></t:PolicyNudges></m:ConfigurationRequestDetails>"#;
    let (d, text) = call(&e, &body(details)).await;
    let m = first(&d, "ServiceConfigurationResponseMessageType");
    assert_eq!(m.attr("ResponseClass"), Some("Success"), "{text}");
    let c = first(m, "PolicyNudgeRulesConfiguration");
    assert_eq!(first(c, "PolicyNudgeRules").attr("apply"), Some("True"), "{text}");
    assert_eq!(first(c, "ClassificationDefinitions").attr("apply"), Some("True"), "{text}");
    // Without the details the service dereferences null.
    let (d, text) = call(&e, &body("")).await;
    assert_eq!(first(first(&d, "GetServiceConfigurationResponse"), "ResponseCode").trimmed(), "ErrorInternalServerError", "{text}");
}

#[tokio::test]
async fn default_search_folders_open_on_a_fresh_mailbox() {
    let e = env().await;
    let a = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    assert!(e.state.store.folders_all(a.id).await.unwrap().iter().all(|f| !f.is_search()));
    for (dn, name) in [("allitems", "AllItems"), ("unifiedinbox", "Unified Inbox")] {
        let get = || async {
            let (d, text) = call(&e, &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="{dn}"/></m:FolderIds></m:GetFolder>"#)).await;
            assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{dn}: {text}");
            let f = all(&d, "Folders")[0].children[0].clone();
            assert_eq!(f.t_text("DisplayName"), Some(name), "{dn}");
            f.t("FolderId").unwrap().attr("Id").unwrap().to_owned()
        };
        let id = get().await;
        assert_eq!(get().await, id, "{dn} twice");
        let (d, text) = call(&e, &format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="{dn}"/></m:ParentFolderIds></m:FindItem>"#)).await;
        assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{dn}: {text}");
    }
}

#[tokio::test]
async fn discovery_holds_and_document_centric_conversations_are_made_on_request() {
    // DocumentCentricConversations (83) are `AlwaysDeferInitialization`, so a fresh mailbox has neither until asked.
    let e = env().await;
    let st = &e.state.store;
    let a = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    st.grant_mailbox_rights(a.id, ex_store::Trustee::Account(st.account_by_address("bob@example.test").await.unwrap().unwrap().id), ex_store::mailbox_rights::FULL_ACCESS, None).await.unwrap();
    let in_alice = |dn: &str| format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="{dn}"><t:Mailbox><t:EmailAddress>alice@example.test</t:EmailAddress></t:Mailbox></t:DistinguishedFolderId></m:FolderIds></m:GetFolder>"#);
    for (dn, name) in [("recoverableitemsdiscoveryholds", "DiscoveryHolds"), ("documentcentricconversations", "Document Centric Conversations")] {
        // A delegate does not create it.
        let (_, text, d) = call_as(&e, "bob@example.test", &in_alice(dn)).await;
        assert_eq!(first(&d, "ResponseCode").trimmed(), "ErrorFolderNotFound", "{dn} as delegate: {text}");
        assert!(st.folders_all(a.id).await.unwrap().iter().all(|f| f.display_name != name), "{dn}: made for a delegate");
        let get = || async {
            let (d, text) = call(&e, &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="{dn}"/></m:FolderIds></m:GetFolder>"#)).await;
            assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{dn}: {text}");
            let f = all(&d, "Folders")[0].children[0].clone();
            assert_eq!(f.t_text("DisplayName"), Some(name), "{dn}");
            f.t("FolderId").unwrap().attr("Id").unwrap().to_owned()
        };
        let id = get().await;
        assert_eq!(get().await, id, "{dn} twice");
        assert_eq!(st.folders_all(a.id).await.unwrap().iter().filter(|f| f.display_name == name).count(), 1, "{dn}");
        // The id it answered opens the folder again.
        let (d, text) = call(&e, &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:FolderId Id="{id}"/></m:FolderIds></m:GetFolder>"#)).await;
        assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{dn} by id: {text}");
    }
    let discovery = st.special_folder(a.id, "rdiscoveryholds").await.unwrap();
    assert_eq!(discovery.parent_id, Some(st.special_folder(a.id, "recoverableitems").await.unwrap().id));
    // `audits` is no DistinguishedFolderIdName: the request is refused before any folder is looked at.
    let (st_code, text, _) = call_as(&e, "alice@example.test", &in_alice("audits")).await;
    assert_eq!(st_code, axum::http::StatusCode::INTERNAL_SERVER_ERROR, "{text}");
    assert!(text.contains("ErrorInvalidRequest"), "{text}");
    assert!(st.special_folder(a.id, "raudits").await.is_err());
    // AdminAuditLogs: GetAdminAuditLogsFolderId, only for a system logon.
    let (_, text, d) = call_as(&e, "alice@example.test", &in_alice("adminauditlogs")).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "ErrorAccessDenied", "{text}");
    assert!(st.special_folder(a.id, "radminauditlogs").await.is_err());
}

// ---- default extensions, the user's extension table, InstallApp (own small manifests; no Microsoft files)

const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const USER_APP: &str = "cccccccc-0000-4000-8000-000000000003";

fn manifest_1_0(id: &str, url_prefix: &str, caps: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<OfficeApp xmlns="http://schemas.microsoft.com/office/appforoffice/1.0" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="MailApp">
  <Id>{id}</Id>
  <Version>1.0</Version>
  <ProviderName>Test</ProviderName>
  <DefaultLocale>en-US</DefaultLocale>
  <DisplayName DefaultValue="App {id}" />
  <Description DefaultValue="d" />
  <IconUrl DefaultValue="{url_prefix}icon.png" />
  <SourceLocation DefaultValue="{url_prefix}page.html" />
  <Permissions>{caps}</Permissions>
  <Rule xsi:type="ItemIs" ItemType="Message" />
</OfficeApp>"#
    )
}

fn manifest_1_1(id: &str) -> String {
    format!(
        r#"<OfficeApp xmlns="http://schemas.microsoft.com/office/appforoffice/1.1" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="MailApp"><Id>{id}</Id><Version>2.0</Version><ProviderName>Test</ProviderName><DefaultLocale>en-US</DefaultLocale><DisplayName DefaultValue="Eleven" /><Description DefaultValue="d" /><Hosts><Host Name="Mailbox" /></Hosts><Requirements><Sets DefaultMinVersion="1.1"><Set Name="Mailbox" /></Sets></Requirements><FormSettings><Form xsi:type="ItemRead"><DesktopSettings><SourceLocation DefaultValue="page.html" /><RequestedHeight>200</RequestedHeight></DesktopSettings></Form></FormSettings><Permissions>ReadItem</Permissions><Rule xsi:type="ItemIs" ItemType="Message" /></OfficeApp>"#
    )
}

/// A client_dir with two default extensions (schema 1.0 and 1.1) and one directory without a manifest.
async fn env_with_defaults() -> (crate::tests::Env, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let def = dir.path().join("prem/15.2.2562.57/ext/def");
    for (id, xml) in [(A, manifest_1_0(A, "", "ReadWriteMailbox")), (B, manifest_1_1(B))] {
        std::fs::create_dir_all(def.join(id)).unwrap();
        std::fs::write(def.join(id).join("manifest.xml"), xml).unwrap();
    }
    std::fs::create_dir_all(def.join("dddddddd-0000-4000-8000-000000000004")).unwrap();
    std::fs::write(def.join("dddddddd-0000-4000-8000-000000000004/default.html"), "x").unwrap();
    let e = crate::tests::env_with(&format!("[owa]\nclient_dir = {:?}\n", dir.path())).await;
    (e, dir)
}

/// A call as alice with the given `RequestServerVersion`.
async fn call_v(e: &crate::tests::Env, version: &str, body: &str) -> (crate::xml::Node, String) {
    let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("alice@example.test:secret"));
    let (_, _, text) = crate::tests::send(e, "POST", "/EWS/Exchange.asmx", Some(auth), crate::tests::envelope(Some(version), body)).await;
    (crate::xml::parse(text.as_bytes()).unwrap_or_else(|er| panic!("{er}\n{text}")), text)
}

fn manifests(d: &crate::xml::Node) -> Vec<String> {
    all(d, "Manifest").iter().map(|m| String::from_utf8(base64::engine::general_purpose::STANDARD.decode(m.trimmed()).unwrap()).unwrap()).collect()
}

#[tokio::test]
async fn default_extensions_are_served_by_schema_version_with_rewritten_urls() {
    let (e, _dir) = env_with_defaults().await;
    // A request without versions is a 1.0 client: only the 1.0 extension. The directory without a manifest is no extension.
    let (d, text) = call(&e, "<m:GetAppManifests/>").await;
    let m = manifests(&d);
    assert_eq!(m.len(), 1, "{text}");
    assert!(m[0].starts_with("<OfficeApp "), "{}", m[0]);
    assert!(!m[0].contains("<?xml"), "{}", m[0]);
    // Relative URLs of a default extension become the OWA url of the file.
    let mailbox = ex_core::ids::mailbox_guid("alice@example.test");
    let want = format!("https://mail.example.test/owa/{mailbox}%40example.test/prem/15.2.2562.57/ext/def/{A}/page.html");
    assert!(m[0].contains(&format!(r#"<SourceLocation DefaultValue="{want}" />"#)), "{}\n{want}", m[0]);
    // A 1.1 client gets both, in the order of the directory names.
    let (d, text) = call(&e, "<m:GetAppManifests><m:ApiVersionSupported>1.1</m:ApiVersionSupported><m:SchemaVersionSupported>1.1</m:SchemaVersionSupported></m:GetAppManifests>").await;
    let m = manifests(&d);
    assert_eq!(m.len(), 2, "{text}");
    assert!(m[1].contains(&format!("<Id>{B}</Id>")), "{}", m[1]);
    // Entitlement data (Exchange2013_SP1 and later), and `IsMandatory` from V2016_07_13 on.
    let body = "<m:GetAppManifests><m:IncludeEntitlementData>true</m:IncludeEntitlementData><m:IncludeManifestData>false</m:IncludeManifestData></m:GetAppManifests>";
    let (d, text) = call_v(&e, "V2016_07_13", body).await;
    let meta = first(&d, "Metadata");
    assert_eq!(first(meta, "ProductId").trimmed(), A, "{text}");
    assert_eq!(first(meta, "EnabledStatus").trimmed(), "True", "{text}");
    assert_eq!((first(meta, "ConsentState").trimmed(), first(meta, "ExtensionType").trimmed(), first(meta, "IsMandatory").trimmed()), ("NotResponded", "Default", "False"), "{text}");
    assert!(all(&d, "Manifest").is_empty(), "{text}");
    // Before Exchange2013_SP1: `Manifests`.
    let (d, text) = call_v(&e, "Exchange2013", "<m:GetAppManifests/>").await;
    assert_eq!(all(&d, "Manifests").len(), 1, "{text}");
    assert_eq!(manifests(&d).len(), 1, "{text}");
}

#[tokio::test]
async fn client_extension_lists_the_defaults_for_the_administrator_and_filters_for_a_user() {
    let (e, _dir) = env_with_defaults().await;
    let (d, text) = call_system(&e, "<m:GetClientExtension/>").await;
    let ext = all(&d, "ClientExtension");
    assert_eq!(ext.len(), 2, "{text}");
    let a = ext[0];
    assert_eq!((a.attr("IsAvailable"), a.attr("IsMandatory"), a.attr("IsEnabledByDefault"), a.attr("ProvidedTo")), (Some("true"), Some("false"), Some("true"), Some("Everyone")), "{text}");
    assert_eq!((a.attr("Type"), a.attr("Scope"), a.attr("AppStatus")), (Some("Default"), Some("Default"), Some("")), "{text}");
    // A user list: needs a user id; EnabledOnly drops what the user disabled.
    let req = |user: &str| format!(r#"<m:GetClientExtension><m:UserParameters UserId="{user}" EnabledOnly="true"><t:UserDisabledExtensions><t:String>{{{}}}</t:String></t:UserDisabledExtensions></m:UserParameters></m:GetClientExtension>"#, A.to_uppercase());
    let (d, text) = call_system(&e, &req("alice@example.test")).await;
    assert_eq!(all(&d, "ClientExtension").len(), 1, "{text}");
    let (d, text) = call_system(&e, &req("")).await;
    assert_eq!(all(&d, "ClientExtension").len(), 0, "{text}");
    let (d, text) = call_system(&e, &format!("<m:GetClientExtension><m:RequestedExtensionIds><t:String>{B}</t:String></m:RequestedExtensionIds></m:GetClientExtension>")).await;
    assert_eq!(all(&d, "ClientExtension").len(), 1, "{text}");
}

#[tokio::test]
async fn disabling_a_default_extension_is_a_record_in_the_users_table() {
    let (e, _dir) = env_with_defaults().await;
    let uninstall = format!("<m:UninstallApp><m:ID>{A}</m:ID></m:UninstallApp>");
    // Without a record of the user the default is not "installed".
    let (d, text) = call(&e, &uninstall).await;
    assert_eq!(code(&d, "UninstallAppResponse"), "ErrorExtensionNotFound", "{text}");
    let disable = format!("<m:DisableApp><m:ID>{{{A}}}</m:ID><m:DisableReason>OutlookClientPerformance</m:DisableReason></m:DisableApp>");
    let (d, text) = call(&e, &disable).await;
    assert_eq!(first(&d, "DisableAppResponse").attr("ResponseClass"), Some("Success"), "{text}");
    // Disabled extensions are not listed unless all installed add-ins are asked for.
    let (d, text) = call(&e, "<m:GetAppManifests/>").await;
    assert!(manifests(&d).is_empty(), "{text}");
    let body = "<m:GetAppManifests><m:IncludeAllInstalledAddIns>true</m:IncludeAllInstalledAddIns><m:IncludeEntitlementData>true</m:IncludeEntitlementData></m:GetAppManifests>";
    let (d, text) = call(&e, body).await;
    assert_eq!(first(&d, "EnabledStatus").trimmed(), "False", "{text}");
    // The record is in the Inbox's `ExtensionMasterTable`.
    let get = r#"<m:GetUserConfiguration><m:UserConfigurationName Name="ExtensionMasterTable"><t:DistinguishedFolderId Id="inbox"/></m:UserConfigurationName><m:UserConfigurationProperties>XmlData</m:UserConfigurationProperties></m:GetUserConfiguration>"#;
    let (d, text) = call(&e, get).await;
    let xml = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(first(&d, "XmlData").trimmed()).unwrap()).unwrap();
    assert!(xml.starts_with("<ExtensionList><Extension><ExtensionId>") && xml.contains("<enabled>False</enabled>") && xml.contains("<appstatus>4.1</appstatus>"), "{xml} {text}");
    // A default with a record of the user cannot be uninstalled, an unknown extension cannot be disabled.
    let (d, text) = call(&e, &uninstall).await;
    assert_eq!(code(&d, "UninstallAppResponse"), "ErrorCannotUninstallProvidedExtensions", "{text}");
    let (d, text) = call(&e, &format!("<m:DisableApp><m:ID>{ID}</m:ID><m:DisableReason>NoReason</m:DisableReason></m:DisableApp>")).await;
    assert_eq!(code(&d, "DisableAppResponse"), "ErrorExtensionNotFound", "{text}");
}

#[tokio::test]
async fn install_app_stores_a_user_extension_and_uninstall_removes_it() {
    let (e, _dir) = env_with_defaults().await;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    let install = |m: &str| format!("<m:InstallApp><m:Manifest>{}</m:Manifest></m:InstallApp>", b64(m));
    let good = manifest_1_0(USER_APP, "https://apps.example.test/", "ReadItem");
    let (d, text) = call_v(&e, "V2016_07_13", &install(&good)).await;
    let r = first(&d, "InstallAppResponse");
    assert_eq!(r.attr("ResponseClass"), Some("Success"), "{text}");
    assert_eq!(first(r, "WasFirstInstall").trimmed(), "true", "{text}");
    let x = first(r, "Extension");
    assert_eq!((first(x, "Id").trimmed(), first(x, "Type").trimmed(), first(x, "Requirements").trimmed(), first(x, "Version").trimmed()), (USER_APP, "Private", "ReadItem", "1.0"), "{text}");
    assert_eq!((first(x, "DisplayName").trimmed(), first(x, "LicenseStatus").trimmed(), first(x, "IconUrl").trimmed()), (format!("App {USER_APP}").as_str(), "Free", "https://apps.example.test/icon.png"), "{text}");
    // The second install replaces it.
    let (d, text) = call_v(&e, "V2016_07_13", &install(&good)).await;
    assert_eq!(first(&d, "WasFirstInstall").trimmed(), "false", "{text}");
    // The user's list has it, before the schema 1.0 default (master table extensions come first).
    let (d, text) = call(&e, "<m:GetAppManifests/>").await;
    let m = manifests(&d);
    assert_eq!(m.len(), 2, "{text}");
    assert!(m[0].contains(&format!("<Id>{USER_APP}</Id>")) && m[1].contains(&format!("<Id>{A}</Id>")), "{m:?}");
    assert!(m[0].contains(r#"<SourceLocation DefaultValue="https://apps.example.test/page.html" />"#), "{}", m[0]);
    // The master table holds it once.
    let get = r#"<m:GetUserConfiguration><m:UserConfigurationName Name="ExtensionMasterTable"><t:DistinguishedFolderId Id="inbox"/></m:UserConfigurationName><m:UserConfigurationProperties>XmlData</m:UserConfigurationProperties></m:GetUserConfiguration>"#;
    let (d, _) = call(&e, get).await;
    let xml = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(first(&d, "XmlData").trimmed()).unwrap()).unwrap();
    assert_eq!(xml.matches("<Extension>").count(), 1, "{xml}");
    assert!(xml.contains("<type>Private</type><scope>User</scope><manifest><OfficeApp "), "{xml}");
    // Uninstall.
    let (d, text) = call(&e, &format!("<m:UninstallApp><m:ID>{USER_APP}</m:ID></m:UninstallApp>")).await;
    assert_eq!(first(&d, "UninstallAppResponse").attr("ResponseClass"), Some("Success"), "{text}");
    let (d, _) = call(&e, "<m:GetAppManifests/>").await;
    assert_eq!(manifests(&d).len(), 1);
    let (d, text) = call(&e, &format!("<m:UninstallApp><m:ID>{USER_APP}</m:ID></m:UninstallApp>")).await;
    assert_eq!(code(&d, "UninstallAppResponse"), "ErrorExtensionNotFound", "{text}");
}

#[tokio::test]
async fn install_app_validates_the_manifest_like_the_schema_parser() {
    let (e, _dir) = env_with_defaults().await;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    let try_install = |m: String| {
        let e = &e;
        async move {
            let (d, text) = call_v(e, "V2016_07_13", &format!("<m:InstallApp><m:Manifest>{}</m:Manifest></m:InstallApp>", b64(&m))).await;
            let r = first(&d, "InstallAppResponse");
            (first(r, "ResponseCode").trimmed().to_owned(), first(r, "MessageText").trimmed().to_owned(), text)
        }
    };
    let ok = manifest_1_0(USER_APP, "https://apps.example.test/", "ReadItem");
    // A default's id cannot be overwritten.
    let (c, m, t) = try_install(manifest_1_0(A, "https://apps.example.test/", "ReadItem")).await;
    assert_eq!((c.as_str(), m.as_str()), ("ErrorInternalServerError", "The app you're trying to install has the same ID as a default app. You can't overwrite a default app."), "{t}");
    // The id must be a GUID; URLs of a user's extension must be absolute https.
    let (c, m, _) = try_install(ok.replace(USER_APP, "not-a-guid")).await;
    assert_eq!((c.as_str(), m.as_str()), ("ErrorInternalServerError", "This app can't be installed. The app doesn't have a valid identifier."));
    let (_, m, _) = try_install(manifest_1_0(USER_APP, "http://apps.example.test/", "ReadItem")).await;
    assert!(m.contains("contains an unsupported URL. You can only use https:// URLs"), "{m}");
    let (_, m, _) = try_install(manifest_1_0(USER_APP, "", "ReadItem")).await;
    assert!(m.contains("isn't a correctly formatted URL"), "{m}");
    // Regular expression rules need more than Restricted.
    let regex = ok.replace("ReadItem", "Restricted").replace(r#"<Rule xsi:type="ItemIs" ItemType="Message" />"#, r#"<Rule xsi:type="ItemHasRegularExpressionMatch" RegExName="r" RegExValue="a+" PropertyName="BodyAsPlaintext" />"#);
    let (_, m, _) = try_install(regex).await;
    assert!(m.contains("You can't create regex rules for apps when RequestedCapabilities is set to Restricted"), "{m}");
    // Not XML, the wrong schema, a missing OfficeApp, bad base64.
    let (c, m, _) = try_install("<OfficeApp".into()).await;
    assert!(c == "ErrorInternalServerError" && m.contains("The manifest XML file isn't valid."), "{m}");
    let (_, m, _) = try_install(ok.replace("appforoffice/1.0", "appforoffice/9.9")).await;
    assert!(m.contains("The manifest schema version, 9.9"), "{m}");
    let (_, m, _) = try_install("<Other xmlns=\"http://schemas.microsoft.com/office/appforoffice/1.0\"/>".into()).await;
    assert!(m.contains("The OfficeApp element is missing"), "{m}");
    let (d, text) = call_v(&e, "V2016_07_13", "<m:InstallApp><m:Manifest>***</m:Manifest></m:InstallApp>").await;
    assert_eq!(code(&d, "InstallAppResponse"), "ErrorInternalServerError", "{text}");
    // Asset id and manifest together, an asset id without market, a manifest URL (not fetched).
    let both = format!("<m:InstallApp><m:Manifest>{}</m:Manifest><m:MarketplaceAssetId>WA1</m:MarketplaceAssetId><m:MarketplaceContentMarket>en-US</m:MarketplaceContentMarket></m:InstallApp>", b64(&ok));
    let (d, text) = call_v(&e, "V2016_07_13", &both).await;
    assert_eq!(code(&d, "InstallAppResponse"), "ErrorInvalidArgument", "{text}");
    let (d, text) = call_v(&e, "V2016_07_13", "<m:InstallApp><m:Manifest/><m:MarketplaceAssetId>WA1</m:MarketplaceAssetId></m:InstallApp>").await;
    assert_eq!(code(&d, "InstallAppResponse"), "ErrorInvalidArgument", "{text}");
    let (d, text) = call_v(&e, "V2016_07_13", "<m:InstallApp><m:Manifest/><m:ManifestUrl>https://apps.example.test/m.xml</m:ManifestUrl></m:InstallApp>").await;
    assert_eq!(code(&d, "InstallAppResponse"), "ErrorCannotDownloadExtensionManifest", "{text}");
    // Too large.
    let big = format!("{ok}<!--{}-->", "x".repeat(262_144));
    let (c, m, _) = try_install(big).await;
    assert!(c == "ErrorInternalServerError" && m.contains("must be smaller than 256 KB"), "{m}");
}

#[tokio::test]
async fn client_access_tokens_and_the_private_catalog_answer_like_an_on_premises_server() {
    let (e, _dir) = env_with_defaults().await;
    let req = |id: &str, kind: &str, scope: &str| format!("<m:GetClientAccessToken><m:TokenRequests><t:TokenRequest><t:Id>{id}</t:Id><t:TokenType>{kind}</t:TokenType>{scope}</t:TokenRequest></m:TokenRequests></m:GetClientAccessToken>");
    // An extension the user does not have.
    let (d, text) = call(&e, &req(ID, "CallerIdentity", "")).await;
    let m = first(&d, "GetClientAccessTokenResponseMessage");
    assert_eq!((first(m, "ResponseCode").trimmed(), first(m, "MessageText").trimmed()), ("ErrorInvalidClientAccessTokenRequest", "The token for this extension could not be retrieved."), "{text}");
    // B asks for ReadItem only: an extension callback needs ReadWriteMailbox.
    let (d, text) = call(&e, &req(B, "ExtensionCallback", "")).await;
    assert_eq!(code(&d, "GetClientAccessTokenResponseMessage"), "ErrorInvalidClientAccessTokenRequest", "{text}");
    let (d, text) = call_v(&e, "V2017_07_11", &req(B, "ExtensionCallback", "")).await;
    assert_eq!(code(&d, "GetClientAccessTokenResponseMessage"), "ErrorUnauthorizedClientAccessTokenRequest", "{text}");
    let (d, text) = call(&e, &req(A, "ScopedToken", "")).await;
    assert_eq!(first(first(&d, "GetClientAccessTokenResponseMessage"), "MessageText").trimmed(), "The scoped token does not contain a valid scope.", "{text}");
    // The private catalog is off on premises.
    for op in ["GetPrivateCatalogAddIns", "GetLastPrivateCatalogUpdate"] {
        let (d, text) = call(&e, &format!("<m:{op}/>")).await;
        let r = first(&d, &format!("{op}Response"));
        assert_eq!((first(r, "ResponseCode").trimmed(), first(r, "MessageText").trimmed()), ("ErrorPrivateCatalogDisabled", "The Private Catalog feature is disabled."), "{text}");
    }
}
