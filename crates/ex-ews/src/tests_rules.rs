//! GetInboxRules / UpdateInboxRules over the rule table, and a rule written through EWS running at SMTP delivery.

use crate::tests::{all, call, call_as, env, first, folder_id};
use base64::Engine;
use ex_rules::rule::state;
use ex_store::{FolderRole, NewMessage, RuleRow};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// The EWS `RuleId` of a store rule: `RuleId.ToBase64String` is `BitConverter.GetBytes(storeRuleId)`.
fn rule_id_of(id: i64) -> String {
    base64::engine::general_purpose::STANDARD.encode(id.to_le_bytes())
}

async fn alice_inbox(e: &crate::tests::Env) -> (i64, i64) {
    let a = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let f = e.state.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    (a.id, f.id)
}

fn update(ops: &str) -> String {
    format!("<m:UpdateInboxRules><m:Operations>{ops}</m:Operations></m:UpdateInboxRules>")
}

async fn smtp_deliver(addr: std::net::SocketAddr, subject: &str) {
    let s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let (r, mut w) = s.into_split();
    let mut r = BufReader::new(r);
    let mut line = String::new();
    for cmd in [
        None,
        Some("EHLO t".to_owned()),
        Some("MAIL FROM:<x@elsewhere.test>".to_owned()),
        Some("RCPT TO:<alice@example.test>".to_owned()),
        Some("DATA".to_owned()),
        Some(format!("From: x@elsewhere.test\r\nTo: alice@example.test\r\nSubject: {subject}\r\nMessage-ID: <{subject}@x>\r\n\r\nbody\r\n.")),
        Some("QUIT".to_owned()),
    ] {
        if let Some(c) = cmd {
            w.write_all(format!("{c}\r\n").as_bytes()).await.unwrap();
        }
        loop {
            line.clear();
            assert!(r.read_line(&mut line).await.unwrap() > 0);
            if line.as_bytes().get(3) != Some(&b'-') {
                break;
            }
        }
    }
}

#[tokio::test]
async fn update_inbox_rules_then_delivery_and_get_back() {
    let e = env().await;
    let junk = folder_id(&e, "junkemail").await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(ex_smtp::serve(l, e.state.clone(), ex_smtp::Mode::Relay));

    let create = format!(
        r#"<m:UpdateInboxRules><m:Operations>
<t:CreateRuleOperation><t:Rule><t:DisplayName>sort</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled>
<t:Conditions><t:ContainsSubjectStrings><t:String>invoice</t:String></t:ContainsSubjectStrings></t:Conditions>
<t:Actions><t:MoveToFolder><t:FolderId Id="{junk}"/></t:MoveToFolder><t:MarkAsRead>true</t:MarkAsRead><t:StopProcessingRules>true</t:StopProcessingRules></t:Actions></t:Rule></t:CreateRuleOperation>
</m:Operations></m:UpdateInboxRules>"#
    );
    let (d, text) = call(&e, &create).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");

    let (d, text) = call(&e, "<m:GetInboxRules/>").await;
    assert_eq!(first(&d, "DisplayName").trimmed(), "sort", "{text}");
    assert_eq!(first(&d, "Priority").trimmed(), "1");
    assert!(all(&d, "IsNotSupported").is_empty(), "{text}");
    assert_eq!(first(&d, "String").trimmed(), "invoice");
    assert!(all(&d, "MarkAsRead").len() == 1 && all(&d, "StopProcessingRules").len() == 1, "{text}");

    smtp_deliver(addr, "invoice 42").await;
    smtp_deliver(addr, "hello").await;
    let st = &e.state.store;
    let alice = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    let junk_f = st.folder_by_role(alice.id, FolderRole::JunkEmail).await.unwrap();
    let inbox = st.folder_by_role(alice.id, FolderRole::Inbox).await.unwrap();
    let moved = st.items(alice.id, junk_f.id).await.unwrap();
    assert_eq!(moved.len(), 1);
    assert_eq!(st.items(alice.id, inbox.id).await.unwrap().len(), 1);

    // Validation errors come back as ErrorInboxRulesValidationError with the operation index.
    let bad = create.replace("<t:Priority>1</t:Priority>", "<t:Priority>0</t:Priority>");
    let (d, text) = call(&e, &bad).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "ErrorInboxRulesValidationError", "{text}");
    assert_eq!(first(&d, "OperationIndex").trimmed(), "0");

    // Delete.
    let id = first(&call(&e, "<m:GetInboxRules/>").await.0, "RuleId").trimmed().to_owned();
    let del = format!("<m:UpdateInboxRules><m:Operations><t:DeleteRuleOperation><t:RuleId>{id}</t:RuleId></t:DeleteRuleOperation></m:Operations></m:UpdateInboxRules>");
    let (d, text) = call(&e, &del).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
    assert!(all(&call(&e, "<m:GetInboxRules/>").await.0, "Rule").is_empty());
}

