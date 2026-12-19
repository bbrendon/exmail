//! Search and ResolveRecipients.

use crate::{Ctx, Reply, Res, status_only, take_root};
use ex_store::Account;
use ex_wbxml::{
    Element,
    tags::{gal, resolverecipients as rr, search as se},
};

/// Search over the GAL (the accounts of this server) and, for `Mailbox`, over one mail folder.
pub async fn search(ctx: &Ctx, body: Option<Element>) -> Res {
    let invalid = || {
        Reply::Xml(
            Element::new(se::SEARCH)
                .with(Element::text(se::STATUS, 1))
                .with(Element::new(se::RESPONSE).with(Element::new(se::STORE).with(Element::text(se::STATUS, 2)))),
        )
    };
    let root = match take_root(body, se::SEARCH, invalid) {
        Ok(r) => r,
        Err(res) => return res,
    };
    let Some(store) = root.find(se::STORE) else {
        return Ok(invalid());
    };
    let store_status = |n: i64| {
        Ok(Reply::Xml(
            Element::new(se::SEARCH)
                .with(Element::text(se::STATUS, 1))
                .with(Element::new(se::RESPONSE).with(Element::new(se::STORE).with(Element::text(se::STATUS, n)))),
        ))
    };
    let name = store.text_of(se::NAME).unwrap_or("");
    if name.eq_ignore_ascii_case("Mailbox") {
        return crate::search::mailbox(ctx, store).await;
    }
    if !name.eq_ignore_ascii_case("GAL") {
        // `DocumentLibrary` (SharePoint/UNC) is not served here: a request the server cannot satisfy.
        return store_status(2);
    }
    let query = store.find(se::QUERY).and_then(|q| q.as_str()).map(str::trim).unwrap_or("");
    // Range is "first-last" (inclusive): Split('-') and int.Parse, which throws out of the command (HTTP 500) when it
    // overflows; a start past the end, or before 12.0 a start other than 0, is a protocol error (2).
    let range = match store.find(se::OPTIONS).and_then(|o| o.find(se::RANGE)) {
        None => None,
        Some(r) => match crate::util::dotnet_range(r.as_str().unwrap_or("")) {
            Err(crate::util::RangeError::Overflow) => return Err(crate::Fail::SERVER_ERROR),
            Err(crate::util::RangeError::Schema) => return store_status(2),
            Ok((a, b)) if a > b || (ctx.version < 120 && a != 0) => return store_status(2),
            Ok((a, b)) => Some((a.max(0) as usize, b.max(0) as usize)),
        },
    };
    let picture = match store.find(se::OPTIONS).and_then(|o| o.find(se::PICTURE)) {
        None => None,
        Some(p) => match PictureOptions::parse(&p.children.iter().map(|c| (c.tag.name().unwrap_or(""), c.as_str().unwrap_or(""))).collect::<Vec<_>>()) {
            Ok(p) => Some(p),
            Err(PictureError::Protocol) => return store_status(2),
            Err(PictureError::Server) => return Err(crate::Fail::SERVER_ERROR),
        },
    };
    let raw_query = store.find(se::QUERY).and_then(|q| q.as_str()).unwrap_or("");
    if raw_query.is_empty() || raw_query.encode_utf16().count() > 256 {
        return store_status(2);
    }
    // Nothing is returned when the range starts at or beyond
    // MaxGALSearchResults (100), or when the query is shorter than MinGALSearchLength (4) unless it starts with
    // a letter of a script without case (UnicodeCategory.OtherLetter).
    let first_other_letter = raw_query.chars().next().is_some_and(|c| c.is_alphabetic() && !c.is_lowercase() && !c.is_uppercase());
    let too_short = raw_query.encode_utf16().count() < 4 && !first_other_letter;
    let hits = if range.is_some_and(|(a, _)| a >= 100) || too_short { Vec::new() } else { gal_matches(ctx, query).await?.into_iter().take(100).collect() };
    let total = hits.len();
    let (first, last) = range.unwrap_or((0, total.saturating_sub(1)));
    let page: Vec<&ex_store::Account> = hits.iter().skip(first).take(last.saturating_sub(first) + 1).collect();
    let mut st = Element::new(se::STORE).with(Element::text(se::STATUS, 1));
    if page.is_empty() {
        st.push(Element::new(se::RESULT));
    }
    let mut pictures = 0usize;
    for a in &page {
        let alias = a.primary_address.split('@').next().unwrap_or("");
        st.push(
            Element::new(se::RESULT).with(
                Element::new(se::PROPERTIES)
                    .with(Element::text(gal::DISPLAY_NAME, &a.display_name))
                    .with(Element::text(gal::ALIAS, alias))
                    .with(Element::text(gal::EMAIL_ADDRESS, &a.primary_address))
                    .with_opt(picture.as_ref().map(|p| p.element(gal::PICTURE, gal::STATUS, gal::DATA, user_photo(a), &mut pictures))),
            ),
        );
    }
    if range.is_some() && !page.is_empty() {
        st.push(Element::text(se::RANGE, format!("{first}-{}", first + page.len() - 1)));
        st.push(Element::text(se::TOTAL, total));
    }
    Ok(Reply::Xml(Element::new(se::SEARCH).with(Element::text(se::STATUS, 1)).with(Element::new(se::RESPONSE).with(st))))
}


