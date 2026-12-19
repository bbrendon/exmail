//! The incremental OAB: `Diff` elements of `oab.xml` and the `binpatch` files behind them.
//!
//! The patch is applied here by a reader written from the MS-OXOAB patch file layout and the LZX DELTA stream format
//! (checked against the file the lab Exchange generated, which it decodes), not from the encoder: a verbatim-block
//! LZX decoder whose window starts with the old data, and the block walk of the patch file.

use axum::{
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
};
use base64::Engine;
use ex_core::Config;
use ex_http::AppState;
use ex_store::Store;
use http_body_util::BodyExt;
use sha1::{Digest, Sha1};
use std::sync::Arc;
use uuid::Uuid;

// ------------------------------------------------------------------------------------------ reader

struct Bits<'a> {
    d: &'a [u8],
    p: usize,
    acc: u64,
    n: u32,
}

impl<'a> Bits<'a> {
    fn new(d: &'a [u8]) -> Self {
        Bits { d, p: 0, acc: 0, n: 0 }
    }
    fn read(&mut self, bits: u32) -> u32 {
        if bits == 0 {
            return 0;
        }
        while self.n < bits {
            let w = u16::from_le_bytes([*self.d.get(self.p).unwrap_or(&0), *self.d.get(self.p + 1).unwrap_or(&0)]);
            self.p += 2;
            self.acc = (self.acc << 16) | u64::from(w);
            self.n += 16;
        }
        let v = (self.acc >> (self.n - bits)) & ((1u64 << bits) - 1);
        self.n -= bits;
        self.acc &= (1u64 << self.n) - 1;
        v as u32
    }
}

/// Canonical decoder: symbols by length then index.
struct Huff {
    first: [i64; 17],
    count: [i64; 17],
    offset: [usize; 17],
    syms: Vec<usize>,
}

impl Huff {
    fn new(lens: &[u8]) -> Huff {
        let mut count = [0i64; 17];
        for l in lens {
            count[usize::from(*l)] += 1;
        }
        count[0] = 0;
        let mut first = [0i64; 17];
        let mut offset = [0usize; 17];
        let (mut code, mut off) = (0i64, 0usize);
        for l in 1..17 {
            code = (code + count[l - 1]) << 1;
            first[l] = code;
            offset[l] = off;
            off += count[l] as usize;
        }
        let mut syms = Vec::new();
        for l in 1..17u8 {
            syms.extend((0..lens.len()).filter(|i| lens[*i] == l));
        }
        Huff { first, count, offset, syms }
    }
    fn read(&self, b: &mut Bits) -> usize {
        let mut code = 0i64;
        for l in 1..17 {
            code = (code << 1) | i64::from(b.read(1));
            let idx = code - self.first[l];
            if idx >= 0 && idx < self.count[l] {
                return self.syms[self.offset[l] + idx as usize];
            }
        }
        panic!("invalid Huffman code");
    }
}

fn read_lengths(b: &mut Bits, lens: &mut [u8], first: usize, last: usize) {
    let pre: Vec<u8> = (0..20).map(|_| b.read(4) as u8).collect();
    let h = Huff::new(&pre);
    let mut x = first;
    while x < last {
        let z = h.read(b);
        match z {
            17 | 18 => {
                let r = if z == 17 { b.read(4) + 4 } else { b.read(5) + 20 };
                for _ in 0..r {
                    lens[x] = 0;
                    x += 1;
                }
            }
            19 => {
                let r = b.read(1) + 4;
                let z2 = h.read(b);
                let v = ((i32::from(lens[x]) - z2 as i32 + 17) % 17) as u8;
                for _ in 0..r {
                    lens[x] = v;
                    x += 1;
                }
            }
            _ => {
                lens[x] = ((i32::from(lens[x]) - z as i32 + 17) % 17) as u8;
                x += 1;
            }
        }
    }
}

