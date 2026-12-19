use ex_wbxml::{Element, Error, Limits, Tag, decode, decode_with, encode, tags::*};

/// MS-ASWBXML 4.1 style example: FolderSync request with SyncKey 0.
const FOLDERSYNC_0: &[u8] = &[0x03, 0x01, 0x6A, 0x00, 0x00, 0x07, 0x56, 0x52, 0x03, b'0', 0x00, 0x01, 0x01];

#[test]
fn foldersync_request_known_bytes() {
    let doc = Element::new(folderhierarchy::FOLDER_SYNC).with(Element::text(folderhierarchy::SYNC_KEY, "0"));
    assert_eq!(encode(&doc), FOLDERSYNC_0);
    let back = decode(FOLDERSYNC_0).unwrap();
    assert_eq!(back, doc);
    assert_eq!(back.text_of(folderhierarchy::SYNC_KEY), Some("0"));
}

#[test]
fn sync_request_with_page_switches() {
    // <Sync><Collections><Collection><Class>Contacts</Class><SyncKey>2</SyncKey><CollectionId>1</CollectionId>
    // <GetChanges/></Collection></Collections></Sync>   (empty GetChanges is a bare tag)
    let bytes: Vec<u8> = [
        &[0x03, 0x01, 0x6A, 0x00, 0x45, 0x5C, 0x4F, 0x50, 0x03][..],
        b"Contacts",
        &[0x00, 0x01, 0x4B, 0x03, b'2', 0x00, 0x01, 0x52, 0x03, b'1', 0x00, 0x01, 0x13, 0x01, 0x01, 0x01][..],
    ]
    .concat();
    let doc = decode(&bytes).unwrap();
    assert_eq!(doc.tag, airsync::SYNC);
    let col = doc.path(&[airsync::COLLECTIONS, airsync::COLLECTION]).unwrap();
    assert_eq!(col.text_of(airsync::CLASS), Some("Contacts"));
    assert_eq!(col.int_of(airsync::SYNC_KEY), Some(2));
    assert!(col.has(airsync::GET_CHANGES));
    assert!(col.find(airsync::GET_CHANGES).unwrap().children.is_empty());
    assert_eq!(encode(&doc), bytes);
}

#[test]
fn cross_page_and_opaque_round_trip() {
    let mime = vec![0u8, 1, 2, 3, 0xC3, 0xFF, 0x00];
    let doc = Element::new(composemail::SEND_MAIL)
        .with(Element::text(composemail::CLIENT_ID, "abc"))
        .with(Element::new(composemail::SAVE_IN_SENT_ITEMS))
        .with(Element::opaque(composemail::MIME, mime.clone()));
    let bytes = encode(&doc);
    // Single switch to page 21 and no more.
    assert_eq!(&bytes[..6], &[0x03, 0x01, 0x6A, 0x00, 0x00, 21]);
    assert!(bytes.iter().filter(|&&b| b == 0x00).count() >= 2);
    let back = decode(&bytes).unwrap();
    assert_eq!(back, doc);
    assert_eq!(back.find(composemail::MIME).unwrap().opaque.as_deref(), Some(&mime[..]));

    let mixed = Element::new(airsync::SYNC).with(Element::new(airsyncbase::BODY).with(Element::text(airsyncbase::DATA, "héllo € 日本")));
    assert_eq!(decode(&encode(&mixed)).unwrap(), mixed);
}

#[test]
fn large_opaque_uses_multibyte_length() {
    let big = vec![7u8; 300];
    let doc = Element::opaque(composemail::MIME, big.clone());
    let bytes = encode(&doc);
    // 0x00 21 | 0x50 | C3 | 0x82 0x2C (300) | data | END
    assert_eq!(&bytes[4..11], &[0x00, 21, 0x50, 0xC3, 0x82, 0x2C, 7]);
    assert_eq!(decode(&bytes).unwrap().opaque.unwrap(), big);
}

#[test]
fn empty_text_is_bare_tag_and_nul_is_dropped() {
    let doc = Element::new(airsync::SYNC).with(Element::text(airsync::SYNC_KEY, "")).with(Element::text(airsync::STATUS, "a\0b"));
    let bytes = encode(&doc);
    let back = decode(&bytes).unwrap();
    assert!(back.find(airsync::SYNC_KEY).unwrap().text.is_none());
    assert_eq!(back.text_of(airsync::STATUS), Some("ab"));
}

