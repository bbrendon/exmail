//! Remote domains (`Get-/New-/Set-/Remove-RemoteDomain`): what the organization lets out to other domains.
//!
//! Enforced by
//! the categorizer: `MsgTypeRestriction.ExternalRecipientMessageTypeCheck` (DeliveryReportEnabled, NDREnabled,
//! MeetingForwardNotificationEnabled, AutoReplyEnabled, AutoForwardEnabled) and `OofRestriction`
//! (`AllowedOOFType`, `IsInternal`), see [`MsgType`], [`external_block`] and [`internal_block`]; and by
//! `DsnGenerator` (`NDRDiagnosticInfoEnabled`). The content conversion settings (`ContentType`, `CharacterSet`,
//! `NonMimeCharacterSet`, `TNEFEnabled`, `LineWrapSize`, ...) are stored and shown only: exmail relays MIME as it is.
//! Lab `Get-RemoteDomain` of a new Exchange SE organization: analysis/live/smtp-forwarding-lab.txt.

use ex_store::{Loaded, Shape};
use ex_store::Store;
use serde::{Deserialize, Serialize};

const KEY: &str = "remote_domains";
/// The key of the first version, which held only the `Default` domain's two message type flags.
const LEGACY_KEY: &str = "remote_domain_default";

/// `NewRemoteDomain.MaxRemoteDomains` (`TransportInvariantConfig.LimitRemoteDomains`).
pub const MAX_REMOTE_DOMAINS: usize = 200;

/// `AllowedOOFType` (`AcceptMessageType` bits `LegacyOOF` 1, `BlockOOF` 0x20, `InternalDomain` 0x40).
pub const ALLOWED_OOF_TYPES: &[&str] = &["External", "InternalLegacy", "ExternalLegacy", "None"];
/// `ContentType` (`Microsoft.Exchange.Data.Directory.SystemConfiguration.ContentType`).
pub const CONTENT_TYPES: &[&str] = &["MimeHtmlText", "MimeText", "MimeHtml"];
/// `ByteEncoderTypeFor7BitCharsetsEnum`.
pub const BYTE_ENCODERS: &[&str] = &[
    "Use7Bit",
    "UseQP",
    "UseBase64",
    "UseQPHtmlDetectTextPlain",
    "UseBase64HtmlDetectTextPlain",
    "UseQPHtml7BitTextPlain",
    "UseBase64Html7BitTextPlain",
    "Undefined",
];
/// `PreferredInternetCodePageForShiftJisEnum`.
pub const SHIFT_JIS_CODE_PAGES: &[&str] = &["Undefined", "Iso2022Jp", "Esc2022Jp", "Sio2022Jp"];

/// `DomainContentConfig.CharacterSetList`: the values `CharacterSet` and `NonMimeCharacterSet` accept (and "").
pub const CHARACTER_SETS: &[&str] = &[
    "big5",
    "din_66003",
    "euc-jp",
    "euc-kr",
    "gb18030",
    "gb2312",
    "hz-gb-2312",
    "iso-2022-jp",
    "iso-2022-kr",
    "iso-8859-1",
    "iso-8859-13",
    "iso-8859-15",
    "iso-8859-2",
    "iso-8859-3",
    "iso-8859-4",
    "iso-8859-5",
    "iso-8859-6",
    "iso-8859-7",
    "iso-8859-8",
    "iso-8859-9",
    "koi8-r",
    "koi8-u",
    "ks_c_5601-1987",
    "ns_4551-1",
    "sen_850200_b",
    "shift_jis",
    "utf-7",
    "utf-8",
    "windows-1250",
    "windows-1251",
    "windows-1252",
    "windows-1253",
    "windows-1254",
    "windows-1255",
    "windows-1256",
    "windows-1257",
    "windows-1258",
    "windows-874",
];

/// `DomainContentConfig.ThrowOnInvalidCharset` text (`DirectoryStrings.InvalidCharacterSet`).
pub fn invalid_charset_text(v: &str) -> String {
    format!("'{v}' is not a supported value for NonMimeCharacterSet or CharacterSet. Supported values include: {}.", CHARACTER_SETS.join(", "))
}

