//! FindPeople and GetPersona through real SOAP requests (`Services.Core.FindPeople`, `GetPersona`).

use crate::tests::{Env, all, call, env, first};

async fn contact(e: &Env, xml: &str) -> String {
    let (d, text) = call(e, &format!(r#"<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="contacts"/></m:SavedItemFolderId><m:Items>{xml}</m:Items></m:CreateItem>"#)).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
    first(&d, "ItemId").attr("Id").unwrap().to_owned()
}

fn find(parent: &str, view: &str, extra: &str) -> String {
    format!(r#"<m:FindPeople><m:PersonaShape><t:BaseShape>Default</t:BaseShape></m:PersonaShape><m:IndexedPageItemView {view}/>{parent}{extra}</m:FindPeople>"#)
}

const CONTACTS: &str = r#"<m:ParentFolderId><t:DistinguishedFolderId Id="contacts"/></m:ParentFolderId>"#;

#[tokio::test]
async fn browse_search_and_page_the_contacts() {
    let e = env().await;
    for (g, s, mail) in [("Ann", "Archer", "ann@acme.example"), ("Bob", "Baker", "bob@baker.example"), ("Cy", "Cook", "cy@cook.example")] {
        contact(&e, &format!("<t:Contact><t:GivenName>{g}</t:GivenName><t:Surname>{s}</t:Surname><t:CompanyName>Acme</t:CompanyName><t:EmailAddresses><t:Entry Key=\"EmailAddress1\">{mail}</t:Entry></t:EmailAddresses></t:Contact>")).await;
    }
    // Browse, two per page.
    let (d, text) = call(&e, &find(CONTACTS, r#"MaxEntriesReturned="2" Offset="0" BasePoint="Beginning""#, "")).await;
    let r = first(&d, "FindPeopleResponse");
    assert_eq!(r.attr("ResponseClass"), Some("Success"), "{text}");
    assert_eq!(all(&d, "Persona").len(), 2, "{text}");
    assert_eq!(first(&d, "TotalNumberOfPeopleInView").trimmed(), "3");
    assert_eq!(first(&d, "FirstLoadedRowIndex").trimmed(), "0");
    assert_eq!(first(&d, "FirstMatchingRowIndex").trimmed(), "-1");
    let p = first(&d, "Persona");
    assert_eq!(first(p, "PersonaType").trimmed(), "Person");
    assert_eq!(first(p, "GivenName").trimmed(), "Ann");
    assert_eq!(first(first(p, "Address"), "EmailAddress").trimmed(), "ann@acme.example");
    let id = first(p, "PersonaId").attr("Id").unwrap().to_owned();
    // The next page, and from the end.
    let (d, _) = call(&e, &find(CONTACTS, r#"MaxEntriesReturned="2" Offset="2" BasePoint="Beginning""#, "")).await;
    assert_eq!(all(&d, "Persona").len(), 1);
    assert_eq!(first(&d, "FirstLoadedRowIndex").trimmed(), "2");
    let (d, _) = call(&e, &find(CONTACTS, r#"MaxEntriesReturned="1" Offset="0" BasePoint="End""#, "")).await;
    assert_eq!(first(first(&d, "Persona"), "Surname").trimmed(), "Cook");
    // IdOnly.
    let (d, _) = call(&e, r#"<m:FindPeople><m:PersonaShape><t:BaseShape>IdOnly</t:BaseShape></m:PersonaShape><m:IndexedPageItemView MaxEntriesReturned="5" Offset="0" BasePoint="Beginning"/><m:ParentFolderId><t:DistinguishedFolderId Id="contacts"/></m:ParentFolderId></m:FindPeople>"#).await;
    assert!(first(first(&d, "Persona"), "PersonaId").attr("Id").is_some());
    assert!(all(&d, "DisplayName").is_empty());

    // Search: word prefixes of names and addresses, no offset.
    let q = |s: &str| format!("<m:QueryString>{s}</m:QueryString>");
    let (d, text) = call(&e, &find(CONTACTS, r#"MaxEntriesReturned="10" Offset="0" BasePoint="Beginning""#, &q("bak"))).await;
    assert_eq!(all(&d, "Persona").len(), 1, "{text}");
    assert_eq!(first(&d, "TotalNumberOfPeopleInView").trimmed(), "0");
    let (d, _) = call(&e, &find(CONTACTS, r#"MaxEntriesReturned="10" Offset="0" BasePoint="Beginning""#, &q("acme"))).await;
    assert_eq!(all(&d, "Persona").len(), 3);
    let (d, _) = call(&e, &find("", r#"Offset="0" BasePoint="Beginning""#, &q("cy cook"))).await;
    assert_eq!(all(&d, "Persona").len(), 1);

    // GetPersona by id and by address; unknown ids are not found.
    let (d, text) = call(&e, &format!(r#"<m:GetPersona><m:PersonaId Id="{id}"/></m:GetPersona>"#)).await;
    let m = first(&d, "GetPersonaResponseMessage");
    assert_eq!(m.attr("ResponseClass"), Some("Success"), "{text}");
    assert_eq!(first(first(m, "Persona"), "PersonaId").attr("Id"), Some(id.as_str()));
    assert_eq!(first(first(m, "Attribution"), "DisplayName").trimmed(), "Outlook");
    let (d, _) = call(&e, r#"<m:GetPersona><m:EmailAddress><t:EmailAddress>BOB@baker.example</t:EmailAddress></m:EmailAddress></m:GetPersona>"#).await;
    assert_eq!(first(first(&d, "Persona"), "Surname").trimmed(), "Baker");
    let (d, _) = call(&e, r#"<m:GetPersona><m:EmailAddress><t:EmailAddress>nobody@x.example</t:EmailAddress></m:EmailAddress></m:GetPersona>"#).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "ErrorItemNotFound");
}

#[tokio::test]
async fn the_directory_and_the_validation_rules() {
    let e = env().await;
    let dir = r#"<m:ParentFolderId><t:DistinguishedFolderId Id="directory"/></m:ParentFolderId>"#;
    let (d, text) = call(&e, &find(dir, r#"Offset="0" BasePoint="Beginning""#, "<m:QueryString>bob</m:QueryString>")).await;
    assert_eq!(all(&d, "Persona").len(), 1, "{text}");
    assert_eq!(first(first(&d, "Persona"), "DisplayName").trimmed(), "Bob");
    // Browsing needs MaxEntriesReturned, a search takes no offset, MaxEntriesReturned must be positive, AllProperties is refused.
    for (parent, view, extra, code) in [
        (CONTACTS, r#"Offset="0" BasePoint="Beginning""#, "", "ErrorInvalidIndexedPagingParameters"),
        (dir, r#"Offset="3" BasePoint="Beginning""#, "<m:QueryString>a</m:QueryString>", "ErrorInvalidIndexedPagingParameters"),
        (CONTACTS, r#"MaxEntriesReturned="0" Offset="0" BasePoint="Beginning""#, "", "ErrorInvalidPagingMaxRows"),
        ("", r#"MaxEntriesReturned="5" Offset="0" BasePoint="Beginning""#, "", "ErrorInvalidRequest"),
    ] {
        let (d, text) = call(&e, &find(parent, view, extra)).await;
        assert_eq!(first(&d, "FindPeopleResponse").attr("ResponseClass"), Some("Error"), "{text}");
        assert_eq!(first(&d, "ResponseCode").trimmed(), code, "{view}");
    }
    let (d, _) = call(&e, r#"<m:FindPeople><m:PersonaShape><t:BaseShape>AllProperties</t:BaseShape></m:PersonaShape><m:IndexedPageItemView MaxEntriesReturned="5" Offset="0" BasePoint="Beginning"/><m:ParentFolderId><t:DistinguishedFolderId Id="contacts"/></m:ParentFolderId></m:FindPeople>"#).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "ErrorInvalidRequest");
    // One-off address.
    let (d, _) = call(&e, &find("", r#"Offset="0" BasePoint="Beginning""#, "<m:QueryString>who@elsewhere.example</m:QueryString><m:ShouldResolveOneOffEmailAddress>true</m:ShouldResolveOneOffEmailAddress>")).await;
    assert_eq!(first(first(&d, "Persona"), "DisplayName").trimmed(), "who@elsewhere.example");
}