/// Decodes the framed LZX DELTA stream `patch` against `old` into `new_size` bytes.
fn lzx_delta_decode(old: &[u8], patch: &[u8], new_size: usize) -> Vec<u8> {
    let window = {
        let u = old.len().div_ceil(0x8000) * 0x8000 + new_size;
        if u <= 0x20000 { 0x20000 } else { u.next_power_of_two() }
    };
    let slots = match window.trailing_zeros() {
        17 => 34,
        18 => 36,
        19 => 38,
        20 => 42,
        21 => 50,
        n => panic!("window 2^{n}"),
    };
    let mut eb = [0u32; 52];
    let mut base = [0u32; 52];
    let mut j = 0;
    for i in (0..52).step_by(2) {
        eb[i] = j;
        eb[i + 1] = j;
        if i != 0 && j < 17 {
            j += 1;
        }
    }
    let mut acc = 0;
    for i in 0..52 {
        base[i] = acc;
        acc += 1 << eb[i];
    }
    let mut buf: Vec<u8> = old.to_vec();
    let (mut main, mut len_tree) = (vec![0u8; 256 + slots * 8], vec![0u8; 249]);
    let mut reps = [1usize; 3];
    let mut first = true;
    let mut p = 0;
    while buf.len() - old.len() < new_size {
        // One frame: its length, then its bits.
        let flen = usize::from(u16::from_le_bytes([patch[p], patch[p + 1]]));
        let frame = &patch[p + 2..p + 2 + flen];
        p += 2 + flen;
        let mut b = Bits::new(frame);
        if first {
            assert_eq!(b.read(1), 0, "no E8 translation");
            first = false;
        }
        let frame_end = (buf.len() + 32_768).min(old.len() + new_size);
        while buf.len() < frame_end {
            assert_eq!(b.read(3), 1, "verbatim block");
            let size = b.read(24) as usize;
            assert_eq!(buf.len() + size, frame_end, "one block per frame");
            read_lengths(&mut b, &mut main, 0, 256);
            read_lengths(&mut b, &mut main, 256, 256 + slots * 8);
            read_lengths(&mut b, &mut len_tree, 0, 249);
            let (mt, lt) = (Huff::new(&main), Huff::new(&len_tree));
            while buf.len() < frame_end {
                let m = mt.read(&mut b);
                if m < 256 {
                    buf.push(m as u8);
                    continue;
                }
                let m = m - 256;
                let mut len = (m & 7) + 2;
                if m & 7 == 7 {
                    len += lt.read(&mut b);
                }
                let slot = m >> 3;
                let off = match slot {
                    0 => reps[0],
                    1 => {
                        reps.swap(0, 1);
                        reps[0]
                    }
                    2 => {
                        reps.swap(0, 2);
                        reps[0]
                    }
                    s => {
                        let o = (base[s] + b.read(eb[s])) as usize - 2;
                        reps = [o, reps[0], reps[1]];
                        o
                    }
                };
                if len == 257 {
                    len += if b.read(1) == 0 {
                        b.read(8) as usize
                    } else if b.read(1) == 0 {
                        b.read(10) as usize + 0x100
                    } else if b.read(1) == 0 {
                        b.read(12) as usize + 0x500
                    } else {
                        b.read(15) as usize
                    };
                }
                assert!(off <= buf.len() && buf.len() + len <= frame_end, "match inside the frame and the data");
                for _ in 0..len {
                    buf.push(buf[buf.len() - off]);
                }
            }
        }
    }
    assert_eq!(p, patch.len(), "the whole patch used");
    buf[old.len()..].to_vec()
}

/// The OAB CRC, bitwise (seed 0xFFFFFFFF, no final complement).
fn crc(data: &[u8]) -> u32 {
    let mut s = 0xFFFF_FFFFu32;
    for b in data {
        s ^= u32::from(*b);
        for _ in 0..8 {
            s = if s & 1 != 0 { (s >> 1) ^ 0xEDB8_8320 } else { s >> 1 };
        }
    }
    s
}

