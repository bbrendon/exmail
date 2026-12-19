use super::*;
use client::Options;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn names() -> ServerNames {
    ServerNames::from_config("texch.contoso.com", &["contoso.com".into()])
}

// MS-NLMP 4.2.1 / 4.2.4: User "User", Domain "Domain", Password "Password".
#[test]
fn ms_nlmp_4_2_4_ntlmv2_vectors() {
    let nt = nt_hash("Password");
    assert_eq!(nt.to_vec(), hex("a4f49c406510bdcab6824ee7c30fd852"));
    let key = ntowf_v2(&nt, "User", "Domain");
    assert_eq!(key.to_vec(), hex("0c868a403bfd7a93a3001ef22ef02e3f"));
    let server_challenge = hex("0123456789abcdef");
    let client_challenge = [0xaau8; 8];
    // 4.2.4.1.3 temp: blob with the server name target information.
    let mut temp = vec![1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    temp.extend_from_slice(&client_challenge);
    temp.extend_from_slice(&[0; 4]);
    av_pair(&mut temp, av::NB_DOMAIN, &utf16le("Domain"));
    av_pair(&mut temp, av::NB_COMPUTER, &utf16le("Server"));
    av_pair(&mut temp, av::EOL, &[]);
    temp.extend_from_slice(&[0; 4]);
    let proof = hmac_md5(&key, &[&server_challenge, &temp]);
    assert_eq!(proof.to_vec(), hex("68cd0ab851e51c96aabc927bebef6a1c"));
    assert_eq!(
        hmac_md5(&key, &[&proof]).to_vec(),
        hex("8de40ccadbc14a82f15cb0ad0de95ca3")
    );
    let mut lm = hmac_md5(&key, &[&server_challenge, &client_challenge]).to_vec();
    lm.extend_from_slice(&client_challenge);
    assert_eq!(lm, hex("86c35097ac9cec102554764a57cccc19aaaaaaaaaaaaaaaa"));
}

// MS-NLMP 4.2.4.2.4: the KEY_EXCH key encryption (RC4 of the random session key with the session base key).
#[test]
fn ms_nlmp_key_exchange_vector() {
    let sbk = hex("8de40ccadbc14a82f15cb0ad0de95ca3");
    let mut k = [0x55u8; 16];
    Rc4::new(&sbk).apply(&mut k);
    assert_eq!(k.to_vec(), hex("c5dad2544fc9799094ce1ce90bc9d03e"));
}

#[test]
fn rc4_known_answer() {
    // Key "Key", plaintext "Plaintext".
    let mut d = *b"Plaintext";
    Rc4::new(b"Key").apply(&mut d);
    assert_eq!(d.to_vec(), hex("bbf316e8d940af0ad3"));
}

const WINDOWS_FLAGS: u32 = flags::UNICODE
    | flags::REQUEST_TARGET
    | flags::SIGN
    | flags::SEAL
    | flags::NTLM
    | flags::ALWAYS_SIGN
    | flags::EXTENDED_SESSIONSECURITY
    | flags::VERSION
    | flags::BITS_128
    | flags::KEY_EXCH
    | flags::BITS_56;

fn opts(t1: &[u8]) -> Options<'_> {
    Options {
        user: "bob",
        domain: "CONTOSO",
        password: "Secret1!",
        workstation: "PC1",
        client_challenge: [7; 8],
        mic: true,
        version: true,
        zero_lm: true,
        key_exch: true,
        type1: t1,
    }
}

fn issue() -> (Vec<u8>, Challenge) {
    let t1 = client::negotiate(WINDOWS_FLAGS);
    let ch = challenge_with(
        &names(),
        &t1,
        [1, 2, 3, 4, 5, 6, 7, 8],
        0x01d9_0000_0000_0000,
    )
    .unwrap();
    (t1, ch)
}

