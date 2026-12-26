//! The members of the `InboxRule` object of `InboxRules.svc` and the parameters `NewInboxRule`/`SetInboxRule` give the cmdlets.
//!

use crate::ddi::LiveHost;
use crate::ddi::value::V;
use crate::ddi::workflow::Host;
use ex_directory::shell::Value;

type Obj = Vec<(String, V)>;

const WORDS: [&str; 16] = [
    "BodyContainsWords",
    "FromAddressContainsWords",
    "HeaderContainsWords",
    "RecipientAddressContainsWords",
    "SubjectContainsWords",
    "SubjectOrBodyContainsWords",
    "ExceptIfBodyContainsWords",
    "ExceptIfFromAddressContainsWords",
    "ExceptIfHeaderContainsWords",
    "ExceptIfRecipientAddressContainsWords",
    "ExceptIfSubjectContainsWords",
    "ExceptIfSubjectOrBodyContainsWords",
    "",
    "",
    "",
    "",
];
const FLAGS: [&str; 15] = [
    "StopProcessingRules",
    "HasAttachment",
    "MyNameInCcBox",
    "MyNameInToBox",
    "MyNameInToOrCcBox",
    "MyNameNotInToBox",
    "SentOnlyToMe",
    "ExceptIfHasAttachment",
    "ExceptIfMyNameInCcBox",
    "ExceptIfMyNameInToBox",
    "ExceptIfMyNameInToOrCcBox",
    "ExceptIfMyNameNotInToBox",
    "ExceptIfSentOnlyToMe",
    "DeleteMessage",
    "MarkAsRead",
];
const ENUMS: [&str; 9] = [
    "WithImportance",
    "WithSensitivity",
    "MessageTypeMatches",
    "ExceptIfWithImportance",
    "ExceptIfWithSensitivity",
    "ExceptIfMessageTypeMatches",
    "MarkImportance",
    "FlaggedForAction",
    "ExceptIfFlaggedForAction",
];
const PEOPLE: [&str; 7] = [
    "From",
    "SentTo",
    "ForwardTo",
    "RedirectTo",
    "ForwardAsAttachmentTo",
    "ExceptIfFrom",
    "ExceptIfSentTo",
];
const FOLDERS: [&str; 2] = ["MoveToFolder", "CopyToFolder"];
/// Members that are an `Identity` of a task id (`ToTaskIdStringArray`).
const IDS: [&str; 5] = [
    "FromSubscription",
    "ExceptIfFromSubscription",
    "HasClassification",
    "ExceptIfHasClassification",
    "ApplyCategory",
];

fn cell<'a>(o: &'a Obj, n: &str) -> Option<&'a V> {
    o.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(n))
        .map(|(_, v)| v)
}

