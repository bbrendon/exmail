//! The extension (Apps for Office, "add-in") model behind `GetAppManifests`, `GetClientExtension`, `InstallApp`,
//! `UninstallApp`, `DisableApp` and `GetClientAccessToken`.
//!
//!
//! The default extensions are read at run time from the administrator's own copy of the OWA client files
//! (`[owa] client_dir`, `prem/<version>/ext/def/<id>/manifest.xml`, `DefaultExtensionTable.ReadDefaultExtensionData`); exmail does not
//! ship them. Without `client_dir` there are none.
//!
//! Not ported: validation of a manifest against the Microsoft XSD files (`ExtensionDataHelper.GetManifest`): the structure checks
//! below (required elements, `xsi:type`) stand in for it, then the `SchemaParser` checks run; `VersionOverrides` semantic checks;
//! entitlement tokens and Office store apps (`MarketplaceAssetId`); the org mailbox table (`OrgExtensionTable`), exmail has no
//! organization mailbox, so the organization's table is the empty one (`OrgEmptyMasterTableCache`) and gives the default set.

use crate::{
    Ctx,
    error::{EwsError, R},
};
use quick_xml::{NsReader, events::Event, name::ResolveResult};

pub const NS_APP: &str = "http://schemas.microsoft.com/office/appforoffice/";
const NS_BT: &str = "http://schemas.microsoft.com/office/officeappbasictypes/1.0";
const NS_VO11: &str = "http://schemas.microsoft.com/office/mailappversionoverrides/1.1";
/// `ExchangeSetupContext.InstalledVersion` / `ServerVersion` of the build exmail clones.
pub const INSTALLED_VERSION: &str = "15.2.2562.57";
/// `ExtensionData.MaxManifestSize`.
pub const MAX_MANIFEST: usize = 262_144;
/// `InstalledExtensionTable.AddExtension`: the master table limit (10 MB).
const MAX_MASTER_TABLE: usize = 10_485_760;
/// `SchemaConstants.HighestSupportedApiVersion`.
const HIGHEST_API: [u32; 2] = [1, 5];
const MAX_NODES: usize = 100_000;
const MAX_DEPTH: usize = 64;

/// A `System.Version` (two to four components). Comparison follows `Version.CompareTo`: a missing component is smaller than 0.
pub type V = Vec<u32>;

/// `Version.TryParse`.
pub fn parse_version(s: &str) -> Option<V> {
    let parts: Vec<&str> = s.trim().split('.').collect();
    if !(2..=4).contains(&parts.len()) {
        return None;
    }
    parts.iter().map(|p| if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) { None } else { p.parse::<u32>().ok() }).collect()
}

/// `ExtensionDataHelper.FormatExtensionId`.
pub fn format_extension_id(id: &str) -> String {
    if id.trim().is_empty() {
        return id.to_owned();
    }
    id.replace("urn:uuid:", "").trim_matches(['{', '}', ' ', '\t', '\r', '\n']).to_lowercase()
}

/// `GuidHelper.TryParseGuid` of an id `FormatExtensionId` has cleaned up.
pub fn is_guid(s: &str) -> bool {
    uuid::Uuid::parse_str(s).is_ok()
}

/// An `OwaExtensionOperationException`: the response code `ToServiceCommandException` maps its error kind to, and the message.
#[derive(Debug, Clone)]
pub struct ExtErr {
    pub code: &'static str,
    pub msg: String,
}

impl ExtErr {
    /// `ExtensionOperationError.NotSpecified`: `ErrorInternalServerError` with the exception's messages.
    pub fn internal(msg: impl Into<String>) -> Self {
        Self { code: "ErrorInternalServerError", msg: msg.into() }
    }
    pub fn kind(code: &'static str, msg: impl Into<String>) -> Self {
        Self { code, msg: msg.into() }
    }
    /// `Strings.ErrorInvalidManifestData(reason)`.
    fn invalid(reason: impl AsRef<str>) -> Self {
        Self::internal(format!("This app can't be installed. {}.", reason.as_ref()))
    }
}

impl From<ExtErr> for EwsError {
    fn from(e: ExtErr) -> Self {
        EwsError::msg(e.code, e.msg)
    }
}

// ------------------------------------------------------------------ a small XML DOM (an `XmlDocument` with `PreserveWhitespace`)

#[derive(Debug, Clone)]
pub enum Xn {
    El(El),
    Text(String),
    CData(String),
    Comment(String),
}

#[derive(Debug, Clone)]
pub struct El {
    /// The name as written (`xsi:type` holds prefix and local part).
    pub qname: String,
    pub ns: String,
    /// Attributes in document order, `xmlns` declarations included.
    pub attrs: Vec<(String, String)>,
    pub kids: Vec<Xn>,
    /// Written `<x />` (`XmlElement.IsEmpty`).
    pub empty: bool,
}

