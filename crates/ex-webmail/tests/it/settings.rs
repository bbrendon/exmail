//! The Settings dialog's API: `mailboxSettings`, the Inbox rules and the client's pages, stored where OWA and EWS
//! keep the same settings (cross-checked through EWS on the same mailbox).

use crate::common;

use axum::http::{Method, StatusCode};
use common::*;
use ex_store::FolderRole;
use serde_json::{Value, json};

async fn ews(env: &Env, user: &str, xml: &str) -> String {
    let acct = env.store.account_by_address(user).await.unwrap().unwrap();
    ex_ews::run_operation(env.state.clone(), acct, "Exchange2016", xml.as_bytes()).await.unwrap_or_else(|f| panic!("{}: {}", f.code, f.message))
}

const NS: &str = "xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"";

async fn patch(env: &Env, u: &User, path: &str, body: Value) -> Resp {
    send(env, Method::PATCH, path, &u.write(), &body.to_string()).await
}

async fn get(env: &Env, u: &User, path: &str) -> Value {
    let r = send(env, Method::GET, path, &u.get(), "").await;
    assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text());
    r.json()
}

#[tokio::test]
async fn automatic_replies_set_here_are_what_ews_reports_and_back() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let s = get(&env, &alice, "/mail/api/v1/me/mailboxSettings").await;
    assert_eq!(s["automaticRepliesSetting"]["status"], "disabled");
    assert_eq!(s["automaticRepliesSetting"]["externalAudience"], "all");

    let start = (chrono::Utc::now() + chrono::Duration::days(1)).format("%Y-%m-%dT09:00:00").to_string();
    let end = (chrono::Utc::now() + chrono::Duration::days(3)).format("%Y-%m-%dT17:00:00").to_string();
    let r = patch(&env, &alice, "/mail/api/v1/me/mailboxSettings", json!({"automaticRepliesSetting": {
        "status": "scheduled", "externalAudience": "contactsOnly",
        "internalReplyMessage": "<p>Away until <b>Friday</b></p>", "externalReplyMessage": "<p>Out of office</p>",
        "scheduledStartDateTime": {"dateTime": start, "timeZone": "UTC"},
        "scheduledEndDateTime": {"dateTime": end, "timeZone": "UTC"},
    }})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let a = &r.json()["automaticRepliesSetting"];
    assert_eq!(a["status"], "scheduled");
    assert_eq!(a["externalAudience"], "contactsOnly");
    assert!(a["internalReplyMessage"].as_str().unwrap().contains("<b>Friday</b>"), "{a}");
    assert!(a["scheduledStartDateTime"]["dateTime"].as_str().unwrap().starts_with(&start), "{a}");

    // EWS GetUserOofSettings reads the same setting.
    let x = ews(&env, "alice@example.com", "<m:GetUserOofSettingsRequest xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"><t:Mailbox><t:Address>alice@example.com</t:Address></t:Mailbox></m:GetUserOofSettingsRequest>").await;
    assert!(x.contains("<t:OofState>Scheduled</t:OofState>"), "{x}");
    assert!(x.contains("<t:ExternalAudience>Known</t:ExternalAudience>"), "{x}");
    assert!(x.contains("Friday"), "{x}");

    // And a change through EWS shows here.
    let x = ews(&env, "alice@example.com", &format!("<m:SetUserOofSettingsRequest {NS}><t:Mailbox><t:Address>alice@example.com</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>Enabled</t:OofState><t:ExternalAudience>None</t:ExternalAudience><t:InternalReply><t:Message>Back soon</t:Message></t:InternalReply><t:ExternalReply><t:Message></t:Message></t:ExternalReply></t:UserOofSettings></m:SetUserOofSettingsRequest>")).await;
    assert!(x.contains("NoError"), "{x}");
    let s = get(&env, &alice, "/mail/api/v1/me/mailboxSettings").await;
    assert_eq!(s["automaticRepliesSetting"]["status"], "alwaysEnabled");
    assert_eq!(s["automaticRepliesSetting"]["externalAudience"], "none");
    assert!(s["automaticRepliesSetting"]["internalReplyMessage"].as_str().unwrap().contains("Back soon"));
    // Bob's setting is his own.
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(get(&env, &bob, "/mail/api/v1/me/mailboxSettings").await["automaticRepliesSetting"]["status"], "disabled");
}

#[tokio::test]
async fn automatic_replies_are_checked_like_the_cmdlet() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let path = "/mail/api/v1/me/mailboxSettings";
    let at = |d: i64| json!({"dateTime": (chrono::Utc::now() + chrono::Duration::days(d)).format("%Y-%m-%dT10:00:00").to_string(), "timeZone": "UTC"});
    for (body, code) in [
        (json!({"automaticRepliesSetting": {"status": "scheduled", "scheduledStartDateTime": at(3), "scheduledEndDateTime": at(2)}}), "ErrorInvalidScheduledOofDuration"),
        (json!({"automaticRepliesSetting": {"status": "scheduled", "scheduledStartDateTime": at(-3), "scheduledEndDateTime": at(-2)}}), "ErrorInvalidScheduledOofDuration"),
        (json!({"automaticRepliesSetting": {"status": "sometimes"}}), "BadRequest"),
        (json!({"automaticRepliesSetting": {"externalAudience": "everyone"}}), "BadRequest"),
        (json!({"automaticRepliesSetting": {"internalReplyMessage": "x".repeat(200_000)}}), "BadRequest"),
        (json!({"automaticRepliesSetting": {"status": "scheduled", "scheduledStartDateTime": {"dateTime": "soon"}}}), "ErrorInvalidDateTime"),
        (json!({"userPurpose": "user"}), "BadRequest"),
        (json!({"timeZone": "Mars Standard Time"}), "ErrorInvalidTimeZone"),
        (json!({"language": {"locale": "not a culture!"}}), "ErrorInvalidCulture"),
        (json!({"dateFormat": "yyyy!!dd"}), "ErrorInvalidDateFormat"),
        (json!({"workingHours": {"daysOfWeek": ["monday"], "startTime": "17:00:00", "endTime": "08:00:00"}}), "BadRequest"),
        (json!({"workingHours": {"daysOfWeek": ["someday"], "startTime": "08:00:00", "endTime": "17:00:00"}}), "BadRequest"),
    ] {
        let r = patch(&env, &alice, path, body.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}: {}", r.text());
        assert_eq!(r.json()["error"]["code"], code, "{body}");
    }
    // Nothing was saved by the refused requests.
    let s = get(&env, &alice, path).await;
    assert_eq!(s["automaticRepliesSetting"]["status"], "disabled");
    assert_eq!(s["timeZone"], "UTC");
}

