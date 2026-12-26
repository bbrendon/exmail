//! The code-behind of `MailContact.xaml` (`Class="{x:Type MailContactCodeBehind}"`).
//!

use super::{Engine, Fault};
use crate::ddi::value::V;

/// The methods of `MailContactCodeBehind` that exmail runs (`GenerateName` only runs without the Enterprise role).
pub(super) const METHODS: &[&str] = &["UpdateEmailAddresses"];

/// `ProxyAddress.Parse` for the address types the contact dialog works with: `prefix:value`, or a bare SMTP address. `None` is an
/// `InvalidProxyAddress`. The prefix keeps its case (an upper case prefix is the primary address).
fn parse(text: &str) -> Option<(String, String)> {
    let t = text.trim();
    let (prefix, value) = match t.split_once(':') {
        Some((p, v)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric()) => (p.to_owned(), v.to_owned()),
        _ => ("smtp".to_owned(), t.to_owned()),
    };
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return None;
    }
    if prefix.eq_ignore_ascii_case("smtp") {
        let (local, domain) = value.rsplit_once('@')?;
        if local.is_empty() || domain.is_empty() || domain.contains('@') {
            return None;
        }
    }
    Some((prefix, value))
}

fn is_smtp(a: &str) -> bool {
    a.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("smtp:"))
}

fn is_primary_smtp(a: &str) -> bool {
    a.starts_with("SMTP:")
}

impl Engine<'_> {
    /// `EmailAddresses` counts as modified.
    pub(super) fn mail_contact_update_email_addresses(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(super::hooks::no_row());
        }
        let obj = self.objects.get("MailContact").and_then(|d| d.value.clone()).unwrap_or_default();
        let get = |n: &str| obj.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone()).unwrap_or(V::Null);
        let mut addrs: Vec<String> = match get("EmailAddresses") {
            V::List(l) => l.iter().map(V::to_text).collect(),
            _ => Vec::new(),
        };
        let external = match get("ExternalEmailAddress") {
            V::Null => None,
            v => Some(v.to_text()),
        };
        let filtered = match self.rows[0].get("FilteredEmailAddresses") {
            V::List(l) => Some(l.iter().map(V::to_text).collect::<Vec<_>>()),
            _ => None,
        };
        let text = match self.rows[0].get("ExternalEmailAddress") {
            V::Str(s) => Some(s),
            _ => None,
        };
        let pos = |a: &[String], x: &str| a.iter().position(|y| y.eq_ignore_ascii_case(x));
        if filtered.is_some() {
            addrs.retain(|a| !(is_smtp(a) && !is_primary_smtp(a)));
        }
        if let Some(t) = text
            && let Some((prefix, value)) = parse(&t)
        {
            let new = format!("{}:{value}", prefix.to_ascii_uppercase());
            if external.as_deref().is_none_or(|e| !e.eq_ignore_ascii_case(&new)) {
                // `ProxyAddressCollection.MakePrimary` / `Add` of a primary address: the primary of that type becomes secondary.
                let demote = |a: &mut Vec<String>| {
                    for x in a.iter_mut() {
                        if x.get(..prefix.len() + 1).is_some_and(|p| p.eq_ignore_ascii_case(&format!("{prefix}:"))) && x.starts_with(&prefix.to_ascii_uppercase()) {
                            *x = format!("{}{}", prefix.to_ascii_lowercase(), &x[prefix.len()..]);
                        }
                    }
                };
                demote(&mut addrs);
                match pos(&addrs, &new) {
                    Some(i) => addrs[i] = new.clone(),
                    None => addrs.push(new.clone()),
                }
                if let Some(e) = &external
                    && let Some(i) = pos(&addrs, e)
                    && (!is_smtp(&addrs[i]) || !is_primary_smtp(&addrs[i]))
                {
                    addrs.remove(i);
                }
            }
        }
        for a in filtered.unwrap_or_default() {
            let Some((p, v)) = parse(&a) else {
                return Err(Fault::Fault(self.host.string("InvalidProxyAddress").unwrap_or_else(|| format!("The e-mail address \"{a}\" isn't valid."))));
            };
            let entry = format!("{p}:{v}");
            if pos(&addrs, &entry).is_some() {
                let msg = self.host.string("DuplicateProxyAddressError").unwrap_or_else(|| "The address {0} is already in the list.".into());
                return Err(Fault::Fault(msg.replace("{0}", &a)));
            }
            addrs.push(entry);
        }
        self.rows[0].set("EmailAddresses", V::List(addrs.into_iter().map(V::Str).collect()));
        if !self.modified.iter().any(|m| m == "EmailAddresses") {
            self.modified.push("EmailAddresses".to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn parses_addresses() {
        assert_eq!(parse("a@b.c"), Some(("smtp".into(), "a@b.c".into())));
        assert_eq!(parse("SMTP:a@b.c"), Some(("SMTP".into(), "a@b.c".into())));
        assert_eq!(parse("not an address"), None);
        assert_eq!(parse("x400:c=us"), Some(("x400".into(), "c=us".into())));
    }
}