impl El {
    pub fn new(name: &str) -> El {
        El { qname: name.to_owned(), ns: String::new(), attrs: Vec::new(), kids: Vec::new(), empty: true }
    }
    pub fn local(&self) -> &str {
        self.qname.rsplit_once(':').map_or(&self.qname, |(_, l)| l)
    }
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    pub fn elements(&self) -> impl Iterator<Item = &El> {
        self.kids.iter().filter_map(|k| if let Xn::El(e) = k { Some(e) } else { None })
    }
    pub fn elements_mut(&mut self) -> impl Iterator<Item = &mut El> {
        self.kids.iter_mut().filter_map(|k| if let Xn::El(e) = k { Some(e) } else { None })
    }
    /// The first child element with this local name (any namespace).
    pub fn child(&self, local: &str) -> Option<&El> {
        self.elements().find(|e| e.local() == local)
    }
    /// `XmlNode.InnerText`.
    pub fn text(&self) -> String {
        let mut s = String::new();
        for k in &self.kids {
            match k {
                Xn::Text(t) | Xn::CData(t) => s.push_str(t),
                Xn::El(e) => s.push_str(&e.text()),
                Xn::Comment(_) => {}
            }
        }
        s
    }
    pub fn child_text(&self, local: &str) -> Option<String> {
        self.child(local).map(El::text)
    }
    /// Sets the text of the child `local`, creating it (`InstalledExtensionTable.SetMetaDataNodeValue`).
    pub fn set_child_text(&mut self, local: &str, value: &str) {
        if let Some(c) = self.elements_mut().find(|e| e.local() == local) {
            c.kids = vec![Xn::Text(value.to_owned())];
            c.empty = value.is_empty() && c.empty;
            return;
        }
        self.push_text_child(local, value);
    }
    pub fn push_text_child(&mut self, local: &str, value: &str) {
        let mut c = El::new(local);
        c.kids.push(Xn::Text(value.to_owned()));
        c.empty = false;
        self.kids.push(Xn::El(c));
        self.empty = false;
    }
    /// All descendants (document order) in namespace `ns` named `local`.
    pub fn descendants<'a>(&'a self, ns: &str, local: &str, out: &mut Vec<&'a El>) {
        for e in self.elements() {
            if e.ns == ns && e.local() == local {
                out.push(e);
            }
            e.descendants(ns, local, out);
        }
    }
    pub fn to_xml(&self) -> String {
        let mut s = String::new();
        self.write(&mut s);
        s
    }

    fn write(&self, o: &mut String) {
        o.push('<');
        o.push_str(&self.qname);
        for (k, v) in &self.attrs {
            o.push(' ');
            o.push_str(k);
            o.push_str("=\"");
            esc_attr(v, o);
            o.push('"');
        }
        if self.kids.is_empty() && self.empty {
            o.push_str(" />");
            return;
        }
        o.push('>');
        for k in &self.kids {
            match k {
                Xn::El(e) => e.write(o),
                Xn::Text(t) => esc_text(t, o),
                Xn::CData(t) => {
                    o.push_str("<![CDATA[");
                    o.push_str(t);
                    o.push_str("]]>");
                }
                Xn::Comment(t) => {
                    o.push_str("<!--");
                    o.push_str(t);
                    o.push_str("-->");
                }
            }
        }
        o.push_str("</");
        o.push_str(&self.qname);
        o.push('>');
    }
}

fn esc_text(s: &str, o: &mut String) {
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            c => o.push(c),
        }
    }
}

fn esc_attr(s: &str, o: &mut String) {
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\n' => o.push_str("&#xA;"),
            '\r' => o.push_str("&#xD;"),
            '\t' => o.push_str("&#x9;"),
            c => o.push(c),
        }
    }
}

/// Decodes the bytes of an XML file: UTF-8 (a byte order mark is dropped) or UTF-16 with a byte order mark.
fn decode(bytes: &[u8]) -> Result<String, String> {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..].as_chunks::<2>().0.iter().map(|&p| if le { u16::from_le_bytes(p) } else { u16::from_be_bytes(p) }).collect();
        return String::from_utf16(&units).map_err(|e| e.to_string());
    }
    let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    std::str::from_utf8(b).map(str::to_owned).map_err(|e| e.to_string())
}

fn push_text(stack: &mut [El], s: &str) {
    if let Some(top) = stack.last_mut() {
        if let Some(Xn::Text(t)) = top.kids.last_mut() {
            t.push_str(s);
        } else {
            top.kids.push(Xn::Text(s.to_owned()));
        }
        top.empty = false;
    }
}

