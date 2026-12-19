//! `/OAB` through the handler: the manifest, the compressed version 4 details file (parsed back per MS-OXOAB with a
//! reader written from the Exchange classes OABCompressedHeader/OABCompressedBlock/OABFileHeader/OABFileRecord, not
//! from the writer), and the HTTP behaviour of OABRequestHandler and IIS's static file handler.

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, Method, StatusCode},
};
use base64::Engine;
use ex_core::Config;
use ex_http::AppState;
use ex_store::Store;
use http_body_util::BodyExt;
use sha1::{Digest, Sha1};
use std::sync::Arc;
use uuid::Uuid;

struct Env {
    _dir: tempfile::TempDir,
    state: AppState,
    store: Store,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let config: Config = toml::from_str(&format!(
        "hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = \"{}\"\n[listen]\nhttps = \"0.0.0.0:443\"\n",
        dir.path().display()
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let a = store.create_account("bob@example.com", "Bob Smith", Some(&ex_auth::hash_password("pw"))).await.unwrap();
    store.add_address(a.id, "robert@example.com").await.unwrap();
    store.create_account("eve@example.com", "Eve Adams", Some(&ex_auth::hash_password("pw2"))).await.unwrap();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    Env { _dir: dir, state, store }
}

fn basic(user: &str, pw: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}")))
}

async fn send(e: &Env, method: Method, path: &str, auth: bool, headers: &[(&str, &str)]) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut b = Request::builder().method(method).uri(path);
    if auth {
        b = b.header("Authorization", basic("bob@example.com", "pw"));
    }
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = ex_mapi::oab::handle(e.state.clone(), b.body(Body::empty()).unwrap()).await;
    let (status, h) = (resp.status(), resp.headers().clone());
    (status, h, resp.into_body().collect().await.unwrap().to_bytes().to_vec())
}

// ------------------------------------------------------------------------------------------ reader

struct Cur<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn u32(&mut self) -> u32 {
        let v = u32::from_le_bytes(self.d[self.p..self.p + 4].try_into().unwrap());
        self.p += 4;
        v
    }
    fn byte(&mut self) -> u8 {
        self.p += 1;
        self.d[self.p - 1]
    }
    fn take(&mut self, n: usize) -> &'a [u8] {
        self.p += n;
        &self.d[self.p - n..self.p]
    }
    fn cuint(&mut self) -> u32 {
        let b = self.byte();
        if b <= 127 {
            return u32::from(b);
        }
        let n = usize::from(b - 0x80);
        assert!((1..=4).contains(&n), "bad compressed uint head {b:#x}");
        self.take(n).iter().enumerate().fold(0, |v, (i, x)| v | (u32::from(*x) << (8 * i)))
    }
    fn cstr(&mut self) -> Vec<u8> {
        let mut v = Vec::new();
        loop {
            match self.byte() {
                0 => return v,
                b => v.push(b),
            }
        }
    }
}

/// The CRC table of OABCRC, built independently here (bitwise).
fn crc(mut seed: u32, data: &[u8]) -> u32 {
    for b in data {
        seed ^= u32::from(*b);
        for _ in 0..8 {
            seed = if seed & 1 != 0 { (seed >> 1) ^ 0xEDB8_8320 } else { seed >> 1 };
        }
    }
    seed
}

fn decompress(file: &[u8]) -> Vec<u8> {
    let mut c = Cur { d: file, p: 0 };
    assert_eq!((c.u32(), c.u32()), (3, 1), "max/min version");
    let block_size = c.u32();
    assert_eq!(block_size, 262_144);
    let total = c.u32() as usize;
    let mut out = Vec::new();
    while c.p < file.len() {
        let flags = c.u32();
        let (clen, ulen, crc_in) = (c.u32() as usize, c.u32() as usize, c.u32());
        assert_eq!(flags, 1, "LZX block");
        assert!(clen <= block_size as usize && ulen <= block_size as usize);
        let mut z = Cur { d: c.take(clen), p: 0 };
        let mut data = Vec::new();
        let mut first = true;
        while data.len() < ulen {
            let flen = usize::from(u16::from_le_bytes([z.byte(), z.byte()]));
            let mut frame = Cur { d: z.take(flen), p: 0 };
            if first {
                // E8 bit 0, block type 3, 24 bit size, padding: 28 bits in two words.
                let v = u32::from(u16::from_le_bytes([frame.byte(), frame.byte()])) << 16 | u32::from(u16::from_le_bytes([frame.byte(), frame.byte()]));
                assert_eq!(v >> 28, 3, "uncompressed block type, no E8 header");
                assert_eq!((v >> 4) & 0xFF_FFFF, ulen as u32);
                assert_eq!((frame.u32(), frame.u32(), frame.u32()), (1, 1, 1), "R0 R1 R2");
                first = false;
            }
            let n = (ulen - data.len()).min(32_768);
            data.extend_from_slice(frame.take(n));
        }
        assert_eq!(z.p, z.d.len(), "no trailing bytes but the even padding");
        assert_eq!(crc(0xFFFF_FFFF, &data), crc_in, "block CRC");
        out.extend_from_slice(&data);
    }
    assert_eq!(out.len(), total);
    out
}