#[test]
fn type2_layout_and_windows_shape() {
    let t1 = client::negotiate(WINDOWS_FLAGS);
    let ch = challenge_with(&names(), &t1, [9; 8], 42).unwrap();
    let m = &ch.type2;
    assert_eq!(&m[..8], SIGNATURE);
    assert_eq!(u32::from_le_bytes(m[8..12].try_into().unwrap()), 2);
    // What Windows Server answers a Windows client: unicode, target, sign, seal, NTLM, always sign,
    // target type domain, extended session security, target info, version, 128, key exchange, 56.
    assert_eq!(
        u32::from_le_bytes(m[20..24].try_into().unwrap()),
        0xE289_8235
    );
    assert_eq!(&m[24..32], &[9; 8]);
    let (tl, to) = (
        u16::from_le_bytes([m[12], m[13]]) as usize,
        u32::from_le_bytes(m[16..20].try_into().unwrap()) as usize,
    );
    assert_eq!(&m[to..to + tl], &utf16le("CONTOSO")[..]);
    // Target information: NB domain, NB computer, DNS domain, DNS computer, DNS tree, timestamp, EOL.
    let (il, io) = (
        u16::from_le_bytes([m[40], m[41]]) as usize,
        u32::from_le_bytes(m[44..48].try_into().unwrap()) as usize,
    );
    assert_eq!(io + il, m.len());
    let mut ids = vec![];
    let mut r = &m[io..io + il];
    while r.len() >= 4 {
        let (id, len) = (
            u16::from_le_bytes([r[0], r[1]]),
            u16::from_le_bytes([r[2], r[3]]) as usize,
        );
        ids.push((id, r[4..4 + len].to_vec()));
        r = &r[4 + len..];
    }
    assert_eq!(
        ids.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        [2, 1, 4, 3, 5, 7, 0]
    );
    assert_eq!(ids[1].1, utf16le("TEXCH"));
    assert_eq!(ids[3].1, utf16le("texch.contoso.com"));
    assert_eq!(ids[5].1, 42u64.to_le_bytes());
}

#[test]
fn type2_answers_only_what_the_client_asked_for() {
    // No signing: KEY_EXCH is dropped; OEM-only clients get OEM.
    let t1 = client::negotiate(flags::UNICODE | flags::NTLM | flags::KEY_EXCH);
    let ch = challenge_with(&names(), &t1, [0; 8], 1).unwrap();
    assert_eq!(ch.flags & flags::KEY_EXCH, 0);
    let t1 = client::negotiate(flags::OEM | flags::NTLM);
    let ch = challenge_with(&names(), &t1, [0; 8], 1).unwrap();
    assert_eq!(ch.flags & (flags::OEM | flags::UNICODE), flags::OEM);
}

#[test]
fn ntlmv2_with_every_client_shape() {
    let nt = nt_hash("Secret1!");
    for (mic, version, zero_lm, key_exch) in [
        (true, true, true, true),
        (true, false, true, true),
        (false, false, true, false),
        (false, true, false, false),
        (true, true, false, false),
        (false, false, true, true), // KEY_EXCH without a MIC
    ] {
        let (t1, ch) = issue();
        let o = Options {
            mic,
            version,
            zero_lm,
            key_exch,
            ..opts(&t1)
        };
        let (t3, _) = client::authenticate(&ch.type2, &o);
        let p = parse_authenticate(&t3).unwrap();
        verify(&ch, &t3, &p, &nt).unwrap_or_else(|e| {
            panic!("mic={mic} version={version} zero_lm={zero_lm} key_exch={key_exch}: {e}")
        });
    }
}

#[test]
fn version_flag_without_version_struct_is_tolerated() {
    // curl sets NEGOTIATE_VERSION in the Type 3 flags but writes no Version struct: payloads start at 64 (80 with
    // a MIC), and the MIC is at 64.
    let nt = nt_hash("Secret1!");
    let (t1, ch) = issue();
    let o = Options {
        version: false,
        mic: true,
        key_exch: false,
        ..opts(&t1)
    };
    let (mut t3, exported) = client::authenticate(&ch.type2, &o);
    let f = u32::from_le_bytes(t3[60..64].try_into().unwrap()) | flags::VERSION;
    t3[60..64].copy_from_slice(&f.to_le_bytes());
    t3[64..80].fill(0);
    let mic = hmac_md5(&exported, &[&t1, &ch.type2, &t3]);
    t3[64..80].copy_from_slice(&mic);
    let p = parse_authenticate(&t3).unwrap();
    verify(&ch, &t3, &p, &nt).unwrap();
}

