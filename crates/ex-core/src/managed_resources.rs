//! Managed string resources of the control panel assemblies, read at run time from the operator's own `ecp/bin` folder.
//!
//! The control panel looks its texts up with `System.Resources.ResourceManager` over the embedded
//! `Microsoft.Exchange.Management.ControlPanel.{Strings,ClientStrings,EnumStrings}.resources` of
//! `Microsoft.Exchange.Management.ControlPanel.dll`, and the satellite assemblies `bin/<culture>/<assembly>.resources.dll`
//! (`ClientStrings.cs`, `Strings.cs`, `EnumStrings.cs`: `new ResourceManager("...ClientStrings", typeof(...).Assembly)`).
//! Nothing Microsoft is bundled: this module parses the PE/CLI metadata of the operator's files (ECMA-335 II.22, the
//! `ManifestResource` and `CustomAttribute` tables) and the `.resources` format (`System.Resources.ResourceReader`).
//!
//! The assemblies are untrusted input: every offset and length is checked, nothing panics, sizes are capped.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Largest assembly file read (the control panel's own is 4.5 MB).
const MAX_ASSEMBLY: u64 = 128 << 20;
/// Largest single embedded resource.
const MAX_RESOURCE: usize = 64 << 20;
/// Most names in one `.resources` file.
const MAX_NAMES: usize = 1_000_000;
/// The assembly all three tables belong to.
pub const CONTROL_PANEL: &str = "Microsoft.Exchange.Management.ControlPanel";

/// Where a library sits in Exchange's install, seen from the ECP folder (`[ecp] client_dir`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Folder {
    /// `<ecp>/bin`, copied with the folder.
    Ecp,
    /// `V15/Bin`; `<ecp>/bin` in a flat deployment.
    Install,
    /// `V15/ClientAccess/Owa/Bin`; `<ecp>/bin` in a flat deployment.
    Owa,
}

macro_rules! libraries {
    ($($id:ident = $name:expr, $folder:ident;)*) => {
        /// Every library this module reads by name. A text of another library needs a line here, which the start-up check and
        /// the test of the example configuration then cover.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Library { $($id),* }

        impl Library {
            pub const ALL: &[Library] = &[$(Library::$id),*];

            /// The assembly name, without `.dll`.
            pub fn assembly(self) -> &'static str {
                match self { $(Library::$id => $name),* }
            }

            fn folder(self) -> Folder {
                match self { $(Library::$id => Folder::$folder),* }
            }
        }
    };
}

libraries! {
    ControlPanel = CONTROL_PANEL, Ecp;
    OwaOptionStrings = "Microsoft.Exchange.Management.ControlPanel.OwaOptionStrings", Ecp;
    Storage = "Microsoft.Exchange.Data.Storage", Install;
    StorageClientStrings = "Microsoft.Exchange.Data.Storage.ClientStrings", Install;
    CoreStrings = "Microsoft.Exchange.Core.Strings", Install;
    TransportRules = "Microsoft.Exchange.MessagingPolicies.Rules", Install;
    RulesCommon = "Microsoft.Exchange.Rules.Common", Install;
    Directory = "Microsoft.Exchange.Data.Directory", Install;
    AirSync = "Microsoft.Exchange.AirSync.Common", Install;
    ClientsStrings = "Microsoft.Exchange.Clients.Strings", Owa;
}

/// The libraries of [`Library::ALL`] that are not where `client_dir` makes them looked for, with the folder looked in.
pub fn missing_libraries(client_dir: &Path) -> Vec<(Library, PathBuf)> {
    let res = Resources::new(client_dir);
    Library::ALL
        .iter()
        .filter_map(|&lib| {
            let dir = library_dir(client_dir, lib.folder())?;
            res.find_file(&dir, &format!("{}.dll", lib.assembly())).is_none().then_some((lib, dir))
        })
        .collect()
}

fn library_dir(client_dir: &Path, folder: Folder) -> Option<PathBuf> {
    match folder {
        Folder::Ecp => Some(client_dir.join("bin")),
        Folder::Install => install_bin(client_dir),
        Folder::Owa => Some(owa_bin(client_dir)),
    }
}

/// A file that is not the managed assembly or resource file it should be.
#[derive(Debug, PartialEq, Eq)]
pub struct Malformed(pub &'static str);

impl std::fmt::Display for Malformed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "malformed managed resources: {}", self.0)
    }
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o.checked_add(2)?)?.try_into().ok()?))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o.checked_add(4)?)?.try_into().ok()?))
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o.checked_add(8)?)?.try_into().ok()?))
}
fn var_at(b: &[u8], o: usize, size: usize) -> Option<usize> {
    if size == 2 { u16_at(b, o).map(usize::from) } else { u32_at(b, o).map(|v| v as usize) }
}

/// `[assembly: ScriptResource(scriptName, scriptResourceName, typeName)]` (System.Web.UI, `AssemblyInfo.cs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptResource {
    pub script_name: String,
    pub resource_name: String,
    pub type_name: String,
}

/// A parsed managed assembly: its embedded resources and its assembly-level `ScriptResource` attributes.
pub struct Assembly {
    data: Vec<u8>,
    /// (manifest resource name, start, length) of the embedded ones.
    resources: Vec<(String, usize, usize)>,
    pub script_resources: Vec<ScriptResource>,
}