/// Every condition and action the two operations model goes through `CreateRuleOperation`, comes back from
/// `GetInboxRules` in the `RuleType` shape, and `SetRuleOperation`/`DeleteRuleOperation` change it.
#[tokio::test]
async fn create_set_delete_round_trip() {
    let e = env().await;
    let junk = folder_id(&e, "junkemail").await;
    let create = |name: &str, priority: i32, subject: &str| {
        update(&format!(
            r#"<t:CreateRuleOperation><t:Rule><t:DisplayName>{name}</t:DisplayName><t:Priority>{priority}</t:Priority><t:IsEnabled>true</t:IsEnabled>
<t:Conditions><t:Categories><t:String>Red</t:String><t:String>Blue</t:String></t:Categories>
<t:ContainsSubjectStrings><t:String>{subject}</t:String></t:ContainsSubjectStrings>
<t:HasAttachments>true</t:HasAttachments>
<t:FromAddresses><t:Address><t:Name>Carol</t:Name><t:EmailAddress>carol@remote.test</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></t:Address></t:FromAddresses></t:Conditions>
<t:Exceptions><t:SentToMe>true</t:SentToMe></t:Exceptions>
<t:Actions><t:MoveToFolder><t:FolderId Id="{junk}"/></t:MoveToFolder><t:MarkAsRead>true</t:MarkAsRead>
<t:MarkImportance>High</t:MarkImportance><t:AssignCategories><t:String>Red</t:String><t:String>Blue</t:String></t:AssignCategories>
<t:ForwardToRecipients><t:Address><t:Name>bob@example.test</t:Name><t:EmailAddress>bob@example.test</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></t:Address></t:ForwardToRecipients>
<t:StopProcessingRules>true</t:StopProcessingRules></t:Actions></t:Rule></t:CreateRuleOperation>"#
        ))
    };
    let (d, text) = call(&e, &create("rule one", 1, "invoice")).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
    let (d, text) = call(&e, &create("rule two", 2, "ignored")).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");

    let (g, text) = call(&e, "<m:GetInboxRules/>").await;
    let rules = all(&g, "Rule");
    assert_eq!(rules.len(), 2, "{text}");
    assert_eq!(first(rules[0], "DisplayName").trimmed(), "rule one");
    assert_eq!(first(rules[0], "Priority").trimmed(), "1");
    assert_eq!(first(rules[0], "IsEnabled").trimmed(), "true");
    let id = first(rules[0], "RuleId").trimmed().to_owned();
    // The RuleId is the store rule's id, little-endian like RuleId.ToByteArray.
    let (aid, inbox) = alice_inbox(&e).await;
    let rows = e.state.store.rules(aid, inbox).await.unwrap();
    let one = rows.iter().find(|r| r.name == "rule one").unwrap();
    assert_eq!(id, rule_id_of(one.id), "{text}");
    assert_eq!(one.sequence, 10);
    // Conditions, exceptions and actions keep their element shapes.
    let cond_cats: Vec<&str> = all(first(rules[0], "Categories"), "String").iter().map(|n| n.trimmed()).collect();
    assert_eq!(cond_cats, ["Red", "Blue"]);
    assert_eq!(first(rules[0], "ContainsSubjectStrings").t_text("String"), Some("invoice"));
    assert_eq!(first(rules[0], "HasAttachments").trimmed(), "true");
    assert_eq!(first(rules[0], "EmailAddress").trimmed(), "carol@remote.test");
    assert_eq!(first(rules[0], "SentToMe").trimmed(), "true");
    assert_eq!(first(rules[0], "MoveToFolder").t("FolderId").and_then(|f| f.attr("Id")), Some(junk.as_str()));
    assert_eq!(first(rules[0], "MarkImportance").trimmed(), "High");
    let cats: Vec<&str> = all(first(rules[0], "AssignCategories"), "String").iter().map(|n| n.trimmed()).collect();
    assert_eq!(cats, ["Red", "Blue"]);
    assert_eq!(first(rules[0], "ForwardToRecipients").t("Address").and_then(|a| a.t_text("EmailAddress")), Some("bob@example.test"));
    assert_eq!(first(rules[0], "StopProcessingRules").trimmed(), "true");
    assert_eq!(first(rules[1], "DisplayName").trimmed(), "rule two");
    assert_eq!(first(rules[1], "Priority").trimmed(), "2");

    // Move rule one behind rule two and change everything a supported rule allows.
    let set = update(&format!(
        r#"<t:SetRuleOperation><t:Rule><t:RuleId>{id}</t:RuleId><t:DisplayName>renamed</t:DisplayName><t:Priority>3</t:Priority><t:IsEnabled>false</t:IsEnabled><t:IsInError>true</t:IsInError>
<t:Conditions><t:ContainsBodyStrings><t:String>changed</t:String></t:ContainsBodyStrings></t:Conditions>
<t:Actions><t:MarkAsRead>true</t:MarkAsRead></t:Actions></t:Rule></t:SetRuleOperation>"#
    ));
    let (d, text) = call(&e, &set).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
    let (g, text) = call(&e, "<m:GetInboxRules/>").await;
    let rules = all(&g, "Rule");
    assert_eq!(rules.len(), 2, "{text}");
    // Priorities are the list positions: the unchanged rule two is first, the moved rule one second.
    assert_eq!(first(rules[0], "DisplayName").trimmed(), "rule two");
    assert_eq!(first(rules[1], "DisplayName").trimmed(), "renamed");
    assert_eq!(first(rules[1], "Priority").trimmed(), "2");
    assert_eq!(first(rules[1], "IsEnabled").trimmed(), "false");
    assert_eq!(first(rules[1], "IsInError").trimmed(), "true");
    assert_eq!(first(rules[1], "ContainsBodyStrings").t_text("String"), Some("changed"));
    assert!(all(first(rules[1], "Actions"), "StopProcessingRules").is_empty(), "the old actions are replaced: {text}");

    // Delete the first rule by the id GetInboxRules handed out.
    let id = first(rules[0], "RuleId").trimmed().to_owned();
    let (d, text) = call(&e, &update(&format!("<t:DeleteRuleOperation><t:RuleId>{id}</t:RuleId></t:DeleteRuleOperation>"))).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
    let (g, text) = call(&e, "<m:GetInboxRules/>").await;
    assert_eq!(all(&g, "Rule").len(), 1, "{text}");
    assert_eq!(first(&g, "DisplayName").trimmed(), "renamed");
}