/// Parses a document into its root element. DTDs are refused (`SafeXmlDocument`).
pub fn parse_doc(bytes: &[u8]) -> Result<El, String> {
    let text = decode(bytes)?;
    let mut reader = NsReader::from_str(&text);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<El> = Vec::new();
    let mut root: Option<El> = None;
    let mut count = 0usize;
    let make = |res: &ResolveResult<'_>, e: &quick_xml::events::BytesStart<'_>| -> Result<El, String> {
        let ns = match res {
            ResolveResult::Bound(n) => n.as_ref().to_owned(),
            ResolveResult::Unbound => String::new(),
            ResolveResult::Unknown(p) => return Err(format!("'{}' is an undeclared prefix.", p)),
        };
        let mut el = El { qname: e.name().as_ref().to_owned(), ns, attrs: Vec::new(), kids: Vec::new(), empty: true };
        for a in e.attributes() {
            let a = a.map_err(|e| e.to_string())?;
            let v = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|e| e.to_string())?.into_owned();
            el.attrs.push((a.key.as_ref().to_owned(), v));
        }
        Ok(el)
    };
    fn attach(stack: &mut [El], root: &mut Option<El>, el: El) -> Result<(), String> {
        match stack.last_mut() {
            Some(p) => {
                p.kids.push(Xn::El(el));
                p.empty = false;
            }
            None => {
                if root.is_some() {
                    return Err("There are multiple root elements.".into());
                }
                *root = Some(el);
            }
        }
        Ok(())
    }
    loop {
        let (res, ev) = reader.read_resolved_event().map_err(|e| e.to_string())?;
        match ev {
            Event::Start(e) => {
                count += 1;
                if count > MAX_NODES || stack.len() >= MAX_DEPTH {
                    return Err("The document is too large or nested too deeply.".into());
                }
                let mut el = make(&res, &e)?;
                el.empty = false;
                stack.push(el);
            }
            Event::Empty(e) => {
                count += 1;
                if count > MAX_NODES || stack.len() >= MAX_DEPTH {
                    return Err("The document is too large or nested too deeply.".into());
                }
                let el = make(&res, &e)?;
                attach(&mut stack, &mut root, el)?;
            }
            Event::End(_) => {
                let el = stack.pop().ok_or("Unexpected end tag.")?;
                attach(&mut stack, &mut root, el)?;
            }
            Event::Text(t) => {
                if stack.is_empty() {
                    if !t.xml10_content().trim().is_empty() {
                        return Err("Data at the root level is invalid.".into());
                    }
                } else {
                    push_text(&mut stack, &t.xml10_content());
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.kids.push(Xn::CData(t.xml10_content().into_owned()));
                    top.empty = false;
                }
            }
            Event::Comment(c) => {
                if let Some(top) = stack.last_mut() {
                    top.kids.push(Xn::Comment(c.xml10_content().into_owned()));
                    top.empty = false;
                }
            }
            Event::GeneralRef(r) => {
                if stack.is_empty() {
                    continue;
                }
                let mut buf = [0u8; 4];
                let s: String = if r.is_char_ref() {
                    match r.resolve_char_ref().map_err(|e| e.to_string())? {
                        Some(c) => c.encode_utf8(&mut buf).to_owned(),
                        None => return Err("Invalid character reference.".into()),
                    }
                } else {
                    match &*r {
                        "lt" => "<".into(),
                        "gt" => ">".into(),
                        "amp" => "&".into(),
                        "quot" => "\"".into(),
                        "apos" => "'".into(),
                        other => return Err(format!("Reference to undeclared entity '{other}'.")),
                    }
                };
                push_text(&mut stack, &s);
            }
            Event::DocType(_) => return Err("For security reasons DTD is prohibited in this XML document.".into()),
            Event::Eof => break,
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err("Unexpected end of file has occurred.".into());
    }
    root.ok_or_else(|| "Root element is missing.".to_owned())
}

// ------------------------------------------------------------------ the extension

/// `ExtensionData`: a parsed extension and its state in a table.
#[derive(Debug, Clone)]
pub struct Ext {
    /// The formatted id (lower-case GUID).
    pub id: String,
    pub version_str: String,
    pub version: Option<V>,
    pub provider: String,
    pub display_name: String,
    pub description: String,
    pub icon_url: Option<String>,
    pub hi_icon_url: Option<String>,
    /// `RequestedCapabilities`: 0 Restricted, 1 ReadItem, 2 ReadWriteMailbox, 3 ReadWriteItem.
    pub caps: u8,
    pub schema: V,
    pub abs_min_api: V,
    pub mobile: bool,
    /// The `OfficeApp` element.
    pub manifest: El,
    /// `ExtensionType`: `Default` or `Private`.
    pub kind: &'static str,
    /// `ExtensionInstallScope`: `Default` or `User`.
    pub scope: &'static str,
    pub enabled: bool,
    pub disable_reason: String,
    pub app_status: String,
    pub installed_date_time: Option<String>,
    pub installed_by_version: String,
    pub consent: String,
    pub mandatory: bool,
    pub enabled_by_default: bool,
}

impl Ext {
    pub fn caps_name(&self) -> &'static str {
        ["Restricted", "ReadItem", "ReadWriteMailbox", "ReadWriteItem"][usize::from(self.caps.min(3))]
    }
    /// `ExtensionData.GetManifestBytes`/`Manifest.OuterXml`.
    pub fn manifest_xml(&self) -> String {
        self.manifest.to_xml()
    }
    /// `GetAppManifests.GetEncodedManifestString`.
    pub fn encoded_manifest(&self) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(self.manifest_xml().as_bytes())
    }
}

fn caps_of(s: &str) -> Option<u8> {
    ["restricted", "readitem", "readwritemailbox", "readwriteitem"].iter().position(|n| n.eq_ignore_ascii_case(s.trim())).map(|p| p as u8)
}

fn is_absolute_url(u: &str) -> bool {
    match u.split_once(':') {
        Some((scheme, _)) => !scheme.is_empty() && scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) && u[scheme.len()..].starts_with("://"),
        None => false,
    }
}

/// `SchemaParser.ValidateUrl`.
fn validate_url(scope: &str, name: &str, url: &str, require_https: bool) -> Result<(), ExtErr> {
    if url.chars().any(|c| c.is_control()) {
        return Err(ExtErr::invalid(format!("The value of the {name} attribute, '{url}', isn't a valid URL")));
    }
    if is_absolute_url(url) {
        let scheme = url.split_once(':').map_or("", |(s, _)| s).to_ascii_lowercase();
        if scheme == "https" {
            return Ok(());
        }
        if require_https {
            return Err(ExtErr::invalid(format!("The value of the {name} attribute, '{url}', contains an unsupported URL. You can only use https:// URLs")));
        }
        if scheme != "http" {
            return Err(ExtErr::invalid(format!("The value of the {name} attribute, '{url}', contains an unsupported URL. You can only use https:// or http:// URLs")));
        }
    } else if scope != "Default" {
        return Err(ExtErr::invalid(format!("The {name} value '{url}' isn't a correctly formatted URL")));
    }
    Ok(())
}

