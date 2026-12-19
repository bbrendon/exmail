//! `Get-OfflineAddressBook` and `Update-OfflineAddressBook`.
//!
//! This server has the one default OAB, `\Default Offline Address Book` (the OAB `ex-mapi` generates and serves).

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out};
use chrono::{DateTime, Local};
use ex_store::OabInfo;

/// The name of the default OAB of a new Exchange organization.
const NAME: &str = "Default Offline Address Book";
/// The OAB's only address list.
const ADDRESS_LIST: &str = "\\Default Global Address List";

/// The format.ps1xml view of `OfflineAddressBookPresentationObject`.
const VIEW: &[&str] = &["Name", "Versions", "AddressLists"];

/// The generating mailbox: the organization mailbox of Exchange (analysis/live/offline-address-book.txt).
const GENERATING_MAILBOX: &str = "SystemMailbox{bb558c35-97f1-4cb9-8ff7-d53741dc928c}";
/// `ConfiguredAttributes` as `Name, Option`, in the order the lab Exchange SE lists them.
const CONFIGURED: &[(&str, &str)] = &[
    ("OfficeLocation", "ANR"),
    ("ProxyAddresses", "ANR"),
    ("PhoneticGivenName", "ANR"),
    ("GivenName", "ANR"),
    ("PhoneticSurname", "ANR"),
    ("Surname", "ANR"),
    ("Account", "ANR"),
    ("PhoneticDisplayName", "ANR"),
    ("DisplayName", "ANR"),
    ("ExternalDirectoryObjectId", "Value"),
    ("ExternalMemberCount", "Value"),
    ("TotalMemberCount", "Value"),
    ("ModerationEnabled", "Value"),
    ("MailboxGuid", "Value"),
    ("DelivContLength", "Value"),
    ("MailTipTranslations", "Value"),
    ("ObjectGuid", "Value"),
    ("DisplayTypeEx", "Value"),
    ("DisplayNamePrintableAnsi", "Value"),
    ("HomeMdbA", "Value"),
    ("Certificate", "Value"),
    ("UserSMimeCertificate", "Value"),
    ("UserCertificate", "Value"),
    ("Comment", "Value"),
    ("PagerTelephoneNumber", "Value"),
    ("AssistantTelephoneNumber", "Value"),
    ("MobileTelephoneNumber", "Value"),
    ("PrimaryFaxNumber", "Value"),
    ("Home2TelephoneNumberMv", "Value"),
    ("Business2TelephoneNumberMv", "Value"),
    ("HomeTelephoneNumber", "Value"),
    ("TargetAddress", "Value"),
    ("PhoneticDepartmentName", "Value"),
    ("DepartmentName", "Value"),
    ("Assistant", "Value"),
    ("PhoneticCompanyName", "Value"),
    ("CompanyName", "Value"),
    ("Title", "Value"),
    ("Country", "Value"),
    ("PostalCode", "Value"),
    ("StateOrProvince", "Value"),
    ("Locality", "Value"),
    ("StreetAddress", "Value"),
    ("Initials", "Value"),
    ("BusinessTelephoneNumber", "Value"),
    ("SendRichInfo", "Value"),
    ("ObjectType", "Value"),
    ("DisplayType", "Value"),
    ("RejectMessagesFromDLMembers", "Indicator"),
    ("AcceptMessagesOnlyFromDLMembers", "Indicator"),
    ("RejectMessagesFrom", "Indicator"),
    ("AcceptMessagesOnlyFrom", "Indicator"),
    ("UmSpokenName", "Indicator"),
    ("ThumbnailPhoto", "Indicator"),
];

/// `Schedule.ToString()` of the default OAB: daily, a quarter of an hour from 5 AM.
fn schedule() -> Vec<String> {
    ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
        .iter()
        .map(|d| format!("{d}.5:00 AM-{d}.5:15 AM"))
        .collect()
}

/// A `DateTime?` the way the shell prints it (`12/7/2026 5:00:00 AM`), local or UTC.
fn time(secs: Option<i64>, utc: bool) -> Cell {
    const F: &str = "%-m/%-d/%Y %-I:%M:%S %p";
    match secs.and_then(|s| DateTime::from_timestamp(s, 0)) {
        Some(t) if utc => Cell::text(t.format(F).to_string()),
        Some(t) => Cell::text(t.with_timezone(&Local).format(F).to_string()),
        None => Cell::Empty,
    }
}

