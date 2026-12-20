//! The `.msg` export of a stored message (Download as MSG): subject, body, recipients, attachments, an attached message and a
//! named property all come out in the MS-OXMSG streams, and large bodies do not break the container.

use crate::msgfile;
use crate::tests::env;
use ex_store::{Flags, FolderRole};

fn u16s(b: &[u8]) -> String {
    String::from_utf16(&b[..b.len().saturating_sub(2)].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).unwrap()
}

/// Reads the compound file with a minimal reader (header, FAT, mini FAT, directory) and returns `path -> bytes`.
fn read(b: &[u8]) -> std::collections::BTreeMap<String, Vec<u8>> {
    assert_eq!(&b[..8], &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    let u32at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let sector = |n: u32| &b[512 + n as usize * 512..512 + (n as usize + 1) * 512];
    let mut fat = Vec::new();
    for k in 0..u32at(44) as usize {
        let s = sector(u32at(76 + 4 * k));
        fat.extend((0..128).map(|i| u32::from_le_bytes(s[i * 4..i * 4 + 4].try_into().unwrap())));
    }
    let chain = |start: u32| {
        let mut v = Vec::new();
        let mut s = start;
        while s != 0xFFFF_FFFE {
            v.extend_from_slice(sector(s));
            s = fat[s as usize];
        }
        v
    };
    let dir = chain(u32at(48));
    let mini_fat: Vec<u32> = chain(u32at(60)).chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    let ent = |i: u32| dir[i as usize * 128..i as usize * 128 + 128].to_vec();
    let root = ent(0);
    let ministream = chain(u32::from_le_bytes(root[116..120].try_into().unwrap()));
    let mut out = std::collections::BTreeMap::new();
    fn walk(ent: &dyn Fn(u32) -> Vec<u8>, n: u32, prefix: &str, f: &mut dyn FnMut(String, &[u8])) {
        if n == 0xFFFF_FFFF {
            return;
        }
        let e = &ent(n)[..];
        let len = u16::from_le_bytes([e[64], e[65]]) as usize;
        let name = String::from_utf16(&e[..len - 2].chunks(2).map(|x| u16::from_le_bytes([x[0], x[1]])).collect::<Vec<_>>()).unwrap();
        let path = format!("{prefix}{name}");
        walk(ent, u32::from_le_bytes(e[68..72].try_into().unwrap()), prefix, f);
        walk(ent, u32::from_le_bytes(e[72..76].try_into().unwrap()), prefix, f);
        f(path.clone(), e);
        if e[66] == 1 {
            walk(ent, u32::from_le_bytes(e[76..80].try_into().unwrap()), &format!("{path}/"), f);
        }
    }
    let mut found = Vec::new();
    walk(&ent, u32::from_le_bytes(root[76..80].try_into().unwrap()), "", &mut |p, e| found.push((p, e.to_vec())));
    for (p, e) in found {
        if e[66] != 2 {
            continue;
        }
        let size = u64::from_le_bytes(e[120..128].try_into().unwrap()) as usize;
        let start = u32::from_le_bytes(e[116..120].try_into().unwrap());
        let data = if size < 4096 {
            let mut v = Vec::new();
            let mut s = start;
            while s != 0xFFFF_FFFE {
                v.extend_from_slice(&ministream[s as usize * 64..s as usize * 64 + 64]);
                s = mini_fat[s as usize];
            }
            v
        } else {
            chain(start)
        };
        out.insert(p, data[..size].to_vec());
    }
    out
}

#[tokio::test]
async fn a_message_with_an_attachment_an_attached_message_and_a_large_body_exports() {
    let e = env().await;
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = e.state.store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id;
    let body = "Quarterly numbers: ".to_owned() + &"0123456789 ".repeat(1000);
    let raw = format!(
        "From: Carol <carol@example.net>\r\nTo: Alice Example <alice@example.test>, dave@example.net\r\nCc: erin@example.net\r\nSubject: Numbers\r\nDate: Mon, 02 Jan 2023 12:00:00 +0000\r\nMessage-ID: <n1@example.net>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"B\"\r\n\r\n--B\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n--B\r\nContent-Type: application/octet-stream; name=\"data.bin\"\r\nContent-Disposition: attachment; filename=\"data.bin\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n--B\r\nContent-Type: message/rfc822\r\nContent-Disposition: attachment; filename=\"inner.eml\"\r\n\r\nFrom: Zed <zed@example.net>\r\nTo: Alice Example <alice@example.test>\r\nSubject: Inner subject\r\nDate: Mon, 02 Jan 2023 11:00:00 +0000\r\nMessage-ID: <n2@example.net>\r\nContent-Type: text/plain\r\n\r\ninner body\r\n--B--\r\n",
        "QUJD".repeat(2000)
    );
    let item_id = e.state.store.append_message(acct, inbox, raw.as_bytes(), Flags::default(), &[], None).await.unwrap().id;
    let account = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let item = e.state.store.item(acct, item_id).await.unwrap();
    let bytes = msgfile::export_item(&e.state, &account, item, 8 << 20).await.unwrap();
    let f = read(&bytes);
    assert_eq!(u16s(&f["__substg1.0_0037001F"]), "Numbers");
    assert_eq!(u16s(&f["__substg1.0_001A001F"]), "IPM.Note");
    assert!(u16s(&f["__substg1.0_1000001F"]).starts_with("Quarterly numbers: 0123456789"), "plain body (over 4096 bytes: a regular stream)");
    assert!(f["__substg1.0_1000001F"].len() > 4096);
    // Recipients: To x2 and Cc, in the recipient storages.
    let names: Vec<String> = (0..3).map(|i| u16s(&f[&format!("__recip_version1.0_#{i:08X}/__substg1.0_3001001F")])).collect();
    assert!(names.contains(&"Alice Example".to_string()), "{names:?}");
    assert!(f.keys().any(|k| k.starts_with("__recip_version1.0_#00000002/")));
    assert!(!f.keys().any(|k| k.starts_with("__recip_version1.0_#00000003/")));
    // Attachments: the file and the attached message.
    let files: Vec<&String> = f.keys().filter(|k| k.ends_with("/__substg1.0_3707001F") && !k.contains("3701000D")).collect();
    assert_eq!(files.len(), 2, "{files:?}");
    let data_att = f.keys().find(|k| k.starts_with("__attach_version1.0_#") && k.ends_with("/__substg1.0_37010102")).expect("file data");
    assert_eq!(f[data_att].len(), 6000);
    let emb = f.keys().find(|k| k.contains("/__substg1.0_3701000D/__substg1.0_0037001F")).expect("attached message");
    assert_eq!(u16s(&f[emb]), "Inner subject");
    // The counts in the top-level header.
    let head = &f["__properties_version1.0"];
    assert_eq!(u32::from_le_bytes(head[16..20].try_into().unwrap()), 3);
    assert_eq!(u32::from_le_bytes(head[20..24].try_into().unwrap()), 2);
    assert!(f.contains_key("__nameid_version1.0/__substg1.0_00030102"));
    // PidTagStoreSupportMask (0x340D, PtypInteger32) = 0x00040E79 in the top-level and the attached message's property stream.
    let entry = |p: &[u8], prefix: usize| p[prefix..].chunks(16).find(|e| e[..4] == [0x03, 0x00, 0x0D, 0x34]).map(|e| u32::from_le_bytes(e[8..12].try_into().unwrap()));
    assert_eq!(entry(head, 32), Some(0x0004_0E79), "top level");
    let inner = &f[f.keys().find(|k| k.ends_with("3701000D/__properties_version1.0")).unwrap()];
    assert_eq!(entry(inner, 24), Some(0x0004_0E79), "attached message");
    // Deterministic: the same message exports to the same bytes.
    let item = e.state.store.item(acct, item_id).await.unwrap();
    assert_eq!(bytes, msgfile::export_item(&e.state, &account, item, 8 << 20).await.unwrap());
}

#[tokio::test]
async fn a_message_over_the_limit_is_refused() {
    let e = env().await;
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = e.state.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap().id;
    let raw = format!("From: a@example.net\r\nTo: alice@example.test\r\nSubject: Big\r\n\r\n{}\r\n", "x".repeat(50_000));
    let item = e.state.store.append_message(acct.id, inbox, raw.as_bytes(), Flags::default(), &[], None).await.unwrap();
    let item = e.state.store.item(acct.id, item.id).await.unwrap();
    assert!(msgfile::export_item(&e.state, &acct, item, 10_000).await.is_err());
}

#[tokio::test]
async fn an_image_referenced_by_content_id_exports_as_a_mhtml_reference() {
    // An HTML body with an image part of multipart/related and a
    // Content-ID gets PidTagAttachFlags ATT_MHTML_REF (4); a normal attachment keeps 0.
    let e = env().await;
    let account = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = e.state.store.folder_by_role(account.id, FolderRole::Inbox).await.unwrap().id;
    let raw = "From: a@example.net\r\nTo: alice@example.test\r\nSubject: Pic\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=M\r\n\r\n--M\r\nContent-Type: multipart/related; boundary=R\r\n\r\n--R\r\nContent-Type: text/html\r\n\r\n<img src=\"cid:img1\">\r\n--R\r\nContent-Type: image/png; name=\"pic.png\"\r\nContent-ID: <img1>\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0K\r\n--R--\r\n--M\r\nContent-Type: image/png; name=\"plain.png\"\r\nContent-Disposition: attachment; filename=\"plain.png\"\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0K\r\n--M--\r\n";
    let id = e.state.store.append_message(account.id, inbox, raw.as_bytes(), Flags::default(), &[], None).await.unwrap().id;
    let item = e.state.store.item(account.id, id).await.unwrap();
    let f = read(&msgfile::export_item(&e.state, &account, item, 1 << 20).await.unwrap());
    let flags = |att: usize| {
        let p = &f[&format!("__attach_version1.0_#{att:08X}/__properties_version1.0")];
        p[8..].chunks(16).find(|c| c[..4] == [0x03, 0x00, 0x14, 0x37]).map(|c| u32::from_le_bytes(c[8..12].try_into().unwrap()))
    };
    let name = |att: usize| u16s(&f[&format!("__attach_version1.0_#{att:08X}/__substg1.0_3707001F")]);
    let by: std::collections::BTreeMap<String, Option<u32>> = (0..2).map(|i| (name(i), flags(i))).collect();
    assert_eq!(by["pic.png"], Some(4), "{by:?}");
    assert_eq!(by["plain.png"], Some(0), "{by:?}");
}