/// Whether `v` is stored as given: `DomainContentConfig.IsValidCharset` (the empty value is the "None" entry).
pub fn valid_charset(v: &str) -> bool {
    v.is_empty() || CHARACTER_SETS.iter().any(|c| c.eq_ignore_ascii_case(v))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteDomain {
    /// The object name (`Identity`).
    pub name: String,
    /// `SmtpDomainWithSubdomains`: `*`, `contoso.com` or `*.contoso.com` (lower case).
    pub domain_name: String,
    /// The `AcceptMessageType` bits `AllowedOOFType` and `IsInternal` share: LegacyOOF 1, BlockOOF 0x20,
    /// InternalDomain 0x40 (see [`RemoteDomain::allowed_oof_type`]).
    pub oof_bits: u32,
    /// Automatic replies of inbox rules (`IPM.Note.Rules.ReplyTemplate.*`, `ResolverMessageType.AutoReply`) may go to
    /// the domain. Out-of-office replies are not of this type (`AllowedOOFType` governs them).
    pub auto_reply_enabled: bool,
    /// Auto-forwarded messages (mailbox forwarding, rule forwards and redirects) may go to the domain.
    pub auto_forward_enabled: bool,
    pub delivery_report_enabled: bool,
    pub ndr_enabled: bool,
    pub meeting_forward_notification_enabled: bool,
    pub target_delivery_domain: bool,
    pub use_simple_display_name: bool,
    pub ndr_diagnostic_info_enabled: bool,
    pub content_type: String,
    pub display_sender_name: bool,
    pub character_set: String,
    pub non_mime_character_set: String,
    pub byte_encoder_type_for_7bit_charsets: String,
    pub preferred_internet_code_page_for_shift_jis: String,
    pub required_charset_coverage: Option<u32>,
    pub tnef_enabled: Option<bool>,
    /// `None` is `Unlimited`.
    pub line_wrap_size: Option<u32>,
    pub trusted_mail_outbound_enabled: bool,
    pub trusted_mail_inbound_enabled: bool,
    pub message_count_threshold: u32,
    /// `ADObject.Guid`, `WhenCreated` and `WhenChanged` (unix seconds). Empty / 0 in a record written before they were
    /// kept: [`load_all`] fills them in once.
    pub guid: String,
    pub created: i64,
    pub changed: i64,
}

impl Default for RemoteDomain {
    /// The `Default` domain of a fresh organization (`InstallInternetMessageFormat`: AutoForward and AutoReply off,
    /// delivery reports and NDRs on, the culture's MIME character set), the other values are the schema defaults.
    fn default() -> RemoteDomain {
        RemoteDomain {
            name: "Default".into(),
            domain_name: "*".into(),
            character_set: "iso-8859-1".into(),
            non_mime_character_set: "iso-8859-1".into(),
            auto_reply_enabled: false,
            auto_forward_enabled: false,
            // Given once by `load_all` (the object `InstallInternetMessageFormat` created at setup).
            guid: String::new(),
            created: 0,
            changed: 0,
            ..RemoteDomain::new("Default", "*")
        }
    }
}

impl RemoteDomain {
    /// A domain `New-RemoteDomain` creates: the schema defaults of `DomainContentConfigSchema`
    /// (`AcceptMessageTypes` 30 = AutoReply, AutoForward, DR and NDR on; character sets empty; `RemoteDomainFlags` 0).
    pub fn new(name: &str, domain_name: &str) -> RemoteDomain {
        RemoteDomain {
            name: name.into(),
            domain_name: domain_name.to_ascii_lowercase(),
            oof_bits: 0,
            auto_reply_enabled: true,
            auto_forward_enabled: true,
            delivery_report_enabled: true,
            ndr_enabled: true,
            meeting_forward_notification_enabled: false,
            target_delivery_domain: false,
            use_simple_display_name: false,
            ndr_diagnostic_info_enabled: true,
            content_type: "MimeHtmlText".into(),
            display_sender_name: true,
            character_set: String::new(),
            non_mime_character_set: String::new(),
            byte_encoder_type_for_7bit_charsets: "Undefined".into(),
            preferred_internet_code_page_for_shift_jis: "Undefined".into(),
            required_charset_coverage: None,
            tnef_enabled: None,
            line_wrap_size: None,
            trusted_mail_outbound_enabled: false,
            trusted_mail_inbound_enabled: false,
            message_count_threshold: i32::MAX as u32,
            guid: uuid::Uuid::new_v4().to_string(),
            created: chrono::Utc::now().timestamp(),
            changed: chrono::Utc::now().timestamp(),
        }
    }

    pub fn is_star(&self) -> bool {
        self.domain_name == "*"
    }

    pub fn includes_subdomains(&self) -> bool {
        self.domain_name.starts_with("*.")
    }

    /// The domain without the `*.`.
    fn bare(&self) -> &str {
        self.domain_name.strip_prefix("*.").unwrap_or(&self.domain_name)
    }

    /// `DomainContentConfig.AllowedOOFTypeGetter`.
    pub fn allowed_oof_type(&self) -> &'static str {
        match self.oof_bits & 0x61 {
            1 => "ExternalLegacy",
            0x41 => "InternalLegacy",
            0x20 => "None",
            _ => "External",
        }
    }

    /// `DomainContentConfig.AllowedOOFTypeSetter`: replaces the three bits (InternalLegacy is also `IsInternal`).
    pub fn set_allowed_oof_type(&mut self, v: &str) {
        let bits = match v {
            "ExternalLegacy" => 1,
            "InternalLegacy" => 0x41,
            "None" => 0x20,
            _ => 0,
        };
        self.oof_bits = (self.oof_bits & !0x61) | bits;
    }

    /// `AcceptMessageType.InternalDomain`.
    pub fn is_internal(&self) -> bool {
        self.oof_bits & 0x40 != 0
    }

    pub fn set_is_internal(&mut self, v: bool) {
        self.oof_bits = if v { self.oof_bits | 0x40 } else { self.oof_bits & !0x40 };
    }
}

