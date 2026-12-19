//! The SPNEGO (RFC 4178, MS-SPNG) tokens HTTP `Negotiate` carries around NTLM: just enough DER to read a
//! NegTokenInit / NegTokenResp from a client and to write the server's NegTokenResp. Kerberos tokens are handled by [`crate::kerberos`].
//!
//! Client input is untrusted: every length is checked against the data, nesting is fixed by the grammar.

/// DER content of the NTLMSSP mechanism OID 1.3.6.1.4.1.311.2.2.10.
pub const OID_NTLMSSP: &[u8] = &[0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0A];
/// DER content of the SPNEGO OID 1.3.6.1.5.5.2.
const OID_SPNEGO: &[u8] = &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x02];

/// What a client sent in `Authorization: Negotiate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// NegTokenInit.
    Init {
        /// Offered mechanisms (OID contents), in the client's preference order.
        mech_types: Vec<Vec<u8>>,
        /// The DER of the MechTypeList exactly as sent: the data of the mechListMIC.
        mech_types_der: Vec<u8>,
        mech_token: Option<Vec<u8>>,
    },
    /// NegTokenResp.
    Resp {
        response_token: Option<Vec<u8>>,
        mech_list_mic: Option<Vec<u8>>,
    },
}

/// One DER element: tag, content, the whole element, and what follows it.
pub(crate) struct Tlv<'a> {
    pub(crate) tag: u8,
    pub(crate) content: &'a [u8],
    pub(crate) whole: &'a [u8],
    pub(crate) rest: &'a [u8],
}

pub(crate) fn tlv(data: &[u8]) -> Option<Tlv<'_>> {
    let tag = *data.first()?;
    let first = *data.get(1)?;
    let (len, hdr) = if first < 0x80 {
        (usize::from(first), 2)
    } else {
        let n = usize::from(first & 0x7F);
        if n == 0 || n > 3 {
            return None;
        }
        let bytes = data.get(2..2 + n)?;
        (
            bytes.iter().fold(0usize, |a, &b| (a << 8) | usize::from(b)),
            2 + n,
        )
    };
    let end = hdr.checked_add(len)?;
    Some(Tlv {
        tag,
        content: data.get(hdr..end)?,
        whole: &data[..end],
        rest: &data[end..],
    })
}

fn der_len(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        out.push(len as u8);
    } else if len < 0x100 {
        out.extend_from_slice(&[0x81, len as u8]);
    } else {
        out.extend_from_slice(&[0x82, (len >> 8) as u8, len as u8]);
    }
}

pub(crate) fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut v = vec![tag];
    der_len(&mut v, content.len());
    v.extend_from_slice(content);
    v
}

/// Parses a Negotiate token: a bare NegotiationToken or one in the GSS-API InitialContextToken wrapper
/// (`[APPLICATION 0] { OID spnego, NegotiationToken }`).
pub fn parse(data: &[u8]) -> Option<Token> {
    let mut t = tlv(data)?;
    if t.tag == 0x60 {
        let oid = tlv(t.content)?;
        if oid.tag != 0x06 || oid.content != OID_SPNEGO {
            return None;
        }
        t = tlv(oid.rest)?;
    }
    match t.tag {
        0xA0 => parse_init(t.content),
        0xA1 => parse_resp(t.content),
        _ => None,
    }
}

fn parse_init(content: &[u8]) -> Option<Token> {
    let seq = tlv(content)?;
    if seq.tag != 0x30 {
        return None;
    }
    let (mut mech_types, mut mech_types_der, mut mech_token) = (Vec::new(), Vec::new(), None);
    let mut rest = seq.content;
    while !rest.is_empty() {
        let f = tlv(rest)?;
        rest = f.rest;
        match f.tag {
            0xA0 => {
                let list = tlv(f.content)?;
                if list.tag != 0x30 {
                    return None;
                }
                mech_types_der = list.whole.to_vec();
                let mut r = list.content;
                // Bounded: a hostile list cannot make this allocate more than the token it came in.
                while !r.is_empty() {
                    let o = tlv(r)?;
                    if o.tag != 0x06 {
                        return None;
                    }
                    mech_types.push(o.content.to_vec());
                    r = o.rest;
                }
            }
            0xA2 => {
                let o = tlv(f.content)?;
                if o.tag != 0x04 {
                    return None;
                }
                mech_token = Some(o.content.to_vec());
            }
            _ => {}
        }
    }
    if mech_types.is_empty() {
        return None;
    }
    Some(Token::Init {
        mech_types,
        mech_types_der,
        mech_token,
    })
}