/// What went wrong parsing a `Picture` option.
enum PictureError {
    /// `AirSyncPermanentException(protocolError)`: the command's own error status.
    Protocol,
    /// `GetUserPhotoSize` throws `ArgumentOutOfRangeException`: nothing catches it, HTTP 500.
    Server,
}

/// The `Picture` option of Search (GAL) and ResolveRecipients.
struct PictureOptions {
    max_size: i64,
    max_pictures: i64,
}

impl PictureOptions {
    /// `PictureOptions.Parse`, children in order as `(local name, text)`: `MaxSize` and `MaxPictures` are
    /// `int.TryParse`d, `MaxResolution` is an enum value (the request schemas make it an integer) that has to be one of
    /// the nine `UserPhotoResolution` values, else `GetUserPhotoSize` throws; any other child is a protocol error.
    fn parse(children: &[(&str, &str)]) -> Result<PictureOptions, PictureError> {
        let mut o = PictureOptions { max_size: i64::from(i32::MAX), max_pictures: i64::from(i32::MAX) };
        for (name, text) in children {
            match *name {
                // The request schemas make both xsd:unsignedInt; TryParse then caps them at Int32.MaxValue.
                "MaxSize" => o.max_size = crate::util::dotnet_int(text).filter(|v| *v >= 0).map(i64::from).ok_or(PictureError::Protocol)?,
                "MaxPictures" => o.max_pictures = crate::util::dotnet_int(text).filter(|v| *v >= 0).map(i64::from).ok_or(PictureError::Protocol)?,
                "MaxResolution" => {
                    let v = crate::util::dotnet_int(text).ok_or(PictureError::Protocol)?;
                    if !(0..=8).contains(&v) {
                        return Err(PictureError::Server);
                    }
                }
                _ => return Err(PictureError::Protocol),
            }
        }
        Ok(o)
    }

    /// The status of one picture: `NoPicture` (173) first, then `PictureTooLarge` (174), then `PictureLimitReached`
    /// (175): `MaxPictures` pictures were already sent.
    fn status(&self, photo: Option<&[u8]>, sent: usize) -> i64 {
        match photo {
            None | Some([]) => 173,
            Some(p) if p.len() as i64 > self.max_size => 174,
            Some(_) if sent as i64 >= self.max_pictures => 175,
            Some(_) => 1,
        }
    }

    /// The `Picture` element (`Status`, then `Data` for a picture that is sent) and the count of pictures sent so far.
    fn element(&self, picture: ex_wbxml::Tag, status: ex_wbxml::Tag, data: ex_wbxml::Tag, photo: Option<Vec<u8>>, sent: &mut usize) -> Element {
        let st = self.status(photo.as_deref(), *sent);
        let mut e = Element::new(picture).with(Element::text(status, st));
        if st == 1 {
            use base64::Engine as _;
            e.push(Element::text(data, base64::engine::general_purpose::STANDARD.encode(photo.unwrap_or_default())));
            *sent += 1;
        }
        e
    }
}

