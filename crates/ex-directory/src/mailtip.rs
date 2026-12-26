//! Recipient MailTips: the `MailTip` / `MailTipTranslations` pair of a recipient and the tip `GetMailTips` answers.
//!
//! Exchange keeps the tip as the multi-valued `msExchSenderHintTranslations` (`ADRecipientSchema.MailTipTranslations`): one entry per
//! culture, `culture:html`, the culture-neutral one `default:html`. `MailTip` (`ADRecipientSchema.DefaultMailTip`) is the calculated
//! property that reads and writes the `default:` entry (`ADRecipient.DefaultMailTipGetter` / `DefaultMailTipSetter`).
//! exmail stores the entries as a JSON list in the recipient attribute [`ATTR`], oldest first; the lab shows the newest first.

use crate::texthtml;
use std::collections::BTreeMap;

/// The recipient attribute with the entries (a JSON list of `culture:html`, oldest first).
pub const ATTR: &str = "mail_tip_translations";
/// The attribute older builds kept the default tip in (the html of the dynamic distribution group's tip).
const LEGACY_ATTR: &str = "mail_tip";
/// `ConstraintDelegates.TryValidateMailTipDisplayableLength`.
pub const MAX_VISIBLE: usize = 175;

pub const FORMAT_INCORRECT: &str = "A MailTip translation must consist of a Language Culture Name, followed by a colon (:), followed by the MailTip itself. In case a translation is not available, one MailTip translation must be the default translation (use the prefix \"default:\" for that translation).";
pub const CULTURE_NOT_SPECIFIED: &str = "Each MailTip translation must be prefixed with a Language Culture Name. Prefix the default MailTip with \"default.\"";
pub const MUST_NOT_BE_EMPTY: &str = "The content of a MailTip must not be empty.";
pub const TRANSLATIONS_WITHOUT_DEFAULT: &str = "You can't set MailTipTranslations without setting a default MailTip.";
pub const MORE_THAN_ONE_DEFAULT: &str = "More than one culture-neutral MailTip translation was specified.";
pub const REMOVE_DEFAULT_WITH_TRANSLATIONS: &str = "You can't remove the default MailTip while MailTipTranslations still exists.";

/// An error of the MailTip parameters. `bind` errors are the parameter's constraint (reported as a binding error).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TipError {
    pub text: String,
    pub bind: bool,
}

fn plain(t: impl Into<String>) -> TipError {
    TipError { text: t.into(), bind: false }
}

/// The entries of a recipient, oldest first.
pub fn entries(attrs: &BTreeMap<String, String>) -> Vec<String> {
    if let Some(j) = attrs.get(ATTR) {
        return serde_json::from_str(j).unwrap_or_default();
    }
    attrs.get(LEGACY_ATTR).filter(|t| !t.is_empty()).map(|t| format!("default:{t}")).into_iter().collect()
}

/// What to store for a list of entries (`None` clears the attribute).
pub fn encode(list: &[String]) -> Option<String> {
    (!list.is_empty()).then(|| serde_json::to_string(list).unwrap_or_default())
}

/// `ADRecipient.IsDefaultTranslation`.
fn is_default(e: &str) -> bool {
    e.len() >= 8 && e.as_bytes()[..8].eq_ignore_ascii_case(b"default:")
}

/// `ADRecipient.DefaultMailTipGetter`: the html of the first `default:` entry.
pub fn default_tip(list: &[String]) -> Option<&str> {
    list.iter().find(|e| is_default(e)).map(|e| &e[8..])
}

/// `ADRecipient.TryGetMailTipParts`: split at the first colon.
pub fn parts(entry: &str) -> Option<(&str, &str)> {
    entry.split_once(':')
}

/// The text a `Get-*` cmdlet shows: the newest entry first (lab 2026-12-24).
pub fn display(list: &[String]) -> Vec<String> {
    list.iter().rev().cloned().collect()
}

