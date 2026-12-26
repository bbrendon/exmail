//! The accepted domains of the organization and the lookup every component of mail flow shares.
//!
//! The `Get/New/Set/Remove-AcceptedDomain` cmdlets
//! keep the objects in `dir_meta` (key [`KEY`]); the set built from them is cached in the [`Store`](crate::Store), so
//! a recipient check costs no database read.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

/// The `dir_meta` key of the stored list.
pub const KEY: &str = "accepted_domains";

/// `AcceptedDomainType`.
pub const DOMAIN_TYPES: &[&str] = &["Authoritative", "ExternalRelay", "InternalRelay"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AcceptedDomain {
    pub name: String,
    /// As typed (`SmtpDomainWithSubdomains.Domain` keeps the case): `contoso.com`, `*.contoso.com` or `*`.
    pub domain_name: String,
    pub domain_type: String,
    pub match_sub_domains: bool,
    pub address_book_enabled: bool,
    pub default: bool,
    pub email_only: bool,
    pub outbound_only: bool,
    pub pending_removal: bool,
    pub pending_completion: bool,
    pub guid: String,
    pub created: i64,
    pub changed: i64,
}

/// The stored document.
#[derive(Default, Serialize, Deserialize)]
pub struct Stored {
    pub domains: Vec<AcceptedDomain>,
    /// Config-file domains the administrator removed: they do not come back.
    #[serde(default)]
    pub removed: Vec<String>,
}

impl AcceptedDomain {
    /// The object `New-AcceptedDomain` builds (`AcceptedDomainSchema` defaults; `AddressBookEnabled` follows the type).
    pub fn new(name: &str, domain_name: &str, domain_type: &str) -> AcceptedDomain {
        let now = chrono::Utc::now().timestamp();
        AcceptedDomain {
            name: name.to_owned(),
            domain_name: domain_name.to_owned(),
            domain_type: domain_type.to_owned(),
            match_sub_domains: false,
            address_book_enabled: domain_type == "Authoritative",
            default: false,
            email_only: false,
            outbound_only: false,
            pending_removal: false,
            pending_completion: false,
            guid: uuid::Uuid::new_v4().to_string(),
            created: now,
            changed: now,
        }
    }

    pub fn is_star(&self) -> bool {
        self.domain_name == "*"
    }

    /// `SmtpDomainWithSubdomains.Domain`: without the `*.` prefix.
    pub fn bare(&self) -> &str {
        bare(&self.domain_name)
    }

    /// `AcceptedDomainEntry.DomainName.IncludeSubDomains`: the name has `*.` or `MatchSubDomains` is set.
    pub fn includes_subdomains(&self) -> bool {
        self.domain_name.starts_with("*.") || self.match_sub_domains
    }

    /// `AcceptedDomainEntry.IsAuthoritative`.
    pub fn is_authoritative(&self) -> bool {
        self.domain_type == "Authoritative"
    }

    /// `AcceptedDomainEntry.IsInternal`: everything but `ExternalRelay`.
    pub fn is_internal(&self) -> bool {
        self.domain_type != "ExternalRelay"
    }
}

pub fn bare(domain_name: &str) -> &str {
    domain_name.strip_prefix("*.").unwrap_or(domain_name)
}

/// `AcceptedDomain.ConflictingDomainFilters`: the same domain, with or without the `*.`.
pub fn conflicts(a: &str, b: &str) -> bool {
    bare(a).eq_ignore_ascii_case(bare(b))
}

/// The accepted domains with the lookup of `DomainMatchMap` (exact name, then the longest `*.` suffix, then `*`).
#[derive(Debug, Default)]
pub struct DomainSet {
    entries: Vec<AcceptedDomain>,
    exact: HashMap<String, usize>,
    wildcard: HashMap<String, usize>,
    star: Option<usize>,
    default: Option<usize>,
    /// The stored document this set was built from (the poll compares it).
    pub revision: String,
}

impl DomainSet {
    pub fn new(entries: Vec<AcceptedDomain>, revision: String) -> DomainSet {
        let (mut exact, mut wildcard, mut star, mut default) = (HashMap::new(), HashMap::new(), None, None);
        for (i, e) in entries.iter().enumerate() {
            if e.default && !e.is_star() {
                default = Some(i);
            }
            if e.is_star() {
                star = Some(i);
                continue;
            }
            let key = e.bare().to_ascii_lowercase();
            if e.includes_subdomains() {
                wildcard.insert(key.clone(), i);
                // `DomainMatchMap`: the entry is also the exact match of its own domain, unless one is there already.
                exact.entry(key).or_insert(i);
            } else {
                exact.insert(key, i);
            }
        }
        // `AcceptedDomainTable.DefaultDomain`: the flagged one; a set without one (hand-made) takes the first.
        let default = default.or_else(|| entries.iter().position(|e| !e.is_star()));
        DomainSet { entries, exact, wildcard, star, default, revision }
    }

    /// The set of a server whose store holds no list yet: the `domains` of the config file, Authoritative, the first the
    /// default (`InstallDefaultAcceptedDomain`).
    pub fn from_names(names: &[String]) -> DomainSet {
        DomainSet::new(seed(names), String::new())
    }

    pub fn entries(&self) -> &[AcceptedDomain] {
        &self.entries
    }

    /// `DomainMatchMap.GetBestMatch`.
    pub fn best_match(&self, domain: &str) -> Option<&AcceptedDomain> {
        let d = domain.trim_end_matches('.').to_ascii_lowercase();
        if d.is_empty() {
            return None;
        }
        if let Some(&i) = self.exact.get(&d) {
            return Some(&self.entries[i]);
        }
        // Every suffix after a dot, the longest first.
        let mut rest = d.as_str();
        while let Some((_, tail)) = rest.split_once('.') {
            if let Some(&i) = self.wildcard.get(tail) {
                return Some(&self.entries[i]);
            }
            rest = tail;
        }
        self.star.map(|i| &self.entries[i])
    }

    /// The domain part of an address, matched.
    pub fn for_address(&self, address: &str) -> Option<&AcceptedDomain> {
        self.best_match(address.rsplit_once('@')?.1)
    }

    /// `AcceptedDomainMap.CheckAccepted`.
    pub fn is_accepted(&self, domain: &str) -> bool {
        self.best_match(domain).is_some()
    }

    /// `AcceptedDomainMap.CheckAuthoritative`.
    pub fn is_authoritative(&self, domain: &str) -> bool {
        self.best_match(domain).is_some_and(AcceptedDomain::is_authoritative)
    }

    /// `AcceptedDomainMap.CheckInternal`.
    pub fn is_internal(&self, domain: &str) -> bool {
        self.best_match(domain).is_some_and(AcceptedDomain::is_internal)
    }

    /// The default domain (`AcceptedDomainTable.DefaultDomainName`).
    pub fn default_name(&self) -> Option<&str> {
        self.default.map(|i| self.entries[i].bare())
    }

    /// The domain names without `*.` and without the `*` entry, the default first.
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        if let Some(d) = self.default_name() {
            v.push(d.to_owned());
        }
        for e in &self.entries {
            if !e.is_star() && !v.iter().any(|x| x.eq_ignore_ascii_case(e.bare())) {
                v.push(e.bare().to_owned());
            }
        }
        v
    }
}