/// `SmtpDomainWithSubdomains.TryParse`: `*`, `*.domain` or `domain`.
pub fn parse_domain_name(s: &str) -> Result<String, String> {
    let bad = || format!("\"{s}\" isn't a valid SMTP domain.");
    if s.trim().is_empty() {
        return Err(bad());
    }
    if s == "*" {
        return Ok("*".into());
    }
    let d = s.strip_prefix("*.").unwrap_or(s);
    let ok = !d.is_empty()
        && d.len() <= 255
        && d.split('.').all(|l| {
            !l.is_empty() && l.len() <= 63 && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') && !l.starts_with('-') && !l.ends_with('-')
        });
    if !ok {
        return Err(bad());
    }
    Ok(s.to_ascii_lowercase())
}

/// The domains of an organization, the `Default` one first.
pub async fn load_all(store: &Store) -> ex_store::Result<Vec<RemoteDomain>> {
    let mut all: Vec<RemoteDomain> = if let Some(json) = store.dir_meta(KEY).await? {
        serde_json::from_str(&json).map_err(|e| ex_store::Error::Invalid(format!("remote domains: {e}")))?
    } else {
        // The first version of this module: only the Default domain, as a single object.
        let default = match store.dir_meta(LEGACY_KEY).await? {
            Some(json) => serde_json::from_str(&json).map_err(|e| ex_store::Error::Invalid(format!("remote domain: {e}")))?,
            None => RemoteDomain::default(),
        };
        vec![default]
    };
    // `ADObject.Guid` / `WhenCreated`: an object written before they were kept gets them once, and keeps them.
    if all.iter().any(|d| d.guid.is_empty()) {
        store
            .update_dir_meta(KEY, |current| {
                if let Some(stored) = current.and_then(|json| serde_json::from_str(&json).ok()) {
                    all = stored;
                }
                if !all.iter().any(|d| d.guid.is_empty()) {
                    return Ok(None);
                }
                for d in all.iter_mut().filter(|d| d.guid.is_empty()) {
                    let now = chrono::Utc::now().timestamp();
                    (d.guid, d.created, d.changed) = (uuid::Uuid::new_v4().to_string(), now, now);
                }
                Ok(Some(Some(serde_json::to_string(&all)?)))
            })
            .await?;
    }
    Ok(all)
}

/// The domains, to be changed and given to [`save_all`].
pub async fn edit_all(store: &Store) -> ex_store::Result<Loaded<Vec<RemoteDomain>>> {
    Ok(Loaded::read(load_all(store).await?))
}

