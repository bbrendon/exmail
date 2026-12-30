//! Custom MailTips and the organization's MailTips settings through SOAP (lab 2026-12-24: `GetMailTips`, `GetServiceConfiguration`).

use crate::tests::{PW, all, call, codes, env, first, send};
use ex_store::{Member, NewGroup, Source};

fn request(addresses: &[&str], tips: &str) -> String {
    let rcpts: String = addresses.iter().map(|a| format!("<t:Mailbox><t:EmailAddress>{a}</t:EmailAddress></t:Mailbox>")).collect();
    format!(r#"<m:GetMailTips><m:SendingAs><t:EmailAddress>alice@example.test</t:EmailAddress></m:SendingAs><m:Recipients>{rcpts}</m:Recipients><m:MailTipsRequested>{tips}</m:MailTipsRequested></m:GetMailTips>"#)
}

fn oof_empty(t: &crate::xml::Node) -> bool {
    t.t("OutOfOffice").and_then(|o| o.t("ReplyBody")).and_then(|r| r.t_text("Message")).unwrap_or_default().is_empty()
}

fn doc(t: &str) -> String {
    format!("<html>\r\n<body>\r\n{t}\r\n</body>\r\n</html>\r\n")
}

async fn set_tip(e: &crate::tests::Env, id: i64, list: &[String], group: bool) {
    let json = serde_json::to_string(list).unwrap();
    if group {
        e.state.store.set_group_attr(id, ex_directory::mailtip::ATTR, &json).await.unwrap();
    } else {
        e.state.store.set_attr(id, ex_directory::mailtip::ATTR, &json, Source::Local).await.unwrap();
    }
}

async fn culture_call(e: &crate::tests::Env, culture: &str, body: &str) -> (crate::xml::Node, String) {
    let basic = format!("Basic {}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, format!("alice@example.test:{PW}")));
    let env = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"><s:Header><t:RequestServerVersion Version="Exchange2013_SP1"/><t:MailboxCulture>{culture}</t:MailboxCulture></s:Header><s:Body>{body}</s:Body></s:Envelope>"#
    );
    let (_, _, text) = send(e, "POST", "/EWS/Exchange.asmx", Some(basic), env).await;
    (crate::xml::parse(text.as_bytes()).unwrap(), text)
}

#[tokio::test]
async fn the_custom_tip_follows_the_culture_of_the_request() {
    let e = env().await;
    let st = &e.state.store;
    let bob = st.account_by_address("bob@example.test").await.unwrap().unwrap();
    set_tip(&e, bob.id, &[format!("default:{}", doc("ZZ default tip")), format!("de:{}", doc("ZZ Hinweis")), format!("pt:{}", doc("<b>ZZ dica</b>"))], false).await;
    let g = st.create_group(NewGroup { name: "team".into(), address: Some("team@example.test".into()), display_name: "Team".into(), ..Default::default() }).await.unwrap();
    st.add_group_member(g.id, Member::Account(bob.id), Source::Local).await.unwrap();
    set_tip(&e, g.id, &[format!("default:{}", doc("<p>one</p>\r\n<p>two</p>"))], true).await;

    let tip = |d: &crate::xml::Node, i: usize| all(d, "MailTips")[i].t_text("CustomMailTip").map(str::to_owned);
    // Lab: the tip is the html fragment made safe, `<div>text </div>`; no culture means the caller's (none here: the default entry).
    let (d, _) = call(&e, &request(&["bob@example.test", "team@example.test", "alice@example.test"], "CustomMailTip")).await;
    assert_eq!(tip(&d, 0).as_deref(), Some("<div>ZZ default tip </div>"));
    assert_eq!(tip(&d, 1).as_deref(), Some("<div>\r\n<p>one</p>\r\n<p>two</p>\r\n</div>"));
    // A mailbox without a tip has the element, empty.
    assert!(all(&d, "MailTips")[2].t("CustomMailTip").is_some());
    assert_eq!(tip(&d, 2).unwrap_or_default(), "");
    // `MailboxCulture`: de-DE finds `de`, pt-BR finds `pt`, ja-JP and fr-CA fall back to the default entry.
    for (culture, want) in [("de-DE", "<div>ZZ Hinweis </div>"), ("pt-BR", "<div><b>ZZ dica</b> </div>"), ("ja-JP", "<div>ZZ default tip </div>"), ("fr-CA", "<div>ZZ default tip </div>")] {
        let (d, text) = culture_call(&e, culture, &request(&["bob@example.test"], "CustomMailTip")).await;
        assert_eq!(tip(&d, 0).as_deref(), Some(want), "{culture}: {text}");
    }
    // Not asked for: not answered.
    let (d, _) = call(&e, &request(&["bob@example.test"], "Scope")).await;
    assert!(all(&d, "MailTips")[0].t("CustomMailTip").is_none());
}

#[tokio::test]
async fn the_organization_settings_change_the_answers() {
    let e = env().await;
    let st = &e.state.store;
    let bob = st.account_by_address("bob@example.test").await.unwrap().unwrap();
    let alice = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    st.set_attr(bob.id, "name", "bob", Source::Local).await.unwrap();
    let g = st.create_group(NewGroup { name: "team".into(), address: Some("team@example.test".into()), display_name: "Team".into(), ..Default::default() }).await.unwrap();
    st.add_group_member(g.id, Member::Account(bob.id), Source::Local).await.unwrap();
    st.add_group_member(g.id, Member::Account(alice.id), Source::Local).await.unwrap();
    let svc = r#"<m:GetServiceConfiguration><m:ActingAs><t:EmailAddress>alice@example.test</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></m:ActingAs><m:RequestedConfiguration><m:ConfigurationName>MailTips</m:ConfigurationName></m:RequestedConfiguration></m:GetServiceConfiguration>"#;
    // Defaults (lab): all tips on, external recipient tips off, threshold 25, group metrics on.
    let (d, _) = call(&e, svc).await;
    assert_eq!(first(&d, "MailTipsEnabled").trimmed(), "true");
    assert_eq!(first(&d, "LargeAudienceThreshold").trimmed(), "25");
    assert_eq!(first(&d, "ShowExternalRecipientCount").trimmed(), "false");
    let (d, _) = call(&e, &request(&["team@example.test", "bob@example.test"], "All")).await;
    let tips = all(&d, "MailTips");
    assert_eq!(tips[0].t_text("TotalMemberCount"), Some("2"));
    assert!(tips[0].t("ExternalMemberCount").is_none());
    assert_eq!(tips[1].t_text("MailboxFull"), Some("false"));

    st.set_mailtips_org(&ex_store::MailTipsOrg { all_tips_enabled: true, external_recipients_tips_enabled: true, group_metrics_enabled: false, large_audience_threshold: 3, mailbox_sourced_tips_enabled: false }).await.unwrap();
    let (d, _) = call(&e, svc).await;
    assert_eq!(first(&d, "LargeAudienceThreshold").trimmed(), "3");
    assert_eq!(first(&d, "ShowExternalRecipientCount").trimmed(), "true");
    let (d, _) = call(&e, &request(&["team@example.test", "bob@example.test", "x@remote.test"], "All")).await;
    let tips = all(&d, "MailTips");
    // Without group metrics a group is one recipient; the external count is answered now (a mailbox 0, an outside address 1).
    assert_eq!(tips[0].t_text("TotalMemberCount"), Some("1"));
    assert_eq!(tips[0].t_text("ExternalMemberCount"), Some("0"));
    assert_eq!(tips[1].t_text("ExternalMemberCount"), Some("0"));
    assert_eq!(tips[2].t_text("ExternalMemberCount"), Some("1"));
    // No mailbox sourced tips: the defaults (lab: `MailboxFull` false, an empty out-of-office reply).
    assert_eq!(tips[1].t_text("MailboxFull"), Some("false"));
    assert!(oof_empty(tips[1]));

    // Switched off: the whole call is the fault `ErrorMailTipsDisabled`; the configuration says so too.
    st.set_mailtips_org(&ex_store::MailTipsOrg { all_tips_enabled: false, ..Default::default() }).await.unwrap();
    let (d, text) = call(&e, &request(&["bob@example.test"], "All")).await;
    assert_eq!(codes(&d), vec!["ErrorMailTipsDisabled"], "{text}");
    // Lab 2026-12-24: `<GetMailTipsResponse ResponseClass="Error"><MessageText>MailTips aren't available for your organization.</MessageText><ResponseCode>ErrorMailTipsDisabled</ResponseCode><DescriptiveLinkKey>0</DescriptiveLinkKey>`.
    assert!(text.contains("MailTips aren&apos;t available for your organization.") && text.contains(r#"ResponseClass="Error"><m:MessageText>"#), "{text}");
    let (d, _) = call(&e, svc).await;
    assert_eq!(first(&d, "MailTipsEnabled").trimmed(), "false");
}

#[tokio::test]
async fn the_answer_has_the_shape_outlook_parses() {
    // Outlook (OUTLOOK.EXE, `CGetMailTipResponse` grammar, string search 2026-12-24) reads a `MailTipsResponseMessageType` with a `ResponseCode` and a
    // `MailTips` element whose children (an unordered group) are the tips by name, `RecipientAddress` among them; the lab sends `MessageText`
    // (the element as text), `ResponseCode`, `MailTips`. `GetServiceConfiguration` answers `MailTipsConfiguration` as the lab does.
    let e = env().await;
    let (d, text) = call(&e, &request(&["bob@example.test"], "All")).await;
    let msg = first(&d, "MailTipsResponseMessageType");
    assert_eq!(msg.children.first().map(|c| c.name.as_str()), Some("MessageText"), "{text}");
    assert!(msg.children.iter().any(|c| c.name == "ResponseCode") && msg.t("RecipientAddress").is_none());
    let tips = first(msg, "MailTips");
    assert_eq!(tips.children.first().map(|c| c.name.as_str()), Some("RecipientAddress"));
    assert!(tips.t("CustomMailTip").is_some() && tips.t_text("MaxMessageSize").is_some());
    let (d, _) = call(&e, r#"<m:GetServiceConfiguration><m:ActingAs><t:EmailAddress>alice@example.test</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></m:ActingAs><m:RequestedConfiguration><m:ConfigurationName>MailTips</m:ConfigurationName></m:RequestedConfiguration></m:GetServiceConfiguration>"#).await;
    let names: Vec<&str> = first(&d, "MailTipsConfiguration").children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["MailTipsEnabled", "MaxRecipientsPerGetMailTipsRequest", "MaxMessageSize", "LargeAudienceThreshold", "ShowExternalRecipientCount", "InternalDomains", "PolicyTipsEnabled", "LargeAudienceCap"]);
}

/// A mailbox with limits of its own: what `GetServiceConfiguration` gives is the sender's `MaxSendSize`, what `GetMailTips`
/// gives the recipient's `MaxReceiveSize` (else the organization's), and sending a larger message is refused.
#[tokio::test]
async fn size_limits_come_from_the_mailbox() {
    use ex_directory::mailboxlimits::{MAX_RECEIVE, MAX_SEND};
    let e = env().await;
    let st = &e.state.store;
    let alice = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    let config = r#"<m:GetServiceConfiguration><m:ActingAs><t:EmailAddress>alice@example.test</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></m:ActingAs><m:RequestedConfiguration><t:ConfigurationName>MailTips</t:ConfigurationName></m:RequestedConfiguration></m:GetServiceConfiguration>"#;
    let max = |d: &crate::xml::Node| first(d, "MaxMessageSize").trimmed().to_owned();
    assert_eq!(max(&call(&e, config).await.0), "10485760");
    assert_eq!(max(&call(&e, &request(&["alice@example.test"], "All")).await.0), "10485760");
    st.set_attr(alice.id, MAX_SEND, "4096", Source::Local).await.unwrap();
    st.set_attr(alice.id, MAX_RECEIVE, "8192", Source::Local).await.unwrap();
    assert_eq!(max(&call(&e, config).await.0), "4096");
    assert_eq!(max(&call(&e, &request(&["alice@example.test"], "All")).await.0), "8192");

    let item = |disposition: &str, content: &str| {
        let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, content);
        format!(r#"<m:CreateItem MessageDisposition="{disposition}"><m:Items><t:Message><t:MimeContent>{data}</t:MimeContent></t:Message></m:Items></m:CreateItem>"#)
    };
    let attached = |len: usize| {
        format!(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>s</t:Subject><t:Attachments><t:FileAttachment><t:Name>a.bin</t:Name><t:Content>{}</t:Content></t:FileAttachment></t:Attachments><t:ToRecipients><t:Mailbox><t:EmailAddress>alice@example.test</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>"#, base64::Engine::encode(&base64::engine::general_purpose::STANDARD, vec![7u8; len]))
    };
    st.set_attr(alice.id, MAX_RECEIVE, "4096", Source::Local).await.unwrap();
    let plain = format!("From: alice@example.test\r\nTo: alice@example.test\r\nSubject: s\r\n\r\n{}", "x\r\n".repeat(3000));
    assert_eq!(codes(&call(&e, &item("SendOnly", &plain)).await.0), vec!["ErrorMimeContentInvalid"]);
    assert_eq!(codes(&call(&e, &attached(6000)).await.0), vec!["ErrorMessageSizeExceeded"]);
    // The attachment counts as its bytes, not as the base64 that carries it.
    assert_eq!(codes(&call(&e, &attached(3000)).await.0), vec!["NoError"]);
}
