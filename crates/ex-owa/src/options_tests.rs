//! Options area tests: requests shaped like the lab captures (`analysis/live/owa-options-*.txt`).

use super::*;
use crate::options::{html_to_text, iso, normalize_message_html};
use ex_pim::{Audience, Oof, OofState};

fn hdr() -> Value {
    json!({"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "V2016_06_15",
        "TimeZoneContext": {"__type": "TimeZoneContext:#Exchange", "TimeZoneDefinition": {"__type": "TimeZoneDefinitionType:#Exchange", "Id": "UTC"}}})
}

fn req(ty: &str, mut members: Value) -> Value {
    let o = members.as_object_mut().unwrap();
    o.insert("__type".into(), json!(format!("{ty}:#Exchange")));
    o.insert("Header".into(), hdr());
    members
}

async fn login(e: &Env) -> (String, String) {
    let cookies = logon(e, "alice@example.test", "secret", "4").await;
    get_canary(e, &cookies).await
}

#[tokio::test]
async fn automatic_replies_round_trip_with_ews_and_the_quick_oof() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;

    // A fresh mailbox: disabled, the window is the current hour and the next 24 hours.
    let r = service(&e, &cookies, &canary, "GetMailboxAutoReplyConfiguration", &json!({})).await;
    let v = r.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone(), v["Options"]["AutoReplyState"].clone()), (json!(true), json!(0), json!(0)));
    assert_eq!(v["Options"]["InternalMessageText"], "\r\n");
    assert_eq!(v["Header"]["ServerVersionInfo"]["Version"], "V2017_07_11");

    // A scheduled setting with plain messages: the cmdlet wraps them in a page.
    let set = req(
        "SetMailboxAutoReplyConfigurationRequest",
        json!({"Options": {"__type": "MailboxAutoReplyConfigurationOptions:#Exchange", "AutoReplyState": 2, "ExternalAudience": 1,
            "InternalMessage": "in <b>office</b>", "ExternalMessage": "a < b\nline2", "StartTime": "2030-01-01T10:00:00", "EndTime": "2030-01-02T10:00:00Z"}}),
    );
    let r = service(&e, &cookies, &canary, "SetMailboxAutoReplyConfiguration", &set).await;
    let v = r.json();
    assert_eq!((v["WasSuccessful"].clone(), v["IsUserError"].clone(), v["Header"]["ServerVersionInfo"]["Version"].clone()), (json!(true), json!(false), json!("V2017_08_18")));
    let r = service(&e, &cookies, &canary, "GetMailboxAutoReplyConfiguration", &json!({})).await;
    let o = r.json()["Options"].clone();
    assert_eq!(o["AutoReplyState"], 2);
    assert_eq!((o["StartTime"].as_str(), o["EndTime"].as_str()), (Some("2030-01-01T10:00:00Z"), Some("2030-01-02T10:00:00Z")));
    assert_eq!(o["InternalMessage"], "<html>\r\n<body>\r\nin <b>office</b>\r\n</body>\r\n</html>\r\n");
    assert_eq!(o["InternalMessageText"], "in office\r\n");
    assert_eq!(o["ExternalMessage"], "<html>\r\n<body>\r\na &lt; b line2\r\n</body>\r\n</html>\r\n");
    assert_eq!((o["ExternalAudience"].clone(), o["EventsToDeleteIDs"].clone()), (json!(1), Value::Null));

    // The same setting is what EWS (and so Outlook and phones) sees.
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let oof = Oof::load(&e.state.store, alice.id).await.unwrap();
    assert_eq!((oof.state, oof.external_audience), (OofState::Scheduled, Audience::Known));
    assert!(oof.internal_reply.contains("in <b>office</b>"));
    assert_eq!(oof.start.map(iso).as_deref(), Some("2030-01-01T10:00:00Z"));

    // An end before the start is a user error of the cmdlet.
    let bad = req(
        "SetMailboxAutoReplyConfigurationRequest",
        json!({"Options": {"__type": "MailboxAutoReplyConfigurationOptions:#Exchange", "AutoReplyState": 2, "StartTime": "2030-01-10T10:00:00", "EndTime": "2030-01-09T10:00:00"}}),
    );
    let v = service(&e, &cookies, &canary, "SetMailboxAutoReplyConfiguration", &bad).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone(), v["IsUserError"].clone()), (json!(false), json!(2), json!(true)));
    assert!(v["ErrorMessage"].as_str().unwrap().starts_with("The end time that you entered occurs before the start time"));

    // The mail pane's quick setting writes plain text; the schedule stays, the two views agree.
    let quick = json!({"userOofSettings": {"__type": "UserOofSettingsType:#Exchange", "ExternalAudience": 2, "ExternalReply": "x <b> & y\nz",
        "InternalReply": "hello", "IsOofOn": true, "IsScheduled": false, "EndTime": "2030-01-02T10:00:00Z"}});
    let r = service(&e, &cookies, &canary, "SetOwaUserOofSettings", &quick).await;
    assert_eq!(r.body, "true");
    let v = service(&e, &cookies, &canary, "GetOwaUserOofSettings", &json!({})).await.json();
    assert_eq!((v["ExternalReply"].clone(), v["InternalReply"].clone(), v["IsOofOn"].clone(), v["IsScheduled"].clone()), (json!("x <b> & y\r\nz\r\n"), json!("hello\r\n"), json!(true), json!(false)));
    let v = service(&e, &cookies, &canary, "GetMailboxAutoReplyConfiguration", &json!({})).await.json();
    assert!(v["Options"]["ExternalMessage"].as_str().unwrap().contains("<div class=\"PlainText\">x &lt;b&gt; &amp; y<br>\r\nz</div>"));
    assert_eq!(v["Options"]["AutoReplyState"], 1);

    // EWS writes, OWA reads; OWA writes, EWS reads.
    let ns = "xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"";
    let xml = format!("<m:SetUserOofSettingsRequest {ns}><t:Mailbox><t:Address>alice@example.test</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>Disabled</t:OofState><t:ExternalAudience>None</t:ExternalAudience><t:InternalReply><t:Message>Back soon</t:Message></t:InternalReply><t:ExternalReply><t:Message>Away</t:Message></t:ExternalReply></t:UserOofSettings></m:SetUserOofSettingsRequest>");
    ex_ews::run_operation(e.state.clone(), alice.clone(), "Exchange2016", xml.as_bytes()).await.unwrap();
    let o = service(&e, &cookies, &canary, "GetMailboxAutoReplyConfiguration", &json!({})).await.json()["Options"].clone();
    assert_eq!((o["AutoReplyState"].clone(), o["ExternalAudience"].clone(), o["InternalMessageText"].clone()), (json!(0), json!(0), json!("Back soon\r\n")));
    let set = req("SetMailboxAutoReplyConfigurationRequest", json!({"Options": {"__type": "MailboxAutoReplyConfigurationOptions:#Exchange", "AutoReplyState": 1, "InternalMessage": "Hello"}}));
    service(&e, &cookies, &canary, "SetMailboxAutoReplyConfiguration", &set).await;
    let get = format!("<m:GetUserOofSettingsRequest {ns}><t:Mailbox><t:Address>alice@example.test</t:Address></t:Mailbox></m:GetUserOofSettingsRequest>");
    let out = ex_ews::run_operation(e.state.clone(), alice, "Exchange2016", get.as_bytes()).await.unwrap();
    assert!(out.contains("<t:OofState>Enabled</t:OofState>") && out.contains("Hello"), "{out}");
}

#[test]
fn html_and_text_conversions_follow_the_lab() {
    assert_eq!(html_to_text(""), "\r\n");
    assert_eq!(html_to_text("<html>\r\n<body>\r\nout\r\n</body>\r\n</html>\r\n"), "out\r\n");
    assert_eq!(
        html_to_text("<html><head><title>t</title></head><body><p>para1</p><p>para2<br>br</p><ul><li>one</li><li>two</li></ul></body></html>"),
        "para1\r\n\r\npara2\r\nbr\r\n\r\n  *   one\r\n  *   two\r\n"
    );
    assert_eq!(html_to_text("<b>x</b> frag"), "x frag\r\n");
    assert_eq!(html_to_text("a &lt; b &amp; c"), "a < b & c\r\n");
    assert_eq!(normalize_message_html(""), "");
    assert_eq!(normalize_message_html("<html><body>plain <b>in</b> &amp; more</body></html>"), "<html>\r\n<body>\r\nplain <b>in</b> &amp; more\r\n</body>\r\n</html>\r\n");
    let doc = "<html><head><title>t</title></head><body>x</body></html>";
    assert_eq!(normalize_message_html(doc), doc);
}