#[derive(Debug)]
struct Flt {
    record_count: u32,
    header_props: Vec<(u32, u32)>,
    detail_props: Vec<(u32, u32)>,
    /// name, dn, sequence, container guid
    header: (String, Vec<u8>, u32, String),
    /// One map per record: property index to raw value.
    records: Vec<Vec<Option<Value>>>,
}

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Str(String),
    Ansi(Vec<u8>),
    Int(u32),
    Bool(bool),
    Bin(Vec<u8>),
    MvStr(Vec<String>),
}

fn parse_flt(d: &[u8]) -> Flt {
    let mut c = Cur { d, p: 0 };
    assert_eq!(c.u32(), 32, "version 4");
    let file_crc = c.u32();
    let record_count = c.u32();
    assert_eq!(crc(0xFFFF_FFFF, &d[12..]), file_crc, "CRC covers everything after the 12 byte header");
    let start = c.p;
    let size = c.u32() as usize;
    let mut lists = Vec::new();
    for _ in 0..2 {
        let n = c.u32() as usize;
        lists.push((0..n).map(|_| (c.u32(), c.u32())).collect::<Vec<_>>());
    }
    assert_eq!(c.p - start, size, "property list size");
    let (header_props, detail_props) = (lists.remove(0), lists.remove(0));

    let read_record = |c: &mut Cur, props: &[(u32, u32)]| {
        let rec_start = c.p;
        let size = c.u32() as usize;
        let bitmap = c.take(props.len().div_ceil(8)).to_vec();
        let mut vals = Vec::new();
        for (i, (tag, _)) in props.iter().enumerate() {
            if bitmap[i / 8] & (0x80 >> (i % 8)) == 0 {
                vals.push(None);
                continue;
            }
            vals.push(Some(match tag & 0xFFFF {
                0x001F => Value::Str(String::from_utf8(c.cstr()).unwrap()),
                0x001E => Value::Ansi(c.cstr()),
                0x0003 => Value::Int(c.cuint()),
                0x000B => Value::Bool(c.byte() != 0),
                0x0102 => {
                    let n = c.cuint() as usize;
                    Value::Bin(c.take(n).to_vec())
                }
                0x101F => {
                    let n = c.cuint();
                    Value::MvStr((0..n).map(|_| String::from_utf8(c.cstr()).unwrap()).collect())
                }
                t => panic!("type {t:#x} of {tag:#x} is not written"),
            }));
        }
        assert_eq!(c.p - rec_start, size, "record size");
        vals
    };
    // The header record's bitmap is as long as the values it names (four of the five header properties).
    let hdr = read_record(&mut c, &header_props[..4]);
    let header = match &hdr[..] {
        [Some(Value::Str(n)), Some(Value::Ansi(dn)), Some(Value::Int(s)), Some(Value::Ansi(g))] => (n.clone(), dn.clone(), *s, String::from_utf8(g.clone()).unwrap()),
        other => panic!("header record {other:?}"),
    };
    let records = (0..record_count).map(|_| read_record(&mut c, &detail_props)).collect();
    assert_eq!(c.p, d.len(), "no trailing bytes");
    Flt { record_count, header_props, detail_props, header, records }
}