/// A light syntax check of a regular expression (`ExtensionDataHelper.ValidateRegex` compiles it with .NET): balanced groups and
/// classes, no dangling escape or quantifier.
fn regex_ok(p: &str) -> bool {
    let (mut depth, mut in_class, mut esc, mut atom) = (0i32, false, false, false);
    for c in p.chars() {
        if esc {
            esc = false;
            atom = true;
            continue;
        }
        match c {
            '\\' => esc = true,
            '[' if !in_class => in_class = true,
            ']' if in_class => {
                in_class = false;
                atom = true;
            }
            _ if in_class => {}
            '(' => {
                depth += 1;
                atom = false;
            }
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
                atom = true;
            }
            '*' | '+' | '?' if !atom => return false,
            '|' => atom = false,
            '*' | '+' | '?' => {}
            _ => atom = true,
        }
    }
    depth == 0 && !in_class && !esc
}

fn xsi_type(e: &El) -> Option<String> {
    e.attrs.iter().find(|(k, _)| k.rsplit_once(':').map(|(p, l)| l == "type" && !p.is_empty()).unwrap_or(false)).map(|(_, v)| v.rsplit_once(':').map_or(v.as_str(), |(_, l)| l).to_owned())
}

fn schema_error(detail: String) -> ExtErr {
    ExtErr::invalid(format!("The manifest file doesn't conform to the schema definition. {detail}"))
}

/// The structure the Microsoft XSD of a mail app requires (a stand-in for the XSD validation).
fn validate_structure(root: &El, ns: &str) -> Result<(), ExtErr> {
    if xsi_type(root).as_deref() != Some("MailApp") {
        return Err(schema_error("The 'http://www.w3.org/2001/XMLSchema-instance:type' attribute of the 'OfficeApp' element must be 'MailApp'.".to_string()));
    }
    let v11 = ns.ends_with("/1.1");
    let required: &[&str] = if v11 {
        &["Id", "Version", "ProviderName", "DefaultLocale", "DisplayName", "Description", "Requirements", "FormSettings", "Rule"]
    } else {
        &["Id", "Version", "ProviderName", "DefaultLocale", "DisplayName", "Description", "SourceLocation", "Permissions", "Rule"]
    };
    for r in required {
        if !root.elements().any(|e| e.ns == ns && e.local() == *r) {
            return Err(schema_error(format!("The element 'OfficeApp' in namespace '{ns}' has incomplete content. List of possible elements expected: '{r}' in namespace '{ns}'.")));
        }
    }
    Ok(())
}

/// `SchemaParser.GetLocaleAwareNodeValue` for the user's culture (en-US).
fn locale_value(e: &El) -> String {
    let mut v = e.attr("DefaultValue").unwrap_or_default().to_owned();
    for o in e.elements().filter(|o| o.ns == e.ns && o.local() == "Override") {
        if o.attr("Locale").is_some_and(|l| l.eq_ignore_ascii_case("en-US")) {
            v = o.attr("Value").unwrap_or_default().to_owned();
        }
    }
    v
}

/// `SchemaParser1_1.GetMinApiVersionFromRequirementsNode`.
fn min_api_of_requirements(req: &El) -> Result<Option<V>, ExtErr> {
    let Some(sets) = req.elements().find(|e| e.local() == "Sets") else { return Ok(None) };
    let low = vec![1, 1];
    let mut val = match parse_version(sets.attr("DefaultMinVersion").unwrap_or("1.1")) {
        Some(v) if v >= low => v,
        _ => return Err(ExtErr::invalid("The DefaultMinVersion attribute in the Sets element isn't valid")),
    };
    let only_mailbox = || ExtErr::invalid("The Requirements element can only include one Set element. The name of the Set element must be 'Mailbox'");
    let mut n = 0;
    for s in sets.elements().filter(|e| e.local() == "Set") {
        n += 1;
        if n > 1 || !s.attr("Name").unwrap_or_default().eq_ignore_ascii_case("Mailbox") {
            return Err(only_mailbox());
        }
        if let Some(m) = s.attr("MinVersion").filter(|m| !m.is_empty()) {
            match parse_version(m) {
                Some(v) if v >= low => val = v,
                _ => return Err(ExtErr::invalid("The MinVersion attribute in the Set element isn't valid")),
            }
        }
    }
    if n != 1 {
        return Err(only_mailbox());
    }
    Ok(Some(val))
}