#[tokio::test]
async fn regional_options_share_the_language_page_storage() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let get = req("GetMailboxRegionalConfigurationRequest", json!({"VerifyDefaultFolderNameLanguage": false}));
    let v = service(&e, &cookies, &canary, "GetMailboxRegionalConfiguration", &get).await.json();
    assert_eq!(v["Options"], json!({"DateFormat": "M/d/yyyy", "DefaultFolderNameMatchingUserLanguage": false, "Language": "en-US", "TimeFormat": "h:mm tt", "TimeZone": "UTC"}));
    let set = |o: Value| req("SetMailboxRegionalConfigurationRequest", json!({"Options": o}));
    let v = service(&e, &cookies, &canary, "SetMailboxRegionalConfiguration", &set(json!({"__type": "SetMailboxRegionalConfigurationData:#Exchange",
        "TimeZone": "W. Europe Standard Time", "DateFormat": "yyyy-MM-dd", "TimeFormat": "HH:mm"}))).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["Header"]["ServerVersionInfo"]["Version"].clone()), (json!(true), json!("V2017_08_18")));
    let v = service(&e, &cookies, &canary, "GetMailboxRegionalConfiguration", &get).await.json();
    assert_eq!((v["Options"]["TimeZone"].clone(), v["Options"]["DateFormat"].clone(), v["Options"]["TimeFormat"].clone()), (json!("W. Europe Standard Time"), json!("yyyy-MM-dd"), json!("HH:mm")));
    // GetTimeZone and the boot data see the new zone; EWS reads the same dictionary entry.
    let v = service(&e, &cookies, &canary, "GetTimeZone", &json!({"needTimeZoneList": false})).await.json();
    assert_eq!(v["CurrentTimeZone"], "W. Europe Standard Time");
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    assert_eq!(ex_ews::mailbox_option(&e.state.store, alice.id, "timezone").await.as_deref(), Some("W. Europe Standard Time"));
    // Invalid values: a bad zone is a fault, a bad format a cmdlet error.
    let r = service(&e, &cookies, &canary, "SetMailboxRegionalConfiguration", &set(json!({"TimeZone": "Nowhere Standard Time"}))).await;
    assert_eq!((r.status.as_u16(), r.json()["Body"]["ExceptionName"].clone()), (500, json!("FormatException")));
    let v = service(&e, &cookies, &canary, "SetMailboxRegionalConfiguration", &set(json!({"DateFormat": "foo"}))).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone(), v["IsUserError"].clone()), (json!(false), json!(2), json!(false)));
    // Lab texts (`ServerStrings.ErrorInvalidDateFormat` / `ErrorInvalidTimeFormat`) with the culture's own pattern list.
    assert_eq!(v["ErrorMessage"], "DateFormat \"foo\" isn't valid for current language setting \"en-US\". Valid formats include \"M/d/yyyy, M/d/yy, MM/dd/yy, MM/dd/yyyy, yy/MM/dd, yyyy-MM-dd, dd-MMM-yy\".");
    let v = service(&e, &cookies, &canary, "SetMailboxRegionalConfiguration", &set(json!({"TimeFormat": "foo"}))).await.json();
    assert_eq!(v["ErrorMessage"], "The TimeFormat \"foo\" isn't valid for current language setting \"en-US\". Valid formats include \"h:mm tt, hh:mm tt, H:mm, HH:mm\".");
    let v = service(&e, &cookies, &canary, "SetMailboxRegionalConfiguration", &set(json!({"Language": "de-DE", "DateFormat": "dd.MM.yyyy", "TimeFormat": "HH:mm' Uhr'"}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    // Patterns are compared case-sensitively after trimming.
    let v = service(&e, &cookies, &canary, "SetMailboxRegionalConfiguration", &set(json!({"DateFormat": "DD.MM.yyyy"}))).await.json();
    assert_eq!(v["WasSuccessful"], false);
    assert_eq!(service(&e, &cookies, &canary, "SetMailboxRegionalConfiguration", &set(json!({"DateFormat": " dd.MM.yy "}))).await.json()["WasSuccessful"], true);
    // Offsets: the zone's UTC offset at the start and at each change (the lab's answer for 2026).
    let q = req("GetTimeZoneOffsetsJsonRequest", json!({"Body": {"__type": "GetTimeZoneOffsetsRequest:#Exchange", "StartTime": "2026-01-01T00:00:00", "EndTime": "2027-01-01T00:00:00", "TimeZoneId": "W. Europe Standard Time"}}));
    let v = service(&e, &cookies, &canary, "GetTimeZoneOffsets", &q).await.json();
    assert_eq!(
        v["Body"]["TimeZones"][0]["OffsetRanges"],
        json!([{"Offset": 60, "UtcTime": "2026-01-01T00:00:00Z"}, {"Offset": 120, "UtcTime": "2026-03-29T01:00:00Z"}, {"Offset": 60, "UtcTime": "2026-10-25T01:00:00Z"}])
    );
}

#[tokio::test]
async fn mail_calendar_and_junk_options_are_stored_and_applied() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let msg = |o: Value| req("SetMailboxMessageConfigurationRequest", json!({"Options": o}));
    let v = service(&e, &cookies, &canary, "SetMailboxMessageConfiguration", &msg(json!({"__type": "MailboxMessageConfigurationOptions:#Exchange",
        "DefaultFontName": "Arial", "AutoAddSignature": true, "SignatureText": "sig text", "SignatureHtml": "<div>sig html</div>", "ShowConversationAsTree": true}))).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["Header"]["ServerVersionInfo"]["Version"].clone()), (json!(true), json!("V2017_08_18")));
    let o = service(&e, &cookies, &canary, "GetMailboxMessageConfiguration", &json!({})).await.json()["Options"].clone();
    assert_eq!((o["DefaultFontName"].clone(), o["AutoAddSignature"].clone(), o["ShowConversationAsTree"].clone()), (json!("Arial"), json!(true), json!(true)));
    assert_eq!(o["SignatureHtml"], "<html>\r\n<body>\r\n<div>sig html</div>\r\n</body>\r\n</html>\r\n");
    assert_eq!(o["DefaultFontSize"], 3);
    // The client reads the same options at boot.
    let cfg = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    let u = &cfg["UserOptions"];
    // Lab: the signature texts are not loaded at boot (`UserOptionsType.excludedFromLoadProps`).
    assert_eq!((u["AutoAddSignature"].clone(), u["SignatureText"].clone(), u["SignatureHtml"].clone(), u["ComposeFontName"].clone()), (json!(true), Value::Null, Value::Null, json!("Arial")));
    // A font size outside 1..72 is the cmdlet's DataValidationException.
    let r = service(&e, &cookies, &canary, "SetMailboxMessageConfiguration", &msg(json!({"DefaultFontSize": 99}))).await;
    let v = r.json();
    assert_eq!((r.status.as_u16(), v["Body"]["ExceptionName"].clone()), (500, json!("DataValidationException")));
    assert_eq!(v["Body"]["FaultMessage"], "The property, (99), is out of range. The valid range is from 1 to 72.");

    // Calendar options.
    let cal = |o: Value| req("SetMailboxCalendarConfigurationRequest", json!({"Options": o}));
    let v = service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"DefaultMeetingDuration": 60, "ShowWeekNumbers": true, "WorkDays": 30}))).await.json();
    assert_eq!(v["WasSuccessful"], true);
    let v = service(&e, &cookies, &canary, "GetMailboxCalendarConfiguration", &json!({})).await.json();
    let o = &v["Options"];
    assert_eq!((o["DefaultMeetingDuration"].clone(), o["ShowWeekNumbers"].clone(), o["WorkDays"].clone(), o["WeekStartDay"].clone()), (json!(60), json!(true), json!(30), json!(0)));
    assert_eq!(o["CurrentTimeZone"], json!({"DisplayName": "UTC", "TimeZoneId": "tzone://Microsoft/Utc"}));
    assert_eq!(v["Header"]["ServerVersionInfo"]["Version"], "V2017_07_11");
    let cfg = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    assert_eq!((cfg["UserOptions"]["DefaultMeetingDuration"].clone(), cfg["UserOptions"]["ShowWeekNumbers"].clone()), (json!(60), json!(true)));

    // Junk e-mail: the lists are what SMTP delivery reads (`junk_email`).
    let junk = |o: Value| req("SetMailboxJunkEmailConfigurationRequest", json!({"Options": o}));
    let v = service(&e, &cookies, &canary, "SetMailboxJunkEmailConfiguration", &junk(json!({"BlockedSendersAndDomains": ["x@bad.test", "bad2.test"],
        "TrustedSendersAndDomains": ["good.test"], "ContactsTrusted": true}))).await.json();
    assert_eq!(v["WasSuccessful"], true);
    let o = service(&e, &cookies, &canary, "GetMailboxJunkEmailConfiguration", &json!({})).await.json()["Options"].clone();
    assert_eq!(o["BlockedSendersAndDomains"], json!(["x@bad.test", "bad2.test"]));
    assert_eq!((o["ContactsTrusted"].clone(), o["Enabled"].clone()), (json!(true), json!(true)));
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let stored = e.state.store.get_config(alice.id, "junk_email").await.unwrap().unwrap();
    assert_eq!(stored["TrustedSendersAndDomains"], json!(["good.test"]));
    // Lab (`analysis/live/owa-options-junk-safelist.txt`): the safe sender list is mirrored into the safe recipients; a recipients
    // list in the request is not read.
    assert_eq!((o["TrustedSendersAndDomains"].clone(), o["TrustedRecipientsAndDomains"].clone()), (json!(["good.test"]), json!(["good.test"])));
    service(&e, &cookies, &canary, "SetMailboxJunkEmailConfiguration", &junk(json!({"TrustedRecipientsAndDomains": ["other.test"]}))).await;
    let o = service(&e, &cookies, &canary, "GetMailboxJunkEmailConfiguration", &json!({})).await.json()["Options"].clone();
    assert_eq!((o["TrustedSendersAndDomains"].clone(), o["TrustedRecipientsAndDomains"].clone()), (json!(["good.test"]), json!(["good.test"])));
    service(&e, &cookies, &canary, "SetMailboxJunkEmailConfiguration", &junk(json!({"TrustedSendersAndDomains": ["good.test"]}))).await;
    let v = service(&e, &cookies, &canary, "SetMailboxJunkEmailConfiguration", &junk(json!({"BlockedSendersAndDomains": ["not an address@@"]}))).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone()), (json!(false), json!(2)));
    assert_eq!(v["ErrorMessage"], "Property validation failed. Property = BlockedSendersAndDomains (System.String)\r\nError = \"not an address@@\" is an invalid address and can't be added to Blocked Senders..");
}

#[tokio::test]
async fn account_pages_answer_like_the_lab() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let r = |ty: &str| req(ty, json!({}));
    // My account: the name, quotas and usage.
    let v = service(&e, &cookies, &canary, "GetAccountInformation", &r("GetAccountInformationRequest")).await.json();
    let a = &v["AccountInfo"];
    assert_eq!((a["DisplayName"].clone(), a["FirstName"].clone(), a["PasswordLinkType"].clone()), (json!("Alice"), json!("Alice"), json!("Internal")));
    assert!(a["CountryList"].as_array().unwrap().len() > 200);
    assert_eq!(a["Statistics"]["TotalItemSize"]["IsUnlimited"], false);
    // POP/IMAP/connected accounts: insufficient permissions, with the null body members.
    let v = service(&e, &cookies, &canary, "GetPopSubscription", &req("IdentityRequest", json!({"Identity": {"DisplayName": "x", "RawIdentity": "x"}}))).await.json();
    assert_eq!((v["ErrorCode"].clone(), v["ErrorMessage"].clone(), v["WasSuccessful"].clone(), v["PopSubscription"].clone()), (json!(3), json!("Insufficient permissions."), json!(false), Value::Null));
    let v = service(&e, &cookies, &canary, "GetConnectedAccounts", &r("GetConnectedAccountsRequest")).await.json();
    assert_eq!(v["ConnectedAccountsInformation"]["Subscriptions"], Value::Null);
    // POP and IMAP settings of the CAS mailbox; a changed flag is kept.
    let v = service(&e, &cookies, &canary, "GetCASMailbox", &json!({})).await.json();
    assert_eq!(v["Options"]["InternalImapSettings"], "Server name: mail.example.test\r\nPort: 993\r\nEncryption method: SSL");
    let set = req("SetCASMailboxRequest", json!({"Options": {"__type": "SetCASMailbox:#Exchange", "ImapSuppressReadReceipt": true}}));
    assert_eq!(service(&e, &cookies, &canary, "SetCASMailbox", &set).await.json()["WasSuccessful"], true);
    let v = service(&e, &cookies, &canary, "GetCASMailbox", &json!({})).await.json();
    assert_eq!((v["Options"]["ImapSuppressReadReceipt"].clone(), v["Options"]["PopEnabled"].clone()), (json!(true), json!(true)));
    // Themes: the list, the choice reaches the boot data, `base` is the default (stored as the empty id).
    let v = service(&e, &cookies, &canary, "GetThemes", &json!({})).await.json();
    assert_eq!(v["ThemePath"], "prem/15.2.2562.57/resources/themes/{0}/");
    let set = |id: &str| json!({"request": {"__type": "SetUserThemeRequest:#Exchange", "ThemeId": id, "SkipO365Call": true}});
    assert_eq!(service(&e, &cookies, &canary, "SetUserTheme", &set("orange")).await.json(), json!({"OwaSuccess": true, "O365Success": false}));
    let cfg = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    assert_eq!(cfg["UserOptions"]["ThemeStorageId"], "orange");
    assert_eq!(service(&e, &cookies, &canary, "SetUserTheme", &set("")).await.json()["OwaSuccess"], false);
    assert_eq!(service(&e, &cookies, &canary, "SetUserTheme", &set("base")).await.json()["OwaSuccess"], true);
    let cfg = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    assert_eq!(cfg["UserOptions"]["ThemeStorageId"], "");
    // Mobile devices, sweep rules and add-ins: empty lists.
    let v = service(&e, &cookies, &canary, "GetMobileDeviceStatistics", &req("GetMobileDeviceStatisticsRequest", json!({"Options": {"ActiveSync": true}}))).await.json();
    assert_eq!(v["MobileDeviceStatisticsCollection"]["MobileDevices"], json!([]));
    let v = service(&e, &cookies, &canary, "GetSweepRules", &req("GetSweepRulesJsonRequest", json!({"Body": {"__type": "GetSweepRulesRequest:#Exchange"}}))).await.json();
    assert_eq!(v["Body"]["ResponseMessages"]["Items"][0]["SweepRulesForUser"], json!([]));
    assert_eq!(service(&e, &cookies, &canary, "GetAddIns", &json!({"addInType": 0})).await.body, "\"[]\"");
    let v = service(&e, &cookies, &canary, "GetCalendarProcessing", &json!({})).await.json();
    assert_eq!((v["Options"]["BookingWindowInDays"].clone(), v["Options"]["AutomateProcessing"].clone()), (json!(180), json!("AutoUpdate")));
}

