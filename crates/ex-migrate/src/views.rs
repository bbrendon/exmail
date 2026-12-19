//! What a mailbox keeps besides its items that Exchange's own mailbox move carries along: the associated messages (folder
//! views `IPM.Microsoft.FolderDesign.NamedView` in each folder and in Common Views, `IPM.Configuration.*` messages and the
//! like, in each folder and in the mailbox root) and the user photo.
//!
//! With the default `AssociatedMessagesCopyOption`
//! (`FAICopyOption.Copy`, `NewRequest.AssociatedMessagesCopyOption`) every associated message is copied with all its
//! properties except the classes in `FolderContentsMapper.IgnoredMessageClasses` (`IPM.ExtendedRule.Message`,
//! `IPM.Rule.Message`: the rules are copied through the rule table). Over EWS only the properties that are asked for by tag
//! can be read, so every associated message is copied with its class, subject and the properties of [`ASSOC_PROPS`] (view
//! descriptor, roaming configuration); a message that has none of them is copied as an empty shell and reported.
//!
//! The photo: `MailboxPhotoWriter` keeps it as an associated message `IPM.UserPhoto` of the configuration folder (the
//! mailbox root, `DefaultFolderType.Configuration`), one named binary property per size (`UserPhotoHR648x648` ... in the
//! set `PSETID_Common`, `UserPhotoSchema`).

use crate::{
    ews::{EwsError, EwsResult, Op, check, messages},
    source::{Source, ext_prop},
    transport::TransportError,
    xml::{Node, esc},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};

/// The class of the view messages (MS-OXOCFG: named views are `IPM.Microsoft.FolderDesign.NamedView`).
pub const NAMED_VIEW: &str = "ipm.microsoft.folderdesign.namedview";
/// Classes MRS never copies (`FolderContentsMapper.IgnoredMessageClasses`; the rules have their own path).
pub const IGNORED_CLASSES: [&str; 2] = ["ipm.extendedrule.message", "ipm.rule.message"];
/// The photo message (`IPM.UserPhoto`, also the preview) has its own path (`GetUserPhoto`).
const PHOTO_CLASS: &str = "ipm.userphoto";
/// At most this many associated items are listed per folder, and one property's binary is cut at this size.
const MAX_LISTED: usize = 2000;
pub const MAX_DESCRIPTOR: usize = 1 << 20;

/// The type of an associated-message property EWS can be asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Binary,
    Text,
    Int,
}

impl Kind {
    fn ews(self) -> &'static str {
        match self {
            Kind::Binary => "Binary",
            Kind::Text => "String",
            Kind::Int => "Integer",
        }
    }
}

/// The properties read from every associated message (property id, type): the view descriptor of MS-OXOCFG
/// (PidTagViewDescriptorBinary 0x7001, Strings 0x7002, Name 0x7006, Version 0x7007) and the roaming-configuration
/// properties of the `IPM.Configuration.*` messages (PidTagRoamingDatatypes 0x7C06, RoamingDictionary 0x7C07,
/// RoamingXmlStream 0x7C08, RoamingBinary 0x7C09). EWS returns only properties that are asked for by tag, so these are all
/// that can be read; the subject and class come as item fields.
pub const ASSOC_PROPS: [(u16, Kind); 8] = [
    (0x7001, Kind::Binary),
    (0x7002, Kind::Text),
    (0x7006, Kind::Text),
    (0x7007, Kind::Int),
    (0x7C06, Kind::Int),
    (0x7C07, Kind::Binary),
    (0x7C08, Kind::Binary),
    (0x7C09, Kind::Binary),
];

/// The sizes of the mailbox photo (`UserPhotoSize`, largest first), as the EWS `size` query value.
pub const PHOTO_SIZES: [&str; 9] = ["HR648x648", "HR504x504", "HR432x432", "HR360x360", "HR240x240", "HR120x120", "HR96x96", "HR64x64", "HR48x48"];

#[derive(Debug, Clone, PartialEq)]
pub enum PropVal {
    Binary(Vec<u8>),
    Text(String),
    Int(i32),
}

/// One associated message of a folder (a view, a configuration message ...).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AssocMessage {
    /// The source item id.
    pub src_id: String,
    pub class: String,
    pub subject: String,
    /// The properties of [`ASSOC_PROPS`] the message has, by property id.
    pub props: Vec<(u16, PropVal)>,
}

