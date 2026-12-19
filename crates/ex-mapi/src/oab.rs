//! The offline address book (`/OAB`): what Outlook in cached mode downloads.
//!
//! Exchange generates the files in `OABGeneratorAssistant` (mailbox assistants) and serves them as static files below
//! `ClientAccess\OAB\<oab guid>\` behind `OABRequestHandler.HttpModule`, which only gates the request. Here the files
//! are built in memory from the same directory the NSPI address book reads ([`Gal`]):
//!
//! - `oab.xml`: the manifest ([MS-OXOAB] 2.1): one `OAL`, the Default Global Address List, with its `Full` file.
//! - `<oal id>-data-<seq>.lzx`: the version 4 full details file ([MS-OXOAB] 2.2, 2.3) in the compressed block format
//!   ([`OabCompressStream`]).
//!
//! - `<oal id>-binpatch-<seq>.lzx`: the differential patch from the previous sequence ([`crate::oab_diff`]), kept for
//!   `DiffRetentionPeriod`; the manifest lists them as `Diff` elements, newest first.
//!
//! Differences from the `Template` files are those of `[address_book] template_dir`; the blocks are
//! LZX streams of one uncompressed LZX block (not shrunk).

use crate::gal::{Entry, EntryKind, Gal, entry_cell};
use crate::props::{Cell, PropTag, PropValue};
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use ex_http::AppState;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

/// OABVersion.Version4: the `ver` attribute and the file header version.
const OAB_V4: u32 = 32;
const BLOCK_SIZE: usize = 262_144;
const COMPRESSED_MAX_VERSION: u32 = 3;
const COMPRESSED_MIN_VERSION: u32 = 1;
/// A manifest older than this is regenerated.
const MAX_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);
/// The default OAB's only address list.
const OAL_NAME: &str = "\\Default Global Address List";
const OAL_DN: &str = "/";
/// Code page of the ANSI strings.
const CP_UTF8: u32 = 65001;

const OAB_NAME: u32 = 0x6800_001F;
const OAB_DN: u32 = 0x6804_001E;
const OAB_SEQUENCE: u32 = 0x6801_0003;
const OAB_CONTAINER_GUID: u32 = 0x6802_001E;
const OAB_HAB_ROOT: u32 = 0x8C98_001E;
const TRUNCATED_PROPERTIES: u32 = 0x6805_1003;
/// PidTagAddressBookHomeMessageDatabase (ANSI): the DN of the mailbox database.
const HOME_MDB: u16 = 0x8006;

/// The header properties of the file.
const HEADER_PROPS: [(u32, u32); 5] = [(OAB_NAME, 0), (OAB_DN, 0), (OAB_SEQUENCE, 0), (OAB_CONTAINER_GUID, 0), (OAB_HAB_ROOT, 0)];

/// The record properties with their flags (1 ANR, 2 RDN, 4 Index, 8 Truncated), in the order Exchange writes them:
/// RDN, ANR, details, truncated, required, then the truncated-properties list
/// Taken from the OAB the lab generated.
const DETAIL_PROPS: [(u32, u32); 57] = [
    (0x3003_001E, 2),
    (0x39FE_001F, 2),
    (0x3A19_001F, 1),
    (0x800F_101F, 1),
    (0x8C8E_001F, 1),
    (0x3A06_001F, 1),
    (0x8C8F_001F, 1),
    (0x3A11_001F, 1),
    (0x3A00_001F, 1),
    (0x8C92_001F, 1),
    (0x3001_001F, 1),
    (0x8D0D_001F, 0),
    (0x8CE3_0003, 0),
    (0x8CE2_0003, 0),
    (0x8CB5_000B, 0),
    (0x8C73_0102, 0),
    (0x806A_0003, 0),
    (0x8CAC_101F, 0),
    (0x8C6D_0102, 0),
    (0x3905_0003, 0),
    (0x39FF_001E, 0),
    (0x8006_001E, 0),
    (0x8C6A_1102, 0),
    (0x3A70_1102, 0),
    (0x3A22_0102, 0),
    (0x3004_001F, 0),
    (0x3A21_001F, 0),
    (0x3A2E_001F, 0),
    (0x3A1C_001F, 0),
    (0x3A23_001F, 0),
    (0x3A2F_101F, 0),
    (0x3A1B_101F, 0),
    (0x3A09_001F, 0),
    (0x8011_001F, 0),
    (0x8C90_001F, 0),
    (0x3A18_001F, 0),
    (0x3A30_001F, 0),
    (0x8C91_001F, 0),
    (0x3A16_001F, 0),
    (0x3A17_001F, 0),
    (0x3A26_001F, 0),
    (0x3A2A_001F, 0),
    (0x3A28_001F, 0),
    (0x3A27_001F, 0),
    (0x3A29_001F, 0),
    (0x3A0A_001F, 0),
    (0x3A08_001F, 0),
    (0x3A40_000B, 0),
    (0x0FFE_0003, 0),
    (0x3900_0003, 0),
    (0x8CDB_000D, 8),
    (0x8CDA_000D, 8),
    (0x8CD9_000D, 8),
    (0x8CD8_000D, 8),
    (0x8CC2_0102, 8),
    (0x8C9E_0102, 8),
    (TRUNCATED_PROPERTIES, 0),
];