#[tokio::test]
async fn inbox_rules_go_through_the_mailbox_rule_table() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let new = req("NewInboxRuleRequest", json!({"InboxRule": {"Name": "sort", "SubjectContainsWords": ["invoice"], "HasAttachment": true, "MarkAsRead": true, "StopProcessingRules": true, "ApplyCategory": ["Red"]}}));
    let v = service(&e, &cookies, &canary, "NewInboxRule", &new).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    assert_eq!(v["InboxRule"]["Name"], "sort");
    let v = service(&e, &cookies, &canary, "GetInboxRule", &req("GetInboxRuleRequest", json!({}))).await.json();
    let rules = v["InboxRuleCollection"]["InboxRules"].as_array().unwrap();
    assert_eq!(rules.len(), 1);
    let r = &rules[0];
    assert_eq!((r["SubjectContainsWords"].clone(), r["HasAttachment"].clone(), r["MarkAsRead"].clone(), r["Enabled"].clone()), (json!(["invoice"]), json!(true), json!(true), json!(true)));
    assert_eq!(r["Description"]["ConditionDescriptions"], json!(["the message has an attachment", "the message includes specific words in the subject 'invoice'"]));
    let ident = r["Identity"].clone();
    let off = req("DisableInboxRuleRequest", json!({"Identity": ident}));
    assert_eq!(service(&e, &cookies, &canary, "DisableInboxRule", &off).await.json()["WasSuccessful"], true);
    let v = service(&e, &cookies, &canary, "GetInboxRule", &req("GetInboxRuleRequest", json!({}))).await.json();
    assert_eq!(v["InboxRuleCollection"]["InboxRules"][0]["Enabled"], false);
    let rm = req("RemoveInboxRuleRequest", json!({"Identity": ident}));
    assert_eq!(service(&e, &cookies, &canary, "RemoveInboxRule", &rm).await.json()["WasSuccessful"], true);
    let v = service(&e, &cookies, &canary, "GetInboxRule", &req("GetInboxRuleRequest", json!({}))).await.json();
    assert_eq!(v["InboxRuleCollection"]["InboxRules"], json!([]));
}

/// `service` with the headers the option pages add (`X-TimeZoneContext`, `OwaMessageHeaderProcessor.ProcessHttpHeaders`).
async fn service_with(e: &Env, cookies: &str, canary: &str, action: &str, body: &Value, extra: &[(&str, &str)]) -> Resp {
    let path = format!("/owa/service.svc?action={action}&EP=1");
    let mut h = vec![("cookie", cookies), ("x-owa-canary", canary), ("action", action), ("content-type", "application/json; charset=utf-8")];
    h.extend_from_slice(extra);
    send(e, "POST", &path, &h, &body.to_string()).await
}

/// Lab (reatest1, 2026-12-07): the request's `X-TimeZoneContext` zone is the display zone of both times; an offset-less time
/// of a Set is UTC whatever that zone is; a time with an offset is converted; the quick OOF prints `+00:00` for a zone with
/// no offset except UTC itself; an unknown zone id is a `TimeZoneException` fault; the validation texts are the cmdlet's.
#[tokio::test]
async fn automatic_reply_times_follow_the_request_time_zone() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let pac = [("x-timezonecontext", "Pacific Standard Time")];
    let set = |o: Value| req("SetMailboxAutoReplyConfigurationRequest", json!({"Options": o}));
    let get = req("GetMailboxAutoReplyConfigurationRequest", json!({}));
    let times = |v: Value| (v["Options"]["StartTime"].as_str().unwrap().to_owned(), v["Options"]["EndTime"].as_str().unwrap().to_owned());

    let r = service_with(&e, &cookies, &canary, "SetMailboxAutoReplyConfiguration", &set(json!({"AutoReplyState": 2, "StartTime": "2030-01-10T08:00:00", "EndTime": "2030-01-10T17:00:00"})), &pac).await;
    assert_eq!(r.json()["WasSuccessful"], true, "{}", r.body);
    let utc = service(&e, &cookies, &canary, "GetMailboxAutoReplyConfiguration", &get).await.json();
    assert_eq!(times(utc), ("2030-01-10T08:00:00Z".to_owned(), "2030-01-10T17:00:00Z".to_owned()));
    let p = service_with(&e, &cookies, &canary, "GetMailboxAutoReplyConfiguration", &get, &pac).await.json();
    assert_eq!(times(p), ("2030-01-10T00:00:00-08:00".to_owned(), "2030-01-10T09:00:00-08:00".to_owned()));
    let ams = service_with(&e, &cookies, &canary, "GetMailboxAutoReplyConfiguration", &get, &[("x-timezonecontext", "W. Europe Standard Time")]).await.json();
    assert_eq!(times(ams), ("2030-01-10T09:00:00+01:00".to_owned(), "2030-01-10T18:00:00+01:00".to_owned()));
    // Greenwich has a zero offset: `Z` here (ToOffsetXsdDateTime), `+00:00` in the quick OOF (ToISOString).
    let gmt = [("x-timezonecontext", "Greenwich Standard Time")];
    let g = service_with(&e, &cookies, &canary, "GetMailboxAutoReplyConfiguration", &get, &gmt).await.json();
    assert_eq!(times(g).1, "2030-01-10T17:00:00Z");
    let quick = req("GetOwaUserOofSettingsRequest", json!({}));
    assert_eq!(service(&e, &cookies, &canary, "GetOwaUserOofSettings", &quick).await.json()["EndTime"], "2030-01-10T17:00:00Z");
    assert_eq!(service_with(&e, &cookies, &canary, "GetOwaUserOofSettings", &quick, &gmt).await.json()["EndTime"], "2030-01-10T17:00:00+00:00");
    assert_eq!(service_with(&e, &cookies, &canary, "GetOwaUserOofSettings", &quick, &pac).await.json()["EndTime"], "2030-01-10T09:00:00-08:00");

    // A time with an offset is converted to UTC.
    let r = service_with(&e, &cookies, &canary, "SetMailboxAutoReplyConfiguration", &set(json!({"StartTime": "2030-01-10T08:00:00-05:00", "EndTime": "2030-01-10T17:00:00+0100"})), &pac).await;
    assert_eq!(r.json()["WasSuccessful"], true, "{}", r.body);
    let utc = service(&e, &cookies, &canary, "GetMailboxAutoReplyConfiguration", &get).await.json();
    assert_eq!(times(utc), ("2030-01-10T13:00:00Z".to_owned(), "2030-01-10T16:00:00Z".to_owned()));
    // The state is the one EWS, EAS and MAPI read.
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let oof = Oof::load(&e.state.store, alice.id).await.unwrap();
    assert_eq!(oof.start.map(iso).as_deref(), Some("2030-01-10T13:00:00Z"));

    // Unknown zones (an IANA name too) are a fault.
    for bad in ["Bogus Zone", "America/Los_Angeles"] {
        let r = service_with(&e, &cookies, &canary, "GetMailboxAutoReplyConfiguration", &get, &[("x-timezonecontext", bad)]).await;
        assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(r.json()["Body"]["ExceptionName"], "TimeZoneException");
        assert_eq!(r.json()["Body"]["FaultMessage"], "A time zone with the specified ID could not be found.");
    }
    // The body's `Header.TimeZoneContext` is not used by this service (lab).
    let mut with_body_zone = get.clone();
    with_body_zone["Header"]["TimeZoneContext"]["TimeZoneDefinition"]["Id"] = json!("Tokyo Standard Time");
    assert_eq!(times(service(&e, &cookies, &canary, "GetMailboxAutoReplyConfiguration", &with_body_zone).await.json()).0, "2030-01-10T13:00:00Z");
}

