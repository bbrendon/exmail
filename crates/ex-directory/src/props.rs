//! The properties of a recipient that filters, `Get-Recipient` and the property cmdlets know, and how they map to the
//! directory's attributes.

use crate::opath::{Kind, Schema};
use ex_store::attrs;

/// Properties stored as attributes: `(Exchange property, attribute)`. `CustomAttributeN` and
/// `ExtensionCustomAttributeN` are handled by [`attr_of`].
pub const ATTR_PROPS: &[(&str, &str)] = &[
    ("FirstName", attrs::FIRST_NAME),
    ("LastName", attrs::LAST_NAME),
    ("Initials", attrs::INITIALS),
    ("Department", attrs::DEPARTMENT),
    ("Company", attrs::COMPANY),
    ("Office", attrs::OFFICE),
    ("Title", attrs::TITLE),
    ("Phone", attrs::PHONE),
    ("MobilePhone", attrs::MOBILE),
    ("Fax", attrs::FAX),
    ("HomePhone", attrs::HOME_PHONE),
    ("WebPage", attrs::WEB_PAGE),
    ("City", attrs::CITY),
    ("StateOrProvince", attrs::STATE),
    ("CountryOrRegion", attrs::COUNTRY),
    ("PostalCode", attrs::POSTAL_CODE),
    ("StreetAddress", attrs::STREET),
    ("Notes", attrs::NOTES),
    ("Manager", attrs::MANAGER),
    ("ResourceCapacity", attrs::CAPACITY),
    ("ResourceCustom", attrs::RESOURCE_CUSTOM),
];

/// The attribute that holds a settable property (`Department`, `CustomAttribute3`, ...).
pub fn attr_of(prop: &str) -> Option<String> {
    if let Some((_, a)) = ATTR_PROPS
        .iter()
        .find(|(p, _)| p.eq_ignore_ascii_case(prop))
    {
        return Some((*a).to_owned());
    }
    let lower = prop.to_ascii_lowercase();
    if let Some(n) = lower
        .strip_prefix("extensioncustomattribute")
        .and_then(|n| n.parse::<u8>().ok())
        .filter(|n| (1..=5).contains(n))
    {
        return Some(attrs::extension_custom_attribute(n));
    }
    lower
        .strip_prefix("customattribute")
        .and_then(|n| n.parse::<u8>().ok())
        .filter(|n| (1..=15).contains(n))
        .map(attrs::custom_attribute)
}

const TEXT: &[&str] = &[
    "Alias",
    "Name",
    "DisplayName",
    "PrimarySmtpAddress",
    "WindowsEmailAddress",
    "EmailAddresses",
    "ExternalEmailAddress",
    "FirstName",
    "LastName",
    "Initials",
    "Department",
    "Company",
    "Office",
    "Title",
    "Phone",
    "MobilePhone",
    "Fax",
    "HomePhone",
    "WebPage",
    "City",
    "StateOrProvince",
    "CountryOrRegion",
    "PostalCode",
    "StreetAddress",
    "Notes",
    "Manager",
    "ResourceCustom",
    "ResourceMetaData",
    "ResourceSearchProperties",
    "ObjectClass",
    "ObjectCategory",
    "UserPrincipalName",
    "SamAccountName",
    "CustomAttribute1",
    "CustomAttribute2",
    "CustomAttribute3",
    "CustomAttribute4",
    "CustomAttribute5",
    "CustomAttribute6",
    "CustomAttribute7",
    "CustomAttribute8",
    "CustomAttribute9",
    "CustomAttribute10",
    "CustomAttribute11",
    "CustomAttribute12",
    "CustomAttribute13",
    "CustomAttribute14",
    "CustomAttribute15",
    "ExtensionCustomAttribute1",
    "ExtensionCustomAttribute2",
    "ExtensionCustomAttribute3",
    "ExtensionCustomAttribute4",
    "ExtensionCustomAttribute5",
];

const BOOL: &[&str] = &[
    "HiddenFromAddressListsEnabled",
    "RequireSenderAuthenticationEnabled",
    "EmailAddressPolicyEnabled",
    "UMEnabled",
];

/// The filterable properties of a recipient.
// Only the ones the directory
// can hold are listed; any other name is refused like an unknown property.
pub struct RecipientSchema;

impl Schema for RecipientSchema {
    fn lookup(&self, name: &str) -> Option<(&'static str, Kind)> {
        let name = name.trim();
        if let Some(p) = TEXT.iter().find(|p| p.eq_ignore_ascii_case(name)) {
            return Some((p, Kind::Text));
        }
        if let Some(p) = BOOL.iter().find(|p| p.eq_ignore_ascii_case(name)) {
            return Some((p, Kind::Bool));
        }
        match name.to_ascii_lowercase().as_str() {
            "recipienttype" => Some(("RecipientType", Kind::RecipientType)),
            "recipienttypedetails" => Some(("RecipientTypeDetails", Kind::RecipientTypeDetails)),
            "recipienttypedetailsvalue" => {
                Some(("RecipientTypeDetailsValue", Kind::RecipientTypeDetails))
            }
            "resourcecapacity" => Some(("ResourceCapacity", Kind::Int)),
            "guid" => Some(("Guid", Kind::Guid)),
            "exchangeguid" => Some(("ExchangeGuid", Kind::Guid)),
            "archiveguid" => Some(("ArchiveGuid", Kind::Guid)),
            "members" => Some(("Members", Kind::Dn)),
            "memberofgroup" => Some(("MemberOfGroup", Kind::Dn)),
            "managedby" => Some(("ManagedBy", Kind::Dn)),
            "directreports" => Some(("DirectReports", Kind::Dn)),
            "database" => Some(("Database", Kind::Dn)),
            "distinguishedname" => Some(("DistinguishedName", Kind::Dn)),
            "id" => Some(("Id", Kind::Dn)),
            _ => None,
        }
    }
}

/// The filterable properties of `Get-Mailbox`: a recipient's plus the mailbox-only `IsInactiveMailbox`.
pub struct MailboxSchema;

impl Schema for MailboxSchema {
    fn lookup(&self, name: &str) -> Option<(&'static str, Kind)> {
        if name.trim().eq_ignore_ascii_case("IsInactiveMailbox") {
            return Some(("IsInactiveMailbox", Kind::Bool));
        }
        RecipientSchema.lookup(name)
    }
}
