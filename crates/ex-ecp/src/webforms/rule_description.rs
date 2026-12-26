//! The text of a mail flow rule in the details pane: the descriptions of its conditions, actions and exceptions and the sections
//! `RuleDetails` adds for a transport rule.
//!

use super::engine::Res;
use super::render::Ctx;
use super::writer::html_encode;
use serde_json::Value;

/// The conditions in the order of `TransportRulePredicate.BridgeheadMappings`: the parameter and the resource of its description.
const CONDITIONS: [(&str, &str); 26] = [
    ("SentTo", "RuleDescriptionSentTo"),
    ("RecipientAddressContainsWords", "RuleDescriptionRecipientAddressContains"),
    ("RecipientAddressMatchesPatterns", "RuleDescriptionRecipientAddressMatches"),
    ("SentToScope", "RuleDescriptionSentToScope"),
    ("SentToMemberOf", "RuleDescriptionSentToMemberOf"),
    ("SCLOver", "RuleDescriptionSclOver"),
    ("WithImportance", "RuleDescriptionWithImportance"),
    ("From", "RuleDescriptionFrom"),
    ("MessageSizeOver", "RuleDescriptionMessageSizeOver"),
    ("AttachmentSizeOver", "RuleDescriptionAttachmentSizeOver"),
    ("HeaderContainsWords", "RuleDescriptionHeaderContains"),
    ("FromAddressContainsWords", "RuleDescriptionFromAddressContains"),
    ("RecipientDomainIs", "RuleDescriptionRecipientDomainIs"),
    ("SenderDomainIs", "RuleDescriptionSenderDomainIs"),
    ("AnyOfRecipientAddressContainsWords", "RuleDescriptionAnyOfRecipientAddressContains"),
    ("SubjectContainsWords", "RuleDescriptionSubjectContains"),
    ("SubjectOrBodyContainsWords", "RuleDescriptionSubjectOrBodyContains"),
    ("HeaderMatchesPatterns", "RuleDescriptionHeaderMatches"),
    ("AnyOfRecipientAddressMatchesPatterns", "RuleDescriptionAnyOfRecipientAddressMatches"),
    ("SubjectMatchesPatterns", "RuleDescriptionSubjectMatches"),
    ("SubjectOrBodyMatchesPatterns", "RuleDescriptionSubjectOrBodyMatches"),
    ("FromAddressMatchesPatterns", "RuleDescriptionFromAddressMatches"),
    ("FromScope", "RuleDescriptionFromScope"),
    ("FromMemberOf", "RuleDescriptionFromMemberOf"),
    ("AttachmentExtensionMatchesWords", "RuleDescriptionAttachmentExtensionMatchesWords"),
    ("AttachmentNameMatchesPatterns", "RuleDescriptionAttachmentNameMatches"),
];

