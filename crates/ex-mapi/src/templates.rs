//! Address book display templates: what NSPI `GetTemplateInfo` answers (the Properties dialog of an address book
//! entry) and what the offline address book publishes as its `Template` files.
//!
//! Exchange reads the templates from the directory: `CN=Display-Templates,CN=Addressing` holds, per locale
//! (`CN=<LCID hex>`), one object per display type (`CN=<type hex>`); `CN=Address-Templates` holds the templates of the
//! address types. They are Microsoft data and are not shipped: like the OWA client files they are copied from the
//! administrator's own Exchange into `[address_book] template_dir` (see `scripts/Export-AddressTemplates.ps1`):
//!
//! - `templates.tsv`: one tab separated line per object: kind (`display` or `address`), locale, name, legacyExchangeDN,
//!   addressEntryDisplayTable, addressEntryDisplayTableMSDOS (both base64), addressType, helpFileName, helpData32 (base64).
//! - `oab-templates.tsv`: `<name>.lzx<TAB><base64>` for the `lng<LCID>-<seq>.lzx` / `mac<LCID>-<seq>.lzx` files of an
//!   OAB Exchange generated.

use crate::props::{PropTag, PropValue, encode_string8, pt};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

pub const TI_TEMPLATE: u32 = 1;
pub const TI_SCRIPT: u32 = 4;
pub const TI_EMT: u32 = 0x10;
pub const TI_HELPFILE_NAME: u32 = 0x20;
pub const TI_HELPFILE_CONTENTS: u32 = 0x40;

/// An object of the Display-Templates or Address-Templates container.
#[derive(Debug, Clone, Default)]
pub struct Template {
    pub display: bool,
    pub locale: u32,
    /// The RDN: the display type in hex for a display template, the address type for an address template.
    pub name: String,
    pub legacy_dn: String,
    /// addressEntryDisplayTable (PidTagTemplateData).
    pub table: Vec<u8>,
    /// addressEntryDisplayTableMSDOS (PidTagScriptData).
    pub script: Vec<u8>,
    pub address_type: String,
    pub help_file_name: String,
    pub help_data: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct Templates {
    items: Vec<Template>,
    /// `lng0409` / `mac0409` -> the file Exchange generated (the sequence in its name is dropped).
    oab: BTreeMap<String, Arc<Vec<u8>>>,
}

fn b64(s: &str) -> Vec<u8> {
    STANDARD.decode(s.trim()).unwrap_or_default()
}

impl Templates {
    /// Parses `templates.tsv`; malformed lines are skipped.
    pub fn parse(tsv: &str, oab_tsv: &str) -> Templates {
        let mut t = Templates::default();
        for line in tsv.lines() {
            let f: Vec<&str> = line.trim_end_matches('\r').split('\t').collect();
            if f.len() < 9 || !matches!(f[0], "display" | "address") {
                continue;
            }
            t.items.push(Template {
                display: f[0] == "display",
                locale: u32::from_str_radix(f[1], 16).unwrap_or(0),
                name: f[2].to_owned(),
                legacy_dn: f[3].to_owned(),
                table: b64(f[4]),
                script: b64(f[5]),
                address_type: f[6].to_owned(),
                help_file_name: f[7].to_owned(),
                help_data: b64(f[8]),
            });
        }
        for line in oab_tsv.lines() {
            let Some((name, data)) = line.trim_end_matches('\r').split_once('\t') else { continue };
            // `lng0409-2.lzx`
            let Some(stem) = name.strip_suffix(".lzx") else { continue };
            let Some((kind, _seq)) = stem.rsplit_once('-') else { continue };
            let bytes = b64(data);
            if !bytes.is_empty() {
                t.oab.insert(kind.to_ascii_lowercase(), Arc::new(bytes));
            }
        }
        t
    }

    pub fn find_display(&self, locale: u32, display_type: u32) -> Option<&Template> {
        let name = format!("{display_type:X}");
        self.items.iter().find(|t| t.display && t.locale == locale && t.name.eq_ignore_ascii_case(&name))
    }

    /// With a DN: the object with that legacyExchangeDN (case-insensitive, `FindByExchangeLegacyDNs`).
    pub fn find_dn(&self, dn: &str) -> Option<&Template> {
        self.items.iter().find(|t| t.legacy_dn.eq_ignore_ascii_case(dn))
    }