impl Flt {
    fn idx(&self, tag: u32) -> usize {
        self.detail_props.iter().position(|(t, _)| *t == tag).unwrap_or_else(|| panic!("{tag:#x} not in the list"))
    }
    fn ansi(&self, rec: usize, tag: u32) -> Option<String> {
        match &self.records[rec][self.idx(tag)] {
            Some(Value::Ansi(b)) => Some(String::from_utf8(b.clone()).unwrap()),
            None => None,
            v => panic!("{v:?}"),
        }
    }
    fn string(&self, rec: usize, tag: u32) -> Option<String> {
        match &self.records[rec][self.idx(tag)] {
            Some(Value::Str(s)) => Some(s.clone()),
            None => None,
            v => panic!("{v:?}"),
        }
    }
    fn find(&self, smtp: &str) -> usize {
        (0..self.records.len()).find(|i| self.string(*i, 0x39FE_001F).as_deref() == Some(smtp)).unwrap_or_else(|| panic!("{smtp} not in the OAB"))
    }
}

/// `(file name, seq, ver, size, uncompressed size, SHA)` of a `Full` element.
type ManifestFile = (String, u32, String, usize, usize, String);

fn manifest_files(xml: &[u8]) -> (String, Vec<ManifestFile>) {
    assert_eq!(&xml[..3], [0xEF, 0xBB, 0xBF], "BOM");
    let text = std::str::from_utf8(&xml[3..]).unwrap();
    assert!(text.starts_with("<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<OAB>\r\n  <OAL id=\""), "{text}");
    assert!(text.ends_with("</OAL>\r\n</OAB>"), "{text}");
    let attr = |s: &str, name: &str| -> String {
        let pat = format!(" {name}=\"");
        let i = s.find(&pat).unwrap_or_else(|| panic!("{name} in {s}")) + pat.len();
        s[i..i + s[i..].find('"').unwrap()].to_owned()
    };
    let oal = text.lines().find(|l| l.contains("<OAL ")).unwrap();
    assert_eq!(attr(oal, "dn"), "/");
    assert_eq!(attr(oal, "name"), "\\Default Global Address List");
    let mut files = Vec::new();
    for l in text.lines().filter(|l| l.trim_start().starts_with("<Full ")) {
        let name = l.split_once('>').unwrap().1.split_once("</Full>").unwrap().0.to_owned();
        files.push((
            name,
            attr(l, "seq").parse().unwrap(),
            attr(l, "ver"),
            attr(l, "size").parse().unwrap(),
            attr(l, "uncompressedsize").parse().unwrap(),
            attr(l, "SHA"),
        ));
    }
    (attr(oal, "id"), files)
}

/// .NET Guid ordering of the mailbox GUIDs.
fn guid_key(b: &[u8]) -> (u32, u16, u16, Vec<u8>) {
    (u32::from_le_bytes(b[0..4].try_into().unwrap()), u16::from_le_bytes(b[4..6].try_into().unwrap()), u16::from_le_bytes(b[6..8].try_into().unwrap()), b[8..16].to_vec())
}

async fn download(e: &Env) -> (Uuid, String, Vec<u8>, Flt) {
    let guid = e.store.oab_guid().await.unwrap();
    let (s, h, xml) = send(e, Method::GET, &format!("/OAB/{guid}/oab.xml"), true, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["content-type"], "text/xml");
    let (oal_id, files) = manifest_files(&xml);
    assert_eq!(files.len(), 1, "a full file and nothing else");
    let (name, seq, ver, size, un, sha) = &files[0];
    assert_eq!(name, &format!("{oal_id}-data-{seq}.lzx"));
    assert_eq!(ver, "32");
    let (s, h, lzx) = send(e, Method::GET, &format!("/OAB/{guid}/{name}"), true, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["content-type"], "application/octet-stream");
    assert_eq!(lzx.len(), *size);
    let digest: String = Sha1::digest(&lzx).iter().map(|b| format!("{b:02X}")).collect();
    assert_eq!(&digest, sha);
    let flt = decompress(&lzx);
    assert_eq!(flt.len(), *un);
    let parsed = parse_flt(&flt);
    assert_eq!(parsed.header.2, *seq, "header sequence equals the manifest's");
    assert_eq!(parsed.header.3, oal_id);
    (guid, name.clone(), xml, parsed)
}

// ------------------------------------------------------------------------------------------ tests