/// `SchemaParser.ValidateRules`: the rule limits and the checks of the rule kinds.
fn validate_rules(root: &El, ns: &str, caps: u8) -> Result<(), ExtErr> {
    let mut rules = Vec::new();
    root.descendants(ns, "Rule", &mut rules);
    let (mut simple, mut collections, mut regex_count) = (0, 0, 0);
    let (mut regex_names, mut filter_names) = (Vec::new(), Vec::new());
    for r in rules {
        let Some(t) = xsi_type(r) else { continue };
        if t.eq_ignore_ascii_case("RuleCollection") {
            collections += 1;
        } else {
            simple += 1;
        }
        if simple > 15 || collections > 15 {
            return Err(ExtErr::invalid("You can't create any more activation rules. The maximum number of rules is 15"));
        }
        let a = |n: &str| r.attr(n).filter(|v| !v.is_empty());
        let too_many = || ExtErr::invalid("The maximum number of regex rules or entity rules you can have with a regex filter is 5");
        match t.as_str() {
            "ItemIs" => {
                if let Some(c) = r.attr("ItemClass") {
                    let lc = c.to_ascii_lowercase();
                    if lc.starts_with("ipm.note.smime") || lc.starts_with("ipm.note.secure") || lc.starts_with("ipm.note.rightsmanagement") {
                        return Err(ExtErr::invalid("You can't create rules for Information Rights Management (IRM) or S/MIME encrypted messages"));
                    }
                    if c.eq_ignore_ascii_case("IPM") && r.attr("IncludeSubClasses").is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1") {
                        return Err(ExtErr::invalid("The ItemIs rules that are being created must be more specific than the generic IPM type"));
                    }
                }
                if r.attr("FormType").is_some_and(|f| f == "Edit" || f == "ReadOrEdit") && (r.attr("ItemClass").is_some() || r.attr("IncludeSubClasses").is_some()) {
                    return Err(ExtErr::invalid("ItemClass and IncludeSubClasses attributes aren't valid in ItemIs rules that have a FormType attribute value of Edit or ReadAndEdit"));
                }
            }
            "ItemHasKnownEntity" => {
                if caps == 0 && !r.attr("EntityType").is_some_and(|e| ["Address", "Url", "PhoneNumber"].contains(&e)) {
                    return Err(ExtErr::invalid("When RequestedCapabilities is set to Restricted, you can only create Entity rules with the entity type of Address, URL, or PhoneNumber"));
                }
                match (a("FilterName"), a("RegExFilter")) {
                    (Some(_), None) | (None, Some(_)) => return Err(ExtErr::invalid("To use a regular expression in an ItemHasKnownEntity rule, you must specify both RegExFilter and FilterName in the manifest file")),
                    (None, None) => {
                        if a("IgnoreCase").is_some() {
                            return Err(ExtErr::invalid("The IgnoreCase attribute can only be used with a regular expression in the ItemHasKnownEntity rules. Remove the IgnoreCase attribute or specify RegExFilter and FilterName for the ItemHasKnownEntity rule in the manifest file"));
                        }
                    }
                    (Some(name), Some(re)) => {
                        regex_count += 1;
                        if regex_count > 5 && !filter_names.is_empty() {
                            return Err(too_many());
                        }
                        if filter_names.contains(&name) {
                            return Err(ExtErr::invalid(format!("You can't create two rules that have the filter name {name}")));
                        }
                        filter_names.push(name);
                        if !regex_ok(re) {
                            return Err(ExtErr::invalid("The rule ItemHasKnownEntity contains an invalid pattern for the attribute RegExFilter"));
                        }
                    }
                }
            }
            "ItemHasRegularExpressionMatch" => {
                regex_count += 1;
                let name = r.attr("RegExName").unwrap_or_default().to_owned();
                if regex_names.contains(&name) {
                    return Err(ExtErr::invalid(format!("You can't create two or more regex rules that have the name {name}")));
                }
                regex_names.push(name);
                if caps == 0 {
                    return Err(ExtErr::invalid("You can't create regex rules for apps when RequestedCapabilities is set to Restricted"));
                }
                if regex_count > 5 {
                    return Err(too_many());
                }
                if !regex_ok(r.attr("RegExValue").unwrap_or_default()) {
                    return Err(ExtErr::invalid("The rule ItemHasRegularExpressionMatch contains an invalid pattern for the attribute RegExValue"));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// `SchemaParser.ValidateUrlsFromElement`: the `DefaultValue` of every `ns:name` element and the `Value` of its overrides.
fn validate_url_element(root: &El, ns: &str, scope: &str, name: &str, require_https: bool) -> Result<(), ExtErr> {
    let mut els = Vec::new();
    root.descendants(ns, name, &mut els);
    for e in els {
        if let Some(v) = e.attr("DefaultValue") {
            validate_url(scope, name, v, require_https)?;
        }
        for o in e.elements().filter(|o| o.ns == ns && o.local() == "Override") {
            if let Some(v) = o.attr("Value") {
                validate_url(scope, &format!("{name} Override"), v, require_https)?;
            }
        }
    }
    Ok(())
}

fn has_mobile(root: &El) -> bool {
    let mut vos = Vec::new();
    root.descendants(NS_VO11, "Hosts", &mut vos);
    vos.iter().any(|h| h.elements().any(|host| host.local() == "Host" && host.elements().any(|m| m.local() == "MobileFormFactor")))
}

/// `ExtensionData.ParseOsfManifest(Stream, ...)`: parses and validates a manifest. `scope` is `ExtensionInstallScope` (`Default`
/// allows relative URLs), `kind` the `ExtensionType`.
pub fn parse_manifest(bytes: &[u8], scope: &'static str, kind: &'static str) -> Result<Ext, ExtErr> {
    // `ExtensionData.ParseOsfManifest`: the XML must load.
    let doc = parse_doc(bytes).map_err(|e| ExtErr::internal(format!("This app can't be installed. The manifest XML file isn't valid. {e}.")))?;
    // `ExtensionDataHelper.GetManifest`: the office app schema namespace, the `OfficeApp` element.
    if !doc.ns.starts_with(NS_APP) {
        return Err(ExtErr::invalid("This app isn't supported by the version of Exchange Server that your account connects to"));
    }
    if doc.local() != "OfficeApp" {
        return Err(ExtErr::invalid("The OfficeApp element is missing"));
    }
    let ns = doc.ns.clone();
    let schema = match ns.strip_prefix(NS_APP) {
        Some("1.0") => vec![1, 0],
        Some("1.1") => vec![1, 1],
        Some(v) => return Err(ExtErr::internal(format!("The manifest schema version, {v}, used by this app isn't supported by the Exchange Server version, {INSTALLED_VERSION}, that you're connecting to."))),
        None => unreachable!(),
    };
    validate_structure(&doc, &ns)?;
    let one = |name: &str| -> Result<&El, ExtErr> {
        let mut v = Vec::new();
        doc.descendants(&ns, name, &mut v);
        v.into_iter().next().ok_or_else(|| ExtErr::internal(format!("The app list for the mailbox can't be read for the following reason: The //owe{}:{name} element is missing from the specified node..", if schema == [1, 0] { "1_0" } else { "1_1" })))
    };
    // `GetAndValidateExtensionId`
    let id = format_extension_id(&one("Id")?.text());
    if !is_guid(&id) {
        return Err(ExtErr::invalid("The app doesn't have a valid identifier"));
    }
    let hosts = one("Hosts").ok();
    let mailbox_host = hosts.is_some_and(|h| h.elements().any(|e| e.attr("Name").is_some_and(|n| n.eq_ignore_ascii_case("Mailbox"))));
    let prefix = if schema == [1, 0] { "owe1_0" } else { "owe1_1" };
    // `GetRequestedCapabilities`
    let caps_text = one("Permissions").map(|e| e.text()).unwrap_or_else(|_| "Restricted".to_owned());
    let caps = caps_of(&caps_text).ok_or_else(|| ExtErr::internal(format!("The app list for the mailbox can't be read for the following reason: The value of the //{prefix}:Permissions element, {caps_text}, is invalid..")))?;
    validate_rules(&doc, &ns, caps)?;
    // `GetAndValidateHighResolutionIconUrl`, `ValidateSupportUrl`, `ValidateSourceLocations`
    validate_url_element(&doc, &ns, scope, "HighResolutionIconUrl", true)?;
    validate_url_element(&doc, &ns, scope, "SupportUrl", false)?;
    validate_url_element(&doc, &ns, scope, "SourceLocation", true)?;
    // `ValidateHosts`
    if hosts.is_some() && !mailbox_host {
        return Err(ExtErr::invalid("'Mailbox' must be one of the specified Hosts"));
    }
    // `GetMinApiVersion` and the highest API this server supports
    let min_api = if schema == [1, 0] {
        Some(vec![1, 0])
    } else {
        let req = one("Requirements").map_err(|_| ExtErr::internal("The Requirements element is missing from the specified node."))?;
        min_api_of_requirements(req)?
    };
    if min_api.as_ref().is_some_and(|m| *m > HIGHEST_API.to_vec()) {
        let m = min_api.as_ref().unwrap().iter().map(u32::to_string).collect::<Vec<_>>().join(".");
        return Err(ExtErr::internal(format!("The API version ({m}) required by this app isn't supported by the Exchange Server version ({INSTALLED_VERSION}) that you're connecting to.")));
    }
    // `ValidateFormSettings` (1.1): each form type once
    if schema == [1, 1] {
        let mut types: Vec<String> = Vec::new();
        let mut forms = Vec::new();
        doc.descendants(&ns, "Form", &mut forms);
        for f in forms {
            if let Some(t) = xsi_type(f).filter(|t| !t.is_empty()) {
                if types.contains(&t) {
                    return Err(ExtErr::invalid("Each Form element in FormSettings must be of a unique type"));
                }
                types.push(t);
            }
        }
    }
    // `GetAndValidateIconUrl`
    validate_url_element(&doc, &ns, scope, "IconUrl", true)?;
    let first = |name: &str| one(name).ok();
    let icon_url = first("IconUrl").map(locale_value);
    let hi_icon_url = first("HighResolutionIconUrl").map(locale_value);
    let version_str = one("Version")?.text();
    let mut v = version_str.clone();
    if v.len() == 1 {
        v.push_str(".0");
    }
    Ok(Ext {
        id,
        version: parse_version(&v),
        version_str,
        provider: one("ProviderName")?.text(),
        display_name: first("DisplayName").map(locale_value).unwrap_or_default(),
        description: first("Description").map(locale_value).unwrap_or_default(),
        icon_url,
        hi_icon_url,
        caps,
        abs_min_api: min_api.unwrap_or_else(|| vec![1, 0]),
        schema,
        mobile: has_mobile(&doc),
        manifest: doc,
        kind,
        scope,
        enabled: true,
        disable_reason: "NotDisabled".into(),
        app_status: String::new(),
        installed_date_time: None,
        installed_by_version: String::new(),
        consent: "NotResponded".into(),
        mandatory: false,
        enabled_by_default: false,
    })
}

// ------------------------------------------------------------------ the default extensions

/// `UrlEncode` as `HttpUtility.UrlEncode` writes it (lower-case hex, space as `+`).
pub fn url_encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'*' | b'(' | b')' => o.push(b as char),
            b' ' => o.push('+'),
            _ => o.push_str(&format!("%{b:02x}")),
        }
    }
    o
}

/// `UserContext.CurrentOwaVersion`: the newest `a.b.c.d` directory below `prem`.
fn client_version(client_dir: &std::path::Path) -> Option<String> {
    let mut best: Option<(Vec<u64>, String)> = None;
    for e in std::fs::read_dir(client_dir.join("prem")).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let parts: Option<Vec<u64>> = name.split('.').map(|p| p.parse().ok()).collect();
        if let Some(p) = parts.filter(|p| p.len() == 4)
            && best.as_ref().is_none_or(|(b, _)| p > *b)
        {
            best = Some((p, name));
        }
    }
    best.map(|(_, n)| n)
}