fn items(o: &Obj, n: &str) -> Vec<String> {
    match cell(o, n) {
        Some(V::List(l)) => l.iter().map(V::to_text).filter(|s| !s.is_empty()).collect(),
        Some(V::Str(s)) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn s(k: &str, v: V) -> (String, V) {
    (k.to_owned(), v)
}

fn typed(ty: &str, mut m: Vec<(String, V)>) -> V {
    m.insert(0, ("__type".to_owned(), V::Str(ty.to_owned())));
    V::Obj(m)
}

/// `"name" [SMTP:addr]` (`ADRecipientOrAddress.ToString`) back to its parts.
fn split_person(t: &str) -> (String, String) {
    if let Some((name, rest)) = t.rsplit_once(" [SMTP:") {
        return (
            name.trim_matches('"').to_owned(),
            rest.trim_end_matches(']').to_owned(),
        );
    }
    (t.to_owned(), t.to_owned())
}

/// `ToPeopleIdentityArray`: a recipient of this server is an `EX` address (its legacy DN, origin 2), anything else an SMTP address (origin 3).
async fn person(host: &LiveHost, text: &str) -> V {
    let (name, addr) = split_person(text);
    let found = host
        .run(
            "Get-Recipient",
            vec![("Identity".to_owned(), Value::Str(addr.clone()))],
        )
        .await
        .ok()
        .and_then(|o| o.objects.into_iter().next());
    let (dn, origin, routing, display) = match found {
        Some(r) => {
            let primary = r
                .iter()
                .find(|(k, _)| k == "PrimarySmtpAddress")
                .map(|(_, v)| v.to_text())
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| addr.clone());
            let display = r
                .iter()
                .find(|(k, _)| k == "DisplayName")
                .map(|(_, v)| v.to_text())
                .filter(|d| !d.is_empty())
                .unwrap_or(name);
            (ex_core::ids::legacy_dn(&primary), 2, "EX", display)
        }
        None => (
            addr.clone(),
            3,
            "SMTP",
            if name.is_empty() { addr.clone() } else { name },
        ),
    };
    typed(
        "PeopleIdentity:ECP",
        vec![
            s("Address", V::Str(dn)),
            s("AddressOrigin", V::Int(origin)),
            s("DisplayName", V::Str(display)),
            s("RecipientFlag", V::Int(0)),
            s("RoutingType", V::Str(routing.to_owned())),
            s("SMTPAddress", V::Str(addr)),
        ],
    )
}

/// A folder identity as the rule keeps it: the name is its last path component.
fn folder(raw: &str) -> V {
    let name = raw
        .rsplit(['\\', '/'])
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or(raw);
    V::Id {
        raw: raw.to_owned(),
        display: name.to_owned(),
    }
}

/// `ByteQuantifiedSize.ToString` text `1 MB (1,048,576 bytes)` to a number of KB (`ToKB`).
fn kb_of(t: &str) -> i64 {
    let bytes = t
        .rsplit_once('(')
        .and_then(|(_, r)| r.split(" bytes").next())
        .map(|n| n.replace(',', ""))
        .and_then(|n| n.trim().parse::<i64>().ok());
    bytes.map_or(0, |b| b / 1024)
}

/// The date of a rule cell (`M/d/yyyy h:mm:ss tt`) as `yyyy/MM/dd HH:mm:ss`.
fn date_of(t: &str) -> Option<chrono::NaiveDateTime> {
    chrono::NaiveDateTime::parse_from_str(t.trim(), "%m/%d/%Y %I:%M:%S %p").ok()
}

/// `EcpDateTimeHelper.GetWeekdayDateFormat` for the date format of the user (`ddd` + date format), `Fri 1/2/2026`.
pub fn weekday_date(d: &chrono::NaiveDateTime, format: &str) -> String {
    use chrono::Datelike;
    let mut out = String::from(&d.format("%a ").to_string());
    let chars: Vec<char> = format.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let n = chars[i..].iter().take_while(|x| **x == c).count();
        match c {
            'd' => out.push_str(&match n {
                1 => d.day().to_string(),
                2 => format!("{:02}", d.day()),
                3 => d.format("%a").to_string(),
                _ => d.format("%A").to_string(),
            }),
            'M' => out.push_str(&match n {
                1 => d.month().to_string(),
                2 => format!("{:02}", d.month()),
                3 => d.format("%b").to_string(),
                _ => d.format("%B").to_string(),
            }),
            'y' => out.push_str(&if n <= 2 {
                format!("{:02}", d.year() % 100)
            } else {
                format!("{:04}", d.year())
            }),
            _ => out.extend(std::iter::repeat_n(c, n)),
        }
        i += n;
    }
    out
}

