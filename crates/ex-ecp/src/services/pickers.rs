//! `/ecp/Pickers/*.svc`: the recipient pickers of the dialogs (`RecipientPickerBase<F, L>`), each a `GetList` over `Get-Recipient`
//! with the recipient types of its filter.
//!
//! A client cannot choose the recipient types or the filter text: they are the filter class's, `Filter` is rebuilt from `SearchText`
//! after the request is deserialized (`SearchTextFilter.OnDeserialized`). The caller's recipient scope is the cmdlet's.

use super::{Results, Row, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::Fault;
use ex_directory::shell::Value;

const GET_LIST_ROLE: &str = "Get-Recipient?ResultSize&Filter&RecipientTypeDetails&Properties";

/// (path, `RecipientTypeDetailsParam` of the filter). Values are `RecipientTypeDetails` bits, read from the static array data of the
/// original assembly.
const PICKERS: [(&str, &[u64]); 10] = [
    ("/ecp/pickers/recipientpicker.svc", &[16, 32, 8, 2, 1, 64, 2048, 32768, 512, 256, 1024, 128, 4096, 137438953472, 4, 2147483648, 8589934592, 17179869184, 34359738368, 274877906944]),
    ("/ecp/pickers/moderatorpicker.svc", &[1, 4, 137438953472, 2, 8, 128, 64, 32768, 2147483648]),
    ("/ecp/pickers/ownerpicker.svc", &[1, 2, 8, 128, 2147483648]),
    ("/ecp/pickers/mailboxpicker.svc", &[1, 2, 4, 137438953472, 8, 16, 32]),
    (SEARCH_MAILBOX, &[1, 2, 4, 137438953472, 8, 16, 32]),
    ("/ecp/pickers/allowedsenderpicker.svc", &PERSON_OR_GROUP),
    ("/ecp/pickers/bypassmoderationpicker.svc", &PERSON_OR_GROUP),
    ("/ecp/pickers/mailuserandmailboxpicker.svc", &[128, 1]),
    // `AdminPickerFilter` (read from the lab's assembly): device access rule administrators
    ("/ecp/pickers/adminpicker.svc", &[1, 2, 4, 137438953472, 8, 128, 256, 1024, 512, 2048]),
    ("/ecp/pickers/extendedmailboxpicker.svc", &[1, 2, 4, 137438953472, 8, 16, 32, 2147483648, 8589934592, 17179869184, 34359738368, 274877906944]),
];
/// `SearchMailboxPickerFilter : RecipientPickerVersionFilter`, which also sets `RecipientPreviewFilter` (lab: a mailbox user
/// without that parameter is refused).
const SEARCH_MAILBOX: &str = "/ecp/pickers/searchmailboxpicker.svc";
const PERSON_OR_GROUP: [u64; 15] = [1, 2, 4, 137438953472, 8, 16, 32, 128, 64, 32768, 256, 1024, 512, 2048, 2147483648];

/// `RecipientTypeDetails` name by bit (the cmdlet's `-RecipientTypeDetails` values).
const TYPE_NAMES: [(u64, &str); 20 + 7] = [
    (1, "UserMailbox"),
    (2, "LinkedMailbox"),
    (4, "SharedMailbox"),
    (8, "LegacyMailbox"),
    (16, "RoomMailbox"),
    (32, "EquipmentMailbox"),
    (64, "MailContact"),
    (128, "MailUser"),
    (256, "MailUniversalDistributionGroup"),
    (512, "MailNonUniversalGroup"),
    (1024, "MailUniversalSecurityGroup"),
    (2048, "DynamicDistributionGroup"),
    (4096, "PublicFolder"),
    (32768, "MailForestContact"),
    (2147483648, "RemoteUserMailbox"),
    (8589934592, "RemoteRoomMailbox"),
    (17179869184, "RemoteEquipmentMailbox"),
    (34359738368, "RemoteSharedMailbox"),
    (137438953472, "TeamMailbox"),
    (274877906944, "RemoteTeamMailbox"),
    // not in any picker's list; kept so the icon of any row resolves
    (65536, "User"),
    (131072, "Contact"),
    (1 << 24, "MailboxPlan"),
    (1 << 28, "RoomList"),
    (1 << 29, "DiscoveryMailbox"),
    (1 << 30, "RoleGroup"),
    (1 << 36, "PublicFolderMailbox"),
];

pub fn is_path(path: &str) -> bool {
    PICKERS.iter().any(|(p, _)| *p == path)
}

fn type_bit(name: &str) -> u64 {
    TYPE_NAMES.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)).map_or(0, |(b, _)| *b)
}