/// Lab messages of the cmdlet's `ValidateWrite` (ErrorCode 2, IsUserError true) and the faults of bad values.
#[tokio::test]
async fn automatic_reply_validation_follows_the_cmdlet() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let set = |o: Value| req("SetMailboxAutoReplyConfigurationRequest", json!({"Options": o}));
    let user_error = |r: Resp| {
        let v = r.json();
        assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone(), v["IsUserError"].clone()), (json!(false), json!(2), json!(true)), "{v}");
        v["ErrorMessage"].as_str().unwrap().to_owned()
    };
    let call = |o: Value| async { service(&e, &cookies, &canary, "SetMailboxAutoReplyConfiguration", &set(o)).await };
    let before = "The end time that you entered occurs before the start time. The start time must occur before the end time.";
    assert_eq!(user_error(call(json!({"AutoReplyState": 2, "StartTime": "2030-01-10T17:00:00Z", "EndTime": "2030-01-10T08:00:00Z"})).await), before);
    // Equal times are refused too (`StartTime >= EndTime`).
    assert_eq!(user_error(call(json!({"AutoReplyState": 2, "StartTime": "2030-01-10T08:00:00Z", "EndTime": "2030-01-10T08:00:00Z"})).await), before);
    assert_eq!(
        user_error(call(json!({"AutoReplyState": 2, "StartTime": "2019-01-10T08:00:00Z", "EndTime": "2019-01-10T17:00:00Z"})).await),
        "The end time that you entered occurs before the current time."
    );
    assert_eq!(
        user_error(call(json!({"AutoReplyState": 0, "CreateOOFEvent": true})).await),
        "Before you can create a new event for your time away, you need to schedule an automatic reply message."
    );
    assert_eq!(
        user_error(call(json!({"AutoReplyState": 0, "DeclineEventsForScheduledOOF": true})).await),
        "Before you can automatically decline existing events during your time away, you need to schedule an automatic reply message."
    );
    // Times of an unscheduled setting are not checked.
    assert_eq!(call(json!({"AutoReplyState": 1, "StartTime": "2030-01-10T17:00:00Z", "EndTime": "2030-01-10T08:00:00Z"})).await.json()["WasSuccessful"], true);
    // Faults: a date `DateTime.Parse` cannot read, enum values outside the type.
    let r = call(json!({"AutoReplyState": 2, "StartTime": "garbage"})).await;
    assert_eq!((r.status, r.json()["Body"]["ExceptionName"].clone(), r.json()["Body"]["FaultMessage"].clone()), (StatusCode::INTERNAL_SERVER_ERROR, json!("ErrorInvalidValueForPropertyException"), json!("The specified date isn't valid.")));
    for o in [json!({"AutoReplyState": 7}), json!({"ExternalAudience": 5}), json!({"ExternalAudience": -1})] {
        let r = call(o).await;
        assert_eq!((r.status, r.json()["Body"]["ExceptionName"].clone(), r.json()["Body"]["FaultMessage"].clone()), (StatusCode::INTERNAL_SERVER_ERROR, json!("InvalidOperationException"), json!("There was an error generating the XML document.")));
    }
    // `DateTime.Parse` also reads these: date only, no seconds, the invariant culture's date, fractions.
    for (s, want) in [("2030-01-10", "2030-01-10T00:00:00Z"), ("2030-01-10 17:30", "2030-01-10T17:30:00Z"), ("01/10/2030 8:00 AM", "2030-01-10T08:00:00Z"), ("2030-01-10T08:00:00.123Z", "2030-01-10T08:00:00Z")] {
        assert_eq!(crate::options::parse_oof_time(s).map(iso).as_deref(), Some(want), "{s}");
    }
}

fn rule_call<'a>(e: &'a Env, cookies: &'a str, canary: &'a str) -> impl Fn(&'static str, Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + 'a>> {
    move |action, members| {
        Box::pin(async move {
            let ty = format!("{action}Request");
            service(e, cookies, canary, action, &req(&ty, members)).await.json()
        })
    }
}

/// Lab (reatest1, 2026-12-07, `analysis/live/owa-options-rules-write.txt`): the answers of New, Set, Remove, Enable and Disable.
#[tokio::test]
async fn inbox_rule_commands_answer_like_the_lab() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let call = rule_call(&e, &cookies, &canary);
    let names = |v: &Value| -> Vec<(String, i64)> {
        v["InboxRuleCollection"]["InboxRules"].as_array().unwrap().iter().map(|r| (r["Name"].as_str().unwrap().to_owned(), r["Priority"].as_i64().unwrap())).collect()
    };
    let list = || call("GetInboxRule", json!({}));
    let new = |rule: Value| call("NewInboxRule", json!({"InboxRule": rule, "AlwaysDeleteOutlookRulesBlob": false, "Force": false}));

    // The first rule: the answer is the rule with the mailbox's canonical name in the identity and the cmdlet's description.
    let v = new(json!({"Name": "a", "SubjectContainsWords": ["x1"], "MarkAsRead": true})).await;
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone(), v["Header"]["ServerVersionInfo"]["Version"].clone()), (json!(true), json!(0), json!("V2017_08_18")), "{v}");
    let r = &v["InboxRule"];
    assert_eq!((r["Priority"].clone(), r["Enabled"].clone(), r["SupportedByTask"].clone()), (json!(1), json!(true), json!(true)));
    assert!(r["Identity"]["RawIdentity"].as_str().unwrap().starts_with("example.test/Users/alice\\"), "{r}");
    assert_eq!(r["Description"]["ConditionDescriptions"], json!(["the message includes specific words in the subject 'x1'"]));
    assert_eq!(r["Description"]["ActionDescriptions"], json!(["mark the message as Read"]));
    assert_eq!(r["DescriptionTimeFormat"], "ddd, dd MMM yyyy HH':'mm' 'tt");
    assert_eq!(r["DescriptionTimeZone"], "tzone://Microsoft/Utc");

    // A duplicate name is fine; a rule without a condition is fine; the newest rule is first.
    assert_eq!(new(json!({"Name": "a", "SubjectContainsWords": ["x2"], "MarkAsRead": true})).await["WasSuccessful"], true);
    assert_eq!(new(json!({"Name": "nocond", "MarkAsRead": true})).await["InboxRule"]["Priority"], 1);
    assert_eq!(names(&list().await), vec![("nocond".to_owned(), 1), ("a".to_owned(), 2), ("a".to_owned(), 3)]);
    // An explicit priority puts the rule after the one that has it (lab: 1 gives 2, 0 gives 1, 50 the last place).
    assert_eq!(new(json!({"Name": "p1", "MarkAsRead": true, "Priority": 1})).await["InboxRule"]["Priority"], 2);
    assert_eq!(new(json!({"Name": "p0", "MarkAsRead": true, "Priority": 0})).await["InboxRule"]["Priority"], 1);
    assert_eq!(new(json!({"Name": "p50", "MarkAsRead": true, "Priority": 50})).await["InboxRule"]["Priority"], 6);
    let order: Vec<String> = names(&list().await).into_iter().map(|(n, _)| n).collect();
    assert_eq!(order, ["p0", "nocond", "p1", "a", "a", "p50"]);

    // Errors: no action (cmdlet error, not a user error), empty name and a negative priority (faults), bad enum, bad folder id.
    let v = new(json!({"Name": "noaction", "SubjectContainsWords": ["x"]})).await;
    assert_eq!((v["ErrorCode"].clone(), v["IsUserError"].clone(), v["ErrorMessage"].clone(), v["WasSuccessful"].clone()), (json!(2), json!(false), json!("An Inbox rule must include at least one action."), json!(false)));
    let fault = |action: &'static str, members: Value| {
        let (e, cookies, canary) = (&e, &cookies, &canary);
        async move {
            let r = service(e, cookies, canary, action, &req(&format!("{action}Request"), members)).await;
            assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
            let b = r.json()["Body"].clone();
            (b["ExceptionName"].as_str().unwrap().to_owned(), b["FaultMessage"].as_str().unwrap().to_owned())
        }
    };
    assert_eq!(fault("NewInboxRule", json!({"InboxRule": {"Name": "", "MarkAsRead": true}})).await, ("DataValidationException".into(), "You must provide a value for this property.".into()));
    assert_eq!(
        fault("NewInboxRule", json!({"InboxRule": {"Name": "neg", "MarkAsRead": true, "Priority": -3}})).await,
        ("DataValidationException".into(), "The property, (-3), is out of range. The valid range is from 0 to 2147483637.".into())
    );
    assert_eq!(
        fault("NewInboxRule", json!({"InboxRule": {"Name": "enum", "MarkAsRead": true, "WithImportance": "Bogus"}})).await,
        ("ArgumentException".into(), "Invalid value 'Bogus' for enum 'Microsoft.Exchange.Services.Wcf.Types.NullableImportance'".into())
    );
    assert_eq!(
        fault("NewInboxRule", json!({"InboxRule": {"Name": "f", "MarkAsRead": true, "MoveToFolder": {"DisplayName": "nofolder", "RawIdentity": "nofolder"}}})).await,
        ("ErrorInvalidIdMalformedException".into(), "Id is malformed.".into())
    );
    let v = new(json!({"Name": "f", "MarkAsRead": true, "MoveToFolder": {"RawIdentity": "example.test/Users/alice:\\NoSuchFolderZ"}})).await;
    assert_eq!((v["ErrorCode"].clone(), v["IsUserError"].clone()), (json!(2), json!(false)));
    assert!(v["ErrorMessage"].as_str().unwrap().starts_with("Can't find mailbox folder \"example.test/Users/alice:\\NoSuchFolderZ\". Please make sure you typed the name correctly. Reason: "), "{v}");
    assert_eq!(list().await["InboxRuleCollection"]["InboxRules"].as_array().unwrap().len(), 6);

    // Folders: a path or an id; the answer names the folder and its identity.
    let v = new(json!({"Name": "mv", "SubjectContainsWords": ["m1"], "MoveToFolder": {"DisplayName": "Inbox", "RawIdentity": "example.test/Users/alice:\\Inbox"},
        "CopyToFolder": {"RawIdentity": "example.test/Users/alice:\\Sent Items"}})).await;
    let r = &v["InboxRule"];
    assert_eq!(r["MoveToFolder"], json!({"DisplayName": "Inbox", "RawIdentity": "example.test/Users/alice:\\Inbox"}), "{v}");
    assert_eq!(r["CopyToFolder"]["DisplayName"], "Sent Items");
    assert_eq!(r["Description"]["ActionDescriptions"], json!(["copy the message to the following folder: 'Sent Items'", "move the message to folder 'Inbox'"]));

    // Many members: description order and texts of the lab, delete implies stop processing, people as the cmdlet lists them.
    let who = |a: &str| json!({"__type": "PeopleIdentity:#Exchange", "DisplayName": "Somebody", "Address": a, "RoutingType": "SMTP", "MailboxType": "OneOff", "SmtpAddress": a});
    let v = new(json!({"Name": "many", "FromAddressContainsWords": ["z.example"], "HasAttachment": true, "WithImportance": "High", "SubjectOrBodyContainsWords": ["q"],
        "ExceptIfSentOnlyToMe": true, "ExceptIfSubjectContainsWords": ["ex"], "ApplyCategory": ["Red category", "Blue category"], "MarkImportance": "Low",
        "DeleteMessage": true, "ForwardTo": [who("f@z.example")], "RedirectTo": [who("r@z.example")], "ForwardAsAttachmentTo": [who("a@z.example")],
        "From": [who("s1@z.example"), who("s2@z.example")], "WithSensitivity": "CompanyConfidential", "WithinSizeRangeMinimum": 2048, "WithinSizeRangeMaximum": 5000000})).await;
    let r = &v["InboxRule"];
    assert_eq!(v["WasSuccessful"], true, "{v}");
    assert_eq!(
        r["Description"]["ConditionDescriptions"],
        json!([
            "the message was received from 's1@z.example' or 's2@z.example'",
            "the sender's address contains these words: 'z.example'",
            "the message has an attachment",
            "the message includes specific words in the subject or body 'q'",
            "the message was sent with High importance",
            "the message size is between 2 KB (2,048 bytes) and 4.768 MB (4,999,168 bytes)",
            "the message has \"Company Confidential\" sensitivity"
        ])
    );
    assert_eq!(r["Description"]["ExceptionDescriptions"], json!(["the message was sent only to me.", "the message includes specific words in the subject 'ex'"]));
    assert_eq!(
        r["Description"]["ActionDescriptions"],
        json!([
            "apply the following category: ''Red category' and 'Blue category''",
            "delete the message",
            "forward the message to 'a@z.example' as an attachment",
            "forward the message to 'f@z.example'",
            "mark the message as Low importance",
            "redirect the message to 'r@z.example'",
            "stop processing more rules on this message"
        ])
    );
    assert_eq!((r["DeleteMessage"].clone(), r["StopProcessingRules"].clone(), r["WithSensitivity"].clone()), (json!(true), json!(true), json!("CompanyConfidential")));
    assert_eq!((r["WithinSizeRangeMinimum"].clone(), r["WithinSizeRangeMaximum"].clone()), (json!(2048), json!(4_999_168)));
    assert_eq!(r["ForwardTo"], json!([{"Address": "f@z.example", "AddressOrigin": 3, "DisplayName": "f@z.example", "RoutingType": "SMTP", "SmtpAddress": "f@z.example"}]));
    // A condition the rule table cannot hold is refused instead of being dropped.
    let v = new(json!({"Name": "dates", "MarkAsRead": true, "HasClassification": [{"DisplayName": "x", "RawIdentity": "x"}]})).await;
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone()), (json!(false), json!(2)));

    // Set: the identity may use the guid (Get) or the canonical name (New); only the members of the request change.
    let all = list().await;
    let a_rule = all["InboxRuleCollection"]["InboxRules"].as_array().unwrap().iter().find(|r| r["SubjectContainsWords"] == json!(["x1"])).unwrap().clone();
    assert!(a_rule["Identity"]["RawIdentity"].as_str().unwrap().contains('\\') && !a_rule["Identity"]["RawIdentity"].as_str().unwrap().starts_with("example.test"));
    let set = |data: Value| call("SetInboxRule", json!({"InboxRule": data, "AlwaysDeleteOutlookRulesBlob": false, "Force": false}));
    let v = set(json!({"Identity": a_rule["Identity"], "Name": "a renamed", "SubjectContainsWords": ["y1", "y2"]})).await;
    assert_eq!((v["WasSuccessful"].clone(), v["InboxRule"].clone()), (json!(true), Value::Null), "{v}");
    let v = set(json!({"Identity": a_rule["Identity"], "MarkAsRead": false})).await;
    assert_eq!((v["ErrorCode"].clone(), v["ErrorMessage"].clone()), (json!(2), json!("An Inbox rule must include at least one action.")));
    let after = list().await;
    let r = after["InboxRuleCollection"]["InboxRules"].as_array().unwrap().iter().find(|r| r["Name"] == "a renamed").unwrap().clone();
    assert_eq!((r["SubjectContainsWords"].clone(), r["MarkAsRead"].clone()), (json!(["y1", "y2"]), json!(true)));
    // A priority change gives the rule exactly that place; the others close up around it.
    let before: Vec<String> = names(&after).into_iter().map(|(n, _)| n).collect();
    let v = set(json!({"Identity": r["Identity"], "Priority": 1})).await;
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let now: Vec<(String, i64)> = names(&list().await);
    assert_eq!(now[0], ("a renamed".to_owned(), 1));
    assert_eq!(now.len(), before.len());
    assert!(now.iter().enumerate().all(|(i, (_, p))| *p == i as i64 + 1), "{now:?}");

    // Disable / Enable / Remove; errors name what could not be found (lab texts, not user errors).
    let ident = r["Identity"].clone();
    let dis = call("DisableInboxRule", json!({"Identity": ident, "AlwaysDeleteOutlookRulesBlob": false, "Force": false})).await;
    assert_eq!(dis["WasSuccessful"], true, "{dis}");
    let en = |v: &Value| v["InboxRuleCollection"]["InboxRules"].as_array().unwrap().iter().find(|r| r["Name"] == "a renamed").unwrap()["Enabled"].clone();
    assert_eq!(en(&list().await), false);
    assert_eq!(call("EnableInboxRule", json!({"Identity": ident})).await["WasSuccessful"], true);
    assert_eq!(en(&list().await), true);
    let unknown = |id: &str| json!({"Identity": {"DisplayName": id, "RawIdentity": id}});
    let v = call("RemoveInboxRule", unknown("example.test/Users/alice\\123")).await;
    assert_eq!((v["ErrorCode"].clone(), v["IsUserError"].clone()), (json!(2), json!(false)));
    assert_eq!(v["ErrorMessage"], "The operation couldn't be performed because 'example.test/Users/alice\\123' couldn't be found.");
    assert_eq!(call("DisableInboxRule", unknown("example.test/Users/alice\\abc")).await["ErrorMessage"], "The operation couldn't be performed because 'example.test/Users/alice\\abc' couldn't be found.");
    assert_eq!(call("RemoveInboxRule", unknown("abc")).await["ErrorMessage"], "The operation couldn't be performed because 'abc' couldn't be found.");
    assert_eq!(call("RemoveInboxRule", unknown("nobody\\1")).await["ErrorMessage"], "The specified mailbox \"nobody\" doesn't exist.");
    assert_eq!(fault("SetInboxRule", json!({"InboxRule": {"Name": "x"}})).await, ("NullReferenceException".into(), "Object reference not set to an instance of an object.".into()));
    assert_eq!(call("RemoveInboxRule", json!({"Identity": ident})).await["WasSuccessful"], true);
    assert!(!names(&list().await).iter().any(|(n, _)| n == "a renamed"));
}