/// The photo of an account. exmail serves no photo here: ex-eas cannot read the mailbox photo of `GetUserPhoto`
/// (it is private to ex-ews), so every picture is `NoPicture`.
fn user_photo(_account: &ex_store::Account) -> Option<Vec<u8>> {
    None
}

/// Accounts matching a GAL query: every word is a prefix of a word of the display name, the alias or the address.
pub async fn gal_matches(ctx: &Ctx, query: &str) -> Result<Vec<ex_store::Account>, crate::Fail> {
    // Ambiguous-name style match: every word of the query is a prefix of a word of the display name, the alias
    // or the address.
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut hits: Vec<ex_store::Account> = ctx
        .store()
        .accounts()
        .await?
        .into_iter()
        .filter(|a| {
            let hay: Vec<String> = a
                .display_name
                .split(|c: char| !c.is_alphanumeric())
                .chain(std::iter::once(a.primary_address.as_str()))
                .chain(a.primary_address.split(['@', '.', '-', '_']))
                .map(str::to_lowercase)
                .collect();
            words.iter().all(|w| hay.iter().any(|h| h.starts_with(w.as_str())))
        })
        .collect();
    hits.sort_by_key(|a| a.display_name.to_lowercase());
    Ok(hits)
}

/// One answer of the recipient lookup: a directory entry (an account) or a contact of the mailbox.
#[derive(Clone)]
struct Candidate {
    display: String,
    email: String,
    /// `AddressOrigin.Directory`; `None` is `AddressOrigin.Store` (a contact).
    account: Option<Account>,
}

/// A contact of the Contacts folder that has an address: its names and its SMTP addresses.
struct PersonalContact {
    display: String,
    words: Vec<String>,
    emails: Vec<String>,
}

/// The contacts of the Contacts folder with at least one address (`AnrViewParticipant` needs one).
async fn personal_contacts(ctx: &Ctx) -> Vec<PersonalContact> {
    use ex_store::FolderRole;
    let store = ctx.store();
    let Ok(folder) = store.folder_by_role(ctx.aid(), FolderRole::Contacts).await else { return Vec::new() };
    let Ok(items) = store.items(ctx.aid(), folder.id).await else { return Vec::new() };
    items
        .iter()
        .filter(|i| {
            let c = i.item_class.to_ascii_lowercase();
            c == "ipm.contact" || c.starts_with("ipm.contact.")
        })
        .filter_map(|i| {
            let c = ex_pim::Contact::from_props(&i.props);
            let emails = c.email_addresses();
            if emails.is_empty() {
                return None;
            }
            let display = c.display();
            let words = [display.as_str(), c.display_name.as_str(), c.file_as.as_str(), c.given_name.as_str(), c.surname.as_str(), c.nickname.as_str()]
                .iter()
                .flat_map(|n| n.split(|ch: char| !ch.is_alphanumeric()))
                .filter(|w| !w.is_empty())
                .map(str::to_lowercase)
                .collect();
            Some(PersonalContact { display, words, emails })
        })
        .collect()
}

/// The contacts whose name starts with every word of the query, or whose address starts with it: one answer per address.
fn contacts_matching(contacts: &[PersonalContact], q: &str) -> Vec<Candidate> {
    let q = q.trim().to_lowercase();
    let words: Vec<&str> = q.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if q.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<Candidate> = Vec::new();
    for c in contacts {
        let by_name = !words.is_empty() && words.iter().all(|w| c.words.iter().any(|cw| cw.starts_with(w)));
        for e in &c.emails {
            if by_name || e.to_lowercase().starts_with(&q) {
                out.push(Candidate { display: c.display.clone(), email: e.clone(), account: None });
            }
        }
    }
    out.sort_by_key(|c| c.display.to_lowercase());
    out
}