// ---------------------------------------------------------------------------------------------- file format

/// The OAB CRC: CRC-32 (polynomial 0xEDB88320) seeded with 0xFFFFFFFF and without the final
/// complement, which is what [MS-OXOAB] 2.2.? calls the CRC of the file body.
const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
static CRC_TABLE: [u32; 256] = crc_table();
pub(crate) const CRC_SEED: u32 = 0xFFFF_FFFF;

pub fn oab_crc(seed: u32, data: &[u8]) -> u32 {
    data.iter().fold(seed, |s, b| CRC_TABLE[((s & 0xFF) as u8 ^ b) as usize] ^ ((s >> 8) & 0x00FF_FFFF))
}

/// A "compressed unsigned integer" ([MS-OXOAB] 2.2.? /
fn put_cuint(out: &mut Vec<u8>, v: u32) {
    if v <= 127 {
        out.push(v as u8);
        return;
    }
    let n: u8 = if v <= 0xFF { 1 } else if v <= 0xFFFF { 2 } else if v <= 0xFF_FFFF { 3 } else { 4 };
    out.push(0x80 + n);
    out.extend_from_slice(&v.to_le_bytes()[..n as usize]);
}

fn valid_string(s: &str) -> &str {
    if s.contains('\0') { "Corrupted string discarded" } else { s }
}

/// Writes one value in the OAB encoding of its type; false when the type has no encoding.
fn put_value(out: &mut Vec<u8>, tag: u32, v: &PropValue) -> bool {
    match (tag & 0xFFFF, v) {
        (0x001F, PropValue::Unicode(s)) => {
            out.extend_from_slice(valid_string(s).as_bytes());
            out.push(0);
        }
        (0x001E, PropValue::Str8(b)) => {
            out.extend(b.iter().filter(|c| **c != 0));
            out.push(0);
        }
        (0x0003, PropValue::I32(n)) => put_cuint(out, *n as u32),
        (0x000B, PropValue::Bool(b)) => out.push(u8::from(*b)),
        (0x0102, PropValue::Binary(b)) => {
            put_cuint(out, b.len() as u32);
            out.extend_from_slice(b);
        }
        (0x101F, PropValue::MvUnicode(list)) => {
            let mut list: Vec<&String> = list.iter().collect();
            list.sort_by_key(|s| (s.to_lowercase(), std::cmp::Reverse(s.as_str())));
            put_cuint(out, list.len() as u32);
            for s in list {
                out.extend_from_slice(valid_string(s).as_bytes());
                out.push(0);
            }
        }
        _ => return false,
    }
    true
}

/// A record: size, presence bitmap (most significant bit first), the present values
fn put_record(out: &mut Vec<u8>, values: &[Option<Vec<u8>>]) {
    let start = out.len();
    out.extend_from_slice(&[0; 4]);
    let mut bitmap = vec![0u8; values.len().div_ceil(8)];
    for (i, v) in values.iter().enumerate() {
        if v.is_some() {
            bitmap[i / 8] |= 0x80 >> (i % 8);
        }
    }
    out.extend_from_slice(&bitmap);
    for v in values.iter().flatten() {
        out.extend_from_slice(v);
    }
    let size = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&size.to_le_bytes());
}