pub async fn call(host: &LiveHost, path: &str, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let Some(types) = PICKERS.iter().find(|(p, _)| *p == path).map(|(_, t)| *t) else { return Ok(None) };
    if !method.eq_ignore_ascii_case("GetList") {
        return Ok(None);
    }
    let args = parse_args("GetList", body)?;
    // `PrincipalPermission(Role = GetListRole)`
    if !host.is_in_role(GET_LIST_ROLE) || (path == SEARCH_MAILBOX && !host.is_in_role("Get-Recipient?RecipientPreviewFilter")) {
        return Err(Fault::denied());
    }
    get_list(host, types, &args).await.map(Some)
}

/// `RecipientPickerObject.RecipientType` (`ReducedRecipient.RecipientType`).
fn recipient_type(bit: u64) -> &'static str {
    match bit {
        1 | 2 | 4 | 8 | 16 | 32 | 137438953472 | 4096 | 68719476736 => "UserMailbox",
        64 | 32768 => "MailContact",
        128 => "MailUser",
        256 => "MailUniversalDistributionGroup",
        512 => "MailNonUniversalGroup",
        1024 => "MailUniversalSecurityGroup",
        2048 => "DynamicDistributionGroup",
        2147483648 | 8589934592 | 17179869184 | 34359738368 | 274877906944 => "MailUser",
        _ => "",
    }
}

/// `Icons.FromEnum(RecipientTypeDetails)`: `CommandSprite.GetCssClass(<id>)` (the table `ImageStyles` of `CommandSprite`).
fn sprite(bit: u64) -> &'static str {
    match bit {
        1 => "CommandSprite BE-CS",
        2 => "CommandSprite BB-CS",
        4 | 137438953472 => "CommandSprite CG-CS",
        8 => "CommandSprite BA-CS",
        16 => "CommandSprite CF-CS",
        32 => "CommandSprite AP-CS",
        64 | 32768 => "CommandSprite S-CS",
        128 => "CommandSprite BN-CS",
        256 | 512 | 1024 => "CommandSprite AA-CS",
        2048 => "CommandSprite AD-CS",
        4096 => "CommandSprite BM-CS",
        2147483648 | 8589934592 | 17179869184 | 34359738368 | 274877906944 => "CommandSprite CC-CS",
        _ => "",
    }
}

/// `Icons.GenerateIconAltText(RecipientTypeDetails)`: the resource string name.
fn alt_text_key(bit: u64) -> Option<&'static str> {
    Some(match bit {
        1 => "MailboxAltText",
        2 => "LinkedAltText",
        4 => "SharedAltText",
        8 => "LegacyAltText",
        16 => "RoomAltText",
        32 => "EquipmentAltText",
        64 | 32768 => "MailContactAltText",
        128 => "MailUserAltText",
        256 | 512 | 1024 => "DistributionGroupAltText",
        _ => return None,
    })
}

/// `RecipientFilter.TranslateToAnr` with a null search text: no filter text at all.
fn search_text(filter: &serde_json::Value) -> Option<String> {
    let o = filter.as_object()?;
    let text = o.iter().find(|(k, _)| k.eq_ignore_ascii_case("SearchText")).and_then(|(_, v)| v.as_str()).unwrap_or("");
    super::groups::search_filter(text)
}

/// The sortable properties of `RecipientPickerObject` (`BindingFlags.IgnoreCase | Instance | Public`).
fn is_sort_property(prop: &str) -> bool {
    ["DisplayName", "Alias", "RecipientType", "PrimarySmtpAddress", "DistinguishedName", "SpriteId", "IconAltText", "Identity"].iter().any(|n| n.eq_ignore_ascii_case(prop))
}

fn sort_key(row: &Row, prop: &str) -> Option<String> {
    let get = |n: &str| row.2.iter().find(|(k, _)| k == n).map(|(_, v)| v.to_text().to_lowercase());
    let p = ["DisplayName", "Alias", "RecipientType", "PrimarySmtpAddress", "DistinguishedName", "SpriteId", "IconAltText"].into_iter().find(|n| n.eq_ignore_ascii_case(prop));
    match p {
        Some(n) => get(n),
        None if prop.eq_ignore_ascii_case("Identity") => Some(match &row.1 {
            V::Id { display, .. } => display.to_lowercase(),
            _ => String::new(),
        }),
        None => None,
    }
}