pub async fn save_all(store: &Store, all: &Loaded<Vec<RemoteDomain>>) -> ex_store::Result<()> {
    let shape = Shape::Objects { id: "guid", name: Some("name"), item: &Shape::Record(&[]) };
    let check = |current: Option<&Vec<RemoteDomain>>, merged: &mut Vec<RemoteDomain>| {
        crate::within(current.map_or(0, Vec::len), merged.len(), MAX_REMOTE_DOMAINS, too_many)
    };
    store.save_dir_meta_checked(KEY, all, shape, None, check).await.map(drop)
}

pub(crate) fn too_many() -> String {
    format!("The Remote Domain can't be created because the maximum number of Remote Domains already exists. The maximum number is {MAX_REMOTE_DOMAINS}.")
}

/// The `Default` domain (`*`).
pub async fn load(store: &Store) -> ex_store::Result<RemoteDomain> {
    let all = load_all(store).await?;
    Ok(all.iter().find(|d| d.is_star()).cloned().unwrap_or_default())
}

/// Stores the `Default` domain, leaving the others alone.
pub async fn save(store: &Store, d: &RemoteDomain) -> ex_store::Result<()> {
    let mut all = edit_all(store).await?;
    match all.iter_mut().find(|x| x.is_star()) {
        Some(x) => *x = d.clone(),
        None => all.insert(0, d.clone()),
    }
    save_all(store, &all).await
}

/// The domain that governs mail to `domain`: `DomainMatchMap.GetBestMatch`. A plain entry for the domain wins, then
/// the `*.` entry of the longest matching suffix (an entry `*.contoso.com` also covers `contoso.com` itself unless a
/// plain entry exists), then `*`.
pub fn best_match<'a>(all: &'a [RemoteDomain], domain: &str) -> Option<&'a RemoteDomain> {
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    let star = all.iter().find(|d| d.is_star());
    if domain.is_empty() {
        return star;
    }
    if let Some(d) = all.iter().find(|d| !d.is_star() && !d.includes_subdomains() && d.domain_name == domain) {
        return Some(d);
    }
    if let Some(d) = all.iter().find(|d| d.includes_subdomains() && d.bare() == domain) {
        return Some(d);
    }
    // The longest suffix first: after the first dot, after the second, ...
    for (i, _) in domain.match_indices('.') {
        let suffix = &domain[i + 1..];
        if let Some(d) = all.iter().find(|d| d.includes_subdomains() && d.bare() == suffix) {
            return Some(d);
        }
    }
    star
}

/// What the transport calls the message type of a message (`ResolverMessageType`), for the types a remote domain
/// restricts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgType {
    /// A delivery report (`report.*.dr`).
    Dr,
    /// A non-delivery report (`report.*.ndr`).
    Ndr,
    /// `IPM.Schedule.Meeting.Notification.Forward`.
    Mfn,
    /// `IPM.Note.Rules.ReplyTemplate.*`.
    AutoReply,
    /// `IPM.Note.Rules.OofTemplate.*` with an `OofReplyType` other than 2.
    LegacyOof,
    /// `IPM.Note.Rules.OofTemplate.*`.
    InternalOof,
    /// `IPM.Note.Rules.ExternalOofTemplate.*`.
    ExternalOof,
}