impl AssocMessage {
    pub fn from_item(src_id: &str, n: &Node) -> Option<Self> {
        let class = n.text_of("ItemClass")?.to_owned();
        let mut props = Vec::new();
        for (id, kind) in ASSOC_PROPS {
            let Some(v) = ext_prop(n, &format!("0x{id:04x}")) else { continue };
            let val = match kind {
                Kind::Binary if v.len() > MAX_DESCRIPTOR / 3 * 4 + 8 => None,
                Kind::Binary => B64.decode(v.as_bytes()).ok().map(PropVal::Binary),
                Kind::Text => Some(PropVal::Text(v.to_owned())),
                Kind::Int => v.trim().parse().ok().map(PropVal::Int),
            };
            props.extend(val.map(|v| (id, v)));
        }
        Some(Self { src_id: src_id.to_owned(), class, subject: n.text_of("Subject").unwrap_or_default().to_owned(), props })
    }

    /// Identifies what is written (class, subject and every property), to tell an unchanged message from a changed one.
    pub fn fingerprint(&self) -> String {
        use md5::{Digest, Md5};
        let mut h = Md5::new();
        let mut part = |b: &[u8]| {
            h.update((b.len() as u64).to_le_bytes());
            h.update(b);
        };
        part(self.class.as_bytes());
        part(self.subject.as_bytes());
        for (id, v) in &self.props {
            part(&id.to_le_bytes());
            match v {
                PropVal::Binary(b) => part(b),
                PropVal::Text(t) => part(t.as_bytes()),
                PropVal::Int(i) => part(&i.to_le_bytes()),
            }
        }
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// A folder of the source: by its id or by its distinguished name.
#[derive(Debug, Clone, Copy)]
pub enum FolderRef<'a> {
    Id(&'a str),
    Distinguished(&'a str),
}

impl FolderRef<'_> {
    fn xml(self) -> String {
        match self {
            FolderRef::Id(i) => format!("<t:FolderId Id=\"{}\"/>", esc(i)),
            FolderRef::Distinguished(d) => format!("<t:DistinguishedFolderId Id=\"{}\"/>", esc(d)),
        }
    }
}

/// The associated messages of a folder.
#[derive(Debug, Clone, Default)]
pub struct FolderAssoc {
    /// Every copyable associated message that could be read.
    pub messages: Vec<AssocMessage>,
    /// The source ids of all copyable associated messages the folder listed (also those that could not be read).
    pub listed: Vec<String>,
    /// The listing stopped at the limit: the ids that are missing from `listed` are unknown.
    pub capped: bool,
}

impl Source {
    /// The associated messages of a folder: `FindItem` with `Traversal="Associated"`, then each one with its properties
    /// (`GetItem`: a table column would cut the large binary). Rule messages are left out (own path, as MRS does).
    pub async fn folder_assoc(&self, folder: FolderRef<'_>) -> EwsResult<FolderAssoc> {
        let mut ids: Vec<String> = Vec::new();
        let mut out = FolderAssoc::default();
        let (mut offset, mut listed) = (0usize, 0usize);
        loop {
            let resp = self
                .client
                .call(
                    Op::FindItem,
                    " Traversal=\"Associated\"",
                    &format!(
                        "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"item:ItemClass\"/></t:AdditionalProperties></m:ItemShape>\
                         <m:IndexedPageItemView MaxEntriesReturned=\"200\" Offset=\"{offset}\" BasePoint=\"Beginning\"/><m:ParentFolderIds>{}</m:ParentFolderIds>",
                        folder.xml()
                    ),
                )
                .await?;
            let msg = messages(&resp).into_iter().next().ok_or_else(|| EwsError::Parse("FindItem response has no message".into()))?;
            check(Op::FindItem, msg)?;
            let root = msg.c("RootFolder");
            let mut page = 0usize;
            if let Some(items) = root.and_then(|r| r.c("Items")) {
                for it in &items.children {
                    page += 1;
                    let class = it.text_of("ItemClass").unwrap_or_default();
                    let lc = class.to_ascii_lowercase();
                    // Everything but the rule messages is copied.
                    if !IGNORED_CLASSES.contains(&lc.as_str()) && !lc.starts_with("ipm.rule.") && !lc.starts_with(PHOTO_CLASS) && !crate::rules_fai::is_template_class(class) && !lc.is_empty()
                        && let Some(id) = it.c("ItemId").and_then(|i| i.attr("Id"))
                    {
                        ids.push(id.to_owned());
                    }
                }
            }
            listed += page;
            offset += page;
            let last = root.and_then(|r| r.attr("IncludesLastItemInRange")).is_none_or(|v| v == "true");
            if page == 0 || last {
                break;
            }
            if listed >= MAX_LISTED {
                out.capped = true;
                break;
            }
        }
        let mut shape = String::from("<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"item:ItemClass\"/><t:FieldURI FieldURI=\"item:Subject\"/>");
        for (id, kind) in ASSOC_PROPS {
            shape.push_str(&format!("<t:ExtendedFieldURI PropertyTag=\"0x{id:04X}\" PropertyType=\"{}\"/>", kind.ews()));
        }
        shape.push_str("</t:AdditionalProperties></m:ItemShape>");
        out.listed = ids.clone();
        for chunk in ids.chunks(10) {
            let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
            for (id, res) in refs.iter().zip(self.get_items_shape(&shape, &refs).await?) {
                // A message that cannot be read is left out; the next one is still tried.
                if let Some(v) = res.ok().as_ref().and_then(|n| AssocMessage::from_item(id, n)) {
                    out.messages.push(v);
                }
            }
        }
        Ok(out)
    }

    /// The id of the `Common Views` folder in the root of the mailbox (`FindFolder` lists it with the other internal folders).
    pub async fn common_views_folder(&self) -> EwsResult<Option<String>> {
        let resp = self
            .client
            .call(
                Op::FindFolder,
                " Traversal=\"Shallow\"",
                "<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"folder:DisplayName\"/></t:AdditionalProperties></m:FolderShape>\
                 <m:ParentFolderIds><t:DistinguishedFolderId Id=\"root\"/></m:ParentFolderIds>",
            )
            .await?;
        let msg = messages(&resp).into_iter().next().ok_or_else(|| EwsError::Parse("FindFolder response has no message".into()))?;
        check(Op::FindFolder, msg)?;
        Ok(msg
            .c("RootFolder")
            .and_then(|r| r.c("Folders"))
            .and_then(|f| f.children.iter().find(|f| f.c("DisplayName").is_some_and(|d| d.trimmed().eq_ignore_ascii_case("Common Views"))))
            .and_then(|f| f.c("FolderId"))
            .and_then(|i| i.attr("Id"))
            .map(str::to_owned))
    }

    /// `GetUserPhoto` of a user in one size: `GET <ews>/s/GetUserPhoto?email=<address>&size=<size>`. `None` when the user has no
    /// photo (404, or an answer that is not an image).
    pub async fn user_photo(&self, address: &str, size: &str) -> EwsResult<Option<UserPhoto>> {
        let q: String = address.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        let r = self.client.get(&format!("/s/GetUserPhoto?email={q}&size={size}")).await?;
        match r.status.as_u16() {
            200 => {
                let image = r.headers.get(hyper::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.to_ascii_lowercase().starts_with("image/"));
                let thumbprint = r.headers.get(hyper::header::ETAG).and_then(|v| v.to_str().ok()).and_then(parse_thumbprint);
                Ok((image && !r.body.is_empty()).then_some(UserPhoto { data: r.body, thumbprint }))
            }
            404 => Ok(None),
            401 => Err(TransportError::Auth.into()),
            s => Err(EwsError::Status(s)),
        }
    }
}

/// A photo as `GetUserPhoto` answers it.
#[derive(Debug, Clone)]
pub struct UserPhoto {
    pub data: Vec<u8>,
    /// The photo thumbprint of the ETag header: the mailbox property `UserPhotoCacheId`.
    pub thumbprint: Option<i32>,
}

/// The thumbprint of an ETag.
pub fn parse_thumbprint(etag: &str) -> Option<i32> {
    let t = etag.trim().trim_start_matches("W/").trim_matches('"');
    (t.len() == 8).then(|| u32::from_str_radix(t, 16).ok()).flatten().map(|v| v as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_thumbprints() {
        assert_eq!(parse_thumbprint("\"0000002A\""), Some(42));
        assert_eq!(parse_thumbprint("\"FFFFFFFF\""), Some(-1));
        assert_eq!(parse_thumbprint("W/\"A1B2C3D4\""), Some(0xA1B2C3D4u32 as i32));
        assert_eq!(parse_thumbprint("\"abc\""), None);
        assert_eq!(parse_thumbprint("\"ZZZZZZZZ\""), None);
    }
}