/// `GetInboxRules` of EWS wraps the actions of a rule in `<t:Actions>`; the options page reads
/// that output as it is.
/// Flagged for action, message type, recipient words and received dates are stored in the rule table and read back
/// the description texts are the lab's (`analysis/live/owa-options-rules-write.txt`).
#[tokio::test]
async fn inbox_rules_hold_flag_type_recipient_and_date_conditions() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let call = rule_call(&e, &cookies, &canary);
    let new = |rule: Value| call("NewInboxRule", json!({"InboxRule": rule, "AlwaysDeleteOutlookRulesBlob": false, "Force": false}));
    let v = new(json!({
        "Name": "conds", "MarkAsRead": true, "RequestedAction": "ReplyToAll", "MessageTypeMatches": "Voicemail",
        "RecipientAddressContainsWords": ["Boss@Example.COM"], "ReceivedAfterDate": "2030-01-01T10:00:00Z", "ReceivedBeforeDate": "2031-02-03T04:05:06Z",
        "ExceptIfMessageTypeMatches": "NonDeliveryReport", "ExceptIfRequestedAction": "Any", "ExceptIfReceivedBeforeDate": "2020-05-06T00:00:00Z"
    }))
    .await;
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let r = &v["InboxRule"];
    assert_eq!((r["RequestedAction"].clone(), r["FlaggedForAction"].clone(), r["MessageTypeMatches"].clone()), (json!("ReplyToAll"), json!("ReplyToAll"), json!("Voicemail")));
    assert_eq!((r["ReceivedAfterDate"].clone(), r["ReceivedBeforeDate"].clone()), (json!("2030-01-01T10:00:00Z"), json!("2031-02-03T04:05:06Z")));
    assert_eq!(r["RecipientAddressContainsWords"], json!(["boss@example.com"]));
    assert_eq!((r["ExceptIfMessageTypeMatches"].clone(), r["ExceptIfRequestedAction"].clone(), r["ExceptIfReceivedBeforeDate"].clone()), (json!("NonDeliveryReport"), json!("Any"), json!("2020-05-06T00:00:00Z")));
    assert_eq!(
        r["Description"]["ConditionDescriptions"],
        json!([
            "the sender requested you to Reply All",
            "the message is Voice Mail.",
            "the message was received between Tue, 01 Jan 2030 10:00 AM and Mon, 03 Feb 2031 04:05 AM",
            "a recipient address contains the words 'boss@example.com'"
        ])
    );
    assert_eq!(
        r["Description"]["ExceptionDescriptions"],
        json!(["the sender requested any action", "the message is Non-Delivery Report.", "the message was received before Wed, 06 May 2020 00:00 AM"])
    );
    // The same rule as the next GetInboxRule shows it, and a new condition replaces the old one on Set.
    let list = call("GetInboxRule", json!({})).await;
    let got = list["InboxRuleCollection"]["InboxRules"][0].clone();
    assert_eq!((got["RequestedAction"].clone(), got["MessageTypeMatches"].clone(), got["ReceivedAfterDate"].clone()), (json!("ReplyToAll"), json!("Voicemail"), json!("2030-01-01T10:00:00Z")));
    let v = call("SetInboxRule", json!({"InboxRule": {"Identity": got["Identity"], "RequestedAction": "NullInboxRuleMessageFlag", "MessageTypeMatches": "Signed", "ReceivedAfterDate": null}, "AlwaysDeleteOutlookRulesBlob": false, "Force": false})).await;
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let got = call("GetInboxRule", json!({})).await["InboxRuleCollection"]["InboxRules"][0].clone();
    assert_eq!((got["RequestedAction"].clone(), got["MessageTypeMatches"].clone(), got["ReceivedAfterDate"].clone()), (json!("NullInboxRuleMessageFlag"), json!("Signed"), Value::Null));
    assert_eq!(got["ReceivedBeforeDate"], "2031-02-03T04:05:06Z");
    // A range that ends before it starts is refused with the cmdlet's text.
    let v = new(json!({"Name": "bad", "MarkAsRead": true, "ReceivedAfterDate": "2030-01-01T10:00:00Z", "ReceivedBeforeDate": "2029-01-01T10:00:00Z"})).await;
    assert_eq!(v["WasSuccessful"], false, "{v}");
    assert!(v["ErrorMessage"].as_str().unwrap().contains("rangeLow cannot be > rangeHigh"), "{v}");
    // An unknown enum value is refused like the lab does for the other enums.
    let r = service(&e, &cookies, &canary, "NewInboxRule", &req("NewInboxRuleRequest", json!({"InboxRule": {"Name": "x", "MarkAsRead": true, "MessageTypeMatches": "Bogus"}}))).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}

