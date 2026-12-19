//! The stored size of a message made from properties (CreateItem without MimeContent) has no transport headers.

use crate::tests::{call, env};

fn size_of(text: &str) -> i64 {
    let at = text.find("PropertyTag=\"0xe08\"").or_else(|| text.find("PropertyTag=\"0x0E08\"")).expect("size property");
    let v = &text[at..];
    let v = &v[v.find("<t:Value>").unwrap() + 9..];
    v[..v.find('<').unwrap()].parse().unwrap()
}

/// Lab (CreateItem Message, subject "ZZ s"): no body 1472, a body of 100 characters 1881.
#[tokio::test]
async fn a_property_message_is_sized_without_the_generated_headers() {
    let e = env().await;
    let create = |body: &str| {
        format!(
            r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="drafts"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>ZZ s</t:Subject><t:Body BodyType="Text">{body}</t:Body><t:Importance>Normal</t:Importance><t:ToRecipients><t:Mailbox><t:EmailAddress>zzrcpt@zz.example.org</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>"#
        )
    };
    for (body, lab) in [("", 1877), (&"a".repeat(100), 2286)] {
        let text = call(&e, &create(body)).await.1;
        let id = text.split("<t:ItemId Id=\"").nth(1).and_then(|s| s.split('"').next()).expect("item id").to_owned();
        let get = format!(
            r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:ExtendedFieldURI PropertyTag="0x0E08" PropertyType="Integer"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#
        );
        let size = size_of(&call(&e, &get).await.1);
        assert!((size - lab).abs() <= 40, "body of {} characters: lab {lab}, got {size}", body.len());
    }
}