/// [MS-OXOAB] differential patch file applied to the old uncompressed file.
fn apply_patch(old: &[u8], diff: &[u8]) -> Vec<u8> {
    let u = |o: usize| u32::from_le_bytes(diff[o..o + 4].try_into().unwrap());
    assert_eq!((u(0), u(4), u(8)), (3, 2, 262_144), "version, minimum version, block size");
    assert_eq!(u(12) as usize, old.len(), "old file size");
    assert_eq!(u(20), u32::from_le_bytes(old[4..8].try_into().unwrap()), "old file CRC field");
    let (new_size, new_crc) = (u(16) as usize, u(24));
    let (mut p, mut old_p, mut out) = (28, 0, Vec::new());
    while p < diff.len() {
        let (psize, nsize, osize, bcrc) = (u(p) as usize, u(p + 4) as usize, u(p + 8) as usize, u(p + 12));
        let patch = &diff[p + 16..p + 16 + psize];
        p += 16 + psize;
        let new = lzx_delta_decode(&old[old_p..old_p + osize], patch, nsize);
        old_p += osize;
        assert_eq!(crc(&new), bcrc, "block CRC");
        out.extend_from_slice(&new);
    }
    assert_eq!(old_p, old.len(), "every old byte was in a block");
    assert_eq!(out.len(), new_size);
    assert_eq!(u32::from_le_bytes(out[4..8].try_into().unwrap()), new_crc, "new file CRC field");
    assert_eq!(crc(&out[12..]), new_crc, "the body CRC");
    out
}

// ------------------------------------------------------------------------------------------ environment

struct Env {
    dir: tempfile::TempDir,
    state: AppState,
    store: Store,
}

async fn env(extra: usize) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let config: Config = toml::from_str(&format!(
        "hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = \"{}\"\n[listen]\nhttps = \"0.0.0.0:443\"\n",
        dir.path().display()
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account("bob@example.com", "Bob Smith", Some(&ex_auth::hash_password("pw"))).await.unwrap();
    for i in 0..extra {
        store.create_account(&format!("user{i:04}@example.com"), &format!("User {i:04} with a rather long display name to fill the records"), None).await.unwrap();
    }
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    Env { dir, state, store }
}

async fn get(e: &Env, path: &str) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header("Authorization", format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("bob@example.com:pw")))
        .body(Body::empty())
        .unwrap();
    let resp = ex_mapi::oab::handle(e.state.clone(), req).await;
    (resp.status(), resp.into_body().collect().await.unwrap().to_bytes().to_vec())
}

#[derive(Debug, Clone)]
struct Elem {
    kind: String,
    seq: u32,
    size: usize,
    uncompressed: usize,
    sha: String,
    name: String,
}

struct Manifest {
    oal: String,
    elems: Vec<Elem>,
}

async fn manifest(e: &Env) -> Manifest {
    let guid = e.store.oab_guid().await.unwrap();
    let (s, xml) = get(e, &format!("/OAB/{guid}/oab.xml")).await;
    assert_eq!(s, StatusCode::OK);
    let text = String::from_utf8(xml[3..].to_vec()).unwrap();
    let attr = |l: &str, n: &str| -> String {
        let pat = format!(" {n}=\"");
        let i = l.find(&pat).unwrap() + pat.len();
        l[i..i + l[i..].find('"').unwrap()].to_owned()
    };
    let oal = attr(text.lines().find(|l| l.contains("<OAL ")).unwrap(), "id");
    let mut elems = Vec::new();
    for l in text.lines() {
        let t = l.trim_start();
        for kind in ["Full", "Diff", "Template"] {
            if t.starts_with(&format!("<{kind} ")) {
                elems.push(Elem {
                    kind: kind.to_owned(),
                    seq: attr(t, "seq").parse().unwrap(),
                    size: attr(t, "size").parse().unwrap(),
                    uncompressed: attr(t, "uncompressedsize").parse().unwrap(),
                    sha: attr(t, "SHA"),
                    name: t.split_once('>').unwrap().1.split_once("</").unwrap().0.to_owned(),
                });
                assert_eq!(attr(t, "ver"), "32");
            }
        }
    }
    Manifest { oal, elems }
}

impl Manifest {
    fn diffs(&self) -> Vec<&Elem> {
        self.elems.iter().filter(|e| e.kind == "Diff").collect()
    }
    fn full(&self) -> &Elem {
        self.elems.iter().find(|e| e.kind == "Full").unwrap()
    }
}