/// The value of a record property of a directory entry.
fn entry_value(e: &Entry, tag: u32) -> Option<Vec<u8>> {
    let t = PropTag(tag);
    // Truncated-property markers (object types) and the truncated list have no value of their own here.
    if t.ptype() == 0x000D || tag == TRUNCATED_PROPERTIES {
        return None;
    }
    let value = if t.id() == HOME_MDB {
        // The home database of a mailbox: `<server DN>/cn=Microsoft Private MDB`.
        match e.kind {
            EntryKind::Mailbox(_) => PropValue::Str8(format!("{}/cn=Microsoft Private MDB", e.ident.server_dn()).into_bytes()),
            _ => return None,
        }
    } else {
        match entry_cell(e, CP_UTF8, t) {
            Cell::Value(v) => v,
            _ => return None,
        }
    };
    let mut out = Vec::new();
    put_value(&mut out, tag, &value).then_some(out)
}

/// .NET `Guid.CompareTo`: field by field.
fn dotnet_guid_key(g: &Uuid) -> (u32, u16, u16, [u8; 8]) {
    let (a, b, c, d) = g.as_fields();
    (a, b, c, *d)
}

/// The records of the version 4 details file: one per entry, in the order of the object GUID
/// an entry whose GUID was seen is skipped.
fn build_records(entries: &[Entry]) -> (Vec<u8>, u32) {
    let mut keyed: Vec<(Uuid, &Entry)> = entries.iter().map(|e| (e.ident.mailbox_guid, e)).collect();
    keyed.sort_by_key(|(g, _)| dotnet_guid_key(g));
    keyed.dedup_by_key(|(g, _)| *g);
    let mut records = Vec::new();
    for (_, e) in &keyed {
        let values: Vec<Option<Vec<u8>>> = DETAIL_PROPS.iter().map(|(t, _)| entry_value(e, *t)).collect();
        put_record(&mut records, &values);
    }
    (records, keyed.len() as u32)
}

/// The version 4 full details file: header, property list, header record, the records ([MS-OXOAB] 2.2;
fn build_flt(records: &[u8], count: u32, seq: u32, oal_id: &Uuid) -> Vec<u8> {
    let mut body = Vec::new();
    let props_size = 8 + HEADER_PROPS.len() * 8 + 4 + DETAIL_PROPS.len() * 8;
    body.extend_from_slice(&(props_size as u32).to_le_bytes());
    for list in [&HEADER_PROPS[..], &DETAIL_PROPS[..]] {
        body.extend_from_slice(&(list.len() as u32).to_le_bytes());
        for (t, f) in list {
            body.extend_from_slice(&t.to_le_bytes());
            body.extend_from_slice(&f.to_le_bytes());
        }
    }
    let mut name = Vec::new();
    put_value(&mut name, OAB_NAME, &PropValue::Unicode(OAL_NAME.into()));
    let mut dn = Vec::new();
    put_value(&mut dn, OAB_DN, &PropValue::Str8(OAL_DN.as_bytes().to_vec()));
    let mut seq_v = Vec::new();
    put_value(&mut seq_v, OAB_SEQUENCE, &PropValue::I32(seq as i32));
    let mut guid = Vec::new();
    put_value(&mut guid, OAB_CONTAINER_GUID, &PropValue::Str8(oal_id.to_string().into_bytes()));
    // The header record names four of the five header properties (no HAB root).
    put_record(&mut body, &[Some(name), Some(dn), Some(seq_v), Some(guid)]);
    body.extend_from_slice(records);

    let mut file = Vec::with_capacity(12 + body.len());
    file.extend_from_slice(&OAB_V4.to_le_bytes());
    file.extend_from_slice(&oab_crc(CRC_SEED, &body).to_le_bytes());
    file.extend_from_slice(&count.to_le_bytes());
    file.extend_from_slice(&body);
    file
}

/// Frame size of the LZX stream inside a block.
const LZX_FRAME: usize = 32_768;
/// Uncompressed bytes per block: a block's LZX form is a few bytes longer than its data and must still fit
/// [`BLOCK_SIZE`].
const BLOCK_DATA: usize = BLOCK_SIZE - 256;