/// `DefaultExtensionTable.TryConvertToCompleteUrl`: a relative URL of a default extension becomes the OWA URL of the file.
fn complete_url(base: &str, mailbox: &str, version: &str, id: &str, url: &str) -> String {
    if url.starts_with("http://") || url.starts_with("https://") || url.starts_with('/') {
        return url.to_owned();
    }
    format!("{base}/{mailbox}/prem/{version}/ext/def/{id}/{url}")
}

/// `SchemaParser.TryUpdateSourceLocation(XmlNodeList)` for one node: rewrites `DefaultValue` and the `Value` of its overrides in
/// the manifest's namespace.
fn rewrite_node(n: &mut El, oweuri: &str, f: &dyn Fn(&str) -> String) {
    if n.attrs.is_empty() {
        return;
    }
    for (k, v) in n.attrs.iter_mut() {
        if k == "DefaultValue" {
            *v = f(v);
        }
    }
    for o in n.elements_mut().filter(|o| o.ns == oweuri && o.local() == "Override") {
        for (k, v) in o.attrs.iter_mut() {
            if k == "Value" {
                *v = f(v);
            }
        }
    }
}

/// The nodes `DefaultExtensionTable.ReadDefaultExtensionData` updates: `SourceLocation`, `IconUrl` and `HighResolutionIconUrl` of
/// the manifest's namespace, and the children of `bt:Images` and `bt:Urls` (the `VersionOverrides` resources).
fn rewrite_tree(e: &mut El, ns: &str, f: &dyn Fn(&str) -> String) {
    for c in e.elements_mut() {
        if c.ns == ns && matches!(c.local(), "SourceLocation" | "IconUrl" | "HighResolutionIconUrl") {
            rewrite_node(c, ns, f);
        }
        if c.ns == NS_BT && matches!(c.local(), "Images" | "Urls") {
            for k in c.elements_mut() {
                rewrite_node(k, ns, f);
            }
        }
        rewrite_tree(c, ns, f);
    }
}