/// `RuleValidationError` codes, fields and texts of `RuleOperationParser`.
#[tokio::test]
async fn rule_validation_errors() {
    let e = env().await;
    let rule = |body: &str| update(&format!("<t:CreateRuleOperation><t:Rule>{body}</t:Rule></t:CreateRuleOperation>"));

    // Empty display name.
    let (d, text) = call(&e, &rule("<t:DisplayName></t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled><t:Actions><t:MarkAsRead>true</t:MarkAsRead></t:Actions>")).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "ErrorInboxRulesValidationError", "{text}");
    assert_eq!(first(&d, "FieldURI").trimmed(), "DisplayName");
    assert_eq!(first(&d, "ErrorCode").trimmed(), "EmptyValueFound");
    assert_eq!(first(&d, "ErrorMessage").trimmed(), "The value must not be empty.");

    // A create operation may not carry a rule id.
    let (d, text) = call(&e, &rule("<t:RuleId>AAAA</t:RuleId><t:DisplayName>r</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled><t:Actions><t:MarkAsRead>true</t:MarkAsRead></t:Actions>")).await;
    assert_eq!(first(&d, "ErrorCode").trimmed(), "CreateWithRuleId", "{text}");
    assert_eq!(first(&d, "FieldURI").trimmed(), "RuleId");
    assert_eq!(first(&d, "ErrorMessage").trimmed(), "The create rule operation shouldn't have the rule ID set in the request.");

    // Priority zero and a missing action.
    let (d, text) = call(&e, &rule("<t:DisplayName>r</t:DisplayName><t:Priority>0</t:Priority><t:IsEnabled>true</t:IsEnabled>")).await;
    let codes: Vec<&str> = all(&d, "ErrorCode").iter().map(|n| n.trimmed()).collect();
    assert_eq!(codes, ["InvalidValue", "MissingAction"], "{text}");
    assert_eq!(first(&d, "ErrorMessage").trimmed(), "The value isn't valid.");
    assert_eq!(first(&d, "FieldValue").trimmed(), "0");

    // Two operations of one request may not share a priority; nothing is saved when an operation fails.
    let two = update(concat!(
        "<t:CreateRuleOperation><t:Rule><t:DisplayName>a</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled><t:Actions><t:MarkAsRead>true</t:MarkAsRead></t:Actions></t:Rule></t:CreateRuleOperation>",
        "<t:CreateRuleOperation><t:Rule><t:DisplayName>b</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled><t:Actions><t:MarkAsRead>true</t:MarkAsRead></t:Actions></t:Rule></t:CreateRuleOperation>"
    ));
    let (d, text) = call(&e, &two).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "ErrorInboxRulesValidationError", "{text}");
    assert_eq!(first(&d, "OperationIndex").trimmed(), "1");
    assert_eq!(first(&d, "ErrorCode").trimmed(), "DuplicatedPriority");
    assert!(all(&call(&e, "<m:GetInboxRules/>").await.0, "Rule").is_empty(), "no rule is saved when an operation fails");

    // String lengths: a predicate string must be shorter than 255, an item class shorter than 128.
    let long = "x".repeat(255);
    let (d, text) = call(&e, &rule(&format!("<t:DisplayName>r</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled><t:Conditions><t:ContainsSubjectStrings><t:String>{long}</t:String></t:ContainsSubjectStrings></t:Conditions><t:Actions><t:MarkAsRead>true</t:MarkAsRead></t:Actions>"))).await;
    assert_eq!(first(&d, "ErrorCode").trimmed(), "StringValueTooBig", "{text}");
    assert_eq!(first(&d, "ErrorMessage").trimmed(), "The string is too long. The maximum allowed length is 255 characters.");
    assert_eq!(first(&d, "FieldURI").trimmed(), "Condition:ContainsSubjectStrings");
    let long = "x".repeat(128);
    let (d, text) = call(&e, &rule(&format!("<t:DisplayName>r</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled><t:Conditions><t:ItemClasses><t:String>{long}</t:String></t:ItemClasses></t:Conditions><t:Actions><t:MarkAsRead>true</t:MarkAsRead></t:Actions>"))).await;
    assert_eq!(first(&d, "ErrorMessage").trimmed(), "The string is too long. The maximum allowed length is 128 characters.", "{text}");

    // An invalid size range reports both bounds.
    let (d, text) = call(&e, &rule("<t:DisplayName>r</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled><t:Conditions><t:WithinSizeRange><t:MinimumSize>10</t:MinimumSize><t:MaximumSize>5</t:MaximumSize></t:WithinSizeRange></t:Conditions><t:Actions><t:MarkAsRead>true</t:MarkAsRead></t:Actions>")).await;
    assert_eq!(first(&d, "ErrorCode").trimmed(), "InvalidSizeRange", "{text}");
    assert_eq!(first(&d, "ErrorMessage").trimmed(), "The size range is invalid. The minimum size 10 is greater than the maximum size 5.");

    // Bad rule ids: not eight bytes -> InvalidValue, eight bytes without a rule -> RuleNotFound.
    let (d, text) = call(&e, &update("<t:DeleteRuleOperation><t:RuleId>AAAA</t:RuleId></t:DeleteRuleOperation>")).await;
    assert_eq!(first(&d, "ErrorCode").trimmed(), "InvalidValue", "{text}");
    let unknown = rule_id_of(999_999);
    let (d, text) = call(&e, &update(&format!("<t:DeleteRuleOperation><t:RuleId>{unknown}</t:RuleId></t:DeleteRuleOperation>"))).await;
    assert_eq!(first(&d, "ErrorCode").trimmed(), "RuleNotFound", "{text}");
}