/// The domains of the config file as accepted domains (`InstallDefaultAcceptedDomain`: Authoritative, address book on, the
/// first the default).
pub fn seed(names: &[String]) -> Vec<AcceptedDomain> {
    let mut out: Vec<AcceptedDomain> = Vec::new();
    for n in names {
        if out.iter().any(|x| x.domain_name.eq_ignore_ascii_case(n)) {
            continue;
        }
        let mut a = AcceptedDomain::new(n, n, "Authoritative");
        a.default = out.is_empty();
        out.push(a);
    }
    out
}

/// The cell the store keeps the current set in.
pub(crate) type Cache = Arc<std::sync::RwLock<Option<Arc<DomainSet>>>>;

impl crate::Store {
    /// The cached set; `None` until [`Store::set_accepted_domains`] ran (a store nobody seeded yet).
    pub fn accepted_domains_cached(&self) -> Option<Arc<DomainSet>> {
        self.accepted_cache.read().ok().and_then(|g| g.clone())
    }

    /// Replaces the cached set (after a change, and by the poll that notices another process's change).
    pub fn set_accepted_domains(&self, set: DomainSet) {
        if let Ok(mut g) = self.accepted_cache.write() {
            *g = Some(Arc::new(set));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(list: &[(&str, &str, bool)]) -> DomainSet {
        let mut v: Vec<AcceptedDomain> = Vec::new();
        for (i, (d, t, sub)) in list.iter().enumerate() {
            let mut a = AcceptedDomain::new(d, d, t);
            a.default = i == 0;
            a.match_sub_domains = *sub;
            v.push(a);
        }
        DomainSet::new(v, String::new())
    }

    #[test]
    fn exact_wildcard_star_and_case() {
        let s = set(&[("a.test", "Authoritative", false), ("*.b.test", "InternalRelay", false), ("c.test", "ExternalRelay", true)]);
        assert!(s.is_accepted("A.TEST") && !s.is_accepted("x.a.test"));
        assert!(s.is_accepted("b.test") && s.is_accepted("x.y.b.test") && !s.is_accepted("ab.test"));
        assert!(s.is_accepted("deep.c.test"), "MatchSubDomains");
        assert!(s.is_authoritative("a.test") && !s.is_authoritative("b.test"));
        assert!(s.is_internal("a.test") && s.is_internal("x.b.test") && !s.is_internal("c.test") && !s.is_internal("nope.test"));
        assert!(!s.is_accepted("other.test"));
        let s = set(&[("a.test", "Authoritative", false), ("*", "ExternalRelay", false)]);
        assert!(s.is_accepted("anything.example") && !s.is_authoritative("anything.example"));
        assert!(s.default_name() == Some("a.test") && s.names() == vec!["a.test".to_owned()]);
    }

    #[test]
    fn the_longest_suffix_wins() {
        let s = set(&[("a.test", "Authoritative", false), ("*.x.test", "InternalRelay", false), ("*.y.x.test", "ExternalRelay", false)]);
        assert_eq!(s.best_match("q.y.x.test").unwrap().domain_type, "ExternalRelay");
        assert_eq!(s.best_match("q.x.test").unwrap().domain_type, "InternalRelay");
    }

    #[test]
    fn seed_makes_the_first_the_default() {
        let s = DomainSet::from_names(&["One.test".into(), "two.test".into(), "one.test".into()]);
        assert_eq!(s.default_name(), Some("One.test"));
        assert_eq!(s.names(), vec!["One.test", "two.test"]);
        assert!(s.entries().iter().all(|e| e.is_authoritative() && e.address_book_enabled));
    }
}
