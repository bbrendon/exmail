//! Messaging records management in the mailbox: the retention properties of items and folders and the `MRM` user
//! configuration the Managed Folder Assistant keeps in the Inbox.
//!
//! The item properties `PolicyTag` 0x3019 (`PR_POLICY_TAG`, the 16 bytes of `Guid.ToByteArray()`),
//! `RetentionPeriod` 0x301A (days), `StartDateEtc` 0x301B (12 bytes: an Int32 and a FILETIME, `CompositeProperty`),
//! `RetentionDate` 0x301C and `RetentionFlags` 0x301D (`RetentionAndArchiveFlags`, `FlagsMan`); the folder carries
//! the same properties for its own tag. Archive tags have their own three (`ArchiveTag`, `ArchivePeriod`, `ArchiveDate`). The tag list clients read is the stream of the Inbox user configuration
//! `MRM` (the FAI message `IPM.Configuration.MRM`, `PidTagRoamingXmlStream` 0x7C08), written by
//! `MrmFaiFormatter.Serialize` and read by `PolicyTagList.GetPolicyTakListFromXmlStream` /
//! `MrmFaiFormatter.Deserialize`.

use chrono::{DateTime, Utc};
use ex_rules::props::{PropValue, Style};
use uuid::Uuid;

use crate::error::Result;
use crate::mapi::PropBlob;
use crate::model::FolderRole;
use crate::store::Store;

pub const POLICY_TAG: u16 = 0x3019;
pub const RETENTION_PERIOD: u16 = 0x301A;
pub const START_DATE_ETC: u16 = 0x301B;
pub const RETENTION_DATE: u16 = 0x301C;
pub const RETENTION_FLAGS: u16 = 0x301D;
/// `PR_ARCHIVE_TAG`, `PR_ARCHIVE_PERIOD` (days) and `PR_ARCHIVE_DATE` (`PropTag.ArchiveTag`, `ArchivePeriod`,
/// `ArchiveDate`): the personal archive tag of an item or folder and when the item is due to move.
pub const ARCHIVE_TAG: u16 = 0x3018;
pub const ARCHIVE_PERIOD: u16 = 0x301E;
pub const ARCHIVE_DATE: u16 = 0x301F;
const ROAMING_XML_STREAM: u32 = 0x7C08;
/// The class of the Inbox's `MRM` user configuration message.
pub const MRM_CLASS: &str = "IPM.Configuration.MRM";
/// `UserConfiguration` XML streams are read up to this size (a client cannot make the store parse more).
const MAX_XML: usize = 8 << 20;
/// More tags than any organization has (`TenantTagLimit` is 500).
const MAX_TAGS: usize = 5000;

/// `RetentionAndArchiveFlags` (`Data.Storage`).
pub mod flags {
    pub const EXPLICIT_TAG: i32 = 1;
    pub const USER_OVERRIDE: i32 = 2;
    pub const AUTOTAG: i32 = 4;
    pub const PERSONAL_TAG: i32 = 8;
    /// `ExplictArchiveTag`: the archive tag of the folder was set on it.
    pub const EXPLICIT_ARCHIVE_TAG: i32 = 0x10;
    /// `KeepInPlace`.
    pub const KEEP_IN_PLACE: i32 = 0x20;
}

/// 100 ns ticks between 1601-01-01 and 1970-01-01.
const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

pub fn filetime(t: DateTime<Utc>) -> u64 {
    (t.timestamp() * 10_000_000 + i64::from(t.timestamp_subsec_nanos()) / 100 + FILETIME_UNIX_EPOCH).max(0) as u64
}

pub fn from_filetime(ft: u64) -> Option<DateTime<Utc>> {
    let ticks = (ft as i64).checked_sub(FILETIME_UNIX_EPOCH)?;
    DateTime::from_timestamp(ticks.div_euclid(10_000_000), (ticks.rem_euclid(10_000_000) * 100) as u32)
}

fn blob(id: u16, v: PropValue) -> PropBlob {
    let mut w = ex_rules::wire::Writer::new();
    v.write(&mut w, Style::Nspi);
    PropBlob { tag: (u32::from(id) << 16) | u32::from(v.ptype()), value: w.into_vec() }
}

fn read(overlay: &[PropBlob], id: u16, ptype: u16) -> Option<PropValue> {
    let b = overlay.iter().find(|b| b.tag == (u32::from(id) << 16) | u32::from(ptype))?;
    PropValue::read(&mut ex_rules::wire::Reader::new(&b.value), ptype, Style::Nspi).ok()
}