#[tokio::test]
async fn inbox_rules_read_the_real_ews_output() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let new = req("NewInboxRuleRequest", json!({"InboxRule": {"Name": "ews", "SubjectContainsWords": ["w"], "MarkAsRead": true, "MarkImportance": "High", "ApplyCategory": ["Red"]}}));
    assert_eq!(service(&e, &cookies, &canary, "NewInboxRule", &new).await.json()["WasSuccessful"], true);
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let xml = "<m:GetInboxRules xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"><m:MailboxSmtpAddress>alice@example.test</m:MailboxSmtpAddress></m:GetInboxRules>";
    let out = ex_ews::run_operation(e.state.clone(), alice, "Exchange2016", xml.as_bytes()).await.unwrap();
    assert!(out.contains("<t:Actions>") && out.contains("<t:MarkAsRead>true</t:MarkAsRead>"), "{out}");
    let v = service(&e, &cookies, &canary, "GetInboxRule", &req("GetInboxRuleRequest", json!({}))).await.json();
    let r = &v["InboxRuleCollection"]["InboxRules"][0];
    assert_eq!((r["MarkAsRead"].clone(), r["MarkImportance"].clone(), r["ApplyCategory"].clone()), (json!(true), json!("High"), json!(["Red"])), "{r}");
}

/// Lab (`analysis/live/owa-options-language-cookies.txt`): a language change sets `mkt` and `UpdatedUserSettings`;
/// `SkipUserCultureCookies` or no language sets neither.
#[tokio::test]
async fn language_change_sets_the_culture_cookies() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let set = |o: Value, skip: bool| req("SetMailboxRegionalConfigurationRequest", json!({"Options": o, "SkipUserCultureCookies": skip}));
    let r = service(&e, &cookies, &canary, "SetMailboxRegionalConfiguration", &set(json!({"Language": "en-US"}), false)).await;
    assert_eq!(r.json()["WasSuccessful"], true, "{}", r.body);
    let all: Vec<&str> = r.headers.get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).collect();
    assert!(all.contains(&"mkt=en-US; path=/") && all.contains(&"UpdatedUserSettings=48; path=/"), "{all:?}");
    for (o, skip) in [(json!({"Language": "en-US"}), true), (json!({"TimeFormat": "h:mm tt"}), false)] {
        let r = service(&e, &cookies, &canary, "SetMailboxRegionalConfiguration", &set(o, skip)).await;
        assert!(r.headers.get_all("set-cookie").iter().all(|v| !v.to_str().unwrap_or("").starts_with("mkt=")));
    }
}

/// `GetAccountInformationCommand`: `Statistics.StorageLimitStatus` is `NullStorageLimitStatus` (-1) whatever the quotas are (the store
/// never sets `PidTagStorageLimitInformation`), with the database quotas, the mailbox's own quotas and `TotalItemSize` next to it.
#[tokio::test]
async fn my_account_storage_status_is_always_null_and_the_quotas_are_reported() {
    use ex_store::{Flags, FolderRole, Limit, Source};
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let store = e.state.store.clone();
    let aid = store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(aid, FolderRole::Inbox).await.unwrap().id;
    store.append_message(aid, inbox, b"Subject: x\r\n\r\nhello\r\n", Flags::default(), &[], None).await.unwrap();
    let size = store.usage(aid).await.unwrap().size;
    assert!(size > 0);
    let info = || async {
        let v = service(&e, &cookies, &canary, "GetAccountInformation", &req("GetAccountInformationRequest", json!({}))).await.json();
        v["AccountInfo"].clone()
    };
    let unlimited = json!({"IsUnlimited": true, "Value": u64::MAX});
    let limited = |n: u64| json!({"IsUnlimited": false, "Value": n});

    // The database defaults (1.899 GB, 2 GB, 2.3 GB) are far above the mailbox: no status, the quotas as the database has them.
    let a = info().await;
    assert_eq!(a["Statistics"]["StorageLimitStatus"], -1);
    assert_eq!(a["Statistics"]["TotalItemSize"], limited(size));
    assert_eq!(a["Statistics"]["DatabaseIssueWarningQuota"], limited(2_039_480_320));
    assert_eq!(a["Statistics"]["DatabaseProhibitSendQuota"], limited(2_147_483_648));
    assert_eq!(a["Statistics"]["DatabaseProhibitSendReceiveQuota"], limited(2_469_396_480));
    // The mailbox's own values read Unlimited while it uses the database defaults.
    assert_eq!(a["Mailbox"], json!({"IssueWarningQuota": unlimited, "ProhibitSendQuota": unlimited, "ProhibitSendReceiveQuota": unlimited, "UseDatabaseQuotaDefaults": true}));

    // Database limits taken from the mailbox size: at the limit is still below it (`Quota.Check`: size > limit).
    let mut d = store.database_defaults().await.unwrap();
    d.issue_warning = Limit::bytes(size);
    d.prohibit_send = Limit::bytes(size + 10);
    d.prohibit_send_receive = Limit::bytes(size + 20);
    store.set_database_defaults(&d).await.unwrap();
    assert_eq!(info().await["Statistics"]["StorageLimitStatus"], -1);
    d.issue_warning = Limit::bytes(size - 1);
    store.set_database_defaults(&d).await.unwrap();
    let a = info().await;
    assert_eq!(a["Statistics"]["StorageLimitStatus"], -1, "over the warning quota: still null");
    assert_eq!(a["Statistics"]["DatabaseIssueWarningQuota"], limited(size - 1));
    d.prohibit_send = Limit::bytes(size - 1);
    store.set_database_defaults(&d).await.unwrap();
    assert_eq!(info().await["Statistics"]["StorageLimitStatus"], -1, "ProhibitSend: null");
    d.prohibit_send_receive = Limit::bytes(size - 1);
    store.set_database_defaults(&d).await.unwrap();
    assert_eq!(info().await["Statistics"]["StorageLimitStatus"], -1, "ProhibitSendReceive: null");
    // Unlimited database quotas: never a status.
    d.issue_warning = Limit::UNLIMITED;
    d.prohibit_send = Limit::UNLIMITED;
    d.prohibit_send_receive = Limit::UNLIMITED;
    store.set_database_defaults(&d).await.unwrap();
    let a = info().await;
    assert_eq!(a["Statistics"]["StorageLimitStatus"], -1);
    assert_eq!((a["Statistics"]["DatabaseIssueWarningQuota"].clone(), a["Statistics"]["DatabaseProhibitSendReceiveQuota"].clone()), (unlimited.clone(), unlimited.clone()));

    // Per-mailbox quotas apply once UseDatabaseQuotaDefaults is false; the database values are still reported as such.
    let set = |k: &'static str, v: String| {
        let store = store.clone();
        async move { store.set_attr(aid, k, &v, Source::Local).await.unwrap() }
    };
    set("quota.use_database_defaults", "false".into()).await;
    set("quota.issue_warning", (size - 1).to_string()).await;
    set("quota.prohibit_send", "unlimited".into()).await;
    set("quota.prohibit_send_receive", "unlimited".into()).await;
    let a = info().await;
    assert_eq!(a["Statistics"]["StorageLimitStatus"], -1);
    assert_eq!(a["Mailbox"], json!({"IssueWarningQuota": limited(size - 1), "ProhibitSendQuota": unlimited, "ProhibitSendReceiveQuota": unlimited, "UseDatabaseQuotaDefaults": false}));
    set("quota.prohibit_send", (size - 1).to_string()).await;
    assert_eq!(info().await["Statistics"]["StorageLimitStatus"], -1);
    set("quota.prohibit_send_receive", (size - 1).to_string()).await;
    assert_eq!(info().await["Statistics"]["StorageLimitStatus"], -1);
    set("quota.prohibit_send_receive", size.to_string()).await;
    set("quota.prohibit_send", size.to_string()).await;
    set("quota.issue_warning", size.to_string()).await;
    assert_eq!(info().await["Statistics"]["StorageLimitStatus"], -1);
}

/// The quick OOF of an InternalOnly mailbox saves the external audience as None.
#[tokio::test]
async fn quick_oof_of_an_internal_only_mailbox_saves_no_external_audience() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let env = ex_directory::shell::Env {
        hostname: "mail.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: std::env::temp_dir(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args: Vec<String> = ["Set-Mailbox", "alice@example.test", "-ExternalOofOptions", "InternalOnly"].iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await.unwrap();
    assert!(err.is_empty());
    let quick = json!({"userOofSettings": {"__type": "UserOofSettingsType:#Exchange", "ExternalAudience": 2, "ExternalReply": "x", "InternalReply": "y", "IsOofOn": true}});
    service(&e, &cookies, &canary, "SetOwaUserOofSettings", &quick).await;
    let v = service(&e, &cookies, &canary, "GetOwaUserOofSettings", &json!({})).await.json();
    assert_eq!(v["ExternalAudience"], json!(0));
}

const EWS_NS: &str = "xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"";

async fn ews(e: &Env, xml: &str) -> String {
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    ex_ews::run_operation(e.state.clone(), alice, "Exchange2016", xml.as_bytes()).await.unwrap()
}

fn work_hours_xml(out: &str) -> String {
    use base64::Engine;
    let b64 = out.split("<t:XmlData>").nth(1).and_then(|r| r.split("</t:XmlData>").next()).unwrap_or_default();
    String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b64).unwrap_or_default()).unwrap()
}

fn availability(who: &str) -> String {
    format!(
        r#"<m:GetUserAvailabilityRequest {EWS_NS}><t:TimeZone><t:Bias>0</t:Bias><t:StandardTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>0</t:DayOrder><t:Month>0</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime><t:DaylightTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>0</t:DayOrder><t:Month>0</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime></t:TimeZone><m:MailboxDataArray><t:MailboxData><t:Email><t:Address>{who}</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType></t:MailboxData></m:MailboxDataArray><t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>2030-05-01T00:00:00</t:StartTime><t:EndTime>2030-05-02T00:00:00</t:EndTime></t:TimeWindow><t:MergedFreeBusyIntervalInMinutes>60</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>FreeBusyMerged</t:RequestedView></t:FreeBusyViewOptions></m:GetUserAvailabilityRequest>"#
    )
}