/// One block's data as an LZX stream made of a single uncompressed block (type 3): the data is not shrunk, but it
/// is valid LZX. Outlook's HrMoveDecompOneAddrFileV4 passes every block through its LZX decoder whatever the flags
/// of the block header say (the flags are read into a buffer and never looked at), so a block flagged
/// `NotCompressed` makes the download fail with 0xC00E4101.
fn lzx_stored(chunk: &[u8]) -> Vec<u8> {
    // Bit stream, 16 bit words little endian, most significant bit first: no E8 translation header bit (0), block type 3
    // (011), 24 bit block size, padding to the word; then R0, R1, R2 and the bytes themselves.
    let v: u32 = (3 << 28) | ((chunk.len() as u32) << 4);
    let mut head = Vec::with_capacity(16);
    head.extend_from_slice(&((v >> 16) as u16).to_le_bytes());
    head.extend_from_slice(&(v as u16).to_le_bytes());
    for _ in 0..3 {
        head.extend_from_slice(&1u32.to_le_bytes());
    }
    let mut out = Vec::with_capacity(chunk.len() + 16 + 2 * (chunk.len() / LZX_FRAME + 1) + 1);
    for (i, raw) in chunk.chunks(LZX_FRAME).enumerate() {
        let last = (i + 1) * LZX_FRAME >= chunk.len();
        let len = raw.len() + if i == 0 { head.len() } else { 0 } + usize::from(last && chunk.len() % 2 == 1);
        out.extend_from_slice(&(len as u16).to_le_bytes());
        if i == 0 {
            out.extend_from_slice(&head);
        }
        out.extend_from_slice(raw);
        if last && chunk.len() % 2 == 1 {
            out.push(0);
        }
    }
    out
}