/// `Guid.ToByteArray()` of the .NET original: the first three groups little endian.
pub fn guid_bytes(g: Uuid) -> Vec<u8> {
    g.to_bytes_le().to_vec()
}

/// `ElcMailboxHelper.GetGuidFromBytes`: `None` for anything but 16 bytes.
pub fn guid_from_bytes(b: &[u8]) -> Option<Uuid> {
    Some(Uuid::from_bytes_le(b.try_into().ok()?))
}

/// The retention properties of an item or a folder.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RetentionProps {
    pub policy_tag: Option<Uuid>,
    /// Days; on an item it is only present for an explicit (personal) tag.
    pub period: Option<i32>,
    /// `CompositeProperty`: the default retention period (days) and the start date.
    pub start_date_etc: Option<(i32, Option<DateTime<Utc>>)>,
    pub retention_date: Option<DateTime<Utc>>,
    pub flags: Option<i32>,
    pub archive_tag: Option<Uuid>,
    /// Days, 0 for "never". On an item it marks a tag set on the item itself; an inherited one has no period.
    pub archive_period: Option<i32>,
    pub archive_date: Option<DateTime<Utc>>,
}

impl RetentionProps {
    pub fn from_overlay(o: &[PropBlob]) -> Self {
        let mut p = Self::default();
        if let Some(PropValue::Binary(b)) = read(o, POLICY_TAG, 0x0102) {
            p.policy_tag = guid_from_bytes(&b);
        }
        if let Some(PropValue::I32(n)) = read(o, RETENTION_PERIOD, 0x0003) {
            p.period = Some(n);
        }
        if let Some(PropValue::Binary(b)) = read(o, START_DATE_ETC, 0x0102)
            && b.len() == 12
        {
            let n = i32::from_le_bytes(b[..4].try_into().unwrap_or_default());
            let ft = u64::from_le_bytes(b[4..].try_into().unwrap_or_default());
            p.start_date_etc = Some((n, if ft == 0 { None } else { from_filetime(ft) }));
        }
        if let Some(PropValue::SysTime(t)) = read(o, RETENTION_DATE, 0x0040) {
            p.retention_date = from_filetime(t);
        }
        if let Some(PropValue::I32(n)) = read(o, RETENTION_FLAGS, 0x0003) {
            p.flags = Some(n);
        }
        if let Some(PropValue::Binary(b)) = read(o, ARCHIVE_TAG, 0x0102) {
            p.archive_tag = guid_from_bytes(&b);
        }
        if let Some(PropValue::I32(n)) = read(o, ARCHIVE_PERIOD, 0x0003) {
            p.archive_period = Some(n);
        }
        if let Some(PropValue::SysTime(t)) = read(o, ARCHIVE_DATE, 0x0040) {
            p.archive_date = from_filetime(t);
        }
        p
    }

    /// The overlay values to set and the property ids to delete so that the item shows exactly this state.
    pub fn to_overlay(&self) -> (Vec<PropBlob>, Vec<u16>) {
        let (mut set, mut del) = (Vec::new(), Vec::new());
        match self.policy_tag {
            Some(g) => set.push(blob(POLICY_TAG, PropValue::Binary(guid_bytes(g)))),
            None => del.push(POLICY_TAG),
        }
        match self.period {
            Some(n) => set.push(blob(RETENTION_PERIOD, PropValue::I32(n))),
            None => del.push(RETENTION_PERIOD),
        }
        match self.start_date_etc {
            Some((n, d)) => {
                let mut b = n.to_le_bytes().to_vec();
                b.extend_from_slice(&d.map_or(0, filetime).to_le_bytes());
                set.push(blob(START_DATE_ETC, PropValue::Binary(b)));
            }
            None => del.push(START_DATE_ETC),
        }
        match self.retention_date {
            Some(d) => set.push(blob(RETENTION_DATE, PropValue::SysTime(filetime(d)))),
            None => del.push(RETENTION_DATE),
        }
        match self.flags {
            Some(n) => set.push(blob(RETENTION_FLAGS, PropValue::I32(n))),
            None => del.push(RETENTION_FLAGS),
        }
        match self.archive_tag {
            Some(g) => set.push(blob(ARCHIVE_TAG, PropValue::Binary(guid_bytes(g)))),
            None => del.push(ARCHIVE_TAG),
        }
        match self.archive_period {
            Some(n) => set.push(blob(ARCHIVE_PERIOD, PropValue::I32(n))),
            None => del.push(ARCHIVE_PERIOD),
        }
        match self.archive_date {
            Some(d) => set.push(blob(ARCHIVE_DATE, PropValue::SysTime(filetime(d)))),
            None => del.push(ARCHIVE_DATE),
        }
        (set, del)
    }
}

