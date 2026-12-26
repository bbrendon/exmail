//! `ValidatorInfo`: what the page's input validation is told about a property (`Validators` of a Get answer).
//! Lab (2026-12-22): `analysis/live/ecp/bodies/n-get.json`.
//! exmail has no AD schema, so the constraints of a data type's properties are a table here (`for_property`); a type that is
//! not in the table has none (an empty `Validators` dictionary, as the base `Workflow` gives).

use crate::fault::js_string;

#[derive(Debug, Clone, PartialEq)]
pub enum Validator {
    /// `IsMandatory`.
    Required,
    NoLeadingOrTrailingWhitespace,
    ContainingNonWhitespace,
    /// `StringLengthConstraint`.
    StringLength { min: i32, max: i32 },
    /// `ADObjectNameStringLengthConstraint`.
    AdObjectNameLength { min: i32, max: i32 },
    /// `ADObjectNameCharacterConstraint`: the characters the name must not contain.
    AdObjectNameCharacter(&'static str),
    /// `RegexConstraint` (`Options` is empty for the default `RegexOptions.None`).
    Regex { pattern: &'static str, description: &'static str },
    /// `CharactersConstraint`: the characters the value may contain; `show_as_valid` is the `ShowAsValid` member.
    Characters { chars: String, show_as_valid: bool },
    /// `RangeConstraint<int>` of an `Unlimited<int>` property (`RangeNumberValidatorInfo`).
    RangeNumber { max: i64, min: i64, accept_null: bool, accept_unlimited: bool },
    /// `CollectionItemValidator` of a multi-valued property: the constraint every item must meet.
    CollectionItem(Box<Validator>),
}

impl Validator {
    /// The member order of `DataContractJsonSerializer`: `__type`, the base `Type`, then the derived members alphabetically.
    pub fn json(&self) -> String {
        match self {
            Validator::Required => info("RequiredFieldValidatorInfo", "RequiredFieldValidator", ""),
            Validator::NoLeadingOrTrailingWhitespace => info("NoLeadingOrTrailingWhitespaceValidatorInfo", "NoLeadingOrTrailingWhitespaceValidator", ""),
            Validator::ContainingNonWhitespace => info("ContainingNonWhitespaceValidatorInfo", "ContainingNonWhitespaceValidator", ""),
            Validator::StringLength { min, max } => info("StringLengthValidatorInfo", "StringLengthValidator", &format!(",\"MaxLength\":{max},\"MinLength\":{min}")),
            Validator::AdObjectNameLength { min, max } => info("ADObjectNameStringLengthValidatorInfo", "ADObjectNameStringLengthValidator", &format!(",\"MaxLength\":{max},\"MinLength\":{min}")),
            Validator::AdObjectNameCharacter(chars) => {
                // `ValidatorHelper.ToVisibleString`: control characters as `'0xNN'`, others quoted.
                let shown: Vec<String> = chars.chars().map(|c| if c.is_control() { format!("'0x{:02X}'", c as u32) } else { format!("'{c}'") }).collect();
                info(
                    "ADObjectNameCharacterValidatorInfo",
                    "ADObjectNameCharacterValidator",
                    &format!(",\"DisplayCharacters\":{},\"InvalidCharacters\":{}", js_string(&shown.join(",")), js_string(chars)),
                )
            }
            Validator::Regex { pattern, description } => info(
                "RegexValidatorInfo",
                "RegexValidator",
                &format!(",\"Options\":\"\",\"Pattern\":{},\"PatternDescription\":{}", js_string(pattern), js_string(description)),
            ),
            Validator::RangeNumber { max, min, accept_null, accept_unlimited } => {
                info("RangeNumberValidatorInfo", "RangeNumberValidator", &format!(",\"AcceptNull\":{accept_null},\"AcceptUnlimted\":{accept_unlimited},\"MaxValue\":{max},\"MinValue\":{min}"))
            }
            Validator::CollectionItem(item) => info("CollectionItemValidatorInfo", "CollectionItemValidator", &format!(",\"ItemValidator\":{}", item.json())),
            Validator::Characters { chars, show_as_valid } => {
                let shown: Vec<String> = chars.chars().map(|c| if c.is_control() { format!("'0x{:02X}'", c as u32) } else { format!("'{c}'") }).collect();
                info(
                    "CharactersConstraintValidatorInfo",
                    "CharactersConstraintValidator",
                    &format!(",\"Characters\":{},\"DisplayCharacters\":{},\"ShowAsValid\":{show_as_valid}", js_string(chars), js_string(&shown.join(","))),
                )
            }
        }
    }
}

fn info(class: &str, ty: &str, rest: &str) -> String {
    format!("{{\"__type\":\"{class}:ECP\",\"Type\":\"{ty}\"{rest}}}")
}

/// `ADObjectSchema.Name` of a configuration object: 1 to 64 characters (`ADObjectNameStringLengthConstraint`), no NUL or line feed.
fn ad_object_name() -> Vec<Validator> {
    vec![
        Validator::NoLeadingOrTrailingWhitespace,
        Validator::AdObjectNameLength { min: 1, max: 64 },
        Validator::ContainingNonWhitespace,
        Validator::AdObjectNameCharacter("\0\n"),
    ]
}

fn len(min: i32, max: i32) -> Vec<Validator> {
    vec![Validator::StringLength { min, max }]
}

/// `ADRecipientSchema.Alias`: 1 to 64 characters of the mail-nickname set.
fn alias() -> Vec<Validator> {
    let chars: String = ('a'..='z').chain('A'..='Z').chain('0'..='9').chain("!#$%&'*+-/=?^_`{|}~.".chars()).chain('\u{a1}'..='\u{ff}').collect();
    vec![
        Validator::StringLength { min: 1, max: 64 },
        Validator::Regex {
            pattern: r"^[!#%&'=`~\$\*\+\-\/\?\^\{\|\}a-zA-Z0-9_\u00A1-\u00FF]+(\.[!#%&'=`~\$\*\+\-\/\?\^\{\|\}a-zA-Z0-9_\u00A1-\u00FF]+)*$",
            description: "Strings formed with characters from A to Z (uppercase or lowercase), digits from 0 to 9, !, #, $, %, &, ', *, +, -, /, =, ?, ^, _, `, {, |, } or ~. One or more periods may be embedded in an alias, but each period should be preceded and followed by at least one of the other characters. Unicode characters from U+00A1 to U+00FF are also valid in an alias, but they will be mapped to a best-fit US-ASCII string in the e-mail address, which is generated from such an alias.",
        },
        Validator::Characters { chars, show_as_valid: true },
    ]
}

/// The validators of `property` of the data type `type_name` (the last name of the .NET type), as the lab shows them.
pub fn for_property(type_name: &str, property: &str) -> Vec<Validator> {
    // `Contact` and `User` share the person properties (`ADOrgPersonSchema`).
    let type_name = if type_name == "Contact" { "User" } else { type_name };
    match (type_name, property.to_ascii_lowercase().as_str()) {
        // `AcceptedDomainSchema.DomainName`: mandatory `SmtpDomainWithSubdomains`, at most 362 characters.
        // `Servers.xaml` and `Databases.xaml` (lab 2026-12-24)
        ("ExchangeServer", "name") => ad_object_name(),
        ("ExchangeServer", "productid") => len(0, 100),
        ("Pop3AdConfiguration" | "PopImapAdConfiguration", "banner") => len(0, 1024),
        ("Pop3AdConfiguration" | "PopImapAdConfiguration", "maxconnections" | "maxconnectionfromsingleip" | "maxconnectionsperuser") => {
            vec![Validator::RangeNumber { max: 2_147_483_647, min: 1, accept_null: false, accept_unlimited: false }]
        }
        ("Pop3AdConfiguration", "maxcommandsize") => vec![Validator::RangeNumber { max: 1024, min: 40, accept_null: false, accept_unlimited: false }],
        ("MailboxDatabase", "name") => vec![
            Validator::NoLeadingOrTrailingWhitespace,
            Validator::AdObjectNameLength { min: 1, max: 64 },
            Validator::ContainingNonWhitespace,
            Validator::AdObjectNameCharacter("\\/=;\0\n"),
        ],
        ("MailboxDatabase", "edbfilepath") => vec![Validator::Required, Validator::NoLeadingOrTrailingWhitespace],
        ("MailboxDatabase", "server") => vec![Validator::Required],
        ("MailboxDatabase", "logfolderpath") => vec![Validator::StringLength { min: 0, max: 247 }, Validator::NoLeadingOrTrailingWhitespace],
        ("AcceptedDomain", "name") => ad_object_name(),
        ("AcceptedDomain", "domainname") => vec![Validator::Required, Validator::StringLength { min: 0, max: 362 }],
        // `Mailbox` / `User` objects of the properties dialog (lab `EditMailbox.aspx` preload, 2026-12-22).
        ("User", "firstname" | "lastname") => len(0, 64),
        ("User", "initials") => len(0, 6),
        ("User", "name") => ad_object_name(),
        ("User", "windowsliveid") => len(0, 256),
        ("Mailbox", "displayname") => vec![Validator::StringLength { min: 1, max: 256 }, Validator::NoLeadingOrTrailingWhitespace],
        ("Mailbox", "userprincipalname") => len(0, 1024),
        ("Mailbox" | "MailUser" | "MailContact", p) if p.starts_with("customattribute") => match p["customattribute".len()..].parse::<u8>() {
            Ok(1..=10) => len(0, 1024),
            Ok(11..=15) => len(0, 2048),
            _ => Vec::new(),
        },
        ("Mailbox", "alias") => alias(),
        // `Mailbox` / `CASMailbox` of the mailbox features tab (lab `GetObject MailboxFeatures`, 2026-12-22). The archive name list carries
        // its item constraint twice in the lab (the property's own constraint and the collection's).
        ("Mailbox", "retentionurl") => len(0, 2048),
        ("Mailbox", "retentioncomment" | "litigationholdowner" | "archivedomain") => len(0, 1024),
        ("Mailbox", "recipientlimits") => vec![Validator::RangeNumber { max: 2_147_483_647, min: 0, accept_null: false, accept_unlimited: true }],
        ("Mailbox", "archivename") => vec![Validator::CollectionItem(Box::new(Validator::StringLength { min: 0, max: 512 })); 2],
        ("CASMailbox", "activesyncalloweddeviceids") => vec![Validator::CollectionItem(Box::new(Validator::StringLength { min: 0, max: 256 }))],
        // `MobileMailboxPolicySchema` (lab `GetObject` of `MobileDeviceMailboxPolicyService`, 2026-12-23).
        ("MobileMailboxPolicy", "name") => ad_object_name(),
        ("MobileMailboxPolicy", "minpasswordcomplexcharacters") => vec![Validator::RangeNumber { max: 4, min: 1, accept_null: false, accept_unlimited: false }],
        ("MobileMailboxPolicy", "minpasswordlength") => vec![Validator::RangeNumber { max: 16, min: 1, accept_null: true, accept_unlimited: false }],
        ("MobileMailboxPolicy", "maxpasswordfailedattempts") => vec![Validator::RangeNumber { max: 16, min: 4, accept_null: false, accept_unlimited: true }],
        ("MobileMailboxPolicy", "passwordhistory") => vec![Validator::RangeNumber { max: 50, min: 0, accept_null: false, accept_unlimited: false }],
        // `ReceiveConnector` / `SmtpSendConnectorConfig` of the connector pages (lab `GetObjectForNew`/`GetObject`, 2026-12-23).
        ("ReceiveConnector" | "SmtpSendConnectorConfig", "name") => ad_object_name(),
        ("ReceiveConnector" | "SmtpSendConnectorConfig", "comment") => len(0, 1024),
        ("ReceiveConnector", "maxlocalhopcount") => vec![Validator::RangeNumber { max: 50, min: 0, accept_null: false, accept_unlimited: false }],
        ("ReceiveConnector", "maxhopcount") => vec![Validator::RangeNumber { max: 500, min: 1, accept_null: false, accept_unlimited: false }],
        ("ReceiveConnector", "remoteipranges" | "bindings") => vec![Validator::Required],
        ("ReceiveConnector", "transportrole") => vec![Validator::RangeNumber { max: 2_147_483_647, min: -2_147_483_648, accept_null: false, accept_unlimited: false }],
        // `DistributionGroup` / `WindowsGroup` of UniversalGroups (lab `GetObject`, 2026-12-22).
        ("DistributionGroup", "displayname") => vec![Validator::StringLength { min: 1, max: 256 }, Validator::NoLeadingOrTrailingWhitespace],
        ("DistributionGroup", "name") => ad_object_name(),
        ("DistributionGroup", "alias") => alias(),
        ("DistributionGroup", "emailaddresses") => vec![Validator::CollectionItem(Box::new(Validator::StringLength { min: 0, max: 1123 })); 2],
        ("WindowsGroup", "notes") => len(0, 1024),
        // `ResourceMailboxService` (lab `GetObject`, 2026-12-22): the booking limits are text variables with a range, the capacity may be empty.
        ("CalendarConfiguration", "bookingwindowindays") => vec![Validator::RangeNumber { max: 1080, min: 0, accept_null: false, accept_unlimited: false }],
        ("CalendarConfiguration", "maximumdurationinminutes") => vec![Validator::RangeNumber { max: 2_147_483_647, min: 0, accept_null: false, accept_unlimited: false }],
        ("Mailbox", "resourcecapacity") => vec![Validator::RangeNumber { max: 2_147_483_647, min: 0, accept_null: true, accept_unlimited: false }],
        ("Mailbox", "name") => ad_object_name(),
        ("Mailbox", "emailaddresses") => vec![Validator::CollectionItem(Box::new(Validator::StringLength { min: 0, max: 1123 })); 2],
        ("ReducedRecipient", "displayname") => vec![Validator::StringLength { min: 1, max: 256 }, Validator::NoLeadingOrTrailingWhitespace],
        // `MailContact` of MailContact.xaml (lab `GetObject`, 2026-12-22).
        ("MailContact", "alias") => alias(),
        ("MailContact", "displayname") => vec![Validator::StringLength { min: 1, max: 256 }, Validator::NoLeadingOrTrailingWhitespace],
        ("MailContact", "externalemailaddress") => len(0, 1123),
        ("MailContact", "emailaddresses") => vec![Validator::CollectionItem(Box::new(Validator::StringLength { min: 0, max: 1123 })); 2],
        // `MailUser` of MailUserService (lab `GetObject`, 2026-12-22).
        ("MailUser", "displayname") => vec![Validator::StringLength { min: 1, max: 256 }, Validator::NoLeadingOrTrailingWhitespace],
        ("MailUser", "name") => ad_object_name(),
        ("MailUser", "externalemailaddress") => len(0, 1123),
        ("MailUser", "userprincipalname") => len(0, 1024),
        ("MailUser", "windowsliveid") => len(0, 256),
        ("User", "streetaddress" | "notes") => len(0, 1024),
        ("User", "city" | "stateorprovince" | "office" | "title" | "department") => len(0, 128),
        ("User", "postalcode") => len(0, 40),
        ("User", "phone" | "mobilephone" | "fax" | "homephone") => len(0, 64),
        ("User", "webpage") => len(0, 2048),
        ("User", "company") => len(0, 256),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_shapes_match_the_lab() {
        assert_eq!(
            Validator::AdObjectNameCharacter("\0\n").json(),
            r#"{"__type":"ADObjectNameCharacterValidatorInfo:ECP","Type":"ADObjectNameCharacterValidator","DisplayCharacters":"'0x00','0x0A'","InvalidCharacters":"\u0000\u000a"}"#
        );
        assert_eq!(Validator::StringLength { min: 0, max: 362 }.json(), r#"{"__type":"StringLengthValidatorInfo:ECP","Type":"StringLengthValidator","MaxLength":362,"MinLength":0}"#);
        // Lab: a `Mailbox` `Name` of ResourceMailboxService is validated (ad object name), so it is not empty.
        assert!(!for_property("Mailbox", "Name").is_empty());
        assert_eq!(for_property("Mailbox", "CustomAttribute12"), vec![Validator::StringLength { min: 0, max: 2048 }]);
    }
}