/// The compressed file format ([MS-OXOAB] 2.3. Every block holds its data as stored LZX
/// ([`lzx_stored`]) and is flagged `Compressed`.
fn compress(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16 + 64 * (data.len() / BLOCK_DATA + 1));
    out.extend_from_slice(&COMPRESSED_MAX_VERSION.to_le_bytes());
    out.extend_from_slice(&COMPRESSED_MIN_VERSION.to_le_bytes());
    out.extend_from_slice(&(BLOCK_SIZE as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    for chunk in data.chunks(BLOCK_DATA) {
        let z = lzx_stored(chunk);
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&(z.len() as u32).to_le_bytes());
        out.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        out.extend_from_slice(&oab_crc(CRC_SEED, chunk).to_le_bytes());
        out.extend_from_slice(&z);
    }
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

fn xml_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// `oab.xml`.
fn manifest(oal_id: &Uuid, seq: u32, file_name: &str, compressed: &[u8], uncompressed_len: usize, diffs: &[DiffFile], templates: &[TemplateFile]) -> Vec<u8> {
    let sha = hex(&Sha1::digest(compressed));
    // The Full file, the Diff files (the newest first), then the templates.
    let mut diff = String::new();
    for d in diffs {
        diff.push_str(&format!(
            "    <Diff seq=\"{}\" ver=\"{OAB_V4}\" size=\"{}\" uncompressedsize=\"{}\" SHA=\"{}\">{}</Diff>\r\n",
            d.seq,
            d.data.len(),
            d.uncompressed,
            hex(&Sha1::digest(&d.data[..])),
            d.name,
        ));
    }
    let mut tpl = String::new();
    for t in templates {
        tpl.push_str(&format!(
            "    <Template seq=\"{seq}\" ver=\"{OAB_V4}\" size=\"{}\" uncompressedsize=\"{}\" SHA=\"{}\" langid=\"{}\" type=\"{}\">{}</Template>\r\n",
            t.data.len(),
            t.uncompressed,
            hex(&Sha1::digest(&t.data[..])),
            t.langid,
            t.kind,
            t.name,
        ));
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<OAB>\r\n  <OAL id=\"{id}\" dn=\"{dn}\" name=\"{name}\">\r\n    <Full seq=\"{seq}\" ver=\"{OAB_V4}\" size=\"{size}\" uncompressedsize=\"{un}\" SHA=\"{sha}\">{file}</Full>\r\n{diff}{tpl}  </OAL>\r\n</OAB>",
        id = oal_id,
        dn = xml_attr(OAL_DN),
        name = xml_attr(OAL_NAME),
        size = compressed.len(),
        un = uncompressed_len,
        file = file_name,
    );
    let mut out = vec![0xEF, 0xBB, 0xBF];
    out.extend_from_slice(xml.as_bytes());
    out
}

/// A `Diff` file of the manifest: the patch that takes the full file of the sequence before `seq` to the one of `seq`.
struct DiffFile {
    seq: u32,
    name: String,
    data: Arc<Vec<u8>>,
    /// Size of the full file the patch produces (the header's new file size).
    uncompressed: u32,
}

const DIFF_RETENTION_DAYS: u32 = 30;
const WORK_CYCLE_MINUTES: u32 = 8 * 60;

fn oldest_sequence_to_keep(current: u32) -> u32 {
    let cycles = DIFF_RETENTION_DAYS * 24 * 60 / WORK_CYCLE_MINUTES;
    if current >= cycles + 2 { current - cycles + 1 } else { 2 }
}

fn diff_name(oal_id: &Uuid, seq: u32) -> String {
    format!("{oal_id}-binpatch-{seq}.lzx")
}

fn flt_name(oal_id: &Uuid, seq: u32) -> String {
    format!("{oal_id}-data-{seq}.flt")
}

/// The sequence a diff file name carries, if it is one of this address list's.
fn diff_seq(oal_id: &Uuid, file: &str) -> Option<u32> {
    file.strip_prefix(&format!("{oal_id}-binpatch-"))?.strip_suffix(".lzx")?.parse().ok()
}

/// Makes the files of the diff chain: writes the patch from the previous sequence's uncompressed full file when the
/// content changed, keeps the uncompressed file of the current sequence (the next patch's old side) and the patches
/// of the retention window, deletes the rest. Exchange keeps the same files in the OAB directory
/// (`<guid>-data-<seq>.flt`, `<guid>-binpatch-<seq>.lzx`).
async fn diff_chain(dir: PathBuf, oal_id: Uuid, seq: u32, changed: bool, flt: Arc<Vec<u8>>) -> Vec<DiffFile> {
    tokio::task::spawn_blocking(move || {
        if std::fs::create_dir_all(&dir).is_err() {
            return Vec::new();
        }
        if changed && seq > 1 {
            // A missing previous file (first generation after an upgrade) means no patch for this step.
            if let Ok(old) = std::fs::read(dir.join(flt_name(&oal_id, seq - 1)))
                && let Some(patch) = crate::oab_diff::make_diff(&old, &flt)
            {
                let tmp = dir.join(format!("{}.tmp", diff_name(&oal_id, seq)));
                if std::fs::write(&tmp, &patch).is_ok() {
                    let _ = std::fs::rename(&tmp, dir.join(diff_name(&oal_id, seq)));
                }
            }
        }
        let flt_path = dir.join(flt_name(&oal_id, seq));
        if std::fs::metadata(&flt_path).ok().map(|m| m.len()) != Some(flt.len() as u64) {
            let tmp = dir.join(format!("{}.tmp", flt_name(&oal_id, seq)));
            if std::fs::write(&tmp, &flt[..]).is_ok() {
                let _ = std::fs::rename(&tmp, &flt_path);
            }
        }
        let oldest = oldest_sequence_to_keep(seq);
        let mut diffs = Vec::new();
        let prefix = oal_id.to_string();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if !name.starts_with(&prefix) {
                    continue;
                }
                if let Some(s) = diff_seq(&oal_id, &name) {
                    if s < oldest || s > seq {
                        let _ = std::fs::remove_file(e.path());
                    } else if let Ok(data) = std::fs::read(e.path())
                        && let Some(n) = data.get(16..20)
                    {
                        let uncompressed = u32::from_le_bytes([n[0], n[1], n[2], n[3]]);
                        diffs.push(DiffFile { seq: s, name, data: Arc::new(data), uncompressed });
                    }
                } else if name.ends_with(".flt") && name != flt_name(&oal_id, seq) || name.ends_with(".tmp") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        diffs.sort_by_key(|d| std::cmp::Reverse(d.seq));
        diffs
    })
    .await
    .unwrap_or_default()
}

/// A `Template` file of the manifest (the display templates of one language, from `[address_book] template_dir`).
struct TemplateFile {
    name: String,
    data: Arc<Vec<u8>>,
    uncompressed: u32,
    /// Four hex digits, lower case (`0409`).
    langid: String,
    /// `windows` or `mac`.
    kind: &'static str,
}

/// The template files named in the manifest, ordered by language, `windows` before `mac`.
fn template_files(state: &AppState, oal_id: &Uuid, seq: u32) -> Vec<TemplateFile> {
    let Some(t) = state.config.address_book.template_dir.as_deref().and_then(crate::templates::load) else { return Vec::new() };
    let mut v: Vec<TemplateFile> = t
        .oab_files()
        .filter_map(|(key, data)| {
            let (kind, lcid) = if let Some(l) = key.strip_prefix("lng") {
                ("windows", l)
            } else {
                ("mac", key.strip_prefix("mac")?)
            };
            let uncompressed = data.get(12..16).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))?;
            Some(TemplateFile { name: format!("{oal_id}-{key}-{seq}.lzx"), data: data.clone(), uncompressed, langid: lcid.to_owned(), kind })
        })
        .collect();
    v.sort_by(|a, b| a.langid.cmp(&b.langid).then(a.kind.len().cmp(&b.kind.len()).reverse()));
    v
}