/// `Participant.TryParse` with a routing type: `a@b` and `Name <a@b>` name an SMTP address.
fn address_form(name: &str) -> Option<String> {
    let valid = |a: &str| {
        let mut p = a.split('@');
        matches!((p.next(), p.next(), p.next()), (Some(l), Some(d), None) if !l.is_empty() && !d.is_empty()) && !a.chars().any(|c| c.is_whitespace() || matches!(c, '<' | '>' | ',' | ';' | '"'))
    };
    let t = name.trim();
    if let Some(rest) = t.strip_suffix('>')
        && let Some((_, addr)) = rest.rsplit_once('<')
    {
        return valid(addr.trim()).then(|| addr.trim().to_owned());
    }
    valid(t).then(|| t.to_owned())
}

/// What `ResolveRecipients/Options` asked for.
struct RrOptions {
    certificates: bool,
    max_ambiguous: usize,
    availability: Option<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>)>,
    picture: Option<PictureOptions>,
}

/// The request as `ResolveRecipientsCommand.ReadXmlRequest` and the request schema accept it: `None` is the
/// command's validation error (Status 5).
fn rr_parse<'a>(root: &'a Element, server_error: &mut bool) -> Option<(Vec<&'a str>, RrOptions)> {
    use chrono::{Duration, NaiveDateTime};
    let mut to = Vec::new();
    let mut opts = RrOptions { certificates: false, max_ambiguous: 65535, availability: None, picture: None };
    let mut seen_options = false;
    let int = |e: &Element, lo: i64, hi: i64| -> Option<i64> { e.as_i64().filter(|v| (lo..=hi).contains(v)) };
    for c in &root.children {
        if c.tag == rr::TO {
            let t = c.as_str().unwrap_or("");
            // MaxRetrievedItems: the hundredth recipient is already too many.
            if t.is_empty() || t.chars().count() > 256 || to.len() + 1 >= 100 {
                return None;
            }
            to.push(t);
        } else if c.tag == rr::OPTIONS {
            if seen_options || c.children.is_empty() {
                return None;
            }
            seen_options = true;
            let mut seen = std::collections::HashSet::new();
            for o in &c.children {
                if !seen.insert(o.tag) {
                    return None;
                }
                match o.tag {
                    t if t == rr::CERTIFICATE_RETRIEVAL => opts.certificates = int(o, 1, 3)? != 1,
                    t if t == rr::MAX_CERTIFICATES => {
                        int(o, 0, 9999)?;
                    }
                    t if t == rr::MAX_AMBIGUOUS_RECIPIENTS => opts.max_ambiguous = int(o, 0, 9999)? as usize,
                    t if t == rr::AVAILABILITY => {
                        let time = |e: &Element| NaiveDateTime::parse_from_str(e.as_str()?, "%Y-%m-%dT%H:%M:%S%.3fZ").ok().map(|n| n.and_utc());
                        let mut start = None;
                        let mut end = None;
                        let mut seen = std::collections::HashSet::new();
                        for a in &o.children {
                            if !seen.insert(a.tag) {
                                return None;
                            }
                            match a.tag {
                                t if t == rr::START_TIME => start = Some(time(a)?),
                                t if t == rr::END_TIME => end = Some(time(a)?),
                                _ => return None,
                            }
                        }
                        let start = start?;
                        let end = end.unwrap_or(start + Duration::days(7));
                        // AvailabilityOptions: at least 30 minutes, at most MaximumQueryIntervalDays (62).
                        if end <= start || end - start < Duration::minutes(30) || end - start > Duration::days(62) {
                            return None;
                        }
                        opts.availability = Some((start, end));
                    }
                    t if t == rr::PICTURE => {
                        let mut seen = std::collections::HashSet::new();
                        for a in &o.children {
                            // Schema: each child once, only MaxSize, MaxPictures and MaxResolution (an integer).
                            if !seen.insert(a.tag) || !(a.tag == rr::MAX_SIZE || a.tag == rr::MAX_PICTURES || a.tag == rr::MAX_RESOLUTION) || a.as_i64().is_none() {
                                return None;
                            }
                        }
                        let kids: Vec<(&str, &str)> = o.children.iter().map(|a| (a.tag.name().unwrap_or(""), a.as_str().unwrap_or(""))).collect();
                        match PictureOptions::parse(&kids) {
                            Ok(p) => opts.picture = Some(p),
                            Err(PictureError::Protocol) => return None,
                            Err(PictureError::Server) => {
                                *server_error = true;
                                return None;
                            }
                        }
                    }
                    _ => return None,
                }
            }
        } else {
            return None;
        }
    }
    if to.is_empty() {
        return None;
    }
    Some((to, opts))
}