/// `String.Format` with the arguments `{0}`, `{1}`: one pass, so an argument that holds `{1}` stays as it is.
fn format(pattern: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut rest = pattern;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match args.iter().enumerate().find(|(i, _)| rest.starts_with(&format!("{{{i}}}"))) {
            Some((i, a)) => {
                out.push_str(a);
                rest = &rest[format!("{{{i}}}").len()..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `RuleDescription.BuildDescriptionStringFromStringArray`: `'a' or 'b'`, cut after 200 characters.
fn join(values: &[String], delimiter: &str) -> String {
    let mut out = String::new();
    if values.is_empty() {
        return out;
    }
    out.push('\'');
    for (i, v) in values.iter().enumerate() {
        if out.encode_utf16().count() > 200 {
            out.push_str(delimiter);
            out.push_str("...");
            break;
        }
        if i > 0 {
            out.push(' ');
            out.push_str(delimiter);
            out.push_str(" '");
        }
        out.push_str(v);
        out.push('\'');
    }
    out
}

fn values(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        Value::String(s) if !s.is_empty() => vec![s.clone()],
        Value::Number(n) => vec![n.to_string()],
        _ => Vec::new(),
    }
}

fn text(v: &Value) -> String {
    values(v).into_iter().next().unwrap_or_default()
}

/// The descriptions of the rule's conditions (`prefix` empty) or exceptions (`ExceptIf`).
fn predicates(cx: &Ctx, o: &Value, prefix: &str) -> Res<Vec<String>> {
    let res = |key: &str| cx.env.string("RulesTasks", key);
    let or = res("RuleDescriptionOrDelimiter")?;
    let mut out = Vec::new();
    for (param, key) in CONDITIONS {
        let v = values(&o[format!("{prefix}{param}").as_str()]);
        if v.is_empty() {
            continue;
        }
        // `LocalizedDescriptionAttribute.FromEnum` of `FromUserScope`, `ToUserScope`, `Importance`
        let enum_text = |name: &str| {
            res(match name {
                "InOrganization" => "InternalUser",
                "NotInOrganization" => "ExternalUser",
                "ExternalPartner" => "ExternalPartner",
                "ExternalNonPartner" => "ExternalNonPartner",
                "Low" => "ImportanceLow",
                "High" => "ImportanceHigh",
                _ => "ImportanceNormal",
            })
        };
        let pattern = res(key)?;
        out.push(match param {
            "SentToScope" | "FromScope" | "WithImportance" => format(&pattern, &[&enum_text(&v[0])?]),
            "SCLOver" | "MessageSizeOver" | "AttachmentSizeOver" => format(&pattern, &[&v[0]]),
            "HeaderContainsWords" => format(&pattern, &[&text(&o[format!("{prefix}HeaderContainsMessageHeader").as_str()]), &join(&v, &or)]),
            "HeaderMatchesPatterns" => format(&pattern, &[&text(&o[format!("{prefix}HeaderMatchesMessageHeader").as_str()]), &join(&v, &or)]),
            _ => format(&pattern, &[&join(&v, &or)]),
        });
    }
    Ok(out)
}

/// The descriptions of the actions, in the order of `TransportRuleAction.BridgeheadMappings`.
fn actions(cx: &Ctx, o: &Value) -> Res<Vec<String>> {
    let res = |key: &str| cx.env.string("RulesTasks", key);
    let and = res("RuleDescriptionAndDelimiter")?;
    let mut out = Vec::new();
    let one = |key: &str, param: &str| -> Res<Option<String>> {
        let v = text(&o[param]);
        Ok(if v.is_empty() { None } else { Some(format(&res(key)?, &[&v])) })
    };
    let people = |key: &str, param: &str| -> Res<Option<String>> {
        let v = values(&o[param]);
        Ok(if v.is_empty() { None } else { Some(format(&res(key)?, &[&join(&v, &and)])) })
    };
    let flag = |key: &str, param: &str| -> Res<Option<String>> { Ok(if o[param] == Value::Bool(true) { Some(res(key)?) } else { None }) };
    out.extend(one("RuleDescriptionPrependSubject", "PrependSubject")?);
    let disclaimer = text(&o["ApplyHtmlDisclaimerText"]);
    if !disclaimer.is_empty() {
        let key = if text(&o["ApplyHtmlDisclaimerLocation"]) == "Prepend" { "RuleDescriptionPrependHtmlDisclaimer" } else { "RuleDescriptionApplyHtmlDisclaimer" };
        let fallback = match text(&o["ApplyHtmlDisclaimerFallbackAction"]).as_str() {
            "Ignore" => "RuleDescriptionDisclaimerIgnoreFallback",
            "Reject" => "RuleDescriptionDisclaimerRejectFallback",
            _ => "RuleDescriptionDisclaimerWrapFallback",
        };
        out.push(format!("{} {}", format(&res(key)?, &[&disclaimer]), res(fallback)?));
    }
    out.extend(one("RuleDescriptionSetScl", "SetSCL")?);
    let header = text(&o["SetHeaderName"]);
    if !header.is_empty() {
        out.push(format(&res("RuleDescriptionSetHeader")?, &[&header, &text(&o["SetHeaderValue"])]));
    }
    out.extend(one("RuleDescriptionRemoveHeader", "RemoveHeader")?);
    out.extend(people("RuleDescriptionAddToRecipient", "AddToRecipients")?);
    out.extend(people("RuleDescriptionCopyTo", "CopyTo")?);
    out.extend(people("RuleDescriptionBlindCopyTo", "BlindCopyTo")?);
    out.extend(people("RuleDescriptionModerateMessageByUser", "ModerateMessageByUser")?);
    out.extend(flag("RuleDescriptionModerateMessageByManager", "ModerateMessageByManager")?);
    out.extend(people("RuleDescriptionRedirectMessage", "RedirectMessageTo")?);
    let (status, reason) = (text(&o["RejectMessageEnhancedStatusCode"]), text(&o["RejectMessageReasonText"]));
    if !status.is_empty() || !reason.is_empty() {
        out.push(format(&res("RuleDescriptionRejectMessage")?, &[&reason, &status]));
    }
    out.extend(flag("RuleDescriptionDeleteMessage", "DeleteMessage")?);
    out.extend(flag("RuleDescriptionStopRuleProcessing", "StopRuleProcessing")?);
    Ok(out)
}

/// Adds `ConditionDescriptions`, `ActionDescriptions` and `ExceptionDescriptions` to the rule's values.
pub(super) fn describe(cx: &Ctx, o: &mut Value) -> Res<()> {
    let (cond, act, exc) = (predicates(cx, o, "")?, actions(cx, o)?, predicates(cx, o, "ExceptIf")?);
    o["ConditionDescriptions"] = cond.into();
    o["ActionDescriptions"] = act.into();
    o["ExceptionDescriptions"] = exc.into();
    Ok(())
}

/// The sections after the exceptions: comments, mode, the additional properties and the rule's version.
pub(super) fn transport_sections(cx: &Ctx, ctl: &str, o: &Value) -> Res<String> {
    let strings = |key: &str| cx.env.string("Strings", key);
    let section = |label: &str, description: &str, head: &str, html: &str| {
        format!("<span id=\"{ctl}_{label}\" class=\"RuleDetailsPanel_SectionHeader\">{head}</span><Div id=\"{ctl}_{description}\" class=\"RuleDetailsPanel_Description\">{html}</Div>")
    };
    let mut out = String::new();
    if let Some(comments) = o["Comments"].as_str() {
        out.push_str(&section("lblRuleComment", "lblRuleComment_description", &html_encode(&strings("RuleCommentsLabel")?), &html_encode(comments)));
    }
    let mode = text(&o["Mode"]);
    if !mode.is_empty() {
        let key = match mode.as_str() {
            "Audit" => "ModeAudit",
            "AuditAndNotify" => "ModeAuditAndNotify",
            _ => "ModeEnforce",
        };
        out.push_str(&section("lblRuleMode", "dlppolicy_mode", &html_encode(&strings("RuleMode")?), &html_encode(&cx.env.string("Rules", key)?)));
    }
    let mut lines = Vec::new();
    for (date, label) in [("ActivationDate", "RuleDescriptionActivation"), ("ExpiryDate", "RuleDescriptionExpiry")] {
        if let Some(d) = o[date].as_str() {
            lines.push(format!("{} {d}", cx.env.string("Rules", label)?));
        }
    }
    let location = text(&o["SenderAddressLocation"]);
    if !location.is_empty() {
        let value = cx.env.string("TransportRules", &format!("SenderAddressLocation{location}"))?;
        lines.push(format(&strings("RuleSenderAddressMatches")?, &[&value]));
    }
    if text(&o["RuleErrorAction"]) == "Defer" {
        lines.push(format(&strings("RuleBusinessContinuity")?, &[&cx.env.string("Rules", "RuleErrorActionDefer")?]));
    }
    if !lines.is_empty() {
        let html: String = lines.iter().map(|l| format!("{}<br />", html_encode(l))).collect();
        out.push_str(&section("lblAdditionalProps", "properties_description", &html_encode(&strings("RuleProperties")?), &html));
    }
    let version = text(&o["RuleVersion"]);
    if !version.is_empty() {
        out.push_str(&format!("<div class=\"RuleDetailsPanel_Description\"><span>{}</span></div>", format(&strings("RuleVersion")?, &[&version])));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_list_of_words_reads_as_exchange_writes_it() {
        assert_eq!(super::join(&["a".to_owned(), "b".to_owned()], "or"), "'a' or 'b'");
        let long = vec!["x".repeat(199), "y".to_owned()];
        assert_eq!(super::join(&long, "or"), format!("'{}'or...", "x".repeat(199)));
        assert_eq!(super::format("{0} is {1}", &["{1}", "b"]), "{1} is b");
    }
}