// Metadata table ids used below.
const T_TYPEREF: usize = 0x01;
const T_MEMBERREF: usize = 0x0A;
const T_CUSTOMATTRIBUTE: usize = 0x0C;
const T_MANIFESTRESOURCE: usize = 0x28;
/// Padding id for coded-index tags that name no table (always zero rows).
const NONE: usize = 63;

impl Assembly {
    pub fn parse(data: Vec<u8>) -> Result<Assembly, Malformed> {
        let (resources, script_resources) = parse_assembly(&data).ok_or(Malformed("assembly"))?;
        Ok(Assembly { data, resources, script_resources })
    }

    pub fn open(path: &Path) -> Result<Assembly, Malformed> {
        let md = std::fs::metadata(path).map_err(|_| Malformed("unreadable file"))?;
        if md.len() > MAX_ASSEMBLY {
            return Err(Malformed("file too large"));
        }
        Assembly::parse(std::fs::read(path).map_err(|_| Malformed("unreadable file"))?)
    }

    /// The bytes of an embedded manifest resource (name compared without case).
    pub fn resource(&self, name: &str) -> Option<&[u8]> {
        let (_, start, len) = self.resources.iter().find(|(n, _, _)| n.eq_ignore_ascii_case(name))?;
        self.data.get(*start..start.checked_add(*len)?)
    }
}

type Parsed = (Vec<(String, usize, usize)>, Vec<ScriptResource>);