/// The working hours of the calendar options are the WorkHours message of the Calendar, as Exchange keeps them
/// (`WorkingHoursAdapter`); lab-recorded behaviour (reatest2, 2026-12-13).
#[tokio::test]
async fn calendar_options_working_hours_are_the_work_hours_message() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let cal = |o: Value| req("SetMailboxCalendarConfigurationRequest", json!({"Options": o}));
    let get = || async { service(&e, &cookies, &canary, "GetMailboxCalendarConfiguration", &json!({})).await.json()["Options"].clone() };

    // No WorkHours message: the schema's defaults, in Pacific Standard Time whatever the mailbox's zone; EWS availability
    // has no working hours.
    let o = get().await;
    assert_eq!((o["WorkDays"].clone(), o["WorkingHoursStartTime"].clone(), o["WorkingHoursEndTime"].clone()), (json!(62), json!(480), json!(1020)));
    assert_eq!(o["WorkingHoursTimeZone"], json!({"DisplayName": "(UTC-08:00) Pacific Time (US & Canada)", "TimeZoneId": "Pacific Standard Time"}));
    assert!(!ews(&e, &availability("alice@example.test")).await.contains("WorkingHours>"));

    // Any save writes the message (`WorkingHoursAdapter.InternalSave` runs every time): the defaults in Pacific time.
    let v = service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"ShowWeekNumbers": true}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let w = e.state.store.working_hours(alice.id).await.unwrap();
    assert!(!w.is_default);
    assert_eq!((w.days, w.start_minutes, w.end_minutes, w.time_zone.name.as_str(), w.time_zone.bias), (62, 480, 1020, "Pacific Standard Time", 480));
    let xml = work_hours_xml(&ews(&e, &format!("<m:GetUserConfiguration {EWS_NS}><m:UserConfigurationName Name=\"WorkHours\"><t:DistinguishedFolderId Id=\"calendar\"/></m:UserConfigurationName><m:UserConfigurationProperties>All</m:UserConfigurationProperties></m:GetUserConfiguration>")).await);
    // Lab document (XmlSerializer layout).
    assert!(xml.starts_with("<?xml version=\"1.0\"?>\r\n<Root xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns=\"WorkingHours.xsd\">\r\n  <WorkHoursVersion1>\r\n    <TimeZone>\r\n      <Bias>480</Bias>\r\n"), "{xml}");
    assert!(xml.contains("<Date>00/03/02</Date>") && xml.contains("<WorkDays>Weekdays</WorkDays>"), "{xml}");

    // The hours, then the zone alone (the times stay as they were).
    let v = service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"WorkDays": 42, "WorkingHoursStartTime": 600, "WorkingHoursEndTime": 1080}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let zone = json!({"__type": "TimeZoneInformation:#Exchange", "TimeZoneId": "Tokyo Standard Time", "DisplayName": "x"});
    service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"WorkingHoursTimeZone": zone}))).await;
    let o = get().await;
    assert_eq!((o["WorkDays"].clone(), o["WorkingHoursStartTime"].clone(), o["WorkingHoursEndTime"].clone()), (json!(42), json!(600), json!(1080)));
    assert_eq!(o["WorkingHoursTimeZone"], json!({"DisplayName": "(UTC+09:00) Osaka, Sapporo, Tokyo", "TimeZoneId": "Tokyo Standard Time"}));
    // Not in the older calendar options setting (which is not written any more); the other option is a dictionary entry.
    assert!(e.state.store.get_config(alice.id, crate::options_mail::CALENDAR_KEY).await.unwrap().is_none());
    assert!(ex_ews::mailbox_option_entries(&e.state.store, alice.id).await.unwrap().iter().any(|(k, v)| k == "showweeknumbers" && v["values"][0] == "true"));
    // EWS availability and the boot data read the same message; the boot data in the mailbox's zone (lab: 60-540 in UTC).
    let a = ews(&e, &availability("alice@example.test")).await;
    assert!(a.contains("<t:StartTimeInMinutes>600</t:StartTimeInMinutes>") && a.contains("<t:DayOfWeek>Monday Wednesday Friday</t:DayOfWeek>"), "{a}");
    let boot = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    assert_eq!(boot["UserOptions"]["WorkingHours"], json!({"WorkDays": 42, "WorkHoursEndTimeInMinutes": 540, "WorkHoursStartTimeInMinutes": 60}));

    // Lab: start after end is the cmdlet's validation error, an end of 24:00 the range fault; nothing is saved.
    let v = service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"WorkingHoursStartTime": 1100, "WorkingHoursEndTime": 600}))).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone(), v["IsUserError"].clone()), (json!(false), json!(2), json!(false)));
    assert_eq!(v["ErrorMessage"], "The end time that you entered occurs before the start time. The start time must occur before the end time.");
    let r = service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"WorkingHoursEndTime": 1440}))).await;
    assert_eq!((r.status.as_u16(), r.json()["Body"]["ExceptionName"].clone()), (500, json!("DataValidationException")));
    assert_eq!(r.json()["Body"]["FaultMessage"], "The property, (1.00:00:00), is out of range. The valid range is from 00:00:00 to 23:59:59.9999999.");
    assert_eq!(e.state.store.working_hours(alice.id).await.unwrap().start_minutes, 600);

    // EWS writes the message, OWA reads it.
    let w = ex_store::WorkingHours { days: 2, start_minutes: 420, end_minutes: 900, time_zone: crate::owa_user_options::work_hours_zone("UTC"), is_default: false };
    e.state.store.set_working_hours(alice.id, &w).await.unwrap();
    let o = get().await;
    assert_eq!((o["WorkDays"].clone(), o["WorkingHoursStartTime"].clone(), o["WorkingHoursTimeZone"]["TimeZoneId"].clone()), (json!(2), json!(420), json!("UTC")));
}

/// The mail options are entries of the `OWA.UserOptions` dictionary (`MailboxMessageConfigurationSchema`), typed as Exchange
/// stores them; EWS sees them, the boot data shows the enumerations by name (lab-recorded, reatest2, 2026-12-13).
#[tokio::test]
async fn message_options_are_owa_user_options_entries() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let msg = |o: Value| req("SetMailboxMessageConfigurationRequest", json!({"Options": o}));
    let v = service(&e, &cookies, &canary, "SetMailboxMessageConfiguration", &msg(json!({"DefaultFontName": "Arial", "DefaultFontSize": 4, "DefaultFontColor": "#FF0000",
        "DefaultFontFlags": 1, "AutoAddSignatureOnReply": true, "PreviewMarkAsReadBehavior": 2, "PreviewMarkAsReadDelaytime": 7, "UseDefaultSignatureOnMobile": false,
        "ConversationSortOrder": 1, "ReadReceiptResponse": 1, "AfterMoveOrDeleteBehavior": 2, "AlwaysShowBcc": true, "DefaultFormat": 1, "SignatureHtml": "<div>sig html</div>"}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let out = ews(&e, &format!("<m:GetUserConfiguration {EWS_NS}><m:UserConfigurationName Name=\"OWA.UserOptions\"><t:DistinguishedFolderId Id=\"root\"/></m:UserConfigurationName><m:UserConfigurationProperties>Dictionary</m:UserConfigurationProperties></m:GetUserConfiguration>")).await;
    let entry = |k: &str, ty: &str, v: &str| format!("<t:DictionaryKey><t:Type>String</t:Type><t:Value>{k}</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>{ty}</t:Type><t:Value>{v}</t:Value></t:DictionaryValue>");
    for (k, ty, v) in [("composefontname", "String", "Arial"), ("composefontsize", "Integer32", "4"), ("composefontcolor", "String", "#FF0000"), ("composefontflags", "Integer32", "1"),
        ("autoaddsignatureonreply", "Boolean", "true"), ("previewmarkasread", "Integer32", "2"), ("markasreaddelaytime", "Integer32", "7"), ("usedesktopsignature", "Boolean", "false"),
        ("ConversationSortOrder", "Integer32", "1"), ("readreceipt", "Integer32", "1"), ("nextselection", "Integer32", "2"), ("alwaysshowbcc", "Boolean", "true"), ("composemarkup", "Integer32", "1")]
    {
        assert!(out.contains(&entry(k, ty, v)), "{k}: {out}");
    }
    // Only the members of the request are written (`IsModified`).
    assert!(!out.contains("<t:Value>autoaddsignatureonmobile</t:Value>"), "{out}");
    let o = service(&e, &cookies, &canary, "GetMailboxMessageConfiguration", &json!({})).await.json()["Options"].clone();
    assert_eq!((o["PreviewMarkAsReadBehavior"].clone(), o["ConversationSortOrder"].clone(), o["AfterMoveOrDeleteBehavior"].clone(), o["DefaultFormat"].clone()), (json!(2), json!(1), json!(2), json!(1)));
    assert_eq!(o["SignatureHtml"], "<html>\r\n<body>\r\n<div>sig html</div>\r\n</body>\r\n</html>\r\n");
    let u = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json()["UserOptions"].clone();
    assert_eq!((u["ComposeFontName"].clone(), u["ComposeFontSize"].clone(), u["ComposeFontColor"].clone(), u["ComposeFontFlags"].clone()), (json!("Arial"), json!(4), json!("#FF0000"), json!(1)));
    assert_eq!((u["PreviewMarkAsRead"].clone(), u["MarkAsReadDelaytime"].clone(), u["ReadReceipt"].clone(), u["NextSelection"].clone()), (json!("Never"), json!(7), json!("AlwaysSend"), json!("ReturnToView")));
    assert_eq!((u["UseDesktopSignature"].clone(), u["ComposeMarkup"].clone(), u["SignatureHtml"].clone()), (json!(false), json!("PlainText"), Value::Null));
    // Lab: an entry 1 (not one of the valid 5 and 9) boots as the default.
    assert_eq!(u["ConversationSortOrder"], "ChronologicalNewestOnTop");
    let v = service(&e, &cookies, &canary, "SetMailboxMessageConfiguration", &msg(json!({"ConversationSortOrder": 9}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let u = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json()["UserOptions"].clone();
    assert_eq!(u["ConversationSortOrder"], "ChronologicalNewestOnBottom");

    // EWS writes an entry, OWA reads it.
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    ex_ews::set_mailbox_options(&e.state.store, alice.id, &[("composefontname", "String", "Verdana")]).await.unwrap();
    let o = service(&e, &cookies, &canary, "GetMailboxMessageConfiguration", &json!({})).await.json()["Options"].clone();
    assert_eq!(o["DefaultFontName"], "Verdana");
    // An entry of another type keeps the default (`ConvertValueFromStore` fails).
    ex_ews::set_mailbox_options(&e.state.store, alice.id, &[("composefontsize", "String", "big")]).await.unwrap();
    let o = service(&e, &cookies, &canary, "GetMailboxMessageConfiguration", &json!({})).await.json()["Options"].clone();
    assert_eq!(o["DefaultFontSize"], 3);
    assert!(e.state.store.get_config(alice.id, crate::options_mail::MESSAGE_KEY).await.unwrap().is_none());
}

/// The calendar options are `OWA.UserOptions` entries typed as `StoreValueConverter` writes them, the default reminder time the
/// `piRemindDefault` entry of the Calendar folder's `Calendar` configuration (`MailboxCalendarConfiguration.Save`); the lab
/// answers for invalid values are those of reatest2, 2026-12-14.
#[tokio::test]
async fn calendar_options_are_owa_user_options_entries() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let cal = |o: Value| req("SetMailboxCalendarConfigurationRequest", json!({"Options": o}));
    let get = || async { service(&e, &cookies, &canary, "GetMailboxCalendarConfiguration", &json!({})).await.json()["Options"].clone() };
    let v = service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"WeekStartDay": 1, "TimeIncrement": 15, "ShowWeekNumbers": true, "RemindersEnabled": false,
        "DefaultMeetingDuration": 45, "DefaultReminderTime": 5, "CalendarFeedsRootPageId": "root", "AgendaMailEnabled": true, "Unknown": 3}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let entries = ex_ews::mailbox_option_entries(&e.state.store, alice.id).await.unwrap();
    let entry = |k: &str| entries.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    for (k, ty, val) in [("weekstartday", "Integer32", "1"), ("hourincrement", "Integer32", "15"), ("showweeknumbers", "Boolean", "true"), ("enablereminders", "Boolean", "false"),
        ("DefaultMeetingDuration", "Integer32", "45"), ("CalendarFeedsRootPageId", "String", "root"), ("AgendaMailEnabled", "Boolean", "true")]
    {
        assert_eq!(entry(k), Some(json!({"type": ty, "values": [val]})), "{k}");
    }
    // Only what the request carried; nothing for unknown members, nothing in the older setting.
    assert!(entry("unknown").is_none() && entry("enableremindersound").is_none());
    assert!(e.state.store.get_config(alice.id, crate::options_mail::CALENDAR_KEY).await.unwrap().is_none());
    // The reminder is an entry of the Calendar folder's `Calendar` configuration (Integer32 minutes).
    let out = ews(&e, &format!("<m:GetUserConfiguration {EWS_NS}><m:UserConfigurationName Name=\"Calendar\"><t:DistinguishedFolderId Id=\"calendar\"/></m:UserConfigurationName><m:UserConfigurationProperties>Dictionary</m:UserConfigurationProperties></m:GetUserConfiguration>")).await;
    assert!(out.contains("<t:Value>piRemindDefault</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Integer32</t:Type><t:Value>5</t:Value>"), "{out}");
    let o = get().await;
    assert_eq!((o["WeekStartDay"].clone(), o["TimeIncrement"].clone(), o["ShowWeekNumbers"].clone(), o["RemindersEnabled"].clone(), o["DefaultMeetingDuration"].clone(), o["DefaultReminderTime"].clone()),
        (json!(1), json!(15), json!(true), json!(false), json!(45), json!(5)));
    assert_eq!((o["CalendarFeedsRootPageId"].clone(), o["AgendaMailEnabled"].clone(), o["ReminderSoundEnabled"].clone()), (json!("root"), json!(true), json!(true)));
    let boot = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    assert_eq!(boot["UserOptions"]["ShowWeekNumbers"], json!(true));
    // Lab: the boot data names them differently (`HourIncrement`, `DefaultReminderTimeInMinutes`, `FirstWeekOfYear` as the
    // CalendarWeekRule: FirstDay 1 is 0, FirstFullWeek 3 is 1, FirstFourDayWeek 2 is 2).
    assert_eq!((boot["UserOptions"]["HourIncrement"].clone(), boot["UserOptions"]["DefaultReminderTimeInMinutes"].clone(), boot["UserOptions"]["FirstWeekOfYear"].clone()), (json!(15), json!(5), json!(0)));
    service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"FirstWeekOfYear": 3}))).await;
    assert_eq!(service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json()["UserOptions"]["FirstWeekOfYear"], json!(1));
    // A null value removes the entry (`UserConfigurationDictionaryHelper.Save`); only the nullable members.
    service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"CalendarFeedsRootPageId": null, "DefaultMeetingDuration": null}))).await;
    let entries = ex_ews::mailbox_option_entries(&e.state.store, alice.id).await.unwrap();
    assert!(!entries.iter().any(|(k, _)| k == "CalendarFeedsRootPageId") && entries.iter().any(|(k, _)| k == "DefaultMeetingDuration"));

    // Lab: a time increment that is no `HourIncrement` is stored and read as it is; a week start outside 0..6 reads as the default.
    service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"TimeIncrement": 20, "WeekStartDay": 9}))).await;
    let o = get().await;
    assert_eq!((o["TimeIncrement"].clone(), o["WeekStartDay"].clone()), (json!(20), json!(0)));
    // `Save` stores the getter's value of the calculated week start: 0, not 9.
    let entries = ex_ews::mailbox_option_entries(&e.state.store, alice.id).await.unwrap();
    assert_eq!(entries.iter().find(|(k, _)| k == "weekstartday").map(|(_, v)| v.clone()), Some(json!({"type": "Integer32", "values": ["0"]})));

    // Lab: a negative reminder is a DataValidationException, an unknown zone id a FormatException; nothing else of the request is saved.
    let r = service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"DefaultReminderTime": -5, "ShowWeekNumbers": false}))).await;
    assert_eq!((r.status.as_u16(), r.json()["Body"]["ExceptionName"].clone()), (500, json!("DataValidationException")));
    assert_eq!(r.json()["Body"]["FaultMessage"], "The value \"-00:05:00\" is invalid. The calendar reminder time can't be a negative number.");
    let zone = json!({"__type": "TimeZoneInformation:#Exchange", "TimeZoneId": "Bogus Zone Xyz", "DisplayName": "x"});
    let r = service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"WorkingHoursTimeZone": zone, "ShowWeekNumbers": false}))).await;
    assert_eq!((r.status.as_u16(), r.json()["Body"]["ExceptionName"].clone(), r.json()["Body"]["FaultMessage"].clone()), (500, json!("FormatException"), json!("The time zone specified is not valid.")));
    let o = get().await;
    assert_eq!((o["ShowWeekNumbers"].clone(), o["DefaultReminderTime"].clone()), (json!(true), json!(5)));
    assert!(!e.state.store.has_working_hours_message(alice.id).await.unwrap_or(false) || e.state.store.working_hours(alice.id).await.unwrap().time_zone.name != "Bogus Zone Xyz");
}