#[test]
fn rejects_malformed_documents() {
    assert_eq!(decode(&[]), Err(Error::UnexpectedEof));
    assert!(matches!(decode(&[0x03, 0x01, 0x6A]), Err(Error::UnexpectedEof)));
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00]), Err(Error::NoRoot)));
    assert!(matches!(decode(&[0x03, 0x01, 0x03, 0x00, 0x45, 0x01]), Err(Error::BadHeader { .. })));
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x05, 0x45, 0x01]), Err(Error::StringTable)));
    // Attributes on a tag.
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00, 0xC5, 0x01]), Err(Error::Attributes)));
    // Consecutive SWITCH_PAGE.
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00, 0x00, 0x07, 0x00, 0x08, 0x56, 0x01]), Err(Error::ConsecutiveSwitchPage)));
    // LITERAL, STR_T, ENTITY.
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00, 0x04, 0x00]), Err(Error::UnsupportedToken(4))));
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00, 0x45, 0x83, 0x00, 0x01]), Err(Error::UnsupportedToken(0x83))));
    // Unterminated element, unterminated string, truncated opaque.
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00, 0x45]), Err(Error::UnexpectedEof)));
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00, 0x45, 0x03, b'a']), Err(Error::UnexpectedEof)));
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00, 0x45, 0xC3, 0x7F, 1, 2]), Err(Error::UnexpectedEof)));
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00, 0x45, 0xC3, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F]), Err(Error::BadLength)));
    // Stray content / END, trailing data, tag token below 5.
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00, 0x03, b'a', 0x00]), Err(Error::StrayContent)));
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00, 0x01]), Err(Error::UnbalancedEnd)));
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00, 0x05, 0x05]), Err(Error::TrailingData)));
    assert!(matches!(decode(&[0x03, 0x01, 0x6A, 0x00, 0x42, 0x01]), Err(Error::UnsupportedToken(0x42))));
}

#[test]
fn enforces_limits() {
    let mut deep = vec![0x03, 0x01, 0x6A, 0x00];
    deep.extend(std::iter::repeat_n(0x45, 100));
    deep.extend(std::iter::repeat_n(0x01, 100));
    assert!(matches!(decode(&deep), Err(Error::TooDeep(64))));
    assert!(decode_with(&deep, Limits { max_depth: 100, ..Limits::default() }).is_ok());

    let mut wide = vec![0x03, 0x01, 0x6A, 0x00, 0x45];
    wide.extend(std::iter::repeat_n(0x0B, 50));
    wide.push(0x01);
    assert!(matches!(decode_with(&wide, Limits { max_nodes: 10, ..Limits::default() }), Err(Error::TooManyNodes(10))));
    assert!(matches!(decode_with(&wide, Limits { max_size: 8, ..Limits::default() }), Err(Error::TooLarge(8))));
}

#[test]
fn deep_trees_encode_without_recursion() {
    let mut el = Element::text(airsync::STATUS, "1");
    for _ in 0..50_000 {
        el = Element::new(airsync::COMMANDS).with(el);
    }
    let bytes = encode(&el);
    assert_eq!(bytes.len(), 4 + 50_000 + 5 + 50_000);
    // Drop iteratively to avoid a recursive drop overflow.
    let mut cur = el;
    while let Some(c) = cur.children.pop() {
        cur = c;
    }
}

#[test]
fn never_panics_on_garbage() {
    // Deterministic xorshift fuzz over random and mutated documents.
    let mut x = 0x2545F4914F6CDD1Du64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let seed = encode(
        &Element::new(airsync::SYNC).with(
            Element::new(airsync::COLLECTIONS).with(
                Element::new(airsync::COLLECTION)
                    .with(Element::text(airsync::SYNC_KEY, "12"))
                    .with(Element::opaque(composemail::MIME, vec![1, 2, 3]))
                    .with(Element::new(airsync::GET_CHANGES)),
            ),
        ),
    );
    for _ in 0..20_000 {
        let mut data: Vec<u8> = if next() % 3 == 0 {
            let n = (next() % 40) as usize;
            let mut v = vec![0x03, 0x01, 0x6A, 0x00];
            v.extend((0..n).map(|_| next() as u8));
            v
        } else {
            seed.clone()
        };
        for _ in 0..(next() % 4) {
            if data.is_empty() {
                break;
            }
            let i = (next() as usize) % data.len();
            match next() % 3 {
                0 => data[i] = next() as u8,
                1 => data.truncate(i),
                _ => data.insert(i, next() as u8),
            }
        }
        let _ = decode(&data);
    }
}

#[test]
fn debug_xml_rendering() {
    let doc = Element::new(airsync::SYNC).with(Element::text(airsync::SYNC_KEY, "1 & 2")).with(Element::new(email::READ));
    let xml = doc.to_xml();
    assert!(xml.contains("<Sync xmlns=\"AirSync:\">"));
    assert!(xml.contains("<SyncKey>1 &amp; 2</SyncKey>"));
    assert!(xml.contains("<Read xmlns=\"Email:\"/>"));
    let _ = Tag::new(0, 5);
}

#[test]
fn inline_bytes_are_a_str_i_not_opaque() {
    let mime = b"Subject: x\r\n\r\n\xe9t\xe9".to_vec();
    let doc = Element::new(airsyncbase::BODY).with(Element::inline_bytes(airsyncbase::DATA, mime.clone()));
    let wire = encode(&doc);
    let expect: Vec<u8> = [&[0x03, 0x01, 0x6A, 0x00, 0x00, 0x11, 0x4A, 0x4B, 0x03][..], &mime, &[0x00, 0x01, 0x01]].concat();
    assert_eq!(wire, expect);
}