fn parse_assembly(d: &[u8]) -> Option<Parsed> {
    // PE headers.
    if d.get(0..2)? != b"MZ" {
        return None;
    }
    let pe = u32_at(d, 0x3c)? as usize;
    if d.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let coff = pe + 4;
    let nsec = usize::from(u16_at(d, coff + 2)?);
    let opt_size = usize::from(u16_at(d, coff + 16)?);
    let opt = coff + 20;
    let dirs = match u16_at(d, opt)? {
        0x10b => opt + 96,
        0x20b => opt + 112,
        _ => return None,
    };
    if nsec > 96 {
        return None;
    }
    let sec0 = opt.checked_add(opt_size)?;
    let mut sections = Vec::with_capacity(nsec);
    for i in 0..nsec {
        let s = sec0.checked_add(i * 40)?;
        let vsize = u32_at(d, s + 8)? as usize;
        let va = u32_at(d, s + 12)? as usize;
        let raw_size = u32_at(d, s + 16)? as usize;
        let raw = u32_at(d, s + 20)? as usize;
        sections.push((va, vsize.max(raw_size), raw));
    }
    let rva = |r: usize| -> Option<usize> {
        for &(va, size, raw) in &sections {
            if r >= va && r - va < size {
                let off = raw.checked_add(r - va)?;
                return (off < d.len()).then_some(off);
            }
        }
        None
    };
    // CLI header.
    let clr = u32_at(d, dirs + 14 * 8)? as usize;
    if clr == 0 {
        return None;
    }
    let cli = rva(clr)?;
    let md_off = rva(u32_at(d, cli + 8)? as usize)?;
    let res_rva = u32_at(d, cli + 24)? as usize;
    let res_size = u32_at(d, cli + 28)? as usize;
    // Metadata root and streams.
    if u32_at(d, md_off)? != 0x424A_5342 {
        return None;
    }
    let vlen = u32_at(d, md_off + 12)? as usize;
    let nstreams = usize::from(u16_at(d, md_off.checked_add(16)?.checked_add(vlen)?.checked_add(2)?)?);
    let mut p = md_off.checked_add(16)?.checked_add(vlen)?.checked_add(4)?;
    let (mut tables, mut strings, mut blob) = (None, None, None);
    for _ in 0..nstreams.min(32) {
        let off = u32_at(d, p)? as usize;
        let size = u32_at(d, p + 4)? as usize;
        let mut q = p + 8;
        while *d.get(q)? != 0 {
            q += 1;
        }
        let name = &d[p + 8..q];
        let range = md_off.checked_add(off)?..md_off.checked_add(off)?.checked_add(size)?;
        let s = d.get(range)?;
        match name {
            b"#~" | b"#-" => tables = Some(s),
            b"#Strings" => strings = Some(s),
            b"#Blob" => blob = Some(s),
            _ => {}
        }
        p = (q + 1 + 3) & !3;
    }
    let (tables, strings, blob) = (tables?, strings?, blob.unwrap_or(&[]));

    // Table stream header and row counts.
    let heap = *tables.get(6)?;
    let valid = u64_at(tables, 8)?;
    if valid >> 0x2D != 0 {
        return None;
    }
    let mut rows = [0usize; 64];
    let mut q = 24;
    for (t, row) in rows.iter_mut().enumerate().take(0x2D) {
        if valid >> t & 1 == 1 {
            *row = u32_at(tables, q)? as usize;
            q += 4;
        }
    }
    let str_sz = if heap & 1 != 0 { 4 } else { 2 };
    let guid_sz = if heap & 2 != 0 { 4 } else { 2 };
    let blob_sz = if heap & 4 != 0 { 4 } else { 2 };
    let t = |n: usize| if rows[n] > 0xFFFF { 4 } else { 2 };
    let c = |bits: u32, list: &[usize]| if list.iter().all(|&n| rows[n] < (1usize << (16 - bits))) { 2 } else { 4 };
    let rs = c(2, &[0x00, 0x1A, 0x23, 0x01]);
    let tdr = c(2, &[0x02, 0x01, 0x1B]);
    let hc = c(2, &[0x04, 0x08, 0x17]);
    let hca = c(5, &[0x06, 0x04, 0x01, 0x02, 0x08, 0x09, 0x0A, 0x00, 0x0E, 0x17, 0x14, 0x11, 0x1A, 0x1B, 0x20, 0x23, 0x26, 0x27, 0x28, 0x2A, 0x2C, 0x2B]);
    let hfm = c(1, &[0x04, 0x08]);
    let hds = c(2, &[0x02, 0x06, 0x20]);
    let mrp = c(3, &[0x02, 0x01, 0x1A, 0x06, 0x1B]);
    let hs = c(1, &[0x14, 0x17]);
    let mdr = c(1, &[0x06, 0x0A]);
    let mf = c(1, &[0x04, 0x06]);
    let imp = c(2, &[0x26, 0x23, 0x27]);
    let cat = c(3, &[NONE, NONE, 0x06, 0x0A, NONE]);
    let tom = c(1, &[0x02, 0x06]);
    // ECMA-335 II.22: the row size of every table.
    let row_size = |n: usize| -> usize {
        match n {
            0x00 => 2 + str_sz + 3 * guid_sz,
            0x01 => rs + 2 * str_sz,
            0x02 => 4 + 2 * str_sz + tdr + t(0x04) + t(0x06),
            0x03 => t(0x04),
            0x04 => 2 + str_sz + blob_sz,
            0x05 => t(0x06),
            0x06 => 4 + 2 + 2 + str_sz + blob_sz + t(0x08),
            0x07 => t(0x08),
            0x08 => 4 + str_sz,
            0x09 => t(0x02) + tdr,
            0x0A => mrp + str_sz + blob_sz,
            0x0B => 2 + hc + blob_sz,
            0x0C => hca + cat + blob_sz,
            0x0D => hfm + blob_sz,
            0x0E => 2 + hds + blob_sz,
            0x0F => 2 + 4 + t(0x02),
            0x10 => 4 + t(0x04),
            0x11 => blob_sz,
            0x12 => t(0x02) + t(0x14),
            0x13 => t(0x14),
            0x14 => 2 + str_sz + tdr,
            0x15 => t(0x02) + t(0x17),
            0x16 => t(0x17),
            0x17 => 2 + str_sz + blob_sz,
            0x18 => 2 + t(0x06) + hs,
            0x19 => t(0x02) + 2 * mdr,
            0x1A => str_sz,
            0x1B => blob_sz,
            0x1C => 2 + mf + str_sz + t(0x1A),
            0x1D => 4 + t(0x04),
            0x1E => 8,
            0x1F => 4,
            0x20 => 4 + 8 + 4 + blob_sz + 2 * str_sz,
            0x21 => 4,
            0x22 => 12,
            0x23 => 8 + 4 + blob_sz + 2 * str_sz + blob_sz,
            0x24 => 4 + t(0x23),
            0x25 => 12 + t(0x23),
            0x26 => 4 + str_sz + blob_sz,
            0x27 => 8 + 2 * str_sz + imp,
            0x28 => 8 + str_sz + imp,
            0x29 => 2 * t(0x02),
            0x2A => 4 + tom + str_sz,
            0x2B => mdr + blob_sz,
            _ => tdr + t(0x2A),
        }
    };
    let mut start = [0usize; 64];
    let mut acc = q;
    for n in 0..0x2D {
        start[n] = acc;
        acc = acc.checked_add(rows[n].checked_mul(row_size(n))?)?;
    }
    if acc > tables.len() {
        return None;
    }
    let cell = |n: usize, row: usize, col_off: usize| start[n] + row * row_size(n) + col_off;
    let string_at = |i: usize| -> Option<String> {
        let s = strings.get(i..)?;
        let end = s.iter().position(|&b| b == 0)?;
        Some(String::from_utf8_lossy(&s[..end]).into_owned())
    };

    // Embedded manifest resources: Offset, Flags, Name, Implementation (0 = this file).
    let mut resources = Vec::new();
    let res_base = if res_size > 0 { rva(res_rva) } else { None };
    for r in 0..rows[T_MANIFESTRESOURCE] {
        let off = u32_at(tables, cell(T_MANIFESTRESOURCE, r, 0))? as usize;
        let name = string_at(var_at(tables, cell(T_MANIFESTRESOURCE, r, 8), str_sz)?)?;
        let implementation = var_at(tables, cell(T_MANIFESTRESOURCE, r, 8 + str_sz), imp)?;
        if implementation != 0 {
            continue;
        }
        let at = res_base?.checked_add(off)?;
        let len = u32_at(d, at)? as usize;
        if len > MAX_RESOURCE {
            return None;
        }
        let begin = at + 4;
        d.get(begin..begin.checked_add(len)?)?;
        resources.push((name, begin, len));
    }

    // `[assembly: ScriptResource(..)]`: CustomAttribute rows whose parent is the Assembly (HasCustomAttribute tag 14) and
    // whose constructor is a MemberRef of `System.Web.UI.ScriptResourceAttribute`.
    let mut scripts = Vec::new();
    for r in 0..rows[T_CUSTOMATTRIBUTE] {
        let parent = var_at(tables, cell(T_CUSTOMATTRIBUTE, r, 0), hca)?;
        if parent & 0x1F != 14 {
            continue;
        }
        let ty = var_at(tables, cell(T_CUSTOMATTRIBUTE, r, hca), cat)?;
        if ty & 7 != 3 {
            continue;
        }
        let member = (ty >> 3).checked_sub(1)?;
        if member >= rows[T_MEMBERREF] {
            continue;
        }
        let class = var_at(tables, cell(T_MEMBERREF, member, 0), mrp)?;
        if class & 7 != 1 {
            continue;
        }
        let tr = (class >> 3).checked_sub(1)?;
        if tr >= rows[T_TYPEREF] {
            continue;
        }
        let tname = string_at(var_at(tables, cell(T_TYPEREF, tr, rs), str_sz)?)?;
        if tname != "ScriptResourceAttribute" {
            continue;
        }
        let value = var_at(tables, cell(T_CUSTOMATTRIBUTE, r, hca + cat), blob_sz)?;
        if let Some(sr) = script_resource_blob(blob, value) {
            scripts.push(sr);
        }
    }
    Some((resources, scripts))
}