// ---------------------------------------------------------------------------------------------- generation

/// What one generation published.
pub struct Generated {
    pub oab_guid: Uuid,
    pub oal_id: Uuid,
    pub sequence: u32,
    /// `(file name, bytes)`: `oab.xml` and the full details file.
    pub files: Vec<(String, Arc<Vec<u8>>)>,
    pub modified: DateTime<Utc>,
    dir_generation: i64,
    /// `Update-OfflineAddressBook` requests this generation was built after.
    requested: u64,
}

/// Generates the OAB files from the directory.
pub async fn generate(state: &AppState) -> Option<Generated> {
    let oab_guid = state.store.oab_guid().await.ok()?;
    let oal_id = state.store.oal_id().await.ok()?;
    let dir_generation = state.store.directory_generation().await.unwrap_or(0);
    let requested = state.store.oab_regenerations().await.unwrap_or(0);
    let gal = Gal::load(state, CP_UTF8).await;
    let (records, count) = build_records(gal.entries());
    // The sequence only moves when the records changed.
    let (seq, changed) = state.store.oab_sequence(&hex(&Sha1::digest(&records))).await.ok()?;
    let flt = Arc::new(build_flt(&records, count, seq, &oal_id));
    let diffs = diff_chain(state.config.data_dir.join("oab"), oal_id, seq, changed, flt.clone()).await;
    let data_name = format!("{oal_id}-data-{seq}.lzx");
    let lzx = compress(&flt);
    let tpl = template_files(state, &oal_id, seq);
    let xml = manifest(&oal_id, seq, &data_name, &lzx, flt.len(), &diffs, &tpl);
    let _ = state.store.oab_record_generation(count).await;
    let mut files = vec![("oab.xml".to_owned(), Arc::new(xml)), (data_name, Arc::new(lzx))];
    files.extend(diffs.into_iter().map(|d| (d.name, d.data)));
    files.extend(tpl.into_iter().map(|t| (t.name, t.data)));
    Some(Generated {
        oab_guid,
        oal_id,
        sequence: seq,
        files,
        modified: Utc::now(),
        dir_generation,
        requested,
    })
}

static CACHE: OnceLock<tokio::sync::Mutex<HashMap<PathBuf, Arc<Generated>>>> = OnceLock::new();

/// The current files: regenerated when the directory changed since the last generation or the files are a day old
/// (Exchange regenerates on a schedule, daily at 5 AM by default, and on request when the files are missing).
async fn current(state: &AppState) -> Option<Arc<Generated>> {
    let mut cache = CACHE.get_or_init(Default::default).lock().await;
    let key = state.config.data_dir.clone();
    let gen_now = state.store.directory_generation().await.unwrap_or(0);
    let requested = state.store.oab_regenerations().await.unwrap_or(0);
    if let Some(g) = cache.get(&key)
        && g.dir_generation == gen_now
        && g.requested == requested
        && (Utc::now() - g.modified).to_std().is_ok_and(|age| age < MAX_AGE)
    {
        return Some(g.clone());
    }
    let g = Arc::new(generate(state).await?);
    cache.insert(key, g.clone());
    Some(g)
}

// ---------------------------------------------------------------------------------------------- HTTP

fn http_date(t: DateTime<Utc>) -> String {
    t.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// A bare answer; IIS adds the rest (see ex_http::iis).
fn status(code: u16) -> Response {
    StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR).into_response()
}

/// `Range: bytes=...` with one range: the first and last byte to send. `Err` when it cannot be satisfied.
fn parse_range(value: &str, len: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = value.trim().strip_prefix("bytes=")?;
    if spec.contains(',') || len == 0 {
        // Several ranges are answered with the whole file here; an empty file has no satisfiable range.
        return if len == 0 { Some(Err(())) } else { None };
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    let range = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 {
            return Some(Err(()));
        }
        (len.saturating_sub(n), len - 1)
    } else {
        let first: u64 = a.parse().ok()?;
        let last = if b.is_empty() { len - 1 } else { b.parse::<u64>().ok()?.min(len - 1) };
        if first >= len || first > last {
            return Some(Err(()));
        }
        (first, last)
    };
    Some(Ok(range))
}