/// A WorkHours message naming a zone the server does not have is the customized time zone (lab, reatest2, 2026-12-14): shown as
/// `tzone://Microsoft/Custom`, converted with its stored rules, and saved under that id when the hours change.
#[tokio::test]
async fn working_hours_in_an_unknown_zone_are_the_customized_zone() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let mut zone = crate::owa_user_options::work_hours_zone("W. Europe Standard Time");
    zone.name = "Bogus Zone Xyz".into();
    let w = ex_store::WorkingHours { days: 6, start_minutes: 540, end_minutes: 1050, time_zone: zone, is_default: false };
    e.state.store.set_working_hours(alice.id, &w).await.unwrap();
    let o = service(&e, &cookies, &canary, "GetMailboxCalendarConfiguration", &json!({})).await.json()["Options"].clone();
    assert_eq!(o["WorkingHoursTimeZone"], json!({"DisplayName": "Customized Time Zone", "TimeZoneId": "tzone://Microsoft/Custom"}));
    assert_eq!((o["WorkDays"].clone(), o["WorkingHoursStartTime"].clone(), o["WorkingHoursEndTime"].clone()), (json!(6), json!(540), json!(1050)));
    // The boot data, in the mailbox's zone (UTC), moved with the stored bias: 9:00 in Berlin is 7:00 or 8:00 UTC.
    let boot = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    let start = boot["UserOptions"]["WorkingHours"]["WorkHoursStartTimeInMinutes"].as_i64().unwrap();
    assert!(start == 480 || start == 420, "{boot}");
    // Changing the days keeps the rules and the hours, under the custom zone's id (`WorkHoursInCalendar.Create`).
    let cal = |o: Value| req("SetMailboxCalendarConfigurationRequest", json!({"Options": o}));
    let v = service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"WorkDays": 30}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let w = e.state.store.working_hours(alice.id).await.unwrap();
    assert_eq!((w.days, w.start_minutes, w.time_zone.name.as_str(), w.time_zone.bias), (30, 540, "tzone://Microsoft/Custom", -60));
    let o = service(&e, &cookies, &canary, "GetMailboxCalendarConfiguration", &json!({})).await.json()["Options"].clone();
    assert_eq!(o["WorkingHoursTimeZone"]["TimeZoneId"], "tzone://Microsoft/Custom");
}

/// `Calendar` is a configuration Outlook also writes: a reminder save leaves its other entries as they are.
#[tokio::test]
async fn saving_the_reminder_keeps_the_other_entries_of_the_calendar_configuration() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let create = format!("<m:CreateUserConfiguration {EWS_NS}><m:UserConfiguration><t:UserConfigurationName Name=\"Calendar\"><t:DistinguishedFolderId Id=\"calendar\"/></t:UserConfigurationName><t:Dictionary>\
        <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>OtherSetting</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Boolean</t:Type><t:Value>true</t:Value></t:DictionaryValue></t:DictionaryEntry>\
        <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>Colors</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>StringArray</t:Type><t:Value>red</t:Value><t:Value>blue</t:Value></t:DictionaryValue></t:DictionaryEntry>\
        <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>Stamp</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Integer64</t:Type><t:Value>1234567890123</t:Value></t:DictionaryValue></t:DictionaryEntry>\
        </t:Dictionary></m:UserConfiguration></m:CreateUserConfiguration>");
    assert!(ews(&e, &create).await.contains("NoError"));
    let cal = |o: Value| req("SetMailboxCalendarConfigurationRequest", json!({"Options": o}));
    let v = service(&e, &cookies, &canary, "SetMailboxCalendarConfiguration", &cal(json!({"DefaultReminderTime": 20}))).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let entries = ex_ews::folder_config_entries(&e.state.store, alice.id, ex_store::FolderRole::Calendar, "Calendar").await.unwrap();
    let get = |k: &str| entries.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(get("piRemindDefault"), Some(json!({"type": "Integer32", "values": ["20"]})));
    assert_eq!(get("OtherSetting"), Some(json!({"type": "Boolean", "values": ["true"]})));
    assert_eq!(get("Colors"), Some(json!({"type": "StringArray", "values": ["red", "blue"]})));
    assert_eq!(get("Stamp"), Some(json!({"type": "Integer64", "values": ["1234567890123"]})));
}

#[tokio::test]
async fn archive_shows_in_the_session_settings_and_folder_service() {
    let e = env().await;
    let (cookies, canary) = login(&e).await;
    let s = |cfg: &Value| (cfg["SessionSettings"]["HasArchive"].clone(), cfg["SessionSettings"]["ArchiveDisplayName"].clone());
    let cfg = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    assert_eq!(s(&cfg), (json!(false), json!("")));
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    e.state.store.enable_archive(alice.id, None, "Online Archive - alice").await.unwrap();
    let cfg = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    assert_eq!(s(&cfg), (json!(true), json!("Online Archive - alice")));
    // The client then asks for archivemsgfolderroot (EWS GetFolder behind service.svc).
    let body = json!({"__type": "GetFolderJsonRequest:#Exchange", "Header": hdr(), "Body": {"__type": "GetFolderRequest:#Exchange",
        "FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "IdOnly"},
        "FolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "archivemsgfolderroot"}]}});
    let v = service(&e, &cookies, &canary, "GetFolder", &body).await.json();
    assert_eq!(v["Body"]["ResponseMessages"]["Items"][0]["ResponseClass"], "Success", "{v}");
    e.state.store.disable_archive(alice.id).await.unwrap();
    let cfg = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    assert_eq!(s(&cfg), (json!(false), json!("")));
}