/// The members of the object, alphabetical (the rows' order inside the class).
pub async fn members(host: &LiveHost, o: &Obj) -> Vec<(String, V)> {
    let date_format = host.date_format().await;
    let mut m: Vec<(String, V)> = Vec::new();
    for n in WORDS.iter().filter(|n| !n.is_empty()) {
        let w = items(o, n);
        if !w.is_empty() {
            m.push(s(n, V::List(w.into_iter().map(V::Str).collect())));
        }
    }
    for n in FLAGS {
        if matches!(cell(o, n), Some(V::Bool(true))) {
            m.push(s(n, V::Bool(true)));
        }
    }
    for n in ENUMS {
        if let Some(V::Str(t)) = cell(o, n).filter(|v| !v.to_text().is_empty()) {
            m.push(s(n, V::Str(t.clone())));
        }
    }
    for n in PEOPLE {
        let l = items(o, n);
        if !l.is_empty() {
            let mut v = Vec::new();
            for t in l.iter().take(500) {
                v.push(person(host, t).await);
            }
            m.push(s(n, V::List(v)));
        }
    }
    for n in FOLDERS {
        if let Some(t) = cell(o, n).map(V::to_text).filter(|t| !t.is_empty()) {
            m.push(s(n, folder(&t)));
        }
    }
    for n in IDS {
        let l = items(o, n);
        if !l.is_empty() {
            let t = l.join(",");
            m.push(s(
                n,
                V::Id {
                    raw: t.clone(),
                    display: t,
                },
            ));
        }
    }
    for pre in ["", "ExceptIf"] {
        let (min, max) = (
            cell(o, &format!("{pre}WithinSizeRangeMinimum"))
                .map(V::to_text)
                .unwrap_or_default(),
            cell(o, &format!("{pre}WithinSizeRangeMaximum"))
                .map(V::to_text)
                .unwrap_or_default(),
        );
        let (a, b) = (kb_of(&min), kb_of(&max));
        if a != 0 || b != 0 {
            m.push(s(
                &format!("{pre}WithinSizeRange"),
                typed(
                    "NumberRange:ECP",
                    vec![s("AtLeast", V::Int(a)), s("AtMost", V::Int(b))],
                ),
            ));
        }
        let when = |n: &str| {
            cell(o, &format!("{pre}{n}"))
                .map(V::to_text)
                .and_then(|t| date_of(&t))
        };
        let (after, before) = (when("ReceivedAfterDate"), when("ReceivedBeforeDate"));
        if after.is_some() || before.is_some() {
            let id = |d: Option<chrono::NaiveDateTime>| {
                d.map_or(V::Null, |d| V::Id {
                    raw: d.format("%Y/%m/%d %H:%M:%S").to_string(),
                    display: weekday_date(&d, &date_format),
                })
            };
            let mut r = Vec::new();
            for (k, d) in [("AfterDate", after), ("BeforeDate", before)] {
                // an unset limit is not written (`EmitDefaultValue`)
                if d.is_some() {
                    r.push(s(k, id(d)));
                }
            }
            m.push(s(
                &format!("{pre}WithinDateRange"),
                typed("DateRange:ECP", r),
            ));
        }
    }
    m.sort_by(|a, b| a.0.cmp(&b.0));
    m
}

fn json_str(v: &serde_json::Value, k: &str) -> Option<String> {
    v.as_object()?
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(k))?
        .1
        .as_str()
        .map(str::to_owned)
}

fn raw_of(v: &serde_json::Value) -> Option<String> {
    json_str(v, "RawIdentity").filter(|s| !s.is_empty())
}