/// `MsgTypeRestriction.ExternalRecipientMessageTypeCheck` and `OofRestriction.ExternalUserOofCheck` for one external
/// recipient: the SMTP response text the recipient is dropped with (`250 2.1.5 ...`), or `None` when the message may
/// go. `domain` is the matching remote domain (`None` when the organization has no `*` entry: nothing is blocked).
/// `user_allows_external_oof` is the sender's `ExternalOofOptions` (External).
pub fn external_block(domain: Option<&RemoteDomain>, ty: Option<MsgType>, auto_forwarded: bool, user_allows_external_oof: bool) -> Option<&'static str> {
    let d = domain?;
    // OofRestriction.ExternalUserOofCheck / GetOOFSettings.
    if let Some(t @ (MsgType::LegacyOof | MsgType::InternalOof | MsgType::ExternalOof)) = ty {
        let bits = d.oof_bits;
        let (block_oof, internal, legacy) = (bits & 0x20 != 0, bits & 0x40 != 0, bits & 1 != 0);
        let block_internal = block_oof || !internal;
        let block_external = block_oof || internal || !user_allows_external_oof;
        let block_legacy = block_oof || (!internal && !user_allows_external_oof) || !legacy;
        match t {
            MsgType::LegacyOof if block_legacy => return Some("RESOLVER.OOF.LegacyToExt; handled legacy OOF addressed to external recipient"),
            MsgType::InternalOof if block_internal => return Some("RESOLVER.OOF.IntToExt; handled internal OOF addressed to external recipient"),
            MsgType::ExternalOof if block_external => return Some("RESOLVER.OOF.SuppressExternal; external OOFs are suppressed"),
            _ => {}
        }
    }
    // MsgTypeRestriction: only these types and auto-forwarded messages are restricted.
    if !matches!(ty, Some(MsgType::Dr | MsgType::Ndr | MsgType::Mfn | MsgType::AutoReply)) && !auto_forwarded {
        return None;
    }
    // SmtpResponse.BlockMFNToExternalUser carries the NDR tag (sic).
    if ty == Some(MsgType::Dr) && !d.delivery_report_enabled {
        Some("RESOLVER.MSGTYPE.DR; handled DR addressed to external recipient")
    } else if ty == Some(MsgType::Ndr) && !d.ndr_enabled {
        Some("RESOLVER.MSGTYPE.NDR; handled NDR addressed to external recipient")
    } else if ty == Some(MsgType::Mfn) && !d.meeting_forward_notification_enabled {
        Some("RESOLVER.MSGTYPE.NDR; handled MFN addressed to external recipient")
    } else if ty == Some(MsgType::AutoReply) && !d.auto_reply_enabled {
        Some("RESOLVER.MSGTYPE.AR; handled AutoReply addressed to external recipient")
    } else if auto_forwarded && !d.auto_forward_enabled {
        Some("RESOLVER.MSGTYPE.AF; handled AutoForward addressed to external recipient")
    } else {
        None
    }
}