async fn get_list(host: &LiveHost, types: &[u64], args: &super::Args) -> Result<String, Fault> {
    let filter = args.get("filter").cloned().unwrap_or(serde_json::Value::Null);
    let mut r = Results::new("RecipientPickerObject");
    // `DataSourceService.GetList(.., defaultSortProperty: "DisplayName")`: no sort options is the ascending sort of `DisplayName`
    let (prop, desc) = match args.get("sort").filter(|s| s.is_object()) {
        Some(s) => (
            s.get("PropertyName").and_then(|v| v.as_str()).unwrap_or("").to_owned(),
            s.get("Direction").and_then(serde_json::Value::as_i64) == Some(1),
        ),
        None => ("DisplayName".to_owned(), false),
    };
    // `ResultSizeFilter`: 500 unless the client sends `ResultSize`
    let size = filter.as_object().and_then(|o| o.iter().find(|(k, _)| k.eq_ignore_ascii_case("ResultSize"))).and_then(|(_, v)| v.as_i64()).unwrap_or(500);
    // `Unlimited<uint>` binding of a negative number (`Property` is the parameter, the message the inner exception's)
    if !(0..=i64::from(u32::MAX)).contains(&size) {
        r.cmdlets.push("Get-Recipient".to_owned());
        r.errors.push(crate::ddi::workflow::ErrRec {
            message: format!("Cannot convert value \"{size}\" to type \"System.UInt32\". Error: \"Value was either too large or too small for a UInt32.\""),
            property: Some("ResultSize".to_owned()),
            ..Default::default()
        });
        return Ok(r.json());
    }
    let mut params = vec![("ResultSize".to_owned(), Value::Int(size))];
    if let Some(f) = search_text(&filter) {
        params.push(("Filter".to_owned(), Value::Str(f)));
    }
    let names: Vec<String> = types.iter().filter_map(|b| TYPE_NAMES.iter().find(|(n, _)| n == b).map(|(_, n)| (*n).to_owned())).collect();
    params.push(("RecipientTypeDetails".to_owned(), Value::List(names)));
    let objs = r.run(host, "Get-Recipient", params).await;
    // `Strings.WarningMoreResultsAvailable` is shown as `ClientStrings.ListViewMoreResultsWarning`
    for w in &mut r.warnings {
        if w.starts_with("There are more results available than are currently displayed.") {
            *w = "There are more results available than are currently displayed.".to_owned();
        }
    }
    let Some(objs) = objs else { return Ok(r.json()) };
    let mut rows: Vec<Row> = objs
        .iter()
        .map(|o| {
            let f = |n: &str| super::groups::field(o, n).to_text();
            let name = Some(f("DisplayName")).filter(|d| !d.is_empty()).unwrap_or_else(|| f("Name"));
            let bit = type_bit(&f("RecipientTypeDetails"));
            let alt = alt_text_key(bit).and_then(|k| ExprHost::string(host, k)).unwrap_or_default();
            let ty = Some(f("RecipientType")).filter(|t| !t.is_empty()).unwrap_or_else(|| recipient_type(bit).to_owned());
            let id = V::Id { raw: f("Guid"), display: name.clone() };
            let m = vec![
                ("Alias".to_owned(), V::Str(f("Alias"))),
                ("DisplayName".to_owned(), V::Str(name)),
                ("DistinguishedName".to_owned(), V::Str(f("DistinguishedName"))),
                ("IconAltText".to_owned(), V::Str(alt)),
                ("PrimarySmtpAddress".to_owned(), V::Str(f("PrimarySmtpAddress"))),
                ("RecipientType".to_owned(), V::Str(ty)),
                ("SpriteId".to_owned(), V::Str(sprite(bit).to_owned())),
            ];
            ("RecipientPickerObject:ECP".to_owned(), id, m)
        })
        .collect();
    // `SortOptions.GetSortFunction`: a property the row type lacks is a fault; `OrderBy` and `OrderByDescending` are stable
    if !prop.is_empty() {
        if !is_sort_property(&prop) {
            return Err(Fault::Fault("The server can't sort by the requested property.".to_owned()));
        }
        if desc {
            rows.sort_by_key(|row| std::cmp::Reverse(sort_key(row, &prop)));
        } else {
            rows.sort_by_key(|row| sort_key(row, &prop));
        }
    }
    r.output = rows;
    Ok(r.json())
}