/// A compressed unsigned integer (ECMA-335 II.23.2).
fn compressed(b: &[u8], p: usize) -> Option<(usize, usize)> {
    let f = *b.get(p)?;
    if f & 0x80 == 0 {
        Some((usize::from(f), 1))
    } else if f & 0xC0 == 0x80 {
        Some(((usize::from(f & 0x3F) << 8) | usize::from(*b.get(p + 1)?), 2))
    } else if f & 0xE0 == 0xC0 {
        Some(((usize::from(f & 0x1F) << 24) | (usize::from(*b.get(p + 1)?) << 16) | (usize::from(*b.get(p + 2)?) << 8) | usize::from(*b.get(p + 3)?), 4))
    } else {
        None
    }
}

/// Custom attribute value: prolog `0x0001`, then three `SerString`s.
fn script_resource_blob(blob: &[u8], idx: usize) -> Option<ScriptResource> {
    let (len, n) = compressed(blob, idx)?;
    let v = blob.get(idx + n..(idx + n).checked_add(len)?)?;
    if v.get(0..2)? != [1, 0] {
        return None;
    }
    let mut p = 2;
    let mut out = Vec::with_capacity(3);
    for _ in 0..3 {
        if *v.get(p)? == 0xFF {
            p += 1;
            out.push(String::new());
            continue;
        }
        let (l, n) = compressed(v, p)?;
        p += n;
        out.push(String::from_utf8_lossy(v.get(p..p.checked_add(l)?)?).into_owned());
        p += l;
    }
    let mut it = out.into_iter();
    Some(ScriptResource { script_name: it.next()?, resource_name: it.next()?, type_name: it.next()? })
}

/// The strings of one `.resources` file, in the order `ResourceReader` enumerates them (the name table, sorted by hash).
#[derive(Debug, Default)]
pub struct ResourceSet {
    /// A value that is not a string (or is null) is `None`.
    pub entries: Vec<(String, Option<String>)>,
    index: HashMap<String, usize>,
}

