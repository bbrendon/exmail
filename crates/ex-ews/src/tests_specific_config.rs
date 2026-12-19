//! `GetSpecificUserConfiguration` (`Services.Core.GetSpecificUserConfiguration`, `GetSpecificUserConfigurationRequest.Validate`).

use crate::tests::{all, call, env, first};

fn get(folder: &str, name: &str, props: &str) -> String {
    format!(r#"<m:GetSpecificUserConfiguration><m:UserConfigurationName Name="{name}"><t:DistinguishedFolderId Id="{folder}"/></m:UserConfigurationName><m:UserConfigurationProperties>{props}</m:UserConfigurationProperties></m:GetSpecificUserConfiguration>"#)
}

#[tokio::test]
async fn specific_configuration_answers_the_dictionary_of_the_allowed_pair_only() {
    let e = env().await;
    let create = r#"<m:CreateUserConfiguration><m:UserConfiguration><t:UserConfigurationName Name="OWA.UserOptions"><t:DistinguishedFolderId Id="root"/></t:UserConfigurationName><t:Dictionary><t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>theme</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Integer32</t:Type><t:Value>7</t:Value></t:DictionaryValue></t:DictionaryEntry></t:Dictionary><t:XmlData>PHg+PC94Pg==</t:XmlData></m:UserConfiguration></m:CreateUserConfiguration>"#;
    let (d, text) = call(&e, create).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");

    let (d, text) = call(&e, &get("root", "OWA.UserOptions", "Dictionary")).await;
    let m = first(&d, "GetSpecificUserConfigurationResponseMessage");
    assert_eq!(m.attr("ResponseClass"), Some("Success"), "{text}");
    assert_eq!(first(first(&d, "DictionaryValue"), "Value").trimmed(), "7");
    // No ItemId, XmlData or BinaryData, whatever the stored configuration holds.
    assert!(all(&d, "ItemId").is_empty() && all(&d, "XmlData").is_empty() && all(&d, "BinaryData").is_empty(), "{text}");

    // Validation: only the Dictionary part, only the well-known root folder with OWA.UserOptions.
    for (folder, name, props) in [("root", "OWA.UserOptions", "All"), ("inbox", "OWA.UserOptions", "Dictionary"), ("root", "Other", "Dictionary")] {
        let (d, text) = call(&e, &get(folder, name, props)).await;
        let m = first(&d, "GetSpecificUserConfigurationResponseMessage");
        assert_eq!(m.attr("ResponseClass"), Some("Error"), "{text}");
        assert_eq!(first(m, "ResponseCode").trimmed(), "ErrorInvalidRequest", "{folder} {name} {props}");
    }
}
