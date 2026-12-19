//! The message attached to a message (attach method 5): the properties a client wrote become the `message/rfc822`
//! part of the message it is attached to.
//!

use crate::env::Env;
use crate::mimeview::{Att, MimeDoc, Person};
use crate::props::PropValue;
use crate::pv::{self, PropMap};
use crate::rop_msg::{declare_html_charset, int_of, person_from, resolve_dn, resolve_person, text_of};
use crate::view::{RCPT_BCC, RCPT_CC, Recip};

/// Applies what the client wrote to the attached message `doc` and builds it. `recips` and `atts` replace those of `doc`.
pub(crate) async fn build(env: &Env, mut doc: MimeDoc, previous: Option<&[u8]>, props: &PropMap, recips: Option<&[Recip]>, atts: Option<Vec<Att>>) -> Vec<u8> {
    if let Some(s) = text_of(props.get(&0x0037)) {
        doc.subject = s;
    } else if props.contains_key(&0x0E1D) || props.contains_key(&0x003D) {
        let (prefix, normalized) = pv::split_subject(&doc.subject);
        doc.subject = format!("{}{}", text_of(props.get(&0x003D)).unwrap_or(prefix), text_of(props.get(&0x0E1D)).unwrap_or(normalized));
    }
    if let Some(class) = text_of(props.get(&0x001A)) {
        let declared = env.named.id_of(&crate::named_defs::NAME_CONTENT_TYPE).and_then(|id| text_of(props.get(&id)));
        doc.smime = crate::smime::is_smime(&class).then(|| declared.or_else(|| doc.smime.take()).unwrap_or_default());
    }
    body(&mut doc, props);
    // The SMTP addresses of an Exchange sender travel next to its legacy DN.
    let person = async |name: u16, address: u16, kind: u16, smtp: u16| -> Option<Person> {
        match (person_from(props, name, address, kind), text_of(props.get(&smtp)).filter(|s| !s.is_empty())) {
            (p, Some(email)) => Some(Person { name: p.map(|p| p.0).unwrap_or_default(), email }),
            (Some(p), None) => Some(resolve_person(env, p).await),
            (None, None) => None,
        }
    };
    let sender = person(0x0C1A, 0x0C1F, 0x0C1E, 0x5D01).await;
    if let Some(from) = person(0x0042, 0x0065, 0x0064, 0x5D02).await.or_else(|| sender.clone()) {
        doc.sender = sender.filter(|s| !s.email.eq_ignore_ascii_case(&from.email));
        doc.from = Some(from);
    }
    if let Some(n) = int_of(props.get(&0x0017)) {
        doc.importance = Some(n.clamp(0, 2) as u8);
    }
    if let Some(n) = int_of(props.get(&0x0036)) {
        doc.sensitivity = Some(n.clamp(0, 3) as u8);
    }
    if let Some(PropValue::Binary(b)) = props.get(&0x004F) {
        doc.reply_to = crate::rop_msg::reply_addresses(env, b).await;
    }
    for (id, field) in [(0x1042, &mut doc.in_reply_to), (0x1039, &mut doc.references), (0x1035, &mut doc.message_id)] {
        if let Some(s) = text_of(props.get(&id)).filter(|s| !s.trim().is_empty()) {
            *field = Some(if id == 0x1035 { s.trim().trim_matches(['<', '>']).to_owned() } else { s });
        }
    }
    // When it was submitted, else delivered; a message that never was is dated when it is attached.
    let time = [0x0039, 0x0E06].iter().find_map(|id| match props.get(id) {
        Some(PropValue::SysTime(t)) => pv::from_filetime(*t),
        _ => None,
    });
    if let Some(t) = time {
        doc.date = Some(t.timestamp());
    } else if doc.date.is_none() {
        doc.date = Some(chrono::Utc::now().timestamp());
    }
    if let Some(recips) = recips {
        (doc.to, doc.cc, doc.bcc) = Default::default();
        for r in recips {
            let mut p = r.person();
            // An Exchange address resolves to the directory entry's SMTP address.
            if p.email.starts_with('/') && let Some((name, email)) = resolve_dn(env, &p.email).await {
                p = Person { name: if p.name.is_empty() { name } else { p.name }, email };
            }
            match r.rtype & 0x0F {
                RCPT_CC => doc.cc.push(p),
                RCPT_BCC => doc.bcc.push(p),
                _ => doc.to.push(p),
            }
        }
    }
    if let Some(atts) = atts {
        doc.attachments = atts;
    }
    if let Some(h) = doc.html.take() {
        let mut placed: Vec<_> = std::mem::take(&mut doc.attachments).into_iter().enumerate().map(|(i, a)| (i as u32, a, PropMap::new())).collect();
        doc.html = Some(crate::rtf::place_attachments(&h, &mut placed));
        doc.attachments = placed.into_iter().map(|(_, a, _)| a).collect();
    }
    doc.build(previous)
}

/// The HTML, plain text or compressed RTF body the client wrote.
fn body(doc: &mut MimeDoc, props: &PropMap) {
    let (text, html) = (props.get(&0x1000), props.get(&0x1013));
    let rtf = match props.get(&0x1009) {
        Some(PropValue::Binary(b)) if !b.is_empty() => crate::rtf::convert(b),
        _ => None,
    };
    if text.is_none() && html.is_none() && rtf.is_none() {
        return;
    }
    doc.text = text_of(text).filter(|s| !s.is_empty());
    doc.html = match html {
        Some(PropValue::Binary(b)) => Some(pv::html_text(b, int_of(props.get(&0x3FDE)))),
        other => text_of(other),
    }
    .filter(|s| !s.is_empty())
    .map(|h| declare_html_charset(&h));
    match rtf {
        Some((h, t)) if doc.html.is_none() => {
            doc.html = h.filter(|h| !h.trim().is_empty()).map(|h| declare_html_charset(&h));
            if doc.text.is_none() && !t.trim().is_empty() {
                doc.text = Some(t);
            }
        }
        _ => {}
    }
}