fn seven_bit(b: &[u8], p: &mut usize) -> Option<usize> {
    let mut v: usize = 0;
    for shift in (0..35).step_by(7) {
        let x = *b.get(*p)?;
        *p += 1;
        v |= usize::from(x & 0x7F) << shift;
        if x & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

impl ResourceSet {
    /// `System.Resources.ResourceReader` format, versions 1 and 2.
    pub fn parse(b: &[u8]) -> Result<ResourceSet, Malformed> {
        Self::parse_inner(b).ok_or(Malformed("resources"))
    }

    fn parse_inner(b: &[u8]) -> Option<ResourceSet> {
        if u32_at(b, 0)? != 0xBEEF_CACE {
            return None;
        }
        let skip = u32_at(b, 8)? as usize;
        let mut p = 12usize.checked_add(skip)?;
        let version = u32_at(b, p)?;
        if version != 1 && version != 2 {
            return None;
        }
        let n = u32_at(b, p + 4)? as usize;
        let ntypes = u32_at(b, p + 8)? as usize;
        p += 12;
        if n > MAX_NAMES || ntypes > 65_536 {
            return None;
        }
        for _ in 0..ntypes {
            let l = seven_bit(b, &mut p)?;
            p = p.checked_add(l)?;
        }
        p = p.checked_add(7)? & !7;
        let hashes = p;
        let positions = hashes.checked_add(n.checked_mul(4)?)?;
        let after = positions.checked_add(n.checked_mul(4)?)?;
        let data_off = u32_at(b, after)? as usize;
        let names = after + 4;
        b.get(hashes..after)?;
        let mut entries = Vec::with_capacity(n);
        let mut index = HashMap::with_capacity(n);
        for i in 0..n {
            let mut q = names.checked_add(u32_at(b, positions + i * 4)? as usize)?;
            let l = seven_bit(b, &mut q)?;
            let raw = b.get(q..q.checked_add(l)?)?;
            if l % 2 != 0 {
                return None;
            }
            let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            let name = String::from_utf16_lossy(&units);
            q += l;
            let mut v = data_off.checked_add(u32_at(b, q)? as usize)?;
            let code = seven_bit(b, &mut v)?;
            let value = if code == 1 {
                let l = seven_bit(b, &mut v)?;
                Some(String::from_utf8_lossy(b.get(v..v.checked_add(l)?)?).into_owned())
            } else {
                None
            };
            index.entry(name.clone()).or_insert(entries.len());
            entries.push((name, value));
        }
        Some(ResourceSet { entries, index })
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(*self.index.get(key)?)?.1.as_deref()
    }
}

/// The culture names `ResourceManager` tries for a culture tag, most specific first (`de-DE`: `de-DE`, `de`).
/// `None` for a tag `CultureInfo.GetCultureInfoByIetfLanguageTag` would refuse.
pub fn culture_chain(tag: &str) -> Option<Vec<String>> {
    if tag.is_empty() || tag.len() > 35 || !tag.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') || tag.starts_with('-') || tag.ends_with('-') || tag.contains("--") {
        return None;
    }
    let mut out = vec![tag.to_owned()];
    let mut cur = tag.to_owned();
    loop {
        let lower = cur.to_ascii_lowercase();
        // Windows parents of the Chinese regions are the script cultures.
        let parent = match lower.as_str() {
            "zh-cn" | "zh-sg" => Some("zh-Hans".to_owned()),
            "zh-tw" | "zh-hk" | "zh-mo" => Some("zh-Hant".to_owned()),
            _ => cur.rsplit_once('-').map(|(p, _)| p.to_owned()),
        };
        match parent {
            Some(p) if !p.is_empty() => {
                out.push(p.clone());
                cur = p;
            }
            _ => break,
        }
    }
    Some(out)
}

#[derive(Default)]
struct Cache {
    /// Directory names of `bin` by lower case (once read).
    bin: Option<HashMap<String, String>>,
    sets: HashMap<(String, String, String), Option<Arc<ResourceSet>>>,
    scripts: HashMap<String, Option<Arc<Vec<ScriptResource>>>>,
}

/// The resources of one operator ECP folder (`[ecp] client_dir`).
pub struct Resources {
    bin: PathBuf,
    cache: Mutex<Cache>,
}

impl Resources {
    pub fn new(client_dir: &Path) -> Resources {
        Resources { bin: client_dir.join("bin"), cache: Mutex::new(Cache::default()) }
    }

    /// The shared instance for a `client_dir`.
    pub fn for_dir(client_dir: &Path) -> Arc<Resources> {
        static REG: OnceLock<Mutex<HashMap<PathBuf, Arc<Resources>>>> = OnceLock::new();
        let mut g = REG.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        g.entry(client_dir.to_path_buf()).or_insert_with(|| Arc::new(Resources::new(client_dir))).clone()
    }

    /// `bin/<name>` when it exists (any case), never outside `bin`.
    fn find_file(&self, dir: &Path, name: &str) -> Option<PathBuf> {
        if name.contains(['/', '\\']) || name.contains("..") || name.is_empty() {
            return None;
        }
        let exact = dir.join(name);
        if exact.is_file() {
            return Some(exact);
        }
        std::fs::read_dir(dir).ok()?.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name)).map(|e| e.path())
    }

    fn culture_dir(&self, culture: &str) -> Option<PathBuf> {
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if c.bin.is_none() {
            let mut dirs = HashMap::new();
            if let Ok(rd) = std::fs::read_dir(&self.bin) {
                for e in rd.flatten() {
                    if e.path().is_dir() {
                        let n = e.file_name().to_string_lossy().into_owned();
                        dirs.insert(n.to_ascii_lowercase(), n);
                    }
                }
            }
            c.bin = Some(dirs);
        }
        let name = c.bin.as_ref()?.get(&culture.to_ascii_lowercase())?.clone();
        Some(self.bin.join(name))
    }

    /// The `ScriptResource` attributes of `bin/<assembly>.dll`.
    pub fn script_resources(&self, assembly: &str) -> Option<Arc<Vec<ScriptResource>>> {
        if let Some(v) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).scripts.get(assembly) {
            return v.clone();
        }
        let loaded = self.find_file(&self.bin, &format!("{assembly}.dll")).and_then(|p| Assembly::open(&p).ok()).map(|a| Arc::new(a.script_resources));
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).scripts.insert(assembly.to_owned(), loaded.clone());
        loaded
    }

    /// One resource set: `culture` `None` is the invariant one of the main assembly (`<base>.resources`), else the one of the
    /// satellite `bin/<culture>/<assembly>.resources.dll` (`<base>.<culture>.resources`).
    pub fn set(&self, assembly: &str, base: &str, culture: Option<&str>) -> Option<Arc<ResourceSet>> {
        let key = (assembly.to_owned(), base.to_owned(), culture.map(str::to_ascii_lowercase).unwrap_or_default());
        if let Some(v) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).sets.get(&key) {
            return v.clone();
        }
        let loaded = self.load_set(assembly, base, culture).map(Arc::new);
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).sets.insert(key, loaded.clone());
        loaded
    }

    fn load_set(&self, assembly: &str, base: &str, culture: Option<&str>) -> Option<ResourceSet> {
        let (path, name) = match culture {
            None => (self.find_file(&self.bin, &format!("{assembly}.dll"))?, format!("{base}.resources")),
            Some(c) => {
                let dir = self.culture_dir(c)?;
                (self.find_file(&dir, &format!("{assembly}.resources.dll"))?, format!("{base}.{c}.resources"))
            }
        };
        let asm = Assembly::open(&path).ok()?;
        ResourceSet::parse(asm.resource(&name)?).ok()
    }

    /// `ResourceManager.GetString(key, culture)`: the culture, its parents, then the invariant set; first hit wins.
    pub fn get_string(&self, culture: &str, assembly: &str, base: &str, key: &str) -> Option<String> {
        for set in self.chain(culture, assembly, base) {
            if let Some(v) = set.get(key) {
                return Some(v.to_owned());
            }
        }
        None
    }

    /// The sets `ResourceManager` consults for `culture`, most specific first, ending with the invariant one.
    pub fn chain(&self, culture: &str, assembly: &str, base: &str) -> Vec<Arc<ResourceSet>> {
        let mut out = Vec::new();
        for c in culture_chain(culture).unwrap_or_default() {
            // The satellite folder holds the culture's resources only when there is one.
            if let Some(s) = self.set(assembly, base, Some(&c)) {
                out.push(s);
            }
        }
        out.extend(self.set(assembly, base, None));
        out
    }

    /// One text of the control panel: `table` is `Strings`, `ClientStrings` or `EnumStrings`.
    pub fn strings(&self, culture: &str, table: &str, key: &str) -> Option<String> {
        // `DirectoryStrings` is the resource of `Microsoft.Exchange.Data.Directory.dll` (the install's `Bin`), not of the control panel.
        if table == "Directory" {
            return directory_string(self.bin.parent()?, culture, key);
        }
        if table.is_empty() || !table.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return None;
        }
        let library = if table.starts_with("OwaOption") { Library::OwaOptionStrings } else { Library::ControlPanel };
        self.get_string(culture, library.assembly(), &format!("{CONTROL_PANEL}.{table}"), key)
    }
}