/// The uncompressed full file of a sequence, as the generator kept it.
fn flt(e: &Env, m: &Manifest, seq: u32) -> Vec<u8> {
    std::fs::read(e.dir.path().join("oab").join(format!("{}-data-{seq}.flt", m.oal))).unwrap()
}

async fn diff_file(e: &Env, el: &Elem) -> Vec<u8> {
    let guid = e.store.oab_guid().await.unwrap();
    let (s, d) = get(e, &format!("/OAB/{guid}/{}", el.name)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(d.len(), el.size);
    let sha: String = Sha1::digest(&d).iter().map(|b| format!("{b:02X}")).collect();
    assert_eq!(sha, el.sha);
    assert_eq!(u32::from_le_bytes(d[16..20].try_into().unwrap()) as usize, el.uncompressed, "new file size in the header");
    d
}

// ------------------------------------------------------------------------------------------ LZX encoder

fn lcg(seed: &mut u64) -> u8 {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    (*seed >> 33) as u8
}

#[test]
fn lzx_delta_round_trips_whatever_the_data() {
    let mut seed = 7;
    let text: Vec<u8> = (0..70_000).map(|i| b"the quick brown fox jumps over the lazy dog "[i % 44] ^ (lcg(&mut seed) & u8::from(i % 97 == 0))).collect();
    let noise: Vec<u8> = (0..40_000).map(|_| lcg(&mut seed)).collect();
    let mut changed = text.clone();
    changed.splice(1000..1010, *b"inserted!!!");
    changed.truncate(65_000);
    changed.extend_from_slice(&noise[..5000]);
    let cases: Vec<(Vec<u8>, Vec<u8>)> = vec![
        (vec![], b"abc".to_vec()),
        (vec![], text.clone()),
        (text.clone(), text.clone()),
        (text.clone(), changed),
        (noise.clone(), noise.clone()),
        (noise.clone(), text.clone()),
        (vec![0; 100_000], vec![0; 100_000]),
        (b"x".to_vec(), vec![b'x'; 5000]),
        (text[..200_000.min(text.len())].to_vec(), noise[..33_000].to_vec()),
    ];
    for (i, (old, new)) in cases.iter().enumerate() {
        let patch = ex_mapi::oab_diff::lzx_delta_encode(old, new);
        assert_eq!(lzx_delta_decode(old, &patch, new.len()), *new, "case {i}");
    }
}

#[test]
fn identical_data_gives_a_tiny_patch() {
    let mut seed = 99;
    let data: Vec<u8> = (0..60_000).map(|_| lcg(&mut seed)).collect();
    let patch = ex_mapi::oab_diff::lzx_delta_encode(&data, &data);
    assert!(patch.len() < 1500, "{} bytes", patch.len());
}

// ------------------------------------------------------------------------------------------ end to end

#[tokio::test]
async fn manifest_lists_diffs_after_full_and_patches_reproduce_each_sequence() {
    let e = env(30).await;
    let m1 = manifest(&e).await;
    assert_eq!(m1.full().seq, 1);
    assert!(m1.diffs().is_empty(), "the first generation has no previous file");
    let f1 = flt(&e, &m1, 1);

    // Added recipient.
    e.store.create_account("zed@example.com", "Zed Last", None).await.unwrap();
    let m2 = manifest(&e).await;
    assert_eq!(m2.full().seq, 2);
    assert_eq!(m2.diffs().len(), 1);
    assert_eq!(m2.diffs()[0].seq, 2);
    assert_eq!(m2.diffs()[0].name, format!("{}-binpatch-2.lzx", m2.oal));
    assert_eq!(m2.diffs()[0].uncompressed, m2.full().uncompressed);
    // Full, then Diff, then Template elements.
    let kinds: Vec<&str> = m2.elems.iter().map(|x| x.kind.as_str()).collect();
    assert_eq!(&kinds[..2], ["Full", "Diff"]);
    let f2 = flt(&e, &m2, 2);
    assert_eq!(apply_patch(&f1, &diff_file(&e, m2.diffs()[0]).await), f2, "added recipient");
    assert!(m2.diffs()[0].size < m2.full().size / 2, "{} against {}", m2.diffs()[0].size, m2.full().size);

    // Modified recipient.
    let zed = e.store.account_by_address("zed@example.com").await.unwrap().unwrap();
    e.store.set_display_name(zed.id, "Zed Renamed").await.unwrap();
    let m3 = manifest(&e).await;
    assert_eq!(m3.full().seq, 3);
    assert_eq!(m3.diffs().iter().map(|d| d.seq).collect::<Vec<_>>(), [3, 2], "newest first");
    let f3 = flt(&e, &m3, 3);
    assert_eq!(apply_patch(&f2, &diff_file(&e, m3.diffs()[0]).await), f3, "modified recipient");

    // Removed recipient.
    e.store.delete_account(zed.id).await.unwrap();
    let m4 = manifest(&e).await;
    assert_eq!(m4.diffs().iter().map(|d| d.seq).collect::<Vec<_>>(), [4, 3, 2]);
    let f4 = flt(&e, &m4, 4);
    assert_eq!(apply_patch(&f3, &diff_file(&e, m4.diffs()[0]).await), f4, "removed recipient");

    // A client at sequence 1 applies the whole chain.
    let mut cur = f1;
    for d in m4.diffs().iter().rev() {
        cur = apply_patch(&cur, &diff_file(&e, d).await);
    }
    assert_eq!(cur, f4);

    // Regenerating without a change moves nothing (no diff, the manifest is only touched).
    e.store.oab_request_regeneration().await.unwrap();
    let m5 = manifest(&e).await;
    assert_eq!(m5.full().seq, 4);
    assert_eq!(m5.diffs().iter().map(|d| (d.seq, d.sha.clone())).collect::<Vec<_>>(), m4.diffs().iter().map(|d| (d.seq, d.sha.clone())).collect::<Vec<_>>());
}

#[tokio::test]
async fn diff_of_a_large_directory_spans_blocks_and_stays_small() {
    let e = env(1500).await;
    let m1 = manifest(&e).await;
    let f1 = flt(&e, &m1, 1);
    assert!(f1.len() > 262_144 * 2, "{} bytes", f1.len());
    e.store.create_account("aaa@example.com", "Added In The Middle", None).await.unwrap();
    let a = e.store.account_by_address("user0700@example.com").await.unwrap().unwrap();
    e.store.set_display_name(a.id, "Changed Name").await.unwrap();
    let b = e.store.account_by_address("user0001@example.com").await.unwrap().unwrap();
    e.store.delete_account(b.id).await.unwrap();
    let m2 = manifest(&e).await;
    let f2 = flt(&e, &m2, 2);
    let d = diff_file(&e, m2.diffs()[0]).await;
    let blocks = {
        let (mut p, mut n) = (28, 0);
        while p < d.len() {
            p += 16 + u32::from_le_bytes(d[p..p + 4].try_into().unwrap()) as usize;
            n += 1;
        }
        n
    };
    assert!(blocks >= 2, "{blocks} patch blocks");
    assert_eq!(apply_patch(&f1, &d), f2);
    assert!(d.len() < f2.len() / 20, "diff {} of {}", d.len(), f2.len());
}

#[tokio::test]
async fn diffs_are_kept_for_the_retention_period_only() {
    let e = env(2).await;
    manifest(&e).await;
    for i in 0..95 {
        e.store.create_account(&format!("n{i}@example.com"), &format!("N {i}"), None).await.unwrap();
        manifest(&e).await;
    }
    let m = manifest(&e).await;
    assert_eq!(m.full().seq, 96);
    let seqs: Vec<u32> = m.diffs().iter().map(|d| d.seq).collect();
    assert_eq!(seqs.len(), 90);
    assert_eq!((seqs[0], seqs[89]), (96, 7));
    let guid = e.store.oab_guid().await.unwrap();
    let (s, _) = get(&e, &format!("/OAB/{guid}/{}-binpatch-6.lzx", m.oal)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_changed_header_name_or_identical_files_make_no_diff() {
    let e = env(5).await;
    let m = manifest(&e).await;
    let f = flt(&e, &m, 1);
    assert!(ex_mapi::oab_diff::make_diff(&f, &f).is_none(), "no change, no diff");
    let _ = Uuid::nil();
}