    /// The `Template` files of the OAB: `(kind+LCID such as "lng0409", bytes)`.
    pub fn oab_files(&self) -> impl Iterator<Item = (&str, &Arc<Vec<u8>>)> {
        self.oab.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

type Loaded = (SystemTime, Option<Arc<Templates>>);
static CACHE: OnceLock<Mutex<BTreeMap<PathBuf, Loaded>>> = OnceLock::new();

/// The templates of `dir`, reread when `templates.tsv` changed.
pub fn load(dir: &Path) -> Option<Arc<Templates>> {
    let main = dir.join("templates.tsv");
    let stamp = std::fs::metadata(&main).and_then(|m| m.modified()).ok()?;
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    if let Some((s, t)) = cache.get(dir)
        && *s == stamp
    {
        return t.clone();
    }
    let tsv = std::fs::read_to_string(&main).ok()?;
    let oab = std::fs::read_to_string(dir.join("oab-templates.tsv")).unwrap_or_default();
    let t = Arc::new(Templates::parse(&tsv, &oab));
    cache.insert(dir.to_owned(), (stamp, Some(t.clone())));
    Some(t)
}

/// PidTagTemplateData as `GetTemplateInfo` returns it: the table with its strings converted from UTF-16 to the
/// client's code page. Layout: version (1), count, `count` 36-byte records whose last four bytes are the offset of a
/// UTF-16 string; the strings follow, re-encoded and NUL-terminated, the offsets rewritten.
fn convert_template(table: &[u8], cpid: u32) -> Option<Vec<u8>> {
    let u32_at = |o: usize| table.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if u32_at(0)? != 1 {
        return None;
    }
    let count = u32_at(4)? as usize;
    let head = 8usize.checked_add(count.checked_mul(36)?)?;
    let mut out = table.get(..head)?.to_vec();
    for i in 0..count {
        let at = 8 + i * 36 + 32;
        let off = u32_at(at)? as usize;
        let mut units = Vec::new();
        let mut p = off;
        while let Some(b) = table.get(p..p + 2) {
            let u = u16::from_le_bytes([b[0], b[1]]);
            if u == 0 {
                break;
            }
            units.push(u);
            p += 2;
        }
        let text = String::from_utf16_lossy(&units);
        let here = (out.len() as u32).to_le_bytes();
        out[at..at + 4].copy_from_slice(&here);
        out.extend_from_slice(&encode_string8(&text, cpid));
        out.push(0);
    }
    Some(out)
}

/// PidTagScriptData: the MS-DOS table with the count of 32-bit words ahead of it.
fn convert_script(script: &[u8]) -> Vec<u8> {
    if script.is_empty() {
        return vec![1, 0, 0, 0, 0, 0, 0, 0];
    }
    let words = script.len().div_ceil(4) as u32;
    let mut out = words.to_le_bytes().to_vec();
    out.extend_from_slice(script);
    out
}

/// The row `GetTemplateInfo` returns for the requested parts of a template.
pub fn template_row(t: &Template, flags: u32, cpid: u32) -> Vec<(PropTag, PropValue)> {
    let mut row = Vec::new();
    if flags & TI_TEMPLATE != 0
        && let Some(v) = convert_template(&t.table, cpid)
    {
        row.push((PropTag::new(TI_TEMPLATE as u16, pt::BINARY), PropValue::Binary(v)));
    }
    if flags & TI_SCRIPT != 0 {
        row.push((PropTag::new(TI_SCRIPT as u16, pt::BINARY), PropValue::Binary(convert_script(&t.script))));
    }
    if flags & TI_EMT != 0 {
        let e = if t.address_type.is_empty() { "EX" } else { &t.address_type };
        row.push((PropTag::new(TI_EMT as u16, pt::STRING8), PropValue::Str8(encode_string8(e, cpid))));
    }
    if flags & TI_HELPFILE_NAME != 0 && !t.help_file_name.is_empty() {
        row.push((PropTag::new(TI_HELPFILE_NAME as u16, pt::STRING8), PropValue::Str8(encode_string8(&t.help_file_name, cpid))));
    }
    if flags & TI_HELPFILE_CONTENTS != 0 && !t.help_data.is_empty() {
        row.push((PropTag::new(TI_HELPFILE_CONTENTS as u16, pt::BINARY), PropValue::Binary(t.help_data.clone())));
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Vec<u8> {
        // version 1, one record whose string "Ab" sits at offset 44.
        let mut t = vec![1, 0, 0, 0, 1, 0, 0, 0];
        let mut rec = [0u8; 36];
        rec[32..36].copy_from_slice(&44u32.to_le_bytes());
        t.extend_from_slice(&rec);
        t.extend_from_slice(&[b'A', 0, b'b', 0, 0, 0]);
        t
    }

    #[test]
    fn template_strings_move_to_the_code_page() {
        let out = convert_template(&table(), 1252).unwrap();
        assert_eq!(out.len(), 44 + 3);
        assert_eq!(u32::from_le_bytes(out[40..44].try_into().unwrap()), 44);
        assert_eq!(&out[44..], b"Ab\0");
        assert!(convert_template(&[2, 0, 0, 0, 0, 0, 0, 0], 1252).is_none());
    }

    #[test]
    fn script_gets_its_word_count_and_an_absent_one_is_empty() {
        assert_eq!(convert_script(&[9, 9, 9, 9, 9]), vec![2, 0, 0, 0, 9, 9, 9, 9, 9]);
        assert_eq!(convert_script(&[]), vec![1, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn lookup_by_locale_and_type_has_no_fallback() {
        let tsv = format!("display\t409\t0\t/o=x/cn=0\t{}\t\t\t\t\n", STANDARD.encode(table()));
        let t = Templates::parse(&tsv, "lng0409-2.lzx\tAAEC\n");
        assert!(t.find_display(0x409, 0).is_some());
        assert!(t.find_display(0x407, 0).is_none());
        assert!(t.find_dn("/O=X/CN=0").is_some());
        assert_eq!(t.oab_files().next().unwrap().0, "lng0409");
        let row = template_row(t.find_display(0x409, 0).unwrap(), TI_TEMPLATE | TI_EMT | TI_SCRIPT, 1252);
        assert_eq!(row.len(), 3);
    }
}