/// `Microsoft.Exchange.Clients.Strings.<key>` (the texts the OWA assemblies share, e.g. the format bar tooltips of `RichTextEditor`):
/// the assembly lives in the sibling `Owa/Bin` of the operator's ECP folder (`ClientAccess/ecp` and `ClientAccess/Owa/Bin`).
/// A deployment without the install layout keeps it next to the control panel's own assemblies (`<ecp>/bin`), like `install_bin`.
pub fn clients_string(client_dir: &Path, culture: &str, key: &str) -> Option<String> {
    bin_string(client_dir, culture, Library::ClientsStrings, "Microsoft.Exchange.Clients.Strings", key)
}

/// `ClientAccess/Owa/Bin` next to the ECP folder when the install layout is there, else `<ecp>/bin` (flat deployment).
fn owa_bin(client_dir: &Path) -> PathBuf {
    match client_dir.parent().map(|p| p.join("Owa").join("Bin")) {
        Some(d) if d.is_dir() => d,
        _ => client_dir.join("bin"),
    }
}

/// The folder of the libraries the operator copied from the install's `Bin` (`V15/Bin`, two levels above the ECP folder `V15/ClientAccess/ecp`).
/// A deployment without the install layout keeps them next to the control panel's own assemblies (`<ecp>/bin`).
fn install_bin(client_dir: &Path) -> Option<PathBuf> {
    let install = client_dir.parent()?.parent()?.join("Bin");
    Some(if install.is_dir() { install } else { client_dir.join("bin") })
}

/// A text of the storage library (`Microsoft.Exchange.Data.Storage.dll` in the install's `Bin`, resource `ServerStrings`), the texts of the
/// `LocDescription` attributes of its enums (`CalendarReminder`, `FirstWeekRules`). `None` when the operator did not copy it.
pub fn storage_string(client_dir: &Path, culture: &str, key: &str) -> Option<String> {
    bin_string(client_dir, culture, Library::Storage, "Microsoft.Exchange.Data.Storage.ServerStrings", key)
}

/// A text of the storage client strings (`Microsoft.Exchange.Data.Storage.ClientStrings.dll`, resource `ClientStrings`): the texts of the
/// `ClientStringsLocDescription` attributes (`RequestedAction`). `None` when the operator did not copy it.
pub fn storage_client_string(client_dir: &Path, culture: &str, key: &str) -> Option<String> {
    bin_string(client_dir, culture, Library::StorageClientStrings, "Microsoft.Exchange.Data.Storage.ClientStrings", key)
}

/// A text of Exchange's core library (`Microsoft.Exchange.Core.Strings.dll`, resource `Microsoft.Exchange.Core.CoreStrings`), which sits in the
/// install's `Bin` folder two levels above the ECP folder (`V15/ClientAccess/ecp` -> `V15/Bin`). `None` when the operator did not copy it.
pub fn core_string(client_dir: &Path, culture: &str, key: &str) -> Option<String> {
    bin_string(client_dir, culture, Library::CoreStrings, "Microsoft.Exchange.Core.CoreStrings", key)
}

/// A text of the rule tasks (`RulesTasksStrings`, resource `Microsoft.Exchange.Core.RulesTasksStrings` of the same assembly).
pub fn rules_tasks_string(client_dir: &Path, culture: &str, key: &str) -> Option<String> {
    bin_string(client_dir, culture, Library::CoreStrings, "Microsoft.Exchange.Core.RulesTasksStrings", key)
}