/// `MailboxSmtpAddress`: the caller may name only its own mailbox; a malformed or unknown address is
/// `ErrorNonExistentMailbox`, another user's mailbox `ErrorAccessDenied` (`InboxRulesCommandBase.ValidateRequest`).
#[tokio::test]
async fn mailbox_smtp_address_is_the_callers_own() {
    let e = env().await;
    let get = |addr: &str| format!("<m:GetInboxRules><m:MailboxSmtpAddress>{addr}</m:MailboxSmtpAddress></m:GetInboxRules>");
    let (d, text) = call(&e, &get("bob@example.test")).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "ErrorAccessDenied", "{text}");
    for bad in ["nobody@example.test", "not-an-address"] {
        let (d, text) = call(&e, &get(bad)).await;
        assert_eq!(first(&d, "ResponseCode").trimmed(), "ErrorNonExistentMailbox", "{bad}: {text}");
    }
    let (_, text, d) = call_as(&e, "bob@example.test", &get("bob@example.test")).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
    // Case-insensitive match of the caller's own address.
    let (d, text) = call(&e, &get("ALICE@example.test")).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
}

/// A rule whose condition EWS cannot express is `IsNotSupported`; only its priority may be changed, with the name,
/// enabled flag and content exactly as stored (`RuleOperationParser.ParseRule`, IsNotSupported branch).
#[tokio::test]
async fn unsupported_rule_can_only_be_repriced() {
    let e = env().await;
    let (aid, inbox) = alice_inbox(&e).await;
    let row = RuleRow {
        folder_id: inbox,
        sequence: 10,
        state: state::ENABLED,
        provider: "RuleOrganizer".into(),
        name: "loose".into(),
        // Not a restriction: every read of this rule reports it as not supported.
        condition: Some(vec![0xFF]),
        actions: None,
        ..Default::default()
    };
    let id = e.state.store.apply_rules(aid, inbox, false, &[row], &[]).await.unwrap()[0];

    let (g, text) = call(&e, "<m:GetInboxRules/>").await;
    assert_eq!(first(&g, "IsNotSupported").trimmed(), "true", "{text}");
    assert_eq!(first(&g, "IsEnabled").trimmed(), "true");
    let id_text = first(&g, "RuleId").trimmed().to_owned();
    assert_eq!(id_text, rule_id_of(id));

    let set = |extra: &str| update(&format!("<t:SetRuleOperation><t:Rule><t:RuleId>{id_text}</t:RuleId><t:DisplayName>loose</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled>{extra}</t:Rule></t:SetRuleOperation>"));
    // Any predicate or action, a different name and a changed enabled flag are all UnsupportedRule.
    let (d, text) = call(&e, &set("<t:Conditions><t:HasAttachments>true</t:HasAttachments></t:Conditions>")).await;
    assert_eq!(first(&d, "ErrorCode").trimmed(), "UnsupportedRule", "{text}");
    assert_eq!(first(&d, "FieldURI").trimmed(), "Conditions");
    assert_eq!(first(&d, "ErrorMessage").trimmed(), "The operation on this unsupported rule is not allowed.");
    let (d, text) = call(&e, &update(&format!("<t:SetRuleOperation><t:Rule><t:RuleId>{id_text}</t:RuleId><t:DisplayName>other</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>false</t:IsEnabled></t:Rule></t:SetRuleOperation>"))).await;
    let fields: Vec<&str> = all(&d, "FieldURI").iter().map(|n| n.trimmed()).collect();
    assert!(fields.contains(&"DisplayName") && fields.contains(&"IsEnabled"), "{text}");

    // The untouched rule (no predicates, same name and flag) is accepted.
    let (d, text) = call(&e, &set("")).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
}