/// One `ContentSettings` element of a tag.
#[derive(Debug, Clone, PartialEq)]
pub struct StoreContent {
    pub guid: Uuid,
    /// `ExpiryAgeLimit`: days (`TimeSpan.TotalDays`).
    pub age_days: f64,
    pub message_class: String,
    /// `RetentionActionType` name.
    pub action: String,
}

/// A tag of the `MRM` configuration (`StoreTagData`).
#[derive(Debug, Clone, PartialEq)]
pub struct StoreTag {
    /// `ObjectGuid`: the AD object.
    pub object_guid: Uuid,
    /// `Guid`: the `RetentionId`.
    pub retention_id: Uuid,
    pub name: String,
    pub comment: String,
    /// `ElcFolderType` name.
    pub kind: String,
    /// `ArchiveTag` / `DefaultArchiveTag` elements.
    pub is_archive: bool,
    pub default_archive: bool,
    pub must_display_comment: bool,
    pub is_visible: bool,
    pub opted_into: bool,
    pub localized_names: Vec<String>,
    pub localized_comments: Vec<String>,
    pub content: Vec<StoreContent>,
}

/// The `MRM` configuration (`MrmFaiFormatter`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MrmConfig {
    pub hold_enabled: bool,
    pub hold_comment: String,
    pub hold_url: String,
    pub full_crawl_required: bool,
    pub deleted_tags: Vec<Uuid>,
    pub tags: Vec<StoreTag>,
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c => o.push(c),
        }
    }
    o
}