/// `OofRestriction.InternalUserOofCheck` for an internal recipient (no open domain routing): an external-audience
/// out-of-office reply from an internal sender is not delivered to an internal recipient.
pub fn internal_block(ty: Option<MsgType>, sender_is_internal: bool) -> Option<&'static str> {
    (ty == Some(MsgType::ExternalOof) && sender_is_internal).then_some("RESOLVER.OOF.ExtToInt; handled external OOF addressed to internal recipient")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(name: &str, domain: &str) -> RemoteDomain {
        RemoteDomain::new(name, domain)
    }

    #[test]
    fn defaults_are_the_lab_ones() {
        let x = RemoteDomain::default();
        assert!(!x.auto_forward_enabled && !x.auto_reply_enabled && x.ndr_enabled && x.delivery_report_enabled);
        assert_eq!((x.character_set.as_str(), x.message_count_threshold), ("iso-8859-1", 2147483647));
        let n = RemoteDomain::new("A", "A.Test");
        assert!(n.auto_forward_enabled && n.auto_reply_enabled && n.character_set.is_empty() && n.domain_name == "a.test");
    }

    #[test]
    fn most_specific_domain_wins() {
        let all = vec![RemoteDomain::default(), d("Plain", "contoso.com"), d("Wild", "*.contoso.com"), d("Deep", "*.eu.contoso.com"), d("Other", "*.test")];
        let name = |x: &str| best_match(&all, x).map(|d| d.name.as_str()).unwrap_or("-");
        assert_eq!(name("contoso.com"), "Plain");
        assert_eq!(name("CONTOSO.com"), "Plain");
        assert_eq!(name("mail.contoso.com"), "Wild");
        assert_eq!(name("a.b.contoso.com"), "Wild");
        assert_eq!(name("x.eu.contoso.com"), "Deep");
        // The wildcard entry also answers for its own bare domain (`DomainMatchMap` registers it as exact).
        assert_eq!(name("eu.contoso.com"), "Deep");
        assert_eq!(name("a.test"), "Other");
        assert_eq!(name("test"), "Other");
        assert_eq!(name("example.org"), "Default");
        // A wildcard entry also answers for the bare domain when no plain entry exists.
        let only = vec![RemoteDomain::default(), d("Wild", "*.contoso.com")];
        assert_eq!(best_match(&only, "contoso.com").map(|d| d.name.as_str()), Some("Wild"));
        assert_eq!(best_match(&only, "notcontoso.com").map(|d| d.name.as_str()), Some("Default"));
    }

    #[test]
    fn domain_names_parse_like_smtp_domain_with_subdomains() {
        assert_eq!(parse_domain_name("*").unwrap(), "*");
        assert_eq!(parse_domain_name("*.Contoso.COM").unwrap(), "*.contoso.com");
        for bad in ["", " ", "*.", "a..b", "-a.com", "a b.com", "*a.com"] {
            assert_eq!(parse_domain_name(bad).unwrap_err(), format!("\"{bad}\" isn't a valid SMTP domain."), "{bad}");
        }
    }

    #[test]
    fn message_types_follow_the_domain() {
        let mut x = RemoteDomain::default();
        let go = |x: &RemoteDomain, t, af| external_block(Some(x), t, af, true);
        assert!(go(&x, Some(MsgType::Ndr), false).is_none() && go(&x, Some(MsgType::Dr), false).is_none());
        assert!(go(&x, Some(MsgType::Mfn), false).unwrap().contains("MFN"));
        assert!(go(&x, Some(MsgType::AutoReply), false).unwrap().ends_with("AutoReply addressed to external recipient"));
        assert!(go(&x, None, true).unwrap().contains("MSGTYPE.AF"));
        assert!(go(&x, None, false).is_none());
        x.ndr_enabled = false;
        x.delivery_report_enabled = false;
        assert!(go(&x, Some(MsgType::Ndr), false).unwrap().contains("MSGTYPE.NDR; handled NDR"));
        assert!(go(&x, Some(MsgType::Dr), false).unwrap().contains("MSGTYPE.DR"));
        // A DR that is allowed still meets the AutoForward check when it was auto-forwarded.
        x.delivery_report_enabled = true;
        assert!(go(&x, Some(MsgType::Dr), true).unwrap().contains("MSGTYPE.AF"));
        x.auto_forward_enabled = true;
        assert!(go(&x, Some(MsgType::Dr), true).is_none());
    }

    #[test]
    fn oof_types_follow_allowed_oof_type() {
        let mut x = RemoteDomain::default();
        let go = |x: &RemoteDomain, t, ext| external_block(Some(x), Some(t), false, ext);
        // External (the default): internal and legacy replies are held back, external ones go.
        assert!(go(&x, MsgType::InternalOof, true).unwrap().starts_with("RESOLVER.OOF.IntToExt"));
        assert!(go(&x, MsgType::LegacyOof, true).unwrap().starts_with("RESOLVER.OOF.LegacyToExt"));
        assert!(go(&x, MsgType::ExternalOof, true).is_none());
        assert!(go(&x, MsgType::ExternalOof, false).unwrap().starts_with("RESOLVER.OOF.SuppressExternal"));
        x.set_allowed_oof_type("ExternalLegacy");
        assert!(go(&x, MsgType::LegacyOof, true).is_none() && go(&x, MsgType::ExternalOof, true).is_none());
        x.set_allowed_oof_type("InternalLegacy");
        assert!(go(&x, MsgType::InternalOof, true).is_none() && go(&x, MsgType::LegacyOof, true).is_none());
        assert!(go(&x, MsgType::ExternalOof, true).is_some());
        x.set_allowed_oof_type("None");
        assert!(go(&x, MsgType::InternalOof, true).is_some() && go(&x, MsgType::LegacyOof, true).is_some() && go(&x, MsgType::ExternalOof, true).is_some());
        // IsInternal alone behaves like InternalLegacy without the legacy bit.
        let mut y = RemoteDomain::default();
        y.set_is_internal(true);
        assert!(go(&y, MsgType::InternalOof, true).is_none() && go(&y, MsgType::ExternalOof, true).is_some() && go(&y, MsgType::LegacyOof, true).is_some());
        assert!(internal_block(Some(MsgType::ExternalOof), true).is_some() && internal_block(Some(MsgType::InternalOof), true).is_none());
    }
}