/// The legacy Outlook rule blob (`IPM.RuleOrganizer` associated message): reported by GetInboxRules, gates updates
/// until `RemoveOutlookRuleBlob` is set, and is hard-deleted by the update.
#[tokio::test]
async fn outlook_rule_blob_gates_updates_and_is_removed() {
    let e = env().await;
    let (aid, inbox) = alice_inbox(&e).await;
    e.state.store.create_message(aid, inbox, NewMessage { item_class: "IPM.RuleOrganizer".into(), associated: true, ..Default::default() }).await.unwrap();
    let (g, text) = call(&e, "<m:GetInboxRules/>").await;
    assert_eq!(first(&g, "OutlookRuleBlobExists").trimmed(), "true", "{text}");

    let ops = "<t:CreateRuleOperation><t:Rule><t:DisplayName>r</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled><t:Actions><t:MarkAsRead>true</t:MarkAsRead></t:Actions></t:Rule></t:CreateRuleOperation>";
    let (d, text) = call(&e, &update(ops)).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "ErrorOutlookRuleBlobExists", "{text}");
    assert_eq!(first(&d, "MessageText").trimmed(), "The Windows Outlook rule blob exists, rules cannot be updated without removing the blob first.");
    assert!(all(&call(&e, "<m:GetInboxRules/>").await.0, "Rule").is_empty(), "the blob stops the update");

    let remove = format!("<m:UpdateInboxRules><m:RemoveOutlookRuleBlob>true</m:RemoveOutlookRuleBlob><m:Operations>{ops}</m:Operations></m:UpdateInboxRules>");
    let (d, text) = call(&e, &remove).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
    let (g, text) = call(&e, "<m:GetInboxRules/>").await;
    assert_eq!(first(&g, "OutlookRuleBlobExists").trimmed(), "false", "{text}");
    assert_eq!(all(&g, "Rule").len(), 1, "{text}");
    assert!(e.state.store.items_filtered(aid, inbox, Some(true)).await.unwrap().is_empty(), "the blob message is hard-deleted");
}