fn unesc(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// .NET `bool.ToString()`.
fn net_bool(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}

/// .NET `double.ToString()` of a whole or fractional day count.
fn net_days(d: f64) -> String {
    if d.fract() == 0.0 && d.abs() < 1e15 { format!("{}", d as i64) } else { format!("{d}") }
}

impl MrmConfig {
    /// `MrmFaiFormatter.SerializeStoreTags`.
    pub fn to_xml(&self) -> String {
        let mut o = String::from("<UserConfiguration><Info version=\"Exchange.14\"><Data>");
        o.push_str(&format!(
            "<RetentionHold Enabled=\"{}\" RetentionComment=\"{}\" RetentionUrl=\"{}\" />",
            net_bool(self.hold_enabled),
            esc(&self.hold_comment),
            esc(&self.hold_url)
        ));
        o.push_str(&format!("<ArchiveSync FullCrawlRequired=\"{}\" />", net_bool(self.full_crawl_required)));
        for g in &self.deleted_tags {
            o.push_str(&format!("<DeletedTag Guid=\"{g}\" />"));
        }
        for t in &self.tags {
            let el = if t.default_archive {
                "DefaultArchiveTag"
            } else if t.is_archive {
                "ArchiveTag"
            } else {
                "PolicyTag"
            };
            o.push_str(&format!(
                "<{el} ObjectGuid=\"{}\" Guid=\"{}\" Name=\"{}\" Comment=\"{}\" Type=\"{}\" MustDisplayComment=\"{}\" IsVisible=\"{}\" OptedInto=\"{}\">",
                t.object_guid,
                t.retention_id,
                esc(&t.name),
                esc(&t.comment),
                esc(&t.kind),
                net_bool(t.must_display_comment),
                net_bool(t.is_visible),
                net_bool(t.opted_into)
            ));
            for (parent, child, list) in
                [("LocalizedName", "Name", &t.localized_names), ("LocalizedComment", "Comment", &t.localized_comments)]
            {
                if !list.is_empty() {
                    o.push_str(&format!("<{parent}>"));
                    for v in list {
                        o.push_str(&format!("<{child}>{}</{child}>", esc(v)));
                    }
                    o.push_str(&format!("</{parent}>"));
                }
            }
            for c in &t.content {
                o.push_str(&format!(
                    "<ContentSettings Guid=\"{}\" ExpiryAgeLimit=\"{}\" MessageClass=\"{}\" RetentionAction=\"{}\" />",
                    c.guid,
                    net_days(c.age_days),
                    esc(&c.message_class),
                    esc(&c.action)
                ));
            }
            o.push_str(&format!("</{el}>"));
        }
        o.push_str("</Data></Info></UserConfiguration>");
        o
    }

    /// `MrmFaiFormatter.Deserialize` / `PolicyTagList.GetPolicyTakListFromXmlStream`: what cannot be read is skipped;
    /// the number of tags is bounded.
    pub fn parse_xml(raw: &[u8]) -> Option<Self> {
        if raw.len() > MAX_XML {
            return None;
        }
        let raw = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
        let text = if raw.starts_with(&[0xFF, 0xFE]) {
            let units: Vec<u16> = raw[2..].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            String::from_utf16(&units).ok()?
        } else {
            String::from_utf8(raw.to_vec()).ok()?
        };
        let mut cfg = MrmConfig::default();
        let mut cur: Option<StoreTag> = None;
        // Text of an open <Name> / <Comment> child.
        let mut child: Option<(&'static str, String)> = None;
        let mut rest = text.as_str();
        while let Some(lt) = rest.find('<') {
            let after = &rest[lt + 1..];
            let Some(gt) = tag_end(after) else { break };
            let (inner, tail) = (&after[..gt], &after[gt + 1..]);
            let text_before = &rest[..lt];
            rest = tail;
            if let Some((_, buf)) = child.as_mut() {
                buf.push_str(text_before);
            }
            if inner.starts_with('?') || inner.starts_with('!') {
                continue;
            }
            if let Some(name) = inner.strip_prefix('/') {
                let name = name.trim();
                match name {
                    "PolicyTag" | "ArchiveTag" | "DefaultArchiveTag" => {
                        if let Some(t) = cur.take()
                            && cfg.tags.len() < MAX_TAGS
                        {
                            cfg.tags.push(t);
                        }
                    }
                    "Name" | "Comment" => {
                        if let (Some((k, buf)), Some(t)) = (child.take(), cur.as_mut()) {
                            let v = unesc(&buf);
                            if k == "Name" { t.localized_names.push(v) } else { t.localized_comments.push(v) }
                        }
                    }
                    _ => {}
                }
                continue;
            }
            let selfclose = inner.ends_with('/');
            let body = inner.trim_end_matches('/');
            let (name, attrs) = split_attrs(body);
            let get = |k: &str| attrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
            let flag = |k: &str| get(k).is_some_and(|v| v.eq_ignore_ascii_case("true"));
            match name {
                "RetentionHold" => {
                    cfg.hold_enabled = flag("Enabled");
                    cfg.hold_comment = get("RetentionComment").unwrap_or_default().to_owned();
                    cfg.hold_url = get("RetentionUrl").unwrap_or_default().to_owned();
                }
                "ArchiveSync" => cfg.full_crawl_required = flag("FullCrawlRequired"),
                "DeletedTag" => {
                    if let Some(g) = get("Guid").and_then(|v| Uuid::parse_str(v).ok())
                        && cfg.deleted_tags.len() < MAX_TAGS
                    {
                        cfg.deleted_tags.push(g);
                    }
                }
                "PolicyTag" | "ArchiveTag" | "DefaultArchiveTag" => {
                    let tag = StoreTag {
                        object_guid: get("ObjectGuid").and_then(|v| Uuid::parse_str(v).ok()).unwrap_or_default(),
                        retention_id: get("Guid").and_then(|v| Uuid::parse_str(v).ok()).unwrap_or_default(),
                        name: get("Name").unwrap_or_default().to_owned(),
                        comment: get("Comment").unwrap_or_default().to_owned(),
                        kind: get("Type").unwrap_or("Personal").to_owned(),
                        is_archive: name != "PolicyTag",
                        default_archive: name == "DefaultArchiveTag",
                        must_display_comment: flag("MustDisplayComment"),
                        // `StoreTagData`: a missing attribute reads as false.
                        is_visible: flag("IsVisible"),
                        opted_into: flag("OptedInto"),
                        localized_names: Vec::new(),
                        localized_comments: Vec::new(),
                        content: Vec::new(),
                    };
                    if selfclose {
                        if cfg.tags.len() < MAX_TAGS {
                            cfg.tags.push(tag);
                        }
                    } else {
                        cur = Some(tag);
                    }
                }
                "ContentSettings" => {
                    if let Some(t) = cur.as_mut()
                        && t.content.len() < 64
                    {
                        t.content.push(StoreContent {
                            guid: get("Guid").and_then(|v| Uuid::parse_str(v).ok()).unwrap_or_default(),
                            age_days: get("ExpiryAgeLimit").and_then(|v| v.parse().ok()).filter(|d: &f64| d.is_finite()).unwrap_or(0.0),
                            message_class: get("MessageClass").unwrap_or("*").to_owned(),
                            action: get("RetentionAction").unwrap_or_default().to_owned(),
                        });
                    }
                }
                "Name" if cur.is_some() && !selfclose => child = Some(("Name", String::new())),
                "Comment" if cur.is_some() && !selfclose => child = Some(("Comment", String::new())),
                _ => {}
            }
        }
        Some(cfg)
    }
}

/// The index of the `>` that ends a tag, skipping quoted attribute values.
fn tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return Some(i),
            _ => {}
        }
    }
    None
}