#[test]
fn version_struct_without_version_flag_keeps_the_mic_at_72() {
    // MailCraft clears NEGOTIATE_VERSION but writes the (zero) Version struct, a fixed field in MS-NLMP 2.2.1.3:
    // the MIC is at 72 and payloads start at 88.
    let nt = nt_hash("Secret1!");
    let (t1, ch) = issue();
    let o = Options {
        version: true,
        mic: true,
        key_exch: false,
        ..opts(&t1)
    };
    let (mut t3, exported) = client::authenticate(&ch.type2, &o);
    let f = u32::from_le_bytes(t3[60..64].try_into().unwrap()) & !flags::VERSION;
    t3[60..64].copy_from_slice(&f.to_le_bytes());
    t3[64..88].fill(0);
    let mic = hmac_md5(&exported, &[&t1, &ch.type2, &t3]);
    t3[72..88].copy_from_slice(&mic);
    let p = parse_authenticate(&t3).unwrap();
    verify(&ch, &t3, &p, &nt).unwrap();
    t3[72] ^= 1;
    assert!(matches!(verify(&ch, &t3, &p, &nt), Err(NtlmError::BadMic)));
}

#[test]
fn wrong_password_wrong_user_and_domain_fail() {
    let good = nt_hash("Secret1!");
    let (t1, ch) = issue();
    let (t3, _) = client::authenticate(&ch.type2, &opts(&t1));
    let p = parse_authenticate(&t3).unwrap();
    assert!(matches!(
        verify(&ch, &t3, &p, &nt_hash("Other")),
        Err(NtlmError::BadProof)
    ));
    // The key is derived from the exact strings of the Type 3.
    let mut p = parse_authenticate(&t3).unwrap();
    p.user = "BOB2".into();
    assert!(matches!(
        verify(&ch, &t3, &p, &good),
        Err(NtlmError::BadProof)
    ));
    let mut p = parse_authenticate(&t3).unwrap();
    p.domain = "OTHER".into();
    assert!(matches!(
        verify(&ch, &t3, &p, &good),
        Err(NtlmError::BadProof)
    ));
    // UPN form: the user is the UPN and the domain empty.
    let o = Options {
        user: "bob@contoso.com",
        domain: "",
        ..opts(&t1)
    };
    let (t3, _) = client::authenticate(&ch.type2, &o);
    let p = parse_authenticate(&t3).unwrap();
    assert_eq!(
        (p.user.as_str(), p.domain.as_str()),
        ("bob@contoso.com", "")
    );
    verify(&ch, &t3, &p, &good).unwrap();
}

#[test]
fn tampered_mic_and_other_challenge_fail() {
    let nt = nt_hash("Secret1!");
    let (t1, ch) = issue();
    let (mut t3, _) = client::authenticate(&ch.type2, &opts(&t1));
    let p = parse_authenticate(&t3).unwrap();
    verify(&ch, &t3, &p, &nt).unwrap();
    t3[72] ^= 1; // a MIC byte (the Version struct is present)
    assert!(matches!(verify(&ch, &t3, &p, &nt), Err(NtlmError::BadMic)));
    // A Type 3 answers one server challenge: against another it does not verify.
    let (t3, _) = client::authenticate(&ch.type2, &opts(&t1));
    let ch2 = challenge_with(&names(), &t1, [2; 8], 5).unwrap();
    assert!(verify(&ch2, &t3, &parse_authenticate(&t3).unwrap(), &nt).is_err());
}