/// The cmdlet parameters of the members the client sent. A member that is null clears the condition (`Set`) or is left out (`New`).
pub async fn parameters(
    _host: &LiveHost,
    props: &serde_json::Value,
    is_new: bool,
) -> Vec<(String, Value)> {
    let Some(o) = props.as_object() else {
        return Vec::new();
    };
    let mut p: Vec<(String, Value)> = Vec::new();
    let mut put = |n: &str, v: Value| p.push((n.to_owned(), v));
    for (k, v) in o.iter().take(256) {
        let name = k.as_str();
        fn canon<'a>(list: &[&'a str], name: &str) -> Option<&'a str> {
            list.iter()
                .find(|n| !n.is_empty() && n.eq_ignore_ascii_case(name))
                .copied()
        }
        if name.eq_ignore_ascii_case("Name") {
            if let Some(t) = v.as_str() {
                put("Name", Value::Str(t.to_owned()));
            }
        } else if let Some(n) = canon(&WORDS, name) {
            let w: Vec<String> = v
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .take(1024)
                        .collect()
                })
                .unwrap_or_default();
            if !w.is_empty() || !is_new {
                put(
                    n,
                    if w.is_empty() {
                        Value::Null
                    } else {
                        Value::List(w)
                    },
                );
            }
        } else if let Some(n) = canon(&FLAGS, name) {
            // `base[name] = value == true`
            put(n, Value::Bool(v.as_bool() == Some(true)));
        } else if let Some(n) = canon(&ENUMS, name) {
            match v.as_str() {
                Some(t) if !t.is_empty() => put(n, Value::Str(t.to_owned())),
                _ if !is_new => put(n, Value::Null),
                _ => {}
            }
        } else if let Some(n) = canon(&PEOPLE, name) {
            let l: Vec<String> = v
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| {
                            json_str(x, "SMTPAddress")
                                .filter(|s| !s.is_empty())
                                .or_else(|| json_str(x, "Address").filter(|s| !s.is_empty()))
                        })
                        .take(500)
                        .collect()
                })
                .unwrap_or_default();
            if !l.is_empty() || !is_new {
                put(
                    n,
                    if l.is_empty() {
                        Value::Null
                    } else {
                        Value::List(l)
                    },
                );
            }
        } else if let Some(n) = canon(&FOLDERS, name) {
            match raw_of(v) {
                Some(r) => put(n, Value::Str(r)),
                None if !is_new => put(n, Value::Null),
                None => {}
            }
        } else if let Some(n) = canon(&IDS, name) {
            match raw_of(v) {
                // `ToTaskIdStringArray`: the identities of a comma separated raw identity
                Some(r) => put(
                    n,
                    Value::List(
                        r.split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .take(256)
                            .collect(),
                    ),
                ),
                None if !is_new => put(n, Value::Null),
                None => {}
            }
        } else if name.eq_ignore_ascii_case("StopProcessingRules") {
            put(
                "StopProcessingRules",
                Value::Bool(v.as_bool() == Some(true)),
            );
        } else if name.eq_ignore_ascii_case("WithinSizeRange")
            || name.eq_ignore_ascii_case("ExceptIfWithinSizeRange")
        {
            let pre = if name.starts_with("ExceptIf") {
                "ExceptIf"
            } else {
                ""
            };
            // `value?.AtLeast.ToByteSize()`: KB to a byte count; a null range clears both limits
            let kb = |n: &str| {
                v.as_object()
                    .and_then(|r| r.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)))
                    .and_then(|(_, x)| x.as_u64())
            };
            for (limit, key) in [("Minimum", "AtLeast"), ("Maximum", "AtMost")] {
                match kb(key) {
                    Some(n) if n <= u64::MAX / 4096 => put(
                        &format!("{pre}WithinSizeRange{limit}"),
                        Value::Str(format!("{}", n * 1024)),
                    ),
                    _ if !is_new => put(&format!("{pre}WithinSizeRange{limit}"), Value::Null),
                    _ => {}
                }
            }
        } else if name.eq_ignore_ascii_case("WithinDateRange")
            || name.eq_ignore_ascii_case("ExceptIfWithinDateRange")
        {
            let pre = if name.starts_with("ExceptIf") {
                "ExceptIf"
            } else {
                ""
            };
            for (param, key) in [
                ("ReceivedBeforeDate", "BeforeDate"),
                ("ReceivedAfterDate", "AfterDate"),
            ] {
                let raw = v
                    .as_object()
                    .and_then(|r| r.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)))
                    .and_then(|(_, x)| raw_of(x));
                match raw {
                    // `ToEcpExDateTime("yyyy/MM/dd HH:mm:ss")`: the date as a typed value; the cmdlet takes the en-US text
                    Some(r) => match chrono::NaiveDateTime::parse_from_str(&r, "%Y/%m/%d %H:%M:%S")
                    {
                        Ok(d) => put(
                            &format!("{pre}{param}"),
                            Value::Str(d.format("%m/%d/%Y %I:%M:%S %p").to_string()),
                        ),
                        Err(_) => put(&format!("{pre}{param}"), Value::Str(r)),
                    },
                    None if !is_new => put(&format!("{pre}{param}"), Value::Null),
                    None => {}
                }
            }
        }
    }
    p
}