/// Serves `/OAB/<guid>/<file>` (any case).
pub async fn handle(state: AppState, req: Request) -> Response {
    if let Err(r) = state.authenticate(req.headers()).await {
        return r;
    }
    let method = req.method().clone();
    if method != Method::GET && method != Method::HEAD {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD")]).into_response();
    }
    // The segment after the application path, ended by a `/`.
    let path = req.uri().path().to_owned();
    let rest = path.get(4..).unwrap_or("").trim_start_matches('/');
    let Some((guid_text, file)) = rest.split_once('/') else {
        // RequestStatus.InvalidRequest
        return status(403);
    };
    let Ok(guid) = Uuid::parse_str(guid_text) else { return status(403) };
    if guid.is_nil() {
        return status(403);
    }
    // RequestStatus.AccessDenied (403, substatus 5): no offline address book of that GUID.
    let known = state.store.oab_guid().await.ok();
    if known != Some(guid) {
        return status(403);
    }
    if file.is_empty() {
        // IIS: directory listings are off.
        return status(403);
    }
    let Some(gen_) = current(&state).await else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
    let Some((name, data)) = gen_.files.iter().find(|(n, _)| n.eq_ignore_ascii_case(file)) else {
        // IIS: no such file in the OAB directory.
        return StatusCode::NOT_FOUND.into_response();
    };
    if name.eq_ignore_ascii_case("oab.xml") {
        let _ = state.store.oab_note_requested().await;
    }
    serve(req.headers(), method == Method::HEAD, name, data, gen_.modified)
}

/// IIS static file semantics: `Accept-Ranges`, `ETag`, `Last-Modified`, conditional and single range requests
/// (BITS, which Outlook downloads the OAB with, relies on them).
fn serve(headers: &HeaderMap, head: bool, name: &str, data: &Arc<Vec<u8>>, modified: DateTime<Utc>) -> Response {
    let mime = if name.ends_with(".xml") { "text/xml" } else { "application/octet-stream" };
    // IIS: the hex of the file time and the change number.
    let filetime = (modified.timestamp() as u64 + 11_644_473_600) * 10_000_000;
    let etag = format!("\"{filetime:x}:0\"");
    let last_modified = http_date(modified);
    let len = data.len() as u64;
    let get = |h: &str| headers.get(h).and_then(|v| v.to_str().ok());

    let not_modified = match get("if-none-match") {
        Some(v) => v.split(',').any(|t| t.trim() == etag || t.trim() == "*"),
        None => get("if-modified-since").is_some_and(|v| v.trim() == last_modified),
    };
    let mut b = Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::LAST_MODIFIED, &last_modified)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, &etag);
    if not_modified {
        return b.status(StatusCode::NOT_MODIFIED).body(Body::empty()).unwrap_or_default();
    }
    // If-Range: the range only applies when the validator still matches.
    let range_ok = get("if-range").is_none_or(|v| v.trim() == etag || v.trim() == last_modified);
    let range = if range_ok { get("range").and_then(|v| parse_range(v, len)) } else { None };
    let (code, from, to) = match range {
        Some(Ok((a, z))) => {
            b = b.header(header::CONTENT_RANGE, format!("bytes {a}-{z}/{len}"));
            (StatusCode::PARTIAL_CONTENT, a, z + 1)
        }
        Some(Err(())) => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .body(Body::empty())
                .unwrap_or_default();
        }
        None => (StatusCode::OK, 0, len),
    };
    b = b.header(header::CONTENT_LENGTH, HeaderValue::from(to - from));
    let body = if head { Body::empty() } else { Body::from(data[from as usize..to as usize].to_vec()) };
    b.status(code).body(body).unwrap_or_default()
}