#[tokio::test]
async fn regional_settings_and_working_hours_are_the_mailbox_options() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let path = "/mail/api/v1/me/mailboxSettings";
    let s = get(&env, &alice, path).await;
    assert_eq!(s["language"]["locale"], "en-US");
    assert_eq!(s["workingHours"]["daysOfWeek"], json!(["monday", "tuesday", "wednesday", "thursday", "friday"]));
    assert_eq!(s["workingHours"]["startTime"], "08:00:00.0000000");

    let formats = get(&env, &alice, "/mail/api/v1/me/settings/regionalFormats?locale=en-US").await;
    let date = formats["dateFormats"].as_array().unwrap().iter().filter_map(Value::as_str).find(|f| *f != formats["defaultDateFormat"]).unwrap().to_owned();
    let r = patch(&env, &alice, path, json!({
        "timeZone": "Europe/Berlin", "dateFormat": date, "timeFormat": "HH:mm",
        "workingHours": {"daysOfWeek": ["monday", "tuesday", "wednesday", "thursday"], "startTime": "07:30:00.0000000", "endTime": "16:00:00.0000000", "timeZone": {"name": "W. Europe Standard Time"}},
    })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let s = r.json();
    assert_eq!(s["timeZone"], "W. Europe Standard Time");
    assert_eq!(s["dateFormat"], date.as_str());
    assert_eq!(s["timeFormat"], "HH:mm");
    assert_eq!(s["workingHours"]["daysOfWeek"], json!(["monday", "tuesday", "wednesday", "thursday"]));
    assert_eq!(s["workingHours"]["startTime"], "07:30:00.0000000");
    assert_eq!(s["workingHours"]["timeZone"]["name"], "W. Europe Standard Time");

    // Where EWS and OWA read them: OWA.UserOptions and the WorkHours message.
    let a = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    assert_eq!(ex_ews::mailbox_option(&env.store, a.id, "timezone").await.as_deref(), Some("W. Europe Standard Time"));
    assert_eq!(ex_ews::mailbox_option(&env.store, a.id, "timeformat").await.as_deref(), Some("HH:mm"));
    let w = env.store.working_hours(a.id).await.unwrap();
    assert!(!w.is_default);
    assert_eq!((w.days, w.start_minutes, w.end_minutes), (2 | 4 | 8 | 16, 450, 960));
    assert_eq!(w.time_zone.name, "W. Europe Standard Time");
    assert_eq!(w.time_zone.bias, -60);
    // Only the WorkHours message: OWA's calendar options do not get a copy of their own.
    assert!(env.store.get_config(a.id, "owa.calendar_options").await.unwrap().is_none());

    // The client's calendar page: first day of the week and time scale in OWA's calendar options.
    let r = patch(&env, &alice, "/mail/api/v1/me/settings/calendar", json!({"firstDayOfWeek": "monday", "timeScale": 15})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // `MailboxCalendarConfiguration` defaults for what was never set: reminders on, 15 minutes, 30-minute events.
    let defaults = json!({"showWeekNumbers": false, "remindersEnabled": true, "reminderSoundEnabled": true, "defaultReminderMinutes": 15, "defaultMeetingDuration": 30});
    let with = |first: &str, scale: i64| {
        let mut v = defaults.clone();
        v["firstDayOfWeek"] = json!(first);
        v["timeScale"] = json!(scale);
        v
    };
    assert_eq!(r.json(), with("monday", 15));
    // OWA.UserOptions entries typed as Exchange stores them (`StoreValueConverter`: enumerations as Integer32); the older
    // setting is not written, and OWA's `Get-MailboxCalendarConfiguration` reads the same entries.
    let entries = ex_ews::mailbox_option_entries(&env.store, a.id).await.unwrap();
    let entry = |k: &str| entries.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(entry("weekstartday"), Some(json!({"type": "Integer32", "values": ["1"]})));
    assert_eq!(entry("hourincrement"), Some(json!({"type": "Integer32", "values": ["15"]})));
    assert!(env.store.get_config(a.id, "owa.calendar_options").await.unwrap().is_none());
    let mine = ex_owa::shared_options::calendar_options(&env.state, &a).await;
    assert_eq!((mine["WeekStartDay"].clone(), mine["TimeIncrement"].clone()), (json!(1), json!(15)));
    // An entry that OWA (or EWS) wrote shows in /mail/.
    ex_ews::set_mailbox_options(&env.store, a.id, &[("weekstartday", "Integer32", "6")]).await.unwrap();
    assert_eq!(get(&env, &alice, "/mail/api/v1/me/settings/calendar").await, with("saturday", 15));
    let r = patch(&env, &alice, "/mail/api/v1/me/settings/calendar", json!({"timeScale": 20})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // Events and invitations: reminders and the length of a new event, as OWA's calendar options (`EnableReminders`,
    // `DefaultReminderTime` in the Calendar folder's configuration, `DefaultMeetingDuration`).
    let r = patch(&env, &alice, "/mail/api/v1/me/settings/calendar", json!({"remindersEnabled": false, "reminderSoundEnabled": false, "defaultReminderMinutes": 60, "defaultMeetingDuration": 45})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!((r.json()["remindersEnabled"].clone(), r.json()["defaultReminderMinutes"].clone(), r.json()["defaultMeetingDuration"].clone()), (json!(false), json!(60), json!(45)));
    let mine = ex_owa::shared_options::calendar_options(&env.state, &a).await;
    assert_eq!((mine["RemindersEnabled"].clone(), mine["DefaultReminderTime"].clone(), mine["DefaultMeetingDuration"].clone()), (json!(false), json!(60), json!(45)));
    for bad in [json!({"defaultReminderMinutes": -1}), json!({"defaultMeetingDuration": 0}), json!({"defaultMeetingDuration": 100000}), json!({"remindersEnabled": "yes"})] {
        assert_eq!(patch(&env, &alice, "/mail/api/v1/me/settings/calendar", bad).await.status, StatusCode::BAD_REQUEST);
    }

    let zones = get(&env, &alice, "/mail/api/v1/me/outlook/supportedTimeZones").await;
    assert!(zones["value"].as_array().unwrap().iter().any(|z| z["alias"] == "W. Europe Standard Time"));
    assert!(!get(&env, &alice, "/mail/api/v1/me/outlook/supportedLanguages").await["value"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn signature_compose_and_mark_as_read_are_owa_message_options() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let a = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let sig = get(&env, &alice, "/mail/api/v1/me/settings/signature").await;
    assert_eq!(sig, json!({"html": "", "autoAddOnNew": false, "autoAddOnReply": false}));

    let r = patch(&env, &alice, "/mail/api/v1/me/settings/signature", json!({"html": "<div>Alice <b>Example</b><script>alert(1)</script></div>", "autoAddOnNew": true})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let shown = r.json();
    assert_eq!(shown["autoAddOnNew"], true);
    assert_eq!(shown["autoAddOnReply"], false);
    let html = shown["html"].as_str().unwrap();
    assert!(html.contains("<b>Example</b>") && !html.contains("script"), "{html}");
    // Stored where Exchange keeps them: entries of the OWA.UserOptions dictionary (`MailboxMessageConfigurationSchema`).
    let opt = |k: &'static str| {
        let store = env.store.clone();
        async move { ex_ews::mailbox_option_entries(&store, a.id).await.unwrap().into_iter().find(|(n, _)| n == k).map(|(_, v)| v) }
    };
    assert!(opt("signaturehtml").await.unwrap()["values"][0].as_str().unwrap().contains("Alice <b>Example</b>"));
    assert_eq!(opt("autoaddsignature").await, Some(json!({"type": "Boolean", "values": ["true"]})));
    assert!(opt("signaturetext").await.unwrap()["values"][0].as_str().unwrap().contains("Alice Example"));
    assert!(env.store.get_config(a.id, "owa.message_options").await.unwrap().is_none());

    let r = patch(&env, &alice, "/mail/api/v1/me/settings/compose", json!({"fontName": "Arial", "fontSize": 4, "fontColor": "#1f1f1f"})).await;
    assert_eq!(r.json(), json!({"fontName": "Arial", "fontSize": 4, "fontColor": "#1F1F1F", "fontFlags": 0, "format": "html"}));
    let r = patch(&env, &alice, "/mail/api/v1/me/settings/messageHandling", json!({"markAsRead": "delayed", "markAsReadDelaySeconds": 10})).await;
    assert_eq!(r.json(), json!({"markAsRead": "delayed", "markAsReadDelaySeconds": 10, "readReceipts": "ask", "afterMoveOrDelete": "next"}));
    assert_eq!(opt("composefontname").await, Some(json!({"type": "String", "values": ["Arial"]})));
    assert_eq!(opt("composefontsize").await, Some(json!({"type": "Integer32", "values": ["4"]})));
    assert_eq!(opt("previewmarkasread").await, Some(json!({"type": "Integer32", "values": ["0"]})));
    assert_eq!(opt("markasreaddelaytime").await, Some(json!({"type": "Integer32", "values": ["10"]})));
    // The other entries stay.
    assert_eq!(opt("autoaddsignature").await, Some(json!({"type": "Boolean", "values": ["true"]})));

    // Bounds (Exchange's constraints).
    for (path, body) in [
        ("/mail/api/v1/me/settings/messageHandling", json!({"markAsReadDelaySeconds": 31})),
        ("/mail/api/v1/me/settings/messageHandling", json!({"markAsRead": "sometimes"})),
        ("/mail/api/v1/me/settings/compose", json!({"fontSize": 73})),
        ("/mail/api/v1/me/settings/compose", json!({"fontColor": "red"})),
        ("/mail/api/v1/me/settings/compose", json!({"fontName": "x".repeat(101)})),
        ("/mail/api/v1/me/settings/signature", json!({"html": "x".repeat(1_048_577)})),
        ("/mail/api/v1/me/settings/signature", json!({"autoAddOnNew": "yes"})),
        ("/mail/api/v1/me/settings/layout", json!({"readingPanePosition": "left"})),
        ("/mail/api/v1/me/settings/accessibility", json!({"keyboardShortcuts": "gmail"})),
        ("/mail/api/v1/me/settings/layout", json!({"density": "compact"})),
    ] {
        let r = patch(&env, &alice, path, body.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{path} {}: {}", body.to_string().chars().take(80).collect::<String>(), r.text());
    }
    let huge = format!("{{\"html\":\"{}\"}}", "x".repeat(9 << 20));
    assert_eq!(send(&env, Method::PATCH, "/mail/api/v1/me/settings/signature", &alice.write(), &huge).await.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn junk_layout_and_shortcuts_are_stored_where_owa_and_ews_read_them() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let a = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let r = patch(&env, &alice, "/mail/api/v1/me/settings/junkEmail", json!({
        "trustedSendersAndDomains": ["friend@example.net", "partner.example", "FRIEND@example.net"],
        "blockedSendersAndDomains": ["spam@bad.example"], "contactsTrusted": true,
    })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["trustedSendersAndDomains"], json!(["friend@example.net", "partner.example"]));
    assert_eq!(j["blockedSendersAndDomains"], json!(["spam@bad.example"]));
    assert_eq!((j["enabled"].as_bool(), j["contactsTrusted"].as_bool()), (Some(true), Some(true)));
    let c = env.store.get_config(a.id, "junk_email").await.unwrap().unwrap();
    assert_eq!(c["TrustedSendersAndDomains"], c["TrustedRecipientsAndDomains"]);
    assert_eq!(c["BlockedSendersAndDomains"], json!(["spam@bad.example"]));
    for bad in [json!({"blockedSendersAndDomains": ["not an address"]}), json!({"trustedSendersAndDomains": "x@y.example"})] {
        assert_eq!(patch(&env, &alice, "/mail/api/v1/me/settings/junkEmail", bad).await.status, StatusCode::BAD_REQUEST);
    }
    let many: Vec<String> = (0..1025).map(|i| format!("u{i}@example.net")).collect();
    let r = patch(&env, &alice, "/mail/api/v1/me/settings/junkEmail", json!({"trustedSendersAndDomains": many})).await;
    assert_eq!(r.json()["error"]["code"], "ErrorJunkListTooLong");

    assert_eq!(get(&env, &alice, "/mail/api/v1/me/settings/layout").await, json!({"readingPanePosition": "right", "focusedInbox": true}));
    let r = patch(&env, &alice, "/mail/api/v1/me/settings/layout", json!({"readingPanePosition": "bottom"})).await;
    assert_eq!(r.json(), json!({"readingPanePosition": "bottom", "focusedInbox": true}));
    let l = env.store.get_config(a.id, "owa.layout_options").await.unwrap().unwrap();
    assert_eq!(l["GlobalReadingPanePosition"], 2);

    assert_eq!(get(&env, &alice, "/mail/api/v1/me/settings/accessibility").await, json!({"keyboardShortcuts": "outlook", "preferAccessibleContent": false}));
    let r = patch(&env, &alice, "/mail/api/v1/me/settings/accessibility", json!({"keyboardShortcuts": "off"})).await;
    assert_eq!(r.json(), json!({"keyboardShortcuts": "off", "preferAccessibleContent": false}));
    assert_eq!(ex_ews::mailbox_option(&env.store, a.id, "KeyboardShortcutsMode").await.as_deref(), Some("1"));
}

/// The Compose, Message handling, Junk email and Accessibility pages of round 6: stored as `OWA.UserOptions` entries.
#[tokio::test]
async fn compose_format_after_delete_external_content_and_accessible_content() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let a = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let r = patch(&env, &alice, "/mail/api/v1/me/settings/compose", json!({"format": "plainText", "fontFlags": 5})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!((r.json()["format"].clone(), r.json()["fontFlags"].clone()), (json!("plainText"), json!(5)));
    let r = patch(&env, &alice, "/mail/api/v1/me/settings/messageHandling", json!({"afterMoveOrDelete": "returnToView"})).await;
    assert_eq!(r.json()["afterMoveOrDelete"], "returnToView");
    let entry = |k: &'static str| {
        let store = env.store.clone();
        async move { ex_ews::mailbox_option_entries(&store, a.id).await.unwrap().into_iter().find(|(n, _)| n == k).map(|(_, v)| v) }
    };
    assert_eq!(entry("composemarkup").await, Some(json!({"type": "Integer32", "values": ["1"]})));
    assert_eq!(entry("composefontflags").await, Some(json!({"type": "Integer32", "values": ["5"]})));
    assert_eq!(entry("nextselection").await, Some(json!({"type": "Integer32", "values": ["2"]})));

    assert_eq!(get(&env, &alice, "/mail/api/v1/me/settings/junkEmail").await["blockExternalContent"], true);
    let r = patch(&env, &alice, "/mail/api/v1/me/settings/junkEmail", json!({"blockExternalContent": false})).await;
    assert_eq!(r.json()["blockExternalContent"], false);
    assert_eq!(entry("blockexternalcontent").await, Some(json!({"type": "Boolean", "values": ["false"]})));

    let r = patch(&env, &alice, "/mail/api/v1/me/settings/accessibility", json!({"preferAccessibleContent": true})).await;
    assert_eq!(r.json()["preferAccessibleContent"], true);
    assert_eq!(entry("PreferAccessibleContent").await, Some(json!({"type": "Boolean", "values": ["true"]})));
    for (path, body) in [
        ("/mail/api/v1/me/settings/compose", json!({"fontFlags": 8})),
        ("/mail/api/v1/me/settings/compose", json!({"format": "rtf"})),
        ("/mail/api/v1/me/settings/messageHandling", json!({"afterMoveOrDelete": "up"})),
        ("/mail/api/v1/me/settings/junkEmail", json!({"blockExternalContent": "no"})),
    ] {
        assert_eq!(patch(&env, &alice, path, body).await.status, StatusCode::BAD_REQUEST, "{path}");
    }
}

#[tokio::test]
async fn inbox_rules_are_the_rules_ews_reports() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let a = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let junk = env.store.folder_by_role(a.id, FolderRole::JunkEmail).await.unwrap();
    let path = "/mail/api/v1/me/mailFolders/inbox/messageRules";
    assert_eq!(get(&env, &alice, path).await, json!({"value": []}));

    let r = send(&env, Method::POST, path, &alice.write(), &json!({
        "displayName": "From the boss",
        "conditions": {"fromAddresses": [{"emailAddress": {"name": "Boss", "address": "boss@example.net"}}], "subjectContains": ["report"]},
        "actions": {"moveToFolder": junk.id.to_string(), "markAsRead": true, "stopProcessingRules": true},
    }).to_string()).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let rule = r.json();
    let id = rule["id"].as_str().unwrap().to_owned();
    assert_eq!(rule["displayName"], "From the boss");
    assert_eq!(rule["sequence"], 1);
    assert_eq!(rule["isEnabled"], true);
    assert_eq!(rule["isReadOnly"], false);
    assert_eq!(rule["conditions"]["fromAddresses"][0]["emailAddress"]["address"], "boss@example.net");
    assert_eq!(rule["conditions"]["subjectContains"], json!(["report"]));
    assert_eq!(rule["actions"]["moveToFolder"], junk.id.to_string());
    assert_eq!(rule["actions"]["stopProcessingRules"], true);

    // EWS GetInboxRules returns the same rule.
    let x = ews(&env, "alice@example.com", &format!("<m:GetInboxRules {NS}><m:MailboxSmtpAddress>alice@example.com</m:MailboxSmtpAddress></m:GetInboxRules>")).await;
    assert!(x.contains("<t:DisplayName>From the boss</t:DisplayName>"), "{x}");
    assert!(x.contains("boss@example.net") && x.contains("<t:MoveToFolder>"), "{x}");

    // A second rule goes last; edits keep what the request leaves out.
    let r = send(&env, Method::POST, path, &alice.write(), &json!({"displayName": "Flag", "isEnabled": false, "conditions": {"importance": "high"}, "actions": {"markImportance": "low"}}).to_string()).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["sequence"], 2);
    assert_eq!(r.json()["isEnabled"], false);
    let r = patch(&env, &alice, &format!("{path}/{id}"), json!({"displayName": "Boss mail", "isEnabled": false})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let edited = r.json();
    assert_eq!((edited["displayName"].as_str(), edited["isEnabled"].as_bool()), (Some("Boss mail"), Some(false)));
    assert_eq!(edited["conditions"], rule["conditions"]);
    assert_eq!(edited["actions"], rule["actions"]);
    let r = patch(&env, &alice, &format!("{path}/{id}"), json!({"actions": {"delete": true}})).await;
    // EWS reports Delete with StopProcessingRules (a move to Deleted Items ends the rule run).
    assert_eq!(r.json()["actions"], json!({"delete": true, "stopProcessingRules": true}));
    let list = get(&env, &alice, path).await;
    assert_eq!(list["value"].as_array().unwrap().len(), 2);

    // Checks: no actions (EWS's MissingAction), a folder that is not here, unknown members, too long a name, moving.
    for (method, url, body) in [
        (Method::POST, path.to_owned(), json!({"displayName": "None", "conditions": {"sentToMe": true}})),
        (Method::POST, path.to_owned(), json!({"displayName": "X", "actions": {"moveToFolder": "999999"}})),
        (Method::POST, path.to_owned(), json!({"displayName": "X", "actions": {"sendSms": true}})),
        (Method::POST, path.to_owned(), json!({"actions": {"delete": true}})),
        (Method::POST, path.to_owned(), json!({"displayName": "x".repeat(257), "actions": {"delete": true}})),
        (Method::PATCH, format!("{path}/{id}"), json!({"sequence": 2})),
    ] {
        let r = send(&env, method, &url, &alice.write(), &body.to_string()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}: {}", r.text());
    }

    let r = send(&env, Method::DELETE, &format!("{path}/{id}"), &alice.write(), "").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(send(&env, Method::GET, &format!("{path}/{id}"), &alice.get(), "").await.status, StatusCode::NOT_FOUND);
    let x = ews(&env, "alice@example.com", &format!("<m:GetInboxRules {NS}><m:MailboxSmtpAddress>alice@example.com</m:MailboxSmtpAddress></m:GetInboxRules>")).await;
    assert!(!x.contains("Boss mail") && x.contains("<t:DisplayName>Flag</t:DisplayName>"), "{x}");
}

#[tokio::test]
async fn a_rule_ews_cannot_express_is_read_only() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    // A rule made through EWS with a condition this shape has no member for (a date range).
    let x = ews(&env, "alice@example.com", &format!("<m:UpdateInboxRules {NS}><m:Operations><t:CreateRuleOperation><t:Rule><t:DisplayName>Old mail</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled><t:Conditions><t:WithinDateRange><t:StartDateTime>2020-01-01T00:00:00Z</t:StartDateTime></t:WithinDateRange></t:Conditions><t:Actions><t:MarkAsRead>true</t:MarkAsRead></t:Actions></t:Rule></t:CreateRuleOperation></m:Operations></m:UpdateInboxRules>")).await;
    assert!(x.contains("NoError"), "{x}");
    let path = "/mail/api/v1/me/mailFolders/inbox/messageRules";
    let list = get(&env, &alice, path).await;
    let rule = &list["value"][0];
    assert_eq!(rule["isReadOnly"], true, "{rule}");
    let id = rule["id"].as_str().unwrap();
    let r = patch(&env, &alice, &format!("{path}/{id}"), json!({"displayName": "Renamed"})).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    let r = patch(&env, &alice, &format!("{path}/{id}"), json!({"isEnabled": false})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["isEnabled"], false);
    assert_eq!(r.json()["displayName"], "Old mail");
}

#[tokio::test]
async fn settings_are_per_account_signed_in_and_csrf_protected() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    let path = "/mail/api/v1/me/mailFolders/inbox/messageRules";
    let r = send(&env, Method::POST, path, &alice.write(), &json!({"displayName": "Alice's", "actions": {"markAsRead": true}}).to_string()).await;
    let id = r.json()["id"].as_str().unwrap().to_owned();

    // Bob cannot see, change or delete Alice's rule, nor point his rule at her folders.
    assert_eq!(get(&env, &bob, path).await, json!({"value": []}));
    assert_eq!(send(&env, Method::GET, &format!("{path}/{id}"), &bob.get(), "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(patch(&env, &bob, &format!("{path}/{id}"), json!({"isEnabled": false})).await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&env, Method::DELETE, &format!("{path}/{id}"), &bob.write(), "").await.status, StatusCode::NOT_FOUND);
    let a = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let alice_inbox = env.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let r = send(&env, Method::POST, path, &bob.write(), &json!({"displayName": "Steal", "actions": {"copyToFolder": alice_inbox.id.to_string()}}).to_string()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"]["code"], "ErrorInvalidFolder");
    assert_eq!(get(&env, &alice, path).await["value"][0]["isEnabled"], true);

    // Bob's settings change only Bob's mailbox.
    patch(&env, &bob, "/mail/api/v1/me/settings/signature", json!({"html": "Bob"})).await;
    assert_eq!(get(&env, &alice, "/mail/api/v1/me/settings/signature").await["html"], "");

    // Writes need the CSRF token; everything needs a session.
    for (method, url) in [
        (Method::PATCH, "/mail/api/v1/me/mailboxSettings"),
        (Method::PATCH, "/mail/api/v1/me/settings/signature"),
        (Method::POST, path),
        (Method::DELETE, &format!("{path}/{id}") as &str),
    ] {
        let r = send(&env, method.clone(), url, &alice.get(), "{}").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{method} {url}");
        let r = send(&env, method.clone(), url, &[], "{}").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{method} {url}");
    }
    assert_eq!(send(&env, Method::GET, "/mail/api/v1/me/mailboxSettings", &[], "").await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(get(&env, &alice, path).await["value"].as_array().unwrap().len(), 1);
    // Unknown pages and methods.
    assert_eq!(send(&env, Method::GET, "/mail/api/v1/me/settings/nothing", &alice.get(), "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&env, Method::DELETE, "/mail/api/v1/me/mailboxSettings", &alice.write(), "").await.status, StatusCode::METHOD_NOT_ALLOWED);
}

/// What the Settings dialog saves is what EWS reads: the working hours through `GetUserAvailability` and the `WorkHours`
/// configuration, the mail options through the `OWA.UserOptions` configuration; and what EWS writes shows here.
#[tokio::test]
async fn working_hours_and_mail_options_set_here_are_what_ews_reads() {
    use base64::Engine;
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let hours = json!({"daysOfWeek": ["monday", "friday"], "startTime": "10:00:00.0000000", "endTime": "16:00:00.0000000", "timeZone": {"name": "Tokyo Standard Time"}});
    let r = patch(&env, &alice, "/mail/api/v1/me/mailboxSettings", json!({"workingHours": hours})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let avail = format!(
        r#"<m:GetUserAvailabilityRequest {NS}><t:TimeZone><t:Bias>0</t:Bias><t:StandardTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>0</t:DayOrder><t:Month>0</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime><t:DaylightTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>0</t:DayOrder><t:Month>0</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime></t:TimeZone><m:MailboxDataArray><t:MailboxData><t:Email><t:Address>alice@example.com</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType></t:MailboxData></m:MailboxDataArray><t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>2030-05-01T00:00:00</t:StartTime><t:EndTime>2030-05-02T00:00:00</t:EndTime></t:TimeWindow><t:MergedFreeBusyIntervalInMinutes>60</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>FreeBusyMerged</t:RequestedView></t:FreeBusyViewOptions></m:GetUserAvailabilityRequest>"#
    );
    let x = ews(&env, "alice@example.com", &avail).await;
    assert!(x.contains("<t:DayOfWeek>Monday Friday</t:DayOfWeek>") && x.contains("<t:StartTimeInMinutes>600</t:StartTimeInMinutes>") && x.contains("<t:EndTimeInMinutes>960</t:EndTimeInMinutes>"), "{x}");
    let x = ews(&env, "alice@example.com", &format!("<m:GetUserConfiguration {NS}><m:UserConfigurationName Name=\"WorkHours\"><t:DistinguishedFolderId Id=\"calendar\"/></m:UserConfigurationName><m:UserConfigurationProperties>XmlData</m:UserConfigurationProperties></m:GetUserConfiguration>")).await;
    let b64 = x.split("<t:XmlData>").nth(1).and_then(|r| r.split("</t:XmlData>").next()).unwrap();
    let doc = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b64).unwrap()).unwrap();
    assert!(doc.contains("<Name>Tokyo Standard Time</Name>") && doc.contains("<Start>10:00:00</Start>"), "{doc}");

    patch(&env, &alice, "/mail/api/v1/me/settings/compose", json!({"fontName": "Georgia", "fontSize": 5})).await;
    patch(&env, &alice, "/mail/api/v1/me/settings/signature", json!({"html": "<div>Regards</div>", "autoAddOnReply": true})).await;
    let x = ews(&env, "alice@example.com", &format!("<m:GetUserConfiguration {NS}><m:UserConfigurationName Name=\"OWA.UserOptions\"><t:DistinguishedFolderId Id=\"root\"/></m:UserConfigurationName><m:UserConfigurationProperties>Dictionary</m:UserConfigurationProperties></m:GetUserConfiguration>")).await;
    for (k, ty, v) in [("composefontname", "String", "Georgia"), ("composefontsize", "Integer32", "5"), ("autoaddsignatureonreply", "Boolean", "true")] {
        let e = format!("<t:Value>{k}</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>{ty}</t:Type><t:Value>{v}</t:Value>");
        assert!(x.contains(&e), "{k}: {x}");
    }
    assert!(x.contains("<t:Value>signaturehtml</t:Value>") && x.contains("Regards"), "{x}");

    // EWS changes an entry (as Outlook or OWA would): the page shows it.
    let x = ews(&env, "alice@example.com", &format!("<m:UpdateUserConfiguration {NS}><m:UserConfiguration><t:UserConfigurationName Name=\"OWA.UserOptions\"><t:DistinguishedFolderId Id=\"root\"/></t:UserConfigurationName><t:Dictionary><t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>composefontname</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>String</t:Type><t:Value>Verdana</t:Value></t:DictionaryValue></t:DictionaryEntry></t:Dictionary></m:UserConfiguration></m:UpdateUserConfiguration>")).await;
    assert!(x.contains("NoError"), "{x}");
    assert_eq!(get(&env, &alice, "/mail/api/v1/me/settings/compose").await["fontName"], "Verdana");
}

/// Settings > Mail > Retention policies: the tags GetUserRetentionPolicyTags lists, read-only.
#[tokio::test]
async fn retention_policies_list_the_mailbox_tags() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    assert_eq!(get(&env, &alice, "/mail/api/v1/me/settings/retentionPolicies").await["value"], json!([]));
    let acct = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let pols = ex_directory::retention::load_policies(&env.store).await.unwrap();
    env.store.set_attr(acct.id, ex_directory::retention::POLICY_ATTR, &pols[0].guid, ex_store::Source::Local).await.unwrap();
    ex_directory::mrm::run_mailbox(&env.store, acct.id, chrono::Utc::now()).await.unwrap();
    let v = get(&env, &alice, "/mail/api/v1/me/settings/retentionPolicies").await;
    let tags = v["value"].as_array().unwrap();
    let week = tags.iter().find(|t| t["name"] == "1 Week Delete").unwrap_or_else(|| panic!("{v}"));
    assert_eq!(week["retentionDays"], 7);
    assert!(week["id"].as_str().is_some() && week["type"].as_str().is_some());
    let r = patch(&env, &alice, "/mail/api/v1/me/settings/retentionPolicies", json!({})).await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
}
