//! Extended properties (`ExtendedFieldURI`): saving and reading the values through the store's property overlay (the storage
//! MAPI uses), the validation of the property path, and the
//! use of extended properties in restrictions and sort orders.

use crate::tests::{Env, all, call, codes, env, first};

const PUB: &str = r#"DistinguishedPropertySetId="PublicStrings""#;

fn ext_uri(name: &str, ty: &str) -> String {
    format!(r#"<t:ExtendedFieldURI {PUB} PropertyName="{name}" PropertyType="{ty}"/>"#)
}

/// The `ExtendedProperty` child of a container that sets `name` to `value` (a scalar `Value`).
fn ext_prop(name: &str, ty: &str, value: &str) -> String {
    format!("<t:ExtendedProperty>{}<t:Value>{value}</t:Value></t:ExtendedProperty>", ext_uri(name, ty))
}

async fn create_message(e: &Env, subject: &str, exts: &[String]) -> String {
    let (d, text) = call(
        e,
        &format!(
            r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="inbox"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>{subject}</t:Subject><t:Body BodyType="Text">body</t:Body>{}</t:Message></m:Items></m:CreateItem>"#,
            exts.concat()
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    first(&d, "ItemId").attr("Id").unwrap().to_owned()
}

async fn get_ext(e: &Env, id: &str, uri: &str) -> (String, Option<String>) {
    let (d, text) = call(
        e,
        &format!(
            r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{uri}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#
        ),
    )
    .await;
    let code = codes(&d).first().cloned().unwrap_or_default();
    let v = all(&d, "ExtendedProperty").first().and_then(|p| p.t_text("Value").map(str::to_owned));
    assert!(!text.is_empty());
    (code, v)
}

#[tokio::test]
async fn extended_property_is_saved_read_updated_and_deleted() {
    let e = env().await;
    let uri = ext_uri("zzprop", "String");
    let id = create_message(&e, "ZZ ext", &[ext_prop("zzprop", "String", "v1")]).await;
    assert_eq!(get_ext(&e, &id, &uri).await, ("NoError".into(), Some("v1".into())));

    // UpdateItem replaces the value.
    let (d, text) = call(
        &e,
        &format!(
            r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField>{uri}<t:Message>{}</t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#,
            ext_prop("zzprop", "String", "v2")
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert_eq!(get_ext(&e, &id, &uri).await, ("NoError".into(), Some("v2".into())));

    // Deleting the property removes it from the overlay: GetItem then has no ExtendedProperty at all.
    let (d, text) = call(
        &e,
        &format!(
            r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:DeleteItemField>{uri}</t:DeleteItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert_eq!(get_ext(&e, &id, &uri).await, ("NoError".into(), None));
}

#[tokio::test]
async fn extended_property_array_and_binary_round_trip() {
    let e = env().await;
    // StringArray: the value is a `Values` element of `Value` children.
    let arr = r#"<t:ExtendedProperty><t:ExtendedFieldURI DistinguishedPropertySetId="PublicStrings" PropertyName="zzarr" PropertyType="StringArray"/><t:Values><t:Value>a</t:Value><t:Value>b</t:Value></t:Values></t:ExtendedProperty>"#.to_owned();
    let id = create_message(&e, "ZZ arr", &[arr]).await;
    let (d, text) = call(
        &e,
        &format!(
            r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:ExtendedFieldURI DistinguishedPropertySetId="PublicStrings" PropertyName="zzarr" PropertyType="StringArray"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let vals: Vec<&str> = all(&d, "Value").iter().map(|v| v.trimmed()).collect();
    assert_eq!(vals, vec!["a", "b"], "{text}");

    // Binary is base64 on the wire.
    let bin = r#"<t:ExtendedProperty><t:ExtendedFieldURI DistinguishedPropertySetId="PublicStrings" PropertyName="zzbin" PropertyType="Binary"/><t:Value>AAEC</t:Value></t:ExtendedProperty>"#.to_owned();
    let id = create_message(&e, "ZZ bin", &[bin]).await;
    let uri = ext_uri("zzbin", "Binary");
    assert_eq!(get_ext(&e, &id, &uri).await, ("NoError".into(), Some("AAEC".into())));
}

#[tokio::test]
async fn folder_extended_property_is_saved_read_and_updated() {
    let e = env().await;
    let uri = ext_uri("zzfolder", "String");
    let (d, text) = call(
        &e,
        &format!(
            r#"<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>ZZExtFolder</t:DisplayName>{}</t:Folder></m:Folders></m:CreateFolder>"#,
            ext_prop("zzfolder", "String", "f1")
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let fid = first(&d, "FolderId").attr("Id").unwrap().to_owned();

    let get = |fid: &str| {
        format!(
            r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{uri}</t:AdditionalProperties></m:FolderShape><m:FolderIds><t:FolderId Id="{fid}"/></m:FolderIds></m:GetFolder>"#
        )
    };
    let (d, text) = call(&e, &get(&fid)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert_eq!(first(&d, "ExtendedProperty").t_text("Value"), Some("f1"));

    // UpdateFolder writes the folder's overlay.
    let (d, text) = call(
        &e,
        &format!(
            r#"<m:UpdateFolder><m:FolderChanges><t:FolderChange><t:FolderId Id="{fid}"/><t:Updates><t:SetFolderField>{uri}<t:Folder>{}</t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>"#,
            ext_prop("zzfolder", "String", "f2")
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let (d, text) = call(&e, &get(&fid)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert_eq!(first(&d, "ExtendedProperty").t_text("Value"), Some("f2"));

    // DeleteFolderField removes it.
    let (d, text) = call(
        &e,
        &format!(
            r#"<m:UpdateFolder><m:FolderChanges><t:FolderChange><t:FolderId Id="{fid}"/><t:Updates><t:DeleteFolderField>{uri}</t:DeleteFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>"#
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let (d, text) = call(&e, &get(&fid)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert!(all(&d, "ExtendedProperty").is_empty(), "{text}");
}

#[tokio::test]
async fn invalid_extended_property_paths_fail_the_response_message() {
    let e = env().await;
    let id = create_message(&e, "ZZ invalid", &[]).await;
    // A well-known named property keeps its type: Common 34070
    // (PidLidCommonStart) is a SystemTime, asked for as Integer it is ErrorInvalidExtendedProperty. The lab answers this as a
    // response message error (not a fault) and echoes the path in MessageXml.
    let (d, text) = call(
        &e,
        &format!(
            r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:ExtendedFieldURI PropertyTag="0x0E08" PropertyType="Integer"/><t:ExtendedFieldURI DistinguishedPropertySetId="Common" PropertyId="34070" PropertyType="Integer"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["ErrorInvalidExtendedProperty"], "{text}");
    let xml = first(&d, "MessageXml");
    let uri = first(xml, "ExtendedFieldURI");
    assert_eq!(uri.attr("DistinguishedPropertySetId"), Some("Common"));
    assert_eq!(uri.attr("PropertyId"), Some("34070"));
    assert_eq!(uri.attr("PropertyType"), Some("Integer"));
    assert!(text.contains("The extended property attribute combination is invalid."), "{text}");

    // A tag in the custom (named) range cannot name a custom property; an unrequestable MAPI type is refused.
    for (uri, code) in [
        (r#"<t:ExtendedFieldURI PropertyTag="0x8001" PropertyType="String"/>"#, "ErrorNoPropertyTagForCustomProperties"),
        (r#"<t:ExtendedFieldURI PropertyTag="0x0037" PropertyType="Object"/>"#, "ErrorUnsupportedMapiPropertyType"),
        // An unknown distinguished set and an incomplete path do not classify.
        (r#"<t:ExtendedFieldURI DistinguishedPropertySetId="NoSuchSet" PropertyName="x" PropertyType="String"/>"#, "ErrorInvalidExtendedProperty"),
        (r#"<t:ExtendedFieldURI DistinguishedPropertySetId="PublicStrings" PropertyType="String"/>"#, "ErrorInvalidExtendedProperty"),
    ] {
        let (d, text) = call(
            &e,
            &format!(
                r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{uri}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#
            ),
        )
        .await;
        assert_eq!(codes(&d), vec![code], "{uri}: {text}");
    }
}

#[tokio::test]
async fn restriction_and_sort_on_extended_properties() {
    let e = env().await;
    // Items in delivery order: a (10), b (20), c (30); a String property `zzlabel` for Contains.
    let mut ids = Vec::new();
    for (subject, rank, label) in [("ZZext a", "10", "alpha"), ("ZZext b", "20", "beta"), ("ZZext c", "30", "gamma")] {
        let id = create_message(&e, subject, &[ext_prop("zzrank", "Integer", rank), ext_prop("zzlabel", "String", label)]).await;
        ids.push(id);
    }
    let find = |restriction: &str, sort: &str| {
        format!(
            r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape>{restriction}{sort}<m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#
        )
    };
    let rank_uri = ext_uri("zzrank", "Integer");
    let sort_asc = format!(r#"<m:SortOrder><t:FieldOrder Order="Ascending">{rank_uri}</t:FieldOrder></m:SortOrder>"#);

    // Sort ascending by the stored Integer and descending too (the values are read from the overlay).
    for (order, want) in [("Ascending", vec!["ZZext a", "ZZext b", "ZZext c"]), ("Descending", vec!["ZZext c", "ZZext b", "ZZext a"])] {
        let sort = format!(r#"<m:SortOrder><t:FieldOrder Order="{order}">{rank_uri}</t:FieldOrder></m:SortOrder>"#);
        let (d, text) = call(&e, &find("", &sort)).await;
        assert_eq!(codes(&d), vec!["NoError"], "{text}");
        let got: Vec<String> = all(&d, "Subject").iter().map(|s| s.trimmed().to_owned()).collect();
        assert_eq!(got, want, "{order}");
    }

    // IsEqualTo on the Integer property (the constant is coerced to the property's type).
    let r = format!(r#"<m:Restriction><t:IsEqualTo>{rank_uri}<t:FieldURIOrConstant><t:Constant Value="20"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction>"#);
    let (d, text) = call(&e, &find(&r, &sort_asc)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert_eq!(all(&d, "Subject").iter().map(|s| s.trimmed()).collect::<Vec<_>>(), vec!["ZZext b"], "{text}");

    // IsGreaterThan.
    let r = format!(r#"<m:Restriction><t:IsGreaterThan>{rank_uri}<t:FieldURIOrConstant><t:Constant Value="15"/></t:FieldURIOrConstant></t:IsGreaterThan></m:Restriction>"#);
    let (d, text) = call(&e, &find(&r, &sort_asc)).await;
    assert_eq!(all(&d, "Subject").iter().map(|s| s.trimmed()).collect::<Vec<_>>(), vec!["ZZext b", "ZZext c"], "{text}");

    // Contains on the String property.
    let label = ext_uri("zzlabel", "String");
    let r = format!(r#"<m:Restriction><t:Contains ContainmentMode="Substring" ContainmentComparison="IgnoreCase">{label}<t:Constant Value="LPH"/></t:Contains></m:Restriction>"#);
    let (d, text) = call(&e, &find(&r, &sort_asc)).await;
    assert_eq!(all(&d, "Subject").iter().map(|s| s.trimmed()).collect::<Vec<_>>(), vec!["ZZext a"], "{text}");

    // Exists: only the items that carry the property.
    let r = format!(r#"<m:Restriction><t:Exists>{label}</t:Exists></m:Restriction>"#);
    let (d, text) = call(&e, &find(&r, &sort_asc)).await;
    assert_eq!(all(&d, "Subject").len(), 3, "{text}");
    // A named property nothing stored has no value: no row keeps it.
    let r = format!(r#"<m:Restriction><t:Exists>{}</t:Exists></m:Restriction>"#, ext_uri("zznone", "String"));
    let (d, text) = call(&e, &find(&r, &sort_asc)).await;
    assert!(all(&d, "Subject").is_empty(), "{text}");
    // The same property named by its set GUID is the same property.
    let r = r#"<m:Restriction><t:IsEqualTo><t:ExtendedFieldURI PropertySetId="00020329-0000-0000-C000-000000000046" PropertyName="zzrank" PropertyType="Integer"/><t:FieldURIOrConstant><t:Constant Value="30"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction>"#;
    let (d, text) = call(&e, &find(r, &sort_asc)).await;
    assert_eq!(all(&d, "Subject").iter().map(|s| s.trimmed()).collect::<Vec<_>>(), vec!["ZZext c"], "{text}");

    // Ids survive as a cross-check of the fixture.
    assert_eq!(ids.len(), 3);
}

#[tokio::test]
async fn sort_on_a_builtin_extended_tag_reads_the_item_field() {
    let e = env().await;
    // PidTagMessageClass (0x001A) is the item's own class; an Integer custom tag is read from the overlay. PidTagSubject is
    // refused by the store (lab: "Cannot sort a table"), which the sort path keeps.
    for subject in ["ZZtag a", "ZZtag b"] {
        create_message(&e, subject, &[]).await;
    }
    let sort = r#"<m:SortOrder><t:FieldOrder Order="Ascending"><t:ExtendedFieldURI PropertyTag="0x001A" PropertyType="String"/></t:FieldOrder><t:FieldOrder Order="Ascending"><t:FieldURI FieldURI="item:Subject"/></t:FieldOrder></m:SortOrder>"#;
    let (d, text) = call(
        &e,
        &format!(
            r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape>{sort}<m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let got: Vec<&str> = all(&d, "Subject").iter().map(|s| s.trimmed()).collect();
    assert_eq!(got, vec!["ZZtag a", "ZZtag b"], "{text}");
}