/// `CultureInfo.GetCultureInfo(name)` of the lab: a language of two or three letters with any subtags of up to eight letters or digits.
fn culture_supported(c: &str) -> bool {
    let mut it = c.split('-');
    let lang = it.next().unwrap_or("");
    (2..=3).contains(&lang.len()) && lang.bytes().all(|b| b.is_ascii_alphabetic()) && it.all(|s| (1..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// The visible text of a tip (`HtmlToText`, trimmed) and its length in UTF-16 units.
fn visible(html: &str) -> usize {
    texthtml::html_to_text(html).trim().encode_utf16().count()
}

/// `ConstraintDelegates.ValidateMailTip`: the constraint of `MailTipTranslations` on one entry.
pub fn validate_entry(entry: &str) -> Result<(), String> {
    let Some((culture, tip)) = parts(entry) else { return Err(FORMAT_INCORRECT.into()) };
    if culture.is_empty() {
        return Err(CULTURE_NOT_SPECIFIED.into());
    }
    if culture != "default" && !culture_supported(culture) {
        return Err(format!("\"{culture}\" isn't a supported culture."));
    }
    match visible(tip) {
        0 => Err(MUST_NOT_BE_EMPTY.into()),
        n if n > MAX_VISIBLE => Err(format!("A MailTip can't exceed {MAX_VISIBLE} displayed characters.")),
        _ => Ok(()),
    }
}

/// `TextConverterHelper.SanitizeHtml` of a tip. A text of white space only gives the empty text (lab: `-MailTip '   '` clears the tip).
pub fn sanitize(tip: &str) -> String {
    if tip.trim().is_empty() { String::new() } else { texthtml::sanitize_html(tip) }
}

/// What a `Set-*` cmdlet was given.
#[derive(Debug, Default)]
pub struct Input {
    /// `-MailTip`: `Some("")` for an empty text or `$null`.
    pub tip: Option<String>,
    /// `-MailTipTranslations` as `-P a,b` or `$null` (`replace`), or as `@{Add=..;Remove=..}`.
    pub replace: Option<Vec<String>>,
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub translations_given: bool,
}

/// The entries to store after a `Set-*` cmdlet, or the error Exchange gives. `existing` is the stored list, oldest first.
pub fn plan(existing: &[String], input: &Input) -> Result<Option<Vec<String>>, TipError> {
    let flag = input.tip.is_some();
    let flag2 = input.translations_given;
    if !flag && !flag2 {
        return Ok(None);
    }
    // The parameter constraint, before the task runs.
    for e in input.replace.iter().flatten().chain(input.add.iter()) {
        validate_entry(e).map_err(|text| TipError { text, bind: true })?;
    }
    let tip = input.tip.clone().unwrap_or_default();
    let delta = !input.add.is_empty() || !input.remove.is_empty();
    let deleting_tr = flag2 && !delta && input.replace.as_ref().is_none_or(Vec::is_empty);
    let deleting_default = flag && tip.is_empty();
    let flag3 = flag && !tip.is_empty();
    let mut tip_html = String::new();
    // The list the cmdlet puts in place of the stored one (`None`: the default entry alone changes).
    let mut replacement: Option<Vec<String>> = None;
    if flag2 {
        if delta {
            let mut list = existing.to_vec();
            for r in &input.remove {
                list.retain(|e| !e.eq_ignore_ascii_case(r));
            }
            for a in &input.add {
                let (c, t) = parts(a).unwrap_or(("default", ""));
                let one = format!("{c}:{}", sanitize(t));
                if !list.contains(&one) {
                    list.push(one);
                }
            }
            replacement = Some(list);
        } else if !deleting_tr {
            let mut seen: Vec<String> = Vec::new();
            let mut list = Vec::new();
            for e in input.replace.iter().flatten() {
                let (culture, text) = parts(e).ok_or_else(|| plain(FORMAT_INCORRECT))?;
                let default = culture.eq_ignore_ascii_case("default");
                if default && flag {
                    return Err(plain(MORE_THAN_ONE_DEFAULT));
                }
                if seen.iter().any(|s| s.eq_ignore_ascii_case(culture)) {
                    return Err(plain(if default { MORE_THAN_ONE_DEFAULT.to_owned() } else { format!("More than one MailTip translation was specified for the \"{culture}\" culture.") }));
                }
                if deleting_default && !default {
                    return Err(plain(TRANSLATIONS_WITHOUT_DEFAULT));
                }
                seen.push(culture.to_owned());
                list.push(format!("{culture}:{}", sanitize(text)));
            }
            if !flag && !seen.iter().any(|s| s.eq_ignore_ascii_case("default")) {
                return Err(plain(TRANSLATIONS_WITHOUT_DEFAULT));
            }
            if flag3 {
                tip_html = sanitize(&tip);
                list.push(format!("default:{tip_html}"));
            }
            replacement = Some(list);
        } else if flag3 {
            return Err(plain(MORE_THAN_ONE_DEFAULT));
        } else {
            replacement = Some(Vec::new());
        }
    } else if flag3 {
        tip_html = sanitize(&tip);
    }
    // ResolveLocalSecondaryIdentities: the default tip goes while translations stay.
    if !deleting_tr && deleting_default && existing.iter().any(|e| !is_default(e)) {
        return Err(plain(REMOVE_DEFAULT_WITH_TRANSLATIONS));
    }
    let mut result = match replacement {
        Some(l) => l,
        None if flag3 || deleting_default => existing.to_vec(),
        None => return Ok(None),
    };
    // `DefaultMailTipSetter`: an empty tip clears the whole list, else the default entry is replaced where it is or added.
    if flag && !flag2 || flag && flag2 && delta {
        if tip_html.is_empty() && flag3 {
            tip_html = sanitize(&tip);
        }
        if tip_html.is_empty() {
            result.clear();
        } else {
            let one = format!("default:{tip_html}");
            match result.iter().position(|e| is_default(e)) {
                Some(i) => result[i] = one,
                None => result.push(one),
            }
        }
    } else if flag && tip_html.is_empty() && flag3 {
        // A white-space tip next to translations: nothing is left of it.
        result.retain(|e| !is_default(e));
    }
    // The constraint again on what is saved (`DataValidationException`).
    for e in &result {
        validate_entry(e).map_err(plain)?;
    }
    // Entries that stay keep their place, the others are the newest.
    let mut stored: Vec<String> = existing.iter().filter(|e| result.contains(e)).cloned().collect();
    for e in result {
        if !stored.contains(&e) {
            stored.push(e);
        }
    }
    Ok(Some(stored))
}

/// `MailTipsUtility.GetCustomMailTip`: the entry for a culture (`fr-CA`, then `fr`), else the default one. A single entry is the answer
/// whatever its culture.
pub fn best_translation<'a>(list: &'a [String], culture: &str) -> Option<&'a str> {
    match list {
        [] => return None,
        [one] => return parts(one).map(|(_, t)| t),
        _ => {}
    }
    let mut name = culture.trim();
    loop {
        let prefix = format!("{name}:");
        if let Some(e) = list.iter().find(|e| e.len() >= prefix.len() && e.is_char_boundary(prefix.len()) && e[..prefix.len()].eq_ignore_ascii_case(&prefix)) {
            return parts(e).map(|(_, t)| t);
        }
        if name.is_empty() {
            break;
        }
        name = name.rsplit_once('-').map_or("", |(p, _)| p);
    }
    default_tip(list)
}

/// `MailTipsUtility.MakeSafeHtml`: the tip as the html fragment `GetMailTips` answers. The converter writes the body of the stored
/// document in a `div`; the line end before `</body>` becomes a space after inline content and stays a line end after blocks
/// (lab 2026-12-24: `<div>text </div>`, `<div>\r\n<p>a</p>\r\n</div>`).
pub fn make_safe_fragment(stored: &str) -> String {
    let lower = stored.to_ascii_lowercase();
    let inner = match (lower.find("<body"), lower.rfind("</body")) {
        (Some(s), Some(e)) if s < e => lower[s..].find('>').map(|g| &stored[s + g + 1..e]).unwrap_or(""),
        _ => stored,
    };
    let inner = inner.trim_matches(|c| c == '\r' || c == '\n');
    if inner.trim().is_empty() {
        return String::new();
    }
    const BLOCKS: [&str; 20] = ["<p", "<div", "<ul", "<ol", "<li", "<table", "<h1", "<h2", "<h3", "<h4", "<h5", "<h6", "<blockquote", "<pre", "<hr", "<dl", "<form", "<center", "<address", "<fieldset"];
    let li = inner.to_ascii_lowercase();
    let block = BLOCKS.iter().any(|b| li.match_indices(b).any(|(i, _)| li[i + b.len()..].starts_with(|c: char| c == '>' || c == ' ' || c == '/' || c.is_whitespace())));
    let out = if block { format!("<div>\r\n{inner}\r\n</div>") } else { format!("<div>{inner} </div>") };
    out.trim().to_owned()
}

/// The tip `GetMailTips` answers for a recipient asked by a requester of `culture`: `None` when it has none.
pub fn custom_mail_tip(attrs: &BTreeMap<String, String>, culture: &str) -> Option<String> {
    let list = entries(attrs);
    let html = best_translation(&list, culture)?;
    if html.is_empty() {
        return None;
    }
    let t = make_safe_fragment(html);
    (!t.is_empty()).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    fn input(tip: Option<&str>, tr: Option<&[&str]>) -> Input {
        Input { tip: tip.map(str::to_owned), replace: tr.map(s), translations_given: tr.is_some(), ..Default::default() }
    }

    fn doc(t: &str) -> String {
        format!("<html>\r\n<body>\r\n{t}\r\n</body>\r\n</html>\r\n")
    }

    #[test]
    fn a_plain_tip_is_stored_as_the_default_entry() {
        let p = plan(&[], &input(Some("ZZ test mail tip"), None)).unwrap().unwrap();
        assert_eq!(p, vec![format!("default:{}", doc("ZZ test mail tip"))]);
        assert_eq!(default_tip(&p), Some(doc("ZZ test mail tip").as_str()));
    }

    #[test]
    fn lab_errors_of_the_parameters() {
        let e = |tip: Option<&str>, tr: Option<&[&str]>, ex: &[String]| plan(ex, &input(tip, tr)).unwrap_err();
        assert_eq!(e(None, Some(&["fr:bonjour"]), &[]).text, TRANSLATIONS_WITHOUT_DEFAULT);
        let r = e(None, Some(&["foo"]), &[]);
        assert!(r.bind && r.text == FORMAT_INCORRECT);
        assert_eq!(e(None, Some(&["default:a", ":b"]), &[]).text, CULTURE_NOT_SPECIFIED);
        assert_eq!(e(None, Some(&["DEFAULT:a"]), &[]).text, "\"DEFAULT\" isn't a supported culture.");
        assert_eq!(e(None, Some(&["default:a", "fr:"]), &[]).text, MUST_NOT_BE_EMPTY);
        assert_eq!(e(None, Some(&["default:a", "fr:b", "FR:c"]), &[]).text, "More than one MailTip translation was specified for the \"FR\" culture.");
        assert_eq!(e(None, Some(&["default:a", "default:b"]), &[]).text, MORE_THAN_ONE_DEFAULT);
        assert_eq!(e(Some("x"), Some(&["default:a", "fr:b"]), &[]).text, MORE_THAN_ONE_DEFAULT);
        assert_eq!(e(Some("y"), Some(&[]), &[]).text, MORE_THAN_ONE_DEFAULT);
        assert_eq!(e(Some("<b></b>"), None, &[]).text, MUST_NOT_BE_EMPTY);
        assert_eq!(e(Some(&"a".repeat(176)), None, &[]).text, "A MailTip can't exceed 175 displayed characters.");
        assert!(plan(&[], &input(Some(&"a".repeat(175)), None)).is_ok());
        assert_eq!(e(Some(""), None, &s(&["default:a", "fr:b"])).text, REMOVE_DEFAULT_WITH_TRANSLATIONS);
    }

    #[test]
    fn clearing_and_merging() {
        let ex = s(&["default:a", "fr:b"]);
        assert_eq!(plan(&ex, &input(Some(""), Some(&[]))).unwrap(), Some(vec![]));
        assert_eq!(plan(&ex, &input(None, Some(&[]))).unwrap(), Some(vec![]));
        assert_eq!(plan(&s(&["default:a"]), &input(Some(""), None)).unwrap(), Some(vec![]));
        assert_eq!(plan(&s(&["default:a"]), &input(Some("   "), None)).unwrap(), Some(vec![]));
        // A tip next to translations without a default one is merged in, the newest entry last.
        let p = plan(&[], &input(Some("x"), Some(&["fr:b"]))).unwrap().unwrap();
        assert_eq!(display(&p), vec![format!("default:{}", doc("x")), format!("fr:{}", doc("b"))]);
        // A new default tip replaces the old one and is the newest.
        let ex = vec![format!("default:{}", doc("a")), format!("fr:{}", doc("b"))];
        let p = plan(&ex, &input(Some("y"), None)).unwrap().unwrap();
        assert_eq!(p, vec![format!("fr:{}", doc("b")), format!("default:{}", doc("y"))]);
        assert_eq!(display(&p)[0], format!("default:{}", doc("y")));
        assert!(plan(&ex, &Input::default()).unwrap().is_none());
    }

    #[test]
    fn the_translation_is_chosen_by_culture() {
        let l = s(&["default:d", "de:hallo", "fr-FR:astuce", "fr:salut"]);
        assert_eq!(best_translation(&l, "de-DE"), Some("hallo"));
        assert_eq!(best_translation(&l, "fr-FR"), Some("astuce"));
        assert_eq!(best_translation(&l, "fr-CA"), Some("salut"));
        assert_eq!(best_translation(&l, "FR-fr"), Some("astuce"));
        assert_eq!(best_translation(&l, "ja-JP"), Some("d"));
        assert_eq!(best_translation(&l, ""), Some("d"));
        assert_eq!(best_translation(&s(&["default:only"]), "de"), Some("only"));
        assert_eq!(best_translation(&[], "de"), None);
    }

    #[test]
    fn the_answer_is_a_div_like_the_lab() {
        assert_eq!(make_safe_fragment(&doc("ZZ default tip")), "<div>ZZ default tip </div>");
        assert_eq!(make_safe_fragment(&doc("<b>ZZ dica</b>")), "<div><b>ZZ dica</b> </div>");
        assert_eq!(make_safe_fragment(&doc("<p>one</p>\r\n<p>two</p>")), "<div>\r\n<p>one</p>\r\n<p>two</p>\r\n</div>");
        assert_eq!(make_safe_fragment(&doc("line1<br>\r\nline2")), "<div>line1<br>\r\nline2 </div>");
        assert_eq!(make_safe_fragment(&doc("")), "");
    }

    #[test]
    fn hashtable_add_keeps_the_others() {
        let ex = s(&["default:a"]);
        let i = Input { add: s(&["pt:t"]), translations_given: true, ..Default::default() };
        let p = plan(&ex, &i).unwrap().unwrap();
        assert_eq!(p[0], "default:a");
        assert!(p[1].starts_with("pt:<html>"));
    }
}