/// A text of the transport rule library (`Microsoft.Exchange.MessagingPolicies.Rules.dll` in the install's `Bin`, resource
/// `Microsoft.Exchange.MessagingPolicies.TransportRulesStrings`).
pub fn transport_rules_string(client_dir: &Path, culture: &str, key: &str) -> Option<String> {
    bin_string(client_dir, culture, Library::TransportRules, "Microsoft.Exchange.MessagingPolicies.TransportRulesStrings", key)
}

/// A text of the rules library (`Microsoft.Exchange.Rules.Common.dll`, resource `Microsoft.Exchange.MessagingPolicies.Rules.RulesStrings`).
pub fn rules_string(client_dir: &Path, culture: &str, key: &str) -> Option<String> {
    bin_string(client_dir, culture, Library::RulesCommon, "Microsoft.Exchange.MessagingPolicies.Rules.RulesStrings", key)
}

/// A text of the mailbox storage library (`Microsoft.Exchange.Data.Storage.dll`, resource `...Data.Storage.ServerStrings`).
pub fn server_string(client_dir: &Path, culture: &str, key: &str) -> Option<String> {
    bin_string(client_dir, culture, Library::Storage, "Microsoft.Exchange.Data.Storage.ServerStrings", key)
}

fn bin_string(client_dir: &Path, culture: &str, library: Library, base: &str, key: &str) -> Option<String> {
    library_resources(client_dir, library)?.get_string(culture, library.assembly(), base, key)
}

/// The shared `Resources` of the folder `library` is looked for in.
fn library_resources(client_dir: &Path, library: Library) -> Option<Arc<Resources>> {
    let bin = library_dir(client_dir, library.folder())?;
    static REG: OnceLock<Mutex<HashMap<PathBuf, Arc<Resources>>>> = OnceLock::new();
    let mut g = REG.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    Some(g.entry(bin.clone()).or_insert_with(|| Arc::new(Resources { bin, cache: Mutex::new(Cache::default()) })).clone())
}

/// A text of the directory library (`Microsoft.Exchange.Data.Directory.dll`, resource `Microsoft.Exchange.Data.Directory.Strings`).
pub fn directory_string(client_dir: &Path, culture: &str, key: &str) -> Option<String> {
    bin_string(client_dir, culture, Library::Directory, "Microsoft.Exchange.Data.Directory.Strings", key)
}

/// A text of the ActiveSync library (`Microsoft.Exchange.AirSync.Common.dll` in the install's `Bin`, two levels above the ECP folder).
/// `table` is `Strings` or `EASServerStrings`; `{0}`, `{1}` are filled from `args` like `LocalizedString`'s format arguments.
pub fn airsync_string(client_dir: &Path, culture: &str, table: &str, key: &str, args: &[&str]) -> Option<String> {
    if !matches!(table, "Strings" | "EASServerStrings") {
        return None;
    }
    let library = Library::AirSync;
    let mut text = library_resources(client_dir, library)?.get_string(culture, library.assembly(), &format!("Microsoft.Exchange.AirSync.Common.{table}"), key)?;
    for (i, a) in args.iter().enumerate() {
        text = text.replace(&format!("{{{i}}}"), a);
    }
    Some(text)
}