fn split_attrs(body: &str) -> (&str, Vec<(String, String)>) {
    let body = body.trim();
    let name_end = body.find(char::is_whitespace).unwrap_or(body.len());
    let (name, mut rest) = (&body[..name_end], body[name_end..].trim_start());
    let mut attrs = Vec::new();
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim();
        let after = rest[eq + 1..].trim_start();
        let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
        let Some(end) = after[1..].find(q) else { break };
        if attrs.len() < 64 {
            attrs.push((key.to_owned(), unesc(&after[1..1 + end])));
        }
        rest = after[end + 2..].trim_start();
    }
    (name, attrs)
}

fn xml_blob(xml: &str) -> PropBlob {
    let mut value = vec![1u8];
    value.extend_from_slice(&(xml.len() as u32).to_le_bytes());
    value.extend_from_slice(xml.as_bytes());
    PropBlob { tag: (ROAMING_XML_STREAM << 16) | 0x0102, value }
}

impl Store {
    /// The `MRM` configuration of a mailbox (`None` when the Managed Folder Assistant has not written one or it cannot be
    /// read: `PolicyTagList.GetPolicyTagListFromMailboxSession` returns null then).
    pub async fn mrm_config(&self, account_id: i64) -> Result<Option<MrmConfig>> {
        let Ok(inbox) = self.folder_by_role(account_id, FolderRole::Inbox).await else { return Ok(None) };
        for item in self.items_filtered(account_id, inbox.id, Some(true)).await? {
            if !item.item_class.eq_ignore_ascii_case(MRM_CLASS) {
                continue;
            }
            for b in self.item_overlay(account_id, item.id).await? {
                if b.tag >> 16 != ROAMING_XML_STREAM {
                    continue;
                }
                let v = &b.value;
                if v.first() == Some(&1)
                    && let Some(len) = v.get(1..5).map(|l| u32::from_le_bytes(l.try_into().unwrap_or([0; 4])) as usize)
                    && let Some(xml) = v.get(5..).filter(|x| x.len() == len)
                {
                    return Ok(MrmConfig::parse_xml(xml));
                }
            }
        }
        Ok(None)
    }

    /// Writes the `MRM` configuration (`UserConfiguration.Save` of the Inbox's `MRM` message). Returns whether anything
    /// changed (the XML is only rewritten when it differs, like an assistant that finds the FAI unchanged).
    pub async fn set_mrm_config(&self, account_id: i64, cfg: &MrmConfig) -> Result<bool> {
        let inbox = self.folder_by_role(account_id, FolderRole::Inbox).await?;
        let xml = cfg.to_xml();
        let value = xml_blob(&xml);
        for item in self.items_filtered(account_id, inbox.id, Some(true)).await? {
            if item.item_class.eq_ignore_ascii_case(MRM_CLASS) {
                if self.item_overlay(account_id, item.id).await?.contains(&value) {
                    return Ok(false);
                }
                let up = crate::mapi::MessageUpdate { overlay_set: vec![value], ..Default::default() };
                self.update_message(account_id, item.id, up).await?;
                return Ok(true);
            }
        }
        let new = crate::mapi::NewMessage {
            item_class: MRM_CLASS.to_owned(),
            associated: true,
            props: serde_json::json!({}),
            overlay: vec![value],
            ..Default::default()
        };
        self.create_message(account_id, inbox.id, new).await?;
        Ok(true)
    }