fn parse_resp(content: &[u8]) -> Option<Token> {
    let seq = tlv(content)?;
    if seq.tag != 0x30 {
        return None;
    }
    let (mut response_token, mut mech_list_mic) = (None, None);
    let mut rest = seq.content;
    while !rest.is_empty() {
        let f = tlv(rest)?;
        rest = f.rest;
        match f.tag {
            0xA2 | 0xA3 => {
                let o = tlv(f.content)?;
                if o.tag != 0x04 {
                    return None;
                }
                if f.tag == 0xA2 {
                    response_token = Some(o.content.to_vec());
                } else {
                    mech_list_mic = Some(o.content.to_vec());
                }
            }
            _ => {}
        }
    }
    Some(Token::Resp {
        response_token,
        mech_list_mic,
    })
}

/// NegState values of a NegTokenResp.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NegState {
    AcceptCompleted = 0,
    AcceptIncomplete = 1,
    Reject = 2,
}

/// Writes a NegTokenResp (the server's answer; always selects NTLMSSP when it carries a token).
pub fn resp(
    state: NegState,
    supported_mech: Option<&[u8]>,
    response_token: Option<&[u8]>,
    mech_list_mic: Option<&[u8]>,
) -> Vec<u8> {
    let mut body = der(0xA0, &der(0x0A, &[state as u8]));
    if let Some(m) = supported_mech {
        body.extend(der(0xA1, &der(0x06, m)));
    }
    if let Some(t) = response_token {
        body.extend(der(0xA2, &der(0x04, t)));
    }
    if let Some(m) = mech_list_mic {
        body.extend(der(0xA3, &der(0x04, m)));
    }
    der(0xA1, &der(0x30, &body))
}

/// A NegTokenInit, for tests and clients.
#[doc(hidden)]
pub fn init(mech_types: &[&[u8]], mech_token: Option<&[u8]>) -> Vec<u8> {
    let list: Vec<u8> = mech_types.iter().flat_map(|m| der(0x06, m)).collect();
    let mut body = der(0xA0, &der(0x30, &list));
    if let Some(t) = mech_token {
        body.extend(der(0xA2, &der(0x04, t)));
    }
    let neg = der(0xA0, &der(0x30, &body));
    let mut inner = der(0x06, OID_SPNEGO);
    inner.extend(neg);
    der(0x60, &inner)
}

/// The DER MechTypeList for a list of OIDs (what a mechListMIC is computed over).
#[doc(hidden)]
pub fn mech_type_list(mech_types: &[&[u8]]) -> Vec<u8> {
    let list: Vec<u8> = mech_types.iter().flat_map(|m| der(0x06, m)).collect();
    der(0x30, &list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_round_trip_and_wrapper_forms() {
        let t1 = b"NTLMSSP\0\x01\0\0\0";
        let kerberos: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x12, 0x01, 0x02, 0x02];
        let data = init(&[kerberos, OID_NTLMSSP], Some(t1));
        let Some(Token::Init {
            mech_types,
            mech_types_der,
            mech_token,
        }) = parse(&data)
        else {
            panic!("init")
        };
        assert_eq!(mech_types, vec![kerberos.to_vec(), OID_NTLMSSP.to_vec()]);
        assert_eq!(mech_token.as_deref(), Some(&t1[..]));
        assert_eq!(mech_types_der, mech_type_list(&[kerberos, OID_NTLMSSP]));
        // Without the GSS-API wrapper.
        let bare = &data[data.iter().position(|&b| b == 0xA0).unwrap()..];
        assert!(matches!(parse(bare), Some(Token::Init { .. })));
    }

    #[test]
    fn resp_round_trip() {
        let data = resp(
            NegState::AcceptIncomplete,
            Some(OID_NTLMSSP),
            Some(b"type2"),
            Some(b"mic"),
        );
        assert_eq!(data[0], 0xA1);
        assert_eq!(
            parse(&data),
            Some(Token::Resp {
                response_token: Some(b"type2".to_vec()),
                mech_list_mic: Some(b"mic".to_vec())
            })
        );
        // 300-byte token: long-form lengths.
        let big = vec![7u8; 300];
        let data = resp(NegState::AcceptIncomplete, None, Some(&big), None);
        assert_eq!(
            parse(&data),
            Some(Token::Resp {
                response_token: Some(big),
                mech_list_mic: None
            })
        );
    }

    #[test]
    fn hostile_input_is_refused_not_panicked_on() {
        for bad in [
            &b""[..],
            &[0x60],
            &[0x60, 0x84, 0xFF, 0xFF, 0xFF, 0xFF],
            &[0xA0, 0x05, 0x30],
            &[0xA1, 0x80],
            &[0x60, 0x03, 0x06, 0x01, 0x00],
        ] {
            assert_eq!(parse(bad), None);
        }
        // Truncations of a valid token never panic.
        let data = init(&[OID_NTLMSSP], Some(b"x"));
        for n in 0..data.len() {
            let _ = parse(&data[..n]);
        }
    }
}