/// `Strings.<Name>` / `ClientStrings.<Name>` / `EnumStrings.<Name>` of the control panel for a culture, from the operator's
/// `[ecp] client_dir` (an absent file or key is `None`; the caller falls back like the original's missing-resource path).
pub fn strings(client_dir: &Path, culture: &str, table: &str, key: &str) -> Option<String> {
    Resources::for_dir(client_dir).strings(culture, table, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The libraries come from the install's `Bin` when the install layout is there, else from `<ecp>/bin` (a flat deployment).
    #[test]
    fn install_bin_follows_the_install_layout_or_the_flat_deployment() {
        let d = std::env::temp_dir().join(format!("ib-{}", std::process::id()));
        let ecp = d.join("ClientAccess").join("ecp");
        std::fs::create_dir_all(&ecp).unwrap();
        assert_eq!(install_bin(&ecp), Some(ecp.join("bin")));
        std::fs::create_dir_all(d.join("Bin")).unwrap();
        assert!(install_bin(&ecp).unwrap().ends_with("Bin"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `Microsoft.Exchange.Clients.Strings.dll` comes from the sibling `Owa/Bin` when it exists, else from `<ecp>/bin`.
    #[test]
    fn owa_bin_follows_the_install_layout_or_the_flat_deployment() {
        let d = std::env::temp_dir().join(format!("ob-{}", std::process::id()));
        let ecp = d.join("ClientAccess").join("ecp");
        std::fs::create_dir_all(&ecp).unwrap();
        assert_eq!(owa_bin(&ecp), ecp.join("bin"));
        std::fs::create_dir_all(d.join("ClientAccess").join("Owa").join("Bin")).unwrap();
        assert!(owa_bin(&ecp).ends_with("Owa/Bin"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Every library that is read is named in the example configuration, where an operator of a flat deployment looks.
    #[test]
    fn the_example_configuration_names_every_library() {
        let example = include_str!("../../../deploy/opt/exmail.toml.example");
        for lib in Library::ALL {
            let file = format!("{}.dll", lib.assembly());
            assert!(example.contains(&file), "deploy/opt/exmail.toml.example does not name {file}");
        }
    }

    #[test]
    fn missing_libraries_are_the_ones_not_in_the_folder() {
        let d = std::env::temp_dir().join(format!("ml-{}", std::process::id()));
        let bin = d.join("ecp").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        assert_eq!(missing_libraries(&d.join("ecp")).len(), Library::ALL.len());
        for lib in Library::ALL.iter().filter(|l| **l != Library::RulesCommon) {
            // any case, like the lookup
            std::fs::write(bin.join(format!("{}.DLL", lib.assembly().to_lowercase())), b"").unwrap();
        }
        assert_eq!(missing_libraries(&d.join("ecp")), [(Library::RulesCommon, bin.clone())]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A `.resources` file with string entries in the given order (the order is the file's name table).
    pub fn resources_file(entries: &[(&str, Option<&str>)]) -> Vec<u8> {
        fn seven(out: &mut Vec<u8>, mut v: usize) {
            loop {
                let b = (v & 0x7F) as u8;
                v >>= 7;
                if v == 0 {
                    out.push(b);
                    break;
                }
                out.push(b | 0x80);
            }
        }
        let mut o = Vec::new();
        o.extend(0xBEEF_CACEu32.to_le_bytes());
        o.extend(1u32.to_le_bytes());
        let reader = b"X";
        o.extend((reader.len() as u32 + 1 + reader.len() as u32 + 1).to_le_bytes());
        o.push(1);
        o.extend(reader);
        o.push(1);
        o.extend(reader);
        o.extend(2u32.to_le_bytes());
        o.extend((entries.len() as u32).to_le_bytes());
        o.extend(0u32.to_le_bytes());
        while !o.len().is_multiple_of(8) {
            o.push(b'P');
        }
        for _ in entries {
            o.extend(0u32.to_le_bytes());
        }
        let mut name_sec = Vec::new();
        let mut data = Vec::new();
        let mut name_pos = Vec::new();
        for (k, v) in entries {
            name_pos.push(name_sec.len() as u32);
            let units: Vec<u8> = k.encode_utf16().flat_map(u16::to_le_bytes).collect();
            seven(&mut name_sec, units.len());
            name_sec.extend(units);
            name_sec.extend((data.len() as u32).to_le_bytes());
            match v {
                Some(s) => {
                    data.push(1);
                    seven(&mut data, s.len());
                    data.extend(s.as_bytes());
                }
                None => data.push(0),
            }
        }
        for p in &name_pos {
            o.extend(p.to_le_bytes());
        }
        let data_off = o.len() + 4 + name_sec.len();
        o.extend((data_off as u32).to_le_bytes());
        o.extend(name_sec);
        o.extend(data);
        o
    }

    #[test]
    fn reads_strings_in_table_order() {
        let f = resources_file(&[("b", Some("two")), ("a", Some("one \u{e9}")), ("n", None)]);
        let s = ResourceSet::parse(&f).unwrap();
        assert_eq!(s.entries.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["b", "a", "n"]);
        assert_eq!(s.get("a"), Some("one \u{e9}"));
        assert_eq!(s.get("n"), None);
        assert_eq!(s.get("zz"), None);
    }

    #[test]
    fn malformed_resources_are_errors() {
        let f = resources_file(&[("a", Some("x")), ("b", Some("y"))]);
        for cut in 0..f.len() {
            let _ = ResourceSet::parse(&f[..cut]);
        }
        let mut bad = f.clone();
        bad[0] ^= 1;
        assert!(ResourceSet::parse(&bad).is_err());
        // A huge name count must not allocate.
        let mut huge = f.clone();
        let at = 12 + u32::from_le_bytes(f[8..12].try_into().unwrap()) as usize + 4;
        huge[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(ResourceSet::parse(&huge).is_err());
        assert!(ResourceSet::parse(&[]).is_err());
    }

    #[test]
    fn malformed_assemblies_are_errors() {
        assert!(Assembly::parse(Vec::new()).is_err());
        assert!(Assembly::parse(b"MZ".to_vec()).is_err());
        let mut junk = vec![0u8; 4096];
        junk[0] = b'M';
        junk[1] = b'Z';
        junk[0x3c] = 0x80;
        junk[0x80..0x84].copy_from_slice(b"PE\0\0");
        assert!(Assembly::parse(junk).is_err());
    }

    #[test]
    fn culture_fallback_chain() {
        assert_eq!(culture_chain("de-DE").unwrap(), ["de-DE", "de"]);
        assert_eq!(culture_chain("sr-Cyrl-RS").unwrap(), ["sr-Cyrl-RS", "sr-Cyrl", "sr"]);
        assert_eq!(culture_chain("zh-CN").unwrap(), ["zh-CN", "zh-Hans", "zh"]);
        assert_eq!(culture_chain("en").unwrap(), ["en"]);
        assert!(culture_chain("").is_none());
        assert!(culture_chain("a b").is_none());
        assert!(culture_chain("../x").is_none());
    }

    #[test]
    fn missing_dir_is_none() {
        let r = Resources::new(Path::new("/nonexistent/ecp"));
        assert_eq!(r.strings("en-US", "Strings", "X"), None);
    }
}