/// `MergedFreeBusy` of one mailbox for `[start, end)` in 30 minute slots; the error is the AirSync availability
/// status when it cannot be read.
async fn merged_free_busy_of(
    ctx: &Ctx,
    target: &ex_store::Account,
    start: chrono::DateTime<chrono::Utc>,
    end: chrono::DateTime<chrono::Utc>,
) -> Result<String, i64> {
    use ex_store::{FolderRole, Trustee, folder_rights as fr};
    let store = ctx.store();
    let cal = store.folder_by_role(target.id, FolderRole::Calendar).await.map_err(|_| 163)?;
    if target.id != ctx.account.id {
        // Without a grant the Default entry of the Calendar folder decides (FreeBusyPermission; a folder without
        // one shows simple free/busy).
        let acl = store.folder_acl(cal.id).await.map_err(|_| 163)?;
        let own = acl.iter().find(|a| a.trustee == Trustee::Account(ctx.account.id));
        let rights = own.or_else(|| acl.iter().find(|a| a.trustee == Trustee::Default)).map_or(fr::FREE_BUSY_SIMPLE, |a| a.rights);
        if rights & (fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED) == 0 {
            return Err(163);
        }
    }
    let items = store.items(target.id, cal.id).await.map_err(|_| 163)?;
    let appts: Vec<ex_pim::CalendarItem> =
        items.iter().filter(|i| i.item_class.starts_with("IPM.Appointment")).map(|i| ex_pim::CalendarItem::from_props(&i.props)).collect();
    let blocks = ex_cal::busy::merge(&ex_cal::busy::busy_intervals(&appts, start, end, &ex_cal::busy::BusyOptions::default()));
    Ok(ex_cal::busy::merged_free_busy(&blocks, start, end, 30))
}