/// `https://<host>/OAB/<guid>/`: the URL Autodiscover hands out.
pub fn oab_url(host: &str, guid: &Uuid) -> String {
    format!("https://{host}/OAB/{guid}/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_is_crc32_without_final_complement() {
        // CRC-32 of "123456789" is 0xCBF43926 with the final xor.
        assert_eq!(!oab_crc(CRC_SEED, b"123456789"), 0xCBF4_3926);
    }

    /// A real Exchange file (the decompiled OABRequestHandler sources ship one; git-ignored, so the test is skipped when
    /// it is absent): our CRC, property list and header agree with it.
    #[test]
    fn agrees_with_a_file_exchange_generated() {
        let Ok(d) = std::fs::read("/srv/exchange/analysis/raw/decompiled/Microsoft.Exchange.OABRequestHandler/GUID-data-1.flt") else {
            return;
        };
        assert_eq!(u32::from_le_bytes(d[0..4].try_into().unwrap()), OAB_V4);
        assert_eq!(u32::from_le_bytes(d[4..8].try_into().unwrap()), oab_crc(CRC_SEED, &d[12..]));
        // The property list (size, 5 header properties, 57 detail properties) is byte for byte ours.
        let list_start = 12;
        let mut ours = Vec::new();
        ours.extend_from_slice(&((8 + HEADER_PROPS.len() * 8 + 4 + DETAIL_PROPS.len() * 8) as u32).to_le_bytes());
        for l in [&HEADER_PROPS[..], &DETAIL_PROPS[..]] {
            ours.extend_from_slice(&(l.len() as u32).to_le_bytes());
            for (t, f) in l {
                ours.extend_from_slice(&t.to_le_bytes());
                ours.extend_from_slice(&f.to_le_bytes());
            }
        }
        assert_eq!(&d[list_start..list_start + ours.len()], &ours[..]);
    }

    #[test]
    fn manifest_lists_template_files_after_full() {
        let id = Uuid::nil();
        let data = Arc::new(compress(b"template"));
        let t = TemplateFile { name: "x-lng0409-2.lzx".into(), data: data.clone(), uncompressed: 8, langid: "0409".into(), kind: "windows" };
        let xml = String::from_utf8(manifest(&id, 2, "x-data-2.lzx", &data, 8, &[], &[t])).unwrap();
        assert!(xml.contains("</Full>\r\n    <Template seq=\"2\" ver=\"32\" size=\""));
        assert!(xml.contains("langid=\"0409\" type=\"windows\">x-lng0409-2.lzx</Template>\r\n  </OAL>"));
    }

    #[test]
    fn compressed_uint_encoding() {
        let enc = |v: u32| {
            let mut o = Vec::new();
            put_cuint(&mut o, v);
            o
        };
        assert_eq!(enc(0), [0]);
        assert_eq!(enc(127), [127]);
        assert_eq!(enc(128), [0x81, 0x80]);
        assert_eq!(enc(0x1234), [0x82, 0x34, 0x12]);
        assert_eq!(enc(0x0123_4567), [0x84, 0x67, 0x45, 0x23, 0x01]);
        // The lab writes DisplayTypeEx 0x40000000 as 84 00 00 00 40.
        assert_eq!(enc(0x4000_0000), [0x84, 0, 0, 0, 0x40]);
    }

    /// The stored LZX form, as accepted by Exchange's OABDecompressStream (checked on the lab, sizes 1 to 300001 bytes).
    #[test]
    fn blocks_are_stored_lzx_flagged_compressed() {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(hex(&compress(b"abc")), "030000000100000000000400030000000100000016000000030000003dbedbca14000030300001000000010000000100000061626300");
        assert_eq!(hex(&compress(b"abcd")), "03000000010000000000040004000000010000001600000004000000ee327d1214000030400001000000010000000100000061626364");
        // A 300 KB file takes two blocks, each (with its LZX overhead) within the maximum block size.
        let z = compress(&vec![7u8; 300_001]);
        assert_eq!(u32::from_le_bytes(z[12..16].try_into().unwrap()), 300_001);
        let first = u32::from_le_bytes(z[20..24].try_into().unwrap()) as usize;
        assert!(first <= BLOCK_SIZE);
    }

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range("bytes=0-9", 100), Some(Ok((0, 9))));
        assert_eq!(parse_range("bytes=90-", 100), Some(Ok((90, 99))));
        assert_eq!(parse_range("bytes=-10", 100), Some(Ok((90, 99))));
        assert_eq!(parse_range("bytes=5-500", 100), Some(Ok((5, 99))));
        assert_eq!(parse_range("bytes=100-", 100), Some(Err(())));
        assert_eq!(parse_range("bytes=0-1,5-6", 100), None);
        assert_eq!(parse_range("items=0-1", 100), None);
    }
}