#[tokio::test]
async fn manifest_and_details_file_round_trip() {
    let e = env().await;
    let (_, _, _, f) = download(&e).await;

    assert_eq!(f.header_props, [(0x6800001F, 0), (0x6804001E, 0), (0x68010003, 0), (0x6802001E, 0), (0x8C98001E, 0)]);
    assert_eq!(f.detail_props.len(), 57);
    assert_eq!(f.detail_props[0], (0x3003001E, 2), "RDN properties first");
    assert_eq!(*f.detail_props.last().unwrap(), (0x68051003, 0), "the truncated list is last");
    assert_eq!((f.header.0.as_str(), f.header.1.as_slice()), ("\\Default Global Address List", b"/".as_slice()));
    assert_eq!(f.header.2, 1, "the first generation is sequence 1");
    assert!(f.record_count >= 2 && f.records.len() == f.record_count as usize);

    let bob = f.find("bob@example.com");
    assert_eq!(f.string(bob, 0x3001_001F).as_deref(), Some("Bob Smith"));
    assert_eq!(f.string(bob, 0x3A00_001F).as_deref(), Some("bob"));
    let dn = f.ansi(bob, 0x3003_001E).unwrap();
    assert!(dn.starts_with("/o=First Organization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=") && dn.ends_with("-bob"), "{dn}");
    assert_eq!(f.ansi(bob, 0x39FF_001E).as_deref(), Some("bob"));
    let mdb = f.ansi(bob, 0x8006_001E).unwrap();
    assert!(mdb.starts_with("/o=First Organization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Configuration/cn=Servers/cn=MAIL/cn=Microsoft Private MDB"), "{mdb}");
    assert_eq!(f.records[bob][f.idx(0x0FFE_0003)], Some(Value::Int(6)));
    assert_eq!(f.records[bob][f.idx(0x3900_0003)], Some(Value::Int(0)));
    assert_eq!(f.records[bob][f.idx(0x3905_0003)], Some(Value::Int(0x4000_0000)));
    // The proxy addresses: the primary as SMTP:, the alias as smtp:.
    match &f.records[bob][f.idx(0x800F_101F)] {
        Some(Value::MvStr(v)) => {
            let mut v = v.clone();
            v.sort();
            assert_eq!(v, ["SMTP:bob@example.com", "smtp:robert@example.com"]);
        }
        other => panic!("{other:?}"),
    }
    // Properties the directory does not have stay out of the record.
    assert!(f.records[bob][f.idx(0x3A18_001F)].is_none());

    // The object GUID is the key: present for every record, unique, records in .NET Guid order.
    let guids: Vec<Vec<u8>> = (0..f.records.len())
        .map(|i| match &f.records[i][f.idx(0x8C6D_0102)] {
            Some(Value::Bin(b)) if b.len() == 16 => b.clone(),
            other => panic!("object guid {other:?}"),
        })
        .collect();
    assert!(guids.windows(2).all(|w| guid_key(&w[0]) < guid_key(&w[1])), "sorted and unique");
}

#[tokio::test]
async fn sequence_moves_only_when_the_directory_content_changes() {
    let e = env().await;
    let (guid, name1, _, f1) = download(&e).await;
    assert_eq!(f1.header.2, 1);
    // Nothing changed: same sequence and the same file name.
    let (_, name_again, _, _) = download(&e).await;
    assert_eq!(name_again, name1);

    e.store.create_account("zed@example.com", "Zed Last", None).await.unwrap();
    let (guid2, name2, _, f2) = download(&e).await;
    assert_eq!(guid2, guid, "the OAB GUID never changes");
    assert_eq!(f2.header.2, 2);
    assert_ne!(name2, name1);
    assert_eq!(f2.record_count, f1.record_count + 1);
    f2.find("zed@example.com");
    // The old file is not part of the manifest any more.
    let (s, ..) = send(&e, Method::GET, &format!("/OAB/{guid}/{name1}"), true, &[]).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // A restart keeps the sequence: the numbers live in the store, the files are rebuilt identically.
    let (_, name3, xml3, _) = download(&e).await;
    assert_eq!(name3, name2);
    let (_, _, xml4) = send(&e, Method::GET, &format!("/OAB/{guid}/OAB.XML"), true, &[]).await;
    assert_eq!(xml3, xml4, "file names are matched without regard to case");
}