/// Resolves recipients against the local accounts (the GAL of this server).
pub async fn resolve_recipients(ctx: &Ctx, body: Option<Element>) -> Res {
    let root = match take_root(body, rr::RESOLVE_RECIPIENTS, || status_only(rr::RESOLVE_RECIPIENTS, rr::STATUS, 5)) {
        Ok(r) => r,
        Err(res) => return res,
    };
    let mut server_error = false;
    let Some((targets, opts)) = rr_parse(&root, &mut server_error) else {
        // A MaxResolution that is no UserPhotoResolution throws out of the command (HTTP 500).
        if server_error {
            return Err(crate::Fail::SERVER_ERROR);
        }
        return Ok(status_only(rr::RESOLVE_RECIPIENTS, rr::STATUS, 5));
    };
    let accounts = ctx.store().accounts().await?;
    // The OWA option `checknameincontactsfirst` (true) puts the Contacts folder first.
    let ad_first = !ex_ews::mailbox_option(ctx.store(), ctx.aid(), "checknameincontactsfirst").await.is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let contacts = personal_contacts(ctx).await;
    let mut out = Element::new(rr::RESOLVE_RECIPIENTS).with(Element::text(rr::STATUS, 1));
    // Recipients that get an availability answer: the resolved ones, at most MaximumIdentityArraySize (100).
    let mut availability_slots = 0usize;
    for to in targets {
        let q = address_form(to).unwrap_or_else(|| to.trim().to_owned());
        let q = q.as_str();
        let ql = q.to_lowercase();
        let mut found: Vec<Account> = accounts.iter().filter(|a| a.primary_address.eq_ignore_ascii_case(q)).cloned().collect();
        if found.is_empty() && !ql.is_empty() {
            found = accounts.iter().filter(|a| a.primary_address.to_lowercase().contains(&ql) || a.display_name.to_lowercase().contains(&ql)).cloned().collect();
        }
        if found.is_empty()
            && let Some(a) = ctx.store().account_by_address(q).await? {
                found = vec![a];
            }
        found.sort_by_key(|a| a.display_name.to_lowercase());
        let from_ad: Vec<Candidate> = found.into_iter().map(|a| Candidate { display: a.display_name.clone(), email: a.primary_address.clone(), account: Some(a) }).collect();
        let from_contacts = contacts_matching(&contacts, q);
        // The first source decides alone when it finds exactly one (an
        // exact match) or, when it finds none, the second does; when the first finds several the second is added
        // and the match is not exact. The list is the contacts (sorted), then the directory (sorted).
        let (first, second) = if ad_first { (&from_ad, &from_contacts) } else { (&from_contacts, &from_ad) };
        let exact = match first.len() {
            0 => second.len() == 1,
            n => n == 1,
        };
        // The second source is asked unless the first found exactly one; the contacts come before the directory.
        let ask_second = first.len() != 1;
        let (contacts_part, ad_part): (&[Candidate], &[Candidate]) = match (ad_first, ask_second) {
            (true, true) => (&from_contacts, &from_ad),
            (true, false) => (&[], &from_ad),
            (false, true) => (&from_contacts, &from_ad),
            (false, false) => (&from_contacts, &[]),
        };
        let matches: Vec<Candidate> = contacts_part.iter().chain(ad_part.iter()).cloned().collect();
        // One match is exact and complete; with several, only
        // MaxAmbiguousRecipients are listed (RecipientCount still counts them all).
        let total = matches.len();
        let shown = if exact { total } else { total.min(opts.max_ambiguous) };
        if shown == 0 {
            out.push(Element::new(rr::RESPONSE).with(Element::text(rr::TO, to)).with(Element::text(rr::STATUS, 4)));
            continue;
        }
        let status = if exact { 1 } else if shown == total { 2 } else { 3 };
        let mut r = Element::new(rr::RESPONSE)
            .with(Element::text(rr::TO, to))
            .with(Element::text(rr::STATUS, status))
            .with(Element::text(rr::RECIPIENT_COUNT, total));
        let mut pictures = 0usize;
        for a in matches.iter().take(shown) {
            let mut rec = Element::new(rr::RECIPIENT)
                .with(Element::text(rr::TYPE, if a.account.is_some() { 1 } else { 2 }))
                .with(Element::text(rr::DISPLAY_NAME, &a.display))
                .with(Element::text(rr::EMAIL_ADDRESS, &a.email));
            // No user photos are held (see `user_photo`): NoPicture (173) for every requested Picture.
            if let Some(p) = &opts.picture {
                rec.push(p.element(rr::PICTURE, rr::STATUS, rr::DATA, a.account.as_ref().and_then(user_photo), &mut pictures));
            }
            if exact {
                if opts.certificates {
                    // No S/MIME certificates are published for the accounts of this server: NoCertificates.
                    rec.push(Element::new(rr::CERTIFICATES).with(Element::text(rr::STATUS, 7)));
                }
                if let Some((start, end)) = opts.availability {
                    let mut av = Element::new(rr::AVAILABILITY);
                    if availability_slots >= 100 {
                        av.push(Element::text(rr::STATUS, 160));
                    } else {
                        availability_slots += 1;
                        // A contact is queried by its address: only a mailbox of this server has free/busy.
                        let target = match &a.account {
                            Some(t) => Some(t.clone()),
                            None => ctx.store().account_by_address(&a.email).await?,
                        };
                        let fb = match &target {
                            Some(t) => merged_free_busy_of(ctx, t, start, end).await,
                            None => Err(163),
                        };
                        match fb {
                            Ok(m) => {
                                av.push(Element::text(rr::STATUS, 1));
                                av.push(Element::text(rr::MERGED_FREE_BUSY, m));
                            }
                            Err(n) => av.push(Element::text(rr::STATUS, n)),
                        }
                    }
                    rec.push(av);
                }
            }
            r.push(rec);
        }
        out.push(r);
    }
    Ok(Reply::Xml(out))
}