/// FlaggedForAction, the `Is*` message types, recipient strings and the date range: written by `CreateRuleOperation`, read back
/// by `GetInboxRules` in schema order, as exceptions too, and rejected with the `RuleValidationError` codes of
/// `RuleOperationParser`.
#[tokio::test]
async fn flag_type_recipient_and_date_predicates_round_trip() {
    let e = env().await;
    let junk = folder_id(&e, "junkemail").await;
    let rule = |name: &str, conds: &str, excs: &str| {
        format!(
            r#"<m:UpdateInboxRules><m:Operations><t:CreateRuleOperation><t:Rule><t:DisplayName>{name}</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled>
<t:Conditions>{conds}</t:Conditions><t:Exceptions>{excs}</t:Exceptions><t:Actions><t:MoveToFolder><t:FolderId Id="{junk}"/></t:MoveToFolder></t:Actions></t:Rule></t:CreateRuleOperation></m:Operations></m:UpdateInboxRules>"#
        )
    };
    let conds = "<t:ContainsRecipientStrings><t:String>boss@x</t:String></t:ContainsRecipientStrings><t:FlaggedForAction>ReplyToAll</t:FlaggedForAction><t:IsMeetingRequest>true</t:IsMeetingRequest>\
                 <t:IsVoicemail>true</t:IsVoicemail><t:IsAutomaticForward>true</t:IsAutomaticForward><t:IsNDR>true</t:IsNDR><t:IsEncrypted>true</t:IsEncrypted>\
                 <t:WithinDateRange><t:StartDateTime>2030-01-01T10:00:00Z</t:StartDateTime><t:EndDateTime>2031-02-03T04:05:06Z</t:EndDateTime></t:WithinDateRange>";
    let excs = "<t:FlaggedForAction>Any</t:FlaggedForAction><t:IsAutomaticReply>true</t:IsAutomaticReply><t:IsSigned>true</t:IsSigned><t:IsReadReceipt>true</t:IsReadReceipt>\
                <t:WithinDateRange><t:EndDateTime>2020-05-06T00:00:00Z</t:EndDateTime></t:WithinDateRange>";
    let (d, text) = call(&e, &rule("p", conds, excs)).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
    let (d, text) = call(&e, "<m:GetInboxRules/>").await;
    assert!(all(&d, "IsNotSupported").is_empty(), "{text}");
    for want in [
        "<t:ContainsRecipientStrings><t:String>BOSS@X</t:String></t:ContainsRecipientStrings><t:FlaggedForAction>ReplyToAll</t:FlaggedForAction>",
        "<t:IsAutomaticForward>true</t:IsAutomaticForward>",
        "<t:IsEncrypted>true</t:IsEncrypted><t:IsMeetingRequest>true</t:IsMeetingRequest>",
        "<t:IsNDR>true</t:IsNDR>",
        "<t:IsVoicemail>true</t:IsVoicemail>",
        "<t:WithinDateRange><t:StartDateTime>2030-01-01T10:00:00Z</t:StartDateTime><t:EndDateTime>2031-02-03T04:05:06Z</t:EndDateTime></t:WithinDateRange>",
        "<t:FlaggedForAction>Any</t:FlaggedForAction>",
        "<t:IsAutomaticReply>true</t:IsAutomaticReply>",
        "<t:IsReadReceipt>true</t:IsReadReceipt><t:IsSigned>true</t:IsSigned>",
        "<t:WithinDateRange><t:EndDateTime>2020-05-06T00:00:00Z</t:EndDateTime></t:WithinDateRange>",
    ] {
        assert!(text.contains(want), "{want}\n{text}");
    }
    // The errors of RuleOperationParser.
    for (conds, code) in [
        ("<t:FlaggedForAction>Bogus</t:FlaggedForAction>", "InvalidValue"),
        ("<t:WithinDateRange/>", "MissingRangeValue"),
        ("<t:WithinDateRange><t:StartDateTime>2031-01-01T00:00:00Z</t:StartDateTime><t:EndDateTime>2030-01-01T00:00:00Z</t:EndDateTime></t:WithinDateRange>", "InvalidDateRange"),
        ("<t:WithinDateRange><t:StartDateTime>yesterday</t:StartDateTime></t:WithinDateRange>", "InvalidValue"),
        ("<t:MessageClassifications><t:String>1c9a1d06-6f2c-4cd3-a8b0-3d3a2f2f6f2e</t:String></t:MessageClassifications>", "MessageClassificationNotFound"),
        ("<t:FromConnectedAccounts><t:String>1c9a1d06-6f2c-4cd3-a8b0-3d3a2f2f6f2e</t:String></t:FromConnectedAccounts>", "ConnectedAccountNotFound"),
        ("<t:FromConnectedAccounts><t:String>nope</t:String></t:FromConnectedAccounts>", "InvalidValue"),
    ] {
        let (d, text) = call(&e, &rule("bad", conds, "")).await;
        assert_eq!(first(&d, "ResponseCode").trimmed(), "ErrorInboxRulesValidationError", "{text}");
        assert!(text.contains(code), "{code}\n{text}");
    }
}