#[tokio::test]
async fn request_handling_follows_oabrequesthandler_and_iis() {
    let e = env().await;
    let guid = e.store.oab_guid().await.unwrap();
    let (s, h, _) = send(&e, Method::GET, &format!("/OAB/{guid}/oab.xml"), false, &[]).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert!(h.contains_key("www-authenticate"));

    for path in ["/OAB/", "/OAB", &format!("/OAB/{guid}"), "/OAB/not-a-guid/oab.xml", &format!("/OAB/{}/oab.xml", Uuid::nil()), &format!("/OAB/{}/oab.xml", Uuid::new_v4()), &format!("/OAB/{guid}/")] {
        let (s, ..) = send(&e, Method::GET, path, true, &[]).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{path}");
    }
    for path in [format!("/OAB/{guid}/nothing.lzx"), format!("/OAB/{guid}/a/oab.xml")] {
        let (s, ..) = send(&e, Method::GET, &path, true, &[]).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
    }
    let (s, h, _) = send(&e, Method::POST, &format!("/OAB/{guid}/oab.xml"), true, &[]).await;
    assert_eq!((s, h["allow"].to_str().unwrap()), (StatusCode::METHOD_NOT_ALLOWED, "GET, HEAD"));
}

#[tokio::test]
async fn static_file_semantics_head_range_and_conditional() {
    let e = env().await;
    let (guid, name, _, _) = download(&e).await;
    let path = format!("/OAB/{guid}/{name}");
    let (_, h, full) = send(&e, Method::GET, &path, true, &[]).await;
    assert_eq!(h["accept-ranges"], "bytes");
    assert_eq!(h["content-length"].to_str().unwrap(), full.len().to_string());

    let (s, h2, body) = send(&e, Method::HEAD, &path, true, &[]).await;
    assert_eq!((s, body.len()), (StatusCode::OK, 0));
    assert_eq!(h2["content-length"], h["content-length"]);
    assert_eq!(h2["etag"], h["etag"]);

    // BITS downloads in ranges.
    let (s, h3, part) = send(&e, Method::GET, &path, true, &[("Range", "bytes=10-19")]).await;
    assert_eq!(s, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part, full[10..20]);
    assert_eq!(h3["content-range"].to_str().unwrap(), format!("bytes 10-19/{}", full.len()));
    let (s, _, tail) = send(&e, Method::GET, &path, true, &[("Range", "bytes=-5")]).await;
    assert_eq!((s, tail), (StatusCode::PARTIAL_CONTENT, full[full.len() - 5..].to_vec()));
    let (s, h4, _) = send(&e, Method::GET, &path, true, &[("Range", &format!("bytes={}-", full.len()))]).await;
    assert_eq!((s, h4["content-range"].to_str().unwrap()), (StatusCode::RANGE_NOT_SATISFIABLE, format!("bytes */{}", full.len()).as_str()));
    // A stale If-Range validator gets the whole file.
    let (s, _, all) = send(&e, Method::GET, &path, true, &[("Range", "bytes=0-3"), ("If-Range", "\"stale\"")]).await;
    assert_eq!((s, all.len()), (StatusCode::OK, full.len()));

    let etag = h["etag"].to_str().unwrap().to_owned();
    let (s, _, body) = send(&e, Method::GET, &path, true, &[("If-None-Match", &etag)]).await;
    assert_eq!((s, body.len()), (StatusCode::NOT_MODIFIED, 0));
}

#[tokio::test]
async fn large_directory_spans_several_blocks() {
    // Block boundaries: more than one 262144 byte block.
    let e = env().await;
    for i in 0..1500 {
        e.store.create_account(&format!("user{i:04}@example.com"), &format!("User {i:04} with a rather long display name to fill the records"), None).await.unwrap();
    }
    let (_, _, _, f) = download(&e).await;
    assert_eq!(f.record_count, 1502);
    let guid = e.store.oab_guid().await.unwrap();
    let (_, _, xml) = send(&e, Method::GET, &format!("/OAB/{guid}/oab.xml"), true, &[]).await;
    let (_, files) = manifest_files(&xml);
    assert!(files[0].4 > 262_144, "uncompressed size {} spans blocks", files[0].4);
}