/// `DefaultExtensionTable.ReadDefaultExtensionData`: the extensions of `<client_dir>/prem/<version>/ext/def/*/manifest.xml`, in the
/// order of the directory names. An extension whose manifest does not parse is skipped.
pub fn defaults(ctx: &Ctx) -> Vec<Ext> {
    let Some(dir) = ctx.state.config.owa.client_dir.as_deref() else { return Vec::new() };
    let Some(version) = client_version(dir) else { return Vec::new() };
    let base = dir.join("prem").join(&version).join("ext").join("def");
    let Ok(rd) = std::fs::read_dir(&base) else { return Vec::new() };
    let mut dirs: Vec<std::path::PathBuf> = rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect();
    dirs.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    let host = ctx.state.config.hostname.to_ascii_lowercase();
    let addr = &ctx.acct.primary_address;
    let mailbox = url_encode(&format!("{}@{}", ex_core::ids::mailbox_guid(addr), addr.rsplit_once('@').map_or("", |(_, d)| d)));
    let base_url = format!("https://{host}/owa");
    let mut out = Vec::new();
    for d in dirs {
        let Ok(bytes) = std::fs::read(d.join("manifest.xml")) else { continue };
        let Ok(mut ext) = parse_manifest(&bytes, "Default", "Default") else { continue };
        ext.scope = "Default";
        ext.mandatory = false;
        ext.enabled_by_default = true;
        ext.installed_by_version = INSTALLED_VERSION.to_owned();
        let (id, ns) = (ext.id.clone(), ext.manifest.ns.clone());
        let f = |u: &str| complete_url(&base_url, &mailbox, &version, &id, u);
        rewrite_tree(&mut ext.manifest, &ns, &f);
        // The icon URLs are read again from the rewritten manifest (`GetAndValidateIconUrl` is evaluated before the rewrite in
        // Exchange, `IconURL` is the unrewritten value there; `UpdateSourceLocation` rewrites the manifest only).
        let mut els = Vec::new();
        ext.manifest.descendants(&ns, "IconUrl", &mut els);
        if let Some(e) = els.first() {
            ext.icon_url = Some(locale_value(e));
        }
        let mut els = Vec::new();
        ext.manifest.descendants(&ns, "HighResolutionIconUrl", &mut els);
        if let Some(e) = els.first() {
            ext.hi_icon_url = Some(locale_value(e));
        }
        out.push(ext);
    }
    out
}

// ------------------------------------------------------------------ the user's master table

const TABLE_NAME: &str = "ExtensionMasterTable";

/// The user's `ExtensionMasterTable`: `<ExtensionList><Extension>...`. Records of extensions with a manifest are user-installed
/// extensions; records without one hold the user's choice for a default (provided) extension.
pub struct Table {
    pub doc: El,
    pub size: usize,
}

impl Table {
    fn empty() -> Table {
        Table { doc: El::new("ExtensionList"), size: 0 }
    }
    pub fn records(&self) -> impl Iterator<Item = &El> {
        self.doc.elements().filter(|e| e.local() == "Extension")
    }
    pub fn records_mut(&mut self) -> impl Iterator<Item = &mut El> {
        self.doc.elements_mut().filter(|e| e.local() == "Extension")
    }
    pub fn record_of(&self, id: &str) -> Option<&El> {
        self.records().find(|r| r.child_text("ExtensionId").is_some_and(|i| i.eq_ignore_ascii_case(id)))
    }
    /// `TryConfigureExistingRecord`: runs `f` on every record of the id; whether there was one.
    pub fn configure(&mut self, id: &str, f: &mut dyn FnMut(&mut El)) -> bool {
        let mut hit = false;
        for r in self.records_mut() {
            if r.child_text("ExtensionId").is_some_and(|i| i.eq_ignore_ascii_case(id)) {
                f(r);
                hit = true;
            }
        }
        hit
    }
    pub fn push(&mut self, rec: El) {
        self.doc.kids.push(Xn::El(rec));
        self.doc.empty = false;
    }
    pub fn remove_where(&mut self, pick: &dyn Fn(&El) -> bool) {
        self.doc.kids.retain(|k| !matches!(k, Xn::El(e) if e.local() == "Extension" && pick(e)));
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        self.doc.to_xml().into_bytes()
    }
}