fn object(ctx: &Ctx<'_>, info: &OabInfo) -> Obj {
    let domain = ctx.env.default_domain();
    let dc: Vec<String> = domain.split('.').map(|l| format!("DC={l}")).collect();
    let short = ctx
        .env
        .hostname
        .split('.')
        .next()
        .unwrap_or(&ctx.env.hostname)
        .to_ascii_uppercase();
    let changed = info.last_touched.or(Some(info.created));
    let configured = CONFIGURED.iter().map(|(n, o)| format!("{n}, {o}"));
    // The property order of `Get-OfflineAddressBook | Format-List *` on the lab Exchange SE.
    Obj::new()
        .with("Server", Cell::Empty)
        .with("GeneratingMailbox", Cell::text(ctx.env.identity(GENERATING_MAILBOX)))
        .with("AddressLists", Cell::multi([ADDRESS_LIST]))
        .with("Versions", Cell::multi(["Version4"]))
        .with("IsDefault", Cell::Bool(true))
        .with("PublicFolderDatabase", Cell::Empty)
        .with("PublicFolderDistributionEnabled", Cell::Bool(false))
        .with("GlobalWebDistributionEnabled", Cell::Bool(false))
        .with("WebDistributionEnabled", Cell::Bool(true))
        .with("ShadowMailboxDistributionEnabled", Cell::Bool(false))
        .with("UseE14SortOrder", Cell::Bool(false))
        .with("UseE14SortOrderOrdinal", Cell::Bool(false))
        .with("UseOrdinalSortedMultivaluedProperties", Cell::Bool(true))
        .with("LastTouchedTime", time(info.last_touched, false))
        .with("LastRequestedTime", time(info.last_requested, false))
        .with("LastFailedTime", Cell::Empty)
        .with("LastNumberOfRecords", info.last_records.map_or(Cell::Empty, Cell::Int))
        .with("HttpHomeMdbLastProcessedBucket", Cell::Int(1000))
        .with("LastGeneratingData", Cell::Empty)
        .with("MaxBinaryPropertySize", Cell::Int(32768))
        .with("MaxMultivaluedBinaryPropertySize", Cell::Int(65536))
        .with("MaxStringPropertySize", Cell::Int(3400))
        .with("MaxMultivaluedStringPropertySize", Cell::Int(65536))
        .with("ConfiguredAttributes", Cell::multi(configured))
        .with("DiffRetentionPeriod", Cell::Int(30))
        .with("Schedule", Cell::Multi(schedule()))
        .with("VirtualDirectories", Cell::multi([format!("{short}\\OAB (Default Web Site)"), format!("{short}\\OAB (Exchange Back End)")]))
        .with("AdminDisplayName", Cell::Empty)
        .with("FullOabDownloadPreventionThreshold", Cell::Int(0))
        .with("ZipOabFilesBeforeUploading", Cell::Bool(false))
        .with("Identity", Cell::text(format!("\\{NAME}")))
        .with("IsValid", Cell::Bool(true))
        .with("ExchangeVersion", Cell::text("0.20 (15.0.0.0)"))
        .with("Name", Cell::text(NAME))
        .with(
            "DistinguishedName",
            Cell::text(format!("CN={NAME},CN=Offline Address Lists,CN=Address Lists Container,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}", dc.join(","))),
        )
        .with("Guid", Cell::text(info.guid.to_string()))
        .with("ObjectCategory", Cell::text(format!("{domain}/Configuration/Schema/ms-Exch-OAB")))
        .with("ObjectClass", Cell::multi(["top", "msExchOAB"]))
        .with("WhenChanged", time(changed, false))
        .with("WhenCreated", time(Some(info.created), false))
        .with("WhenChangedUTC", time(changed, true))
        .with("WhenCreatedUTC", time(Some(info.created), true))
        .with("OrganizationId", Cell::Empty)
        .with("Id", Cell::text(format!("\\{NAME}")))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("ObjectState", Cell::text("Unchanged"))
}

/// `OfflineAddressBookIdParameter`: the name (with or without the leading `\`) or the GUID, case-insensitive.
fn matches(info: &OabInfo, ident: &str) -> bool {
    let i = ident.trim();
    let i = i.strip_prefix('\\').unwrap_or(i);
    let guid = info.guid.to_string();
    i.eq_ignore_ascii_case(NAME) || i.trim_matches(['{', '}']).eq_ignore_ascii_case(&guid)
}

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!(
        "The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.",
        ctx.env.hostname
    ))
}

pub(crate) async fn get_oab(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let info = ctx.store.oab_info().await?;
    // The OAB of an
    // Exchange 2013 or later organization has no server, so the filter matches nothing (lab capture).
    if let Some(server) = b.str("Server") {
        let host = ctx.env.hostname.as_str();
        let short = host.split('.').next().unwrap_or(host);
        if !server.eq_ignore_ascii_case(host) && !server.eq_ignore_ascii_case(short) {
            return Err(Error::new(format!(
                "Exchange server \"{server}\" was not found. Please make sure you typed the name correctly."
            )));
        }
        return Ok(Out::table(Vec::new(), VIEW));
    }
    if let Some(ident) = b.str("Identity")
        && !matches(&info, ident)
    {
        return Err(not_found(ctx, ident));
    }
    Ok(Out::table(vec![object(ctx, &info)], VIEW))
}

pub(crate) async fn update_oab(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let info = ctx.store.oab_info().await?;
    let ident = b.str("Identity").unwrap_or_default();
    if !matches(&info, ident) {
        return Err(not_found(ctx, ident));
    }
    // The files are always rebuilt here; the sequence number moves when the records changed.
    ctx.store.oab_request_regeneration().await?;
    Ok(Out::none())
}