    /// Removes the `MRM` configuration (the mailbox has no retention policy any more).
    pub async fn clear_mrm_config(&self, account_id: i64) -> Result<bool> {
        let Ok(inbox) = self.folder_by_role(account_id, FolderRole::Inbox).await else { return Ok(false) };
        let mut any = false;
        for item in self.items_filtered(account_id, inbox.id, Some(true)).await? {
            if item.item_class.eq_ignore_ascii_case(MRM_CLASS) {
                self.purge_item(account_id, item.id).await?;
                any = true;
            }
        }
        Ok(any)
    }

    /// The retention properties of an item.
    pub async fn item_retention(&self, account_id: i64, item_id: i64) -> Result<RetentionProps> {
        Ok(RetentionProps::from_overlay(&self.item_overlay(account_id, item_id).await?))
    }

    /// Makes an item carry exactly these retention properties (one change).
    pub async fn set_item_retention(&self, account_id: i64, item_id: i64, p: &RetentionProps) -> Result<()> {
        let (set, del) = p.to_overlay();
        self.set_item_overlay(account_id, item_id, &set, &del).await.map(|_| ())
    }

    /// The retention properties of a folder (`PolicyTag`, `RetentionPeriod`, `RetentionFlags` and the dates).
    pub async fn folder_retention(&self, account_id: i64, folder_id: i64) -> Result<RetentionProps> {
        Ok(RetentionProps::from_overlay(&self.folder_overlay(account_id, folder_id).await?))
    }

    /// Makes a folder carry exactly these retention properties.
    pub async fn set_folder_retention(&self, account_id: i64, folder_id: i64, p: &RetentionProps) -> Result<()> {
        let (set, del) = p.to_overlay();
        self.set_folder_overlay(account_id, folder_id, &set, &del).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(name: &str) -> StoreTag {
        StoreTag {
            object_guid: Uuid::from_u128(1),
            retention_id: Uuid::from_u128(2),
            name: name.into(),
            comment: "a \"b\" <c> & d".into(),
            kind: "Personal".into(),
            is_archive: false,
            default_archive: false,
            must_display_comment: true,
            is_visible: true,
            opted_into: false,
            localized_names: vec!["de:Eins".into()],
            localized_comments: vec![],
            content: vec![StoreContent {
                guid: Uuid::from_u128(3),
                age_days: 30.0,
                message_class: "*".into(),
                action: "DeleteAndAllowRecovery".into(),
            }],
        }
    }

    #[test]
    fn mrm_xml_round_trips() {
        let cfg = MrmConfig {
            hold_enabled: true,
            hold_comment: "c".into(),
            deleted_tags: vec![Uuid::from_u128(9)],
            tags: vec![tag("One"), StoreTag { is_archive: true, kind: "All".into(), content: vec![], ..tag("Arch") }],
            ..Default::default()
        };
        let xml = cfg.to_xml();
        assert!(xml.contains("ExpiryAgeLimit=\"30\""), "{xml}");
        assert_eq!(MrmConfig::parse_xml(xml.as_bytes()).unwrap(), cfg);
    }

    #[test]
    fn hostile_xml_does_not_panic() {
        for s in ["", "<", "<PolicyTag", "<PolicyTag Name=\"x", "</PolicyTag></Name>", "<Name>", "<<<>>>", "<PolicyTag Guid=\"zz\"><Name>x"] {
            let _ = MrmConfig::parse_xml(s.as_bytes());
        }
        let _ = MrmConfig::parse_xml(&[0xFF, 0xFE, 0x3C]);
    }

    #[test]
    fn retention_props_round_trip() {
        let p = RetentionProps {
            policy_tag: Some(Uuid::from_u128(0x0102030405060708090a0b0c0d0e0f10)),
            period: Some(30),
            start_date_etc: Some((0, DateTime::from_timestamp(1_700_000_000, 0))),
            retention_date: DateTime::from_timestamp(1_702_592_000, 0),
            flags: Some(flags::EXPLICIT_TAG | flags::PERSONAL_TAG),
            archive_tag: Some(Uuid::from_u128(1)),
            archive_period: Some(365),
            archive_date: DateTime::from_timestamp(1_731_536_000, 0),
        };
        let (set, del) = p.to_overlay();
        assert!(del.is_empty());
        assert_eq!(RetentionProps::from_overlay(&set), p);
        // The tag is the .NET byte order of the GUID.
        assert_eq!(guid_bytes(Uuid::parse_str("00112233-4455-6677-8899-aabbccddeeff").unwrap())[..4], [0x33, 0x22, 0x11, 0x00]);
        let (_, del) = RetentionProps::default().to_overlay();
        assert_eq!(del.len(), 8);
    }
}