/// `LoadMasterTable` / `LoadXmlFromMasterTable`: the Inbox configuration `ExtensionMasterTable`, created empty when missing.
pub async fn load_table(ctx: &Ctx) -> R<Table> {
    let bytes = super::userconfig::read_inbox_xml(ctx, TABLE_NAME).await?;
    if bytes.is_empty() {
        return Ok(Table::empty());
    }
    let doc = parse_doc(&bytes).map_err(|e| EwsError::from(ExtErr::internal(format!("The app list for the mailbox can't be read for the following reason: {e}."))))?;
    if doc.local() != "ExtensionList" {
        return Ok(Table::empty());
    }
    Ok(Table { size: bytes.len(), doc })
}

/// `SaveXML`.
pub async fn save_table(ctx: &Ctx, t: &Table) -> R<()> {
    super::userconfig::write_inbox_xml(ctx, TABLE_NAME, &t.to_bytes()).await
}

/// `ExtensionData.ConvertToXml(shouldIncludeManifest, false)`: a record of the master table.
pub fn record_of(e: &Ext, with_manifest: bool) -> El {
    let mut r = El::new("Extension");
    let b = |v: bool| if v { "True" } else { "False" };
    r.push_text_child("ExtensionId", &e.id);
    r.push_text_child("enabled", b(e.enabled));
    r.push_text_child("disablereason", &e.disable_reason);
    r.push_text_child("ConsentState", &e.consent);
    r.push_text_child("installedByVersion", if e.installed_by_version.is_empty() { "15.0.516.0" } else { &e.installed_by_version });
    if let Some(t) = &e.installed_date_time {
        r.push_text_child("installedDateTime", t);
    }
    if with_manifest {
        r.push_text_child("type", e.kind);
        r.push_text_child("scope", e.scope);
        let mut m = El::new("manifest");
        m.kids.push(Xn::El(e.manifest.clone()));
        m.empty = false;
        r.kids.push(Xn::El(m));
    }
    r
}

/// The user-installed extension of a master table record (`ExtensionData.ConvertFromMasterTableXml`); `None` for a record without a
/// manifest, or one that does not read (Exchange removes those from the table).
fn ext_of_record(r: &El) -> Option<Ext> {
    let m = r.child("manifest")?;
    let root = m.elements().next()?;
    let kind = match r.child_text("type")?.as_str() {
        "Default" => "Default",
        "Private" => "Private",
        _ => return None,
    };
    if !r.child_text("scope")?.eq_ignore_ascii_case("User") {
        return None;
    }
    let mut e = parse_manifest(root.to_xml().as_bytes(), "User", kind).ok()?;
    e.enabled = r.child_text("enabled").is_some_and(|v| v.eq_ignore_ascii_case("true"));
    e.disable_reason = r.child_text("disablereason").unwrap_or_else(|| "NotDisabled".into());
    e.app_status = r.child_text("appstatus").unwrap_or_default();
    e.installed_date_time = r.child_text("installedDateTime");
    e.installed_by_version = r.child_text("installedByVersion").unwrap_or_default();
    e.consent = r.child_text("ConsentState").unwrap_or_else(|| "NotResponded".into());
    Some(e)
}

/// The user's installed extensions from the table, in `GetMasterTableExtensions` order: last record first; a repeated
/// id and version is dropped.
pub fn table_extensions(t: &Table) -> Vec<Ext> {
    let recs: Vec<&El> = t.records().collect();
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for r in recs.into_iter().rev() {
        let Some(e) = ext_of_record(r) else { continue };
        let key = format!("{}{}", e.id, e.version_str);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(e);
    }
    out
}

/// `CreateDictionaryFromExtensionList`: one extension per id, the one with the higher schema version.
fn by_id(list: Vec<Ext>, only_1_0: bool) -> Vec<Ext> {
    let mut out: Vec<Ext> = Vec::new();
    for e in list {
        if only_1_0 && e.schema != vec![1, 0] {
            continue;
        }
        match out.iter().position(|x| x.id == e.id) {
            Some(i) => {
                if out[i].schema <= e.schema {
                    out[i] = e;
                }
            }
            None => out.push(e),
        }
    }
    out
}

/// `InstalledExtensionTable.GetExtensions` for a user: the user's installed extensions followed by the provided (default)
/// extensions with the user's choice applied. `only_1_0`: schema 1.0 extensions only; `enabled_only`: the enabled ones.
pub fn merged(t: &Table, provided: &[Ext], enabled_only: bool, only_1_0: bool) -> Vec<Ext> {
    let masters = by_id(table_extensions(t), only_1_0);
    let mut out: Vec<Ext> = Vec::new();
    // `AddMasterTableExtensionsToMergedList`: records of provided extensions only configure those.
    for m in masters.iter().filter(|m| !provided.iter().any(|p| p.id == m.id)) {
        if !enabled_only || m.enabled {
            out.push(m.clone());
        }
    }
    // `AddProvidedExtensionsToMergedList`
    for p in provided.iter().filter(|p| !only_1_0 || p.schema == vec![1, 0]) {
        let mut e = p.clone();
        e.enabled = match t.record_of(&p.id) {
            Some(r) => p.mandatory || r.child_text("enabled").is_some_and(|v| v.eq_ignore_ascii_case("true")),
            None => p.mandatory || p.enabled_by_default,
        };
        if !enabled_only || e.enabled {
            out.push(e);
        }
    }
    out
}

/// The master table's size limit check of `AddExtension`.
pub fn check_table_size(t: &Table) -> Result<(), ExtErr> {
    if t.size > MAX_MASTER_TABLE {
        return Err(ExtErr::internal("This add-in can't be installed because the total add-in size limit has been exceeded. Please uninstall any unused add-ins to free up space."));
    }
    Ok(())
}