#[test]
fn lm_and_ntlmv1_responses_are_refused() {
    let nt = nt_hash("Secret1!");
    let (t1, ch) = issue();
    let (t3, _) = client::authenticate(
        &ch.type2,
        &Options {
            mic: false,
            version: false,
            ..opts(&t1)
        },
    );
    // NTLMv1-sized NT response.
    let mut p = parse_authenticate(&t3).unwrap();
    p.nt_response.truncate(24);
    assert!(matches!(
        verify(&ch, &t3, &p, &nt),
        Err(NtlmError::LegacyResponse)
    ));
    // A garbage LM response next to a valid NTLMv2 one.
    let mut p = parse_authenticate(&t3).unwrap();
    p.lm_response = vec![0x11; 24];
    assert!(matches!(
        verify(&ch, &t3, &p, &nt),
        Err(NtlmError::LegacyResponse)
    ));
}

// curl offers only OEM in its Type 1, gets an OEM Type 2 and answers with OEM-encoded names, while NTOWFv2 still
// covers their UTF-16 text (found with curl --ntlm against the real server).
#[test]
fn oem_only_client_like_curl() {
    let nt = nt_hash("Secret1!");
    let t1 = client::negotiate(
        flags::OEM
            | flags::REQUEST_TARGET
            | flags::NTLM
            | flags::ALWAYS_SIGN
            | flags::EXTENDED_SESSIONSECURITY,
    );
    let ch = challenge_with(&names(), &t1, [1; 8], 5).unwrap();
    assert_eq!(ch.flags & (flags::OEM | flags::UNICODE), flags::OEM);
    let o = Options {
        mic: false,
        version: false,
        key_exch: false,
        zero_lm: false,
        ..opts(&t1)
    };
    let (t3, _) = client::authenticate(&ch.type2, &o);
    let p = parse_authenticate(&t3).unwrap();
    assert_eq!(p.flags & flags::UNICODE, 0);
    assert_eq!((p.user.as_str(), p.domain.as_str()), ("bob", "CONTOSO"));
    verify(&ch, &t3, &p, &nt).unwrap();
}

#[test]
fn hostile_messages_never_panic() {
    let (t1, ch) = issue();
    let (t3, _) = client::authenticate(&ch.type2, &opts(&t1));
    let nt = nt_hash("Secret1!");
    for n in 0..t3.len() {
        if let Ok(p) = parse_authenticate(&t3[..n]) {
            let _ = verify(&ch, &t3[..n], &p, &nt);
        }
        let _ = parse_negotiate(&t3[..n]);
    }
    for i in 0..t3.len() {
        let mut m = t3.clone();
        m[i] ^= 0xFF;
        if let Ok(p) = parse_authenticate(&m) {
            let _ = verify(&ch, &m, &p, &nt);
        }
    }
    assert!(matches!(
        parse_negotiate(&vec![0u8; MAX_MESSAGE + 1]),
        Err(NtlmError::TooLarge)
    ));
    assert!(matches!(
        parse_negotiate(b"GET / HTTP/1.1"),
        Err(NtlmError::NotNtlm)
    ));
    // A buffer pointing outside the message.
    let mut m = t3.clone();
    m[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(parse_authenticate(&m).is_err());
}

#[test]
fn mic_signature_is_stable_and_directional() {
    let s = Session {
        exported_session_key: [3; 16],
        flags: WINDOWS_FLAGS,
    };
    let a = s.mic(true, b"mech list").unwrap();
    assert_eq!(a, s.mic(true, b"mech list").unwrap());
    assert_ne!(a, s.mic(false, b"mech list").unwrap());
    assert_eq!(&a[..4], &1u32.to_le_bytes());
    assert_eq!(&a[12..], &[0; 4], "sequence number 0");
    let no_ess = Session {
        exported_session_key: [3; 16],
        flags: flags::UNICODE,
    };
    assert!(no_ess.mic(true, b"x").is_none());
}

#[test]
fn server_names_follow_the_configuration() {
    let n = ServerNames::from_config(
        "mail.example.org",
        &["example.org".into(), "other.net".into()],
    );
    assert_eq!(
        (
            n.nb_computer.as_str(),
            n.nb_domain.as_str(),
            n.dns_domain.as_str()
        ),
        ("MAIL", "EXAMPLE", "example.org")
    );
    assert!(
        n.is_own_domain("example")
            && n.is_own_domain("")
            && n.is_own_domain("MAIL")
            && n.is_own_domain("example.org")
    );
    assert!(!n.is_own_domain("OTHER"));
}
