//! The directory-object properties the recipient cmdlets and the filter show: `Guid`, `DistinguishedName`,
//! `OrganizationalUnit`, `EmailAddressPolicyEnabled`, `ExchangeGuid`, `ArchiveGuid`, `Database`, `DirectReports`,
//! `Members` and `MemberOfGroup`. Trace: `analysis/107-recipient-properties-trace.md`.

use crate::snapshot::{Facts, Snapshot, Target};
use ex_store::{AccountKind, Member, attrs};
use std::collections::HashMap;
use uuid::Uuid;

/// `msExchPoliciesIncluded` / `msExchPoliciesExcluded` (one value per line). AD sync can map them with
/// `[ldap.sync] attribute_map`; nothing in exmail stamps them.
pub const POLICIES_INCLUDED: &str = "policies_included";
pub const POLICIES_EXCLUDED: &str = "policies_excluded";

/// Namespace of the object GUIDs exmail gives objects that do not come from AD (fixed forever).
const OBJECT_NAMESPACE: Uuid = Uuid::from_u128(0x3d52_c1a7_08be_4b6f_a1c4_5e97_2f60_b813);

/// What a snapshot knows besides the dump: the domain the local objects live in, the mailbox database and the archives.
#[derive(Debug, Clone, Default)]
pub struct PropContext {
    /// The default accepted domain (`contoso.com`): the DN of a local object is `CN=name,CN=Users,DC=contoso,DC=com`.
    pub domain: String,
    /// The mailbox database name (`Database`).
    pub database: String,
    /// The active archive GUID of each mailbox (`ArchiveGuid`).
    pub archives: HashMap<i64, Uuid>,
}

/// The RDNs of a DN (split at unescaped commas), each as `(attribute type, raw value)`.
fn rdns(dn: &str) -> Vec<(String, String)> {
    let (mut out, mut cur, mut esc) = (Vec::new(), String::new(), false);
    for c in dn.chars() {
        if esc {
            cur.push(c);
            esc = false;
        } else if c == '\\' {
            cur.push(c);
            esc = true;
        } else if c == ',' {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out.into_iter()
        .map(|r| match r.split_once('=') {
            Some((k, v)) => (k.trim().to_owned(), v.trim().to_owned()),
            None => (String::new(), r.trim().to_owned()),
        })
        .collect()
}

fn unescape(v: &str) -> String {
    let mut out = String::new();
    let mut esc = false;
    for c in v.chars() {
        if esc {
            out.push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else {
            out.push(c);
        }
    }
    out
}

fn escape(v: &str) -> String {
    let mut out = String::new();
    for (i, c) in v.chars().enumerate() {
        if matches!(c, ',' | '+' | '"' | '\\' | '<' | '>' | ';' | '=') || (i == 0 && matches!(c, '#' | ' ')) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A DN in the form two DNs of one object compare equal in: lower case, RDN types and values trimmed.
pub fn normalize_dn(dn: &str) -> String {
    rdns(dn)
        .into_iter()
        .map(|(k, v)| format!("{}={}", k.to_lowercase(), v.to_lowercase()))
        .collect::<Vec<_>>()
        .join(",")
}

/// `OrganizationalUnit`: the domain, then the `OU=` and `CN=` containers of the parent, top down, joined by `/`.
pub fn organizational_unit(dn: &str) -> String {
    let r = rdns(dn);
    let parent = r.get(1..).unwrap_or_default();
    if !parent.iter().any(|(k, _)| k.eq_ignore_ascii_case("DC")) {
        return String::new();
    }
    let dcs = parent
        .iter()
        .rev()
        .take_while(|(k, _)| k.eq_ignore_ascii_case("DC"))
        .count();
    let domain: Vec<String> = parent[parent.len() - dcs..]
        .iter()
        .map(|(_, v)| unescape(v).to_lowercase())
        .collect();
    let mut out = domain.join(".");
    for (k, v) in parent[..parent.len() - dcs].iter().rev() {
        if k.eq_ignore_ascii_case("OU") || k.eq_ignore_ascii_case("CN") {
            out.push('/');
            out.push_str(&unescape(v));
        }
    }
    out
}

/// The domain of the recipient `dn` when one of its containers (or the domain itself) is named `name` (canonical, lower case) or
/// `unit_dn` (normalized).
fn unit_domain_of(dn: &str, name: &str, unit_dn: &str) -> Option<String> {
    let full = normalize_dn(dn);
    let r = rdns(&full);
    // `organizational_unit` of an object gives the canonical name of what holds it: drop one RDN at a time from the front.
    (0..r.len()).find_map(|i| {
        let child: String = r[i..].iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",");
        let holder = organizational_unit(&child);
        let holder_dn = child.split_once(&format!("{}={},", r[i].0, r[i].1)).map(|(_, rest)| rest).unwrap_or_default();
        // Above the domain there is nothing a recipient can lie in.
        if holder.is_empty() || r[i].0 == "dc" {
            return None;
        }
        (holder.to_lowercase() == name || holder_dn == unit_dn)
            .then(|| holder.split('/').next().unwrap_or_default().to_owned())
    })
}

impl Snapshot {
    /// The same snapshot with the context the property getters need.
    pub fn with_context(mut self, c: PropContext) -> Snapshot {
        self.pctx = c;
        self
    }

    /// `Guid` (`objectGuid`): the AD object's GUID for synchronised objects, otherwise a GUID derived from the row.
    pub fn object_guid(&self, t: Target) -> Uuid {
        let ad = match t {
            Target::Account(id) => self.accounts.get(&id).and_then(|a| a.ad_guid.as_deref()),
            Target::Contact(id) => self.contacts.get(&id).and_then(|c| c.ad_guid.as_deref()),
            _ => None,
        };
        // The string is the 16 bytes of the binary `objectGUID` in hex: little-endian in the first three fields.
        if let Some(b) = ad.and_then(hex16) {
            return Uuid::from_bytes_le(b);
        }
        let (kind, id) = match t {
            Target::Account(i) => ("account", i),
            Target::Group(i) => ("group", i),
            Target::Contact(i) => ("contact", i),
            Target::PublicFolder(i) => ("publicfolder", i),
        };
        Uuid::new_v5(&OBJECT_NAMESPACE, format!("object:{kind}:{id}").as_bytes())
    }

    /// `DistinguishedName`: the AD DN of a synchronised object, otherwise `CN=<name>,CN=Users,DC=...`.
    pub fn distinguished_name(&self, t: Target) -> Option<String> {
        let ad = match t {
            Target::Account(id) => self.accounts.get(&id)?.ad_dn.clone(),
            Target::Group(id) => self.groups.get(&id)?.group.ad_dn.clone(),
            Target::Contact(id) => self.contacts.get(&id)?.ad_dn.clone(),
            Target::PublicFolder(_) => None,
        };
        if let Some(dn) = ad.filter(|d| !d.is_empty()) {
            return Some(dn);
        }
        let f = self.facts(t)?;
        let dc: String = self
            .pctx
            .domain
            .split('.')
            .filter(|l| !l.is_empty())
            .map(|l| format!(",DC={l}"))
            .collect();
        Some(format!("CN={},CN=Users{dc}", escape(&f.name)))
    }

    /// `OrganizationalUnit` of a recipient.
    pub fn organizational_unit(&self, t: Target) -> String {
        self.distinguished_name(t)
            .map(|d| organizational_unit(&d))
            .unwrap_or_default()
    }

    /// The domain (canonical name) of a unit or container that holds a recipient, directly or in a unit below it. `given` is its
    /// canonical name or distinguished name; `None` when no recipient lies in it.
    // The recipients are what exmail
    // knows of the directory's units.
    pub fn unit_domain(&self, given: &str) -> Option<String> {
        let given_dn = normalize_dn(given);
        let given_name = given.trim().to_lowercase();
        self.filter_recipients(None)
            .into_iter()
            .filter_map(|t| self.distinguished_name(t))
            .find_map(|dn| unit_domain_of(&dn, &given_name, &given_dn))
    }

    /// `EmailAddressPolicyEnabled`: the default policy is in `PoliciesIncluded` and not in `PoliciesExcluded`.
    pub fn email_address_policy_enabled(f: &Facts) -> bool {
        let guid = "{26491cfc-9e50-4857-861b-0cb8df22b5d7}";
        let list = |n: &str| -> Vec<String> {
            f.attrs
                .get(n)
                .map(|v| v.split('\n').map(|s| s.trim().to_lowercase()).collect())
                .unwrap_or_default()
        };
        !list(POLICIES_EXCLUDED).iter().any(|e| e == guid)
            && list(POLICIES_INCLUDED).iter().any(|i| i.contains(guid))
    }

    /// `ExchangeGuid` of a mailbox (`Guid.Empty` for every other recipient).
    pub fn exchange_guid(&self, t: Target) -> Uuid {
        match t {
            Target::Account(id) => match self.accounts.get(&id) {
                Some(a) if a.kind != AccountKind::Public => ex_core::ids::mailbox_guid(&a.address),
                _ => Uuid::nil(),
            },
            _ => Uuid::nil(),
        }
    }

    /// `ArchiveGuid` (`Guid.Empty` without an archive).
    pub fn archive_guid(&self, t: Target) -> Uuid {
        match t {
            Target::Account(id) => self.pctx.archives.get(&id).copied().unwrap_or_default(),
            _ => Uuid::nil(),
        }
    }

    /// The name of the server's mailbox database.
    pub fn database_name(&self) -> &str {
        &self.pctx.database
    }

    /// `Database` of a mailbox: the mailbox database; no other recipient has one.
    pub fn database(&self, t: Target) -> Option<&str> {
        match t {
            Target::Account(id) if self.accounts.get(&id).is_some_and(|a| a.kind != AccountKind::Public) => {
                Some(self.pctx.database.as_str())
            }
            _ => None,
        }
    }

    /// The DN of the mailbox database object (what the `Database` ADObjectId holds).
    pub fn database_dn(&self) -> String {
        let dc: String = self
            .pctx
            .domain
            .split('.')
            .filter(|l| !l.is_empty())
            .map(|l| format!(",DC={l}"))
            .collect();
        format!(
            "CN={},CN=Databases,CN={},CN=Administrative Groups,CN={},CN=Microsoft Exchange,CN=Services,CN=Configuration{dc}",
            escape(&self.pctx.database),
            ex_core::ids::ADMIN_GROUP,
            ex_core::ids::ORG_NAME,
        )
    }

    fn target_of_member(m: Member) -> Target {
        match m {
            Member::Account(i) => Target::Account(i),
            Member::Group(i) => Target::Group(i),
            Member::Contact(i) => Target::Contact(i),
        }
    }

    /// `Members` of a group: the DNs of its direct members (`member`). A dynamic group has none.
    pub fn member_dns(&self, group_id: i64) -> Vec<String> {
        self.direct_members(group_id)
            .iter()
            .filter_map(|m| self.distinguished_name(Self::target_of_member(*m)))
            .collect()
    }

    /// `MemberOfGroup` of a recipient: the DNs of the groups it is a direct member of (`memberOf`).
    pub fn member_of_dns(&self, t: Target) -> Vec<String> {
        let map = self.member_of.get_or_init(|| {
            let mut m: HashMap<Target, Vec<i64>> = HashMap::new();
            for (gid, g) in &self.groups {
                for x in &g.members {
                    m.entry(Self::target_of_member(*x)).or_default().push(*gid);
                }
            }
            m
        });
        let mut ids: Vec<i64> = map.get(&t).cloned().unwrap_or_default();
        ids.sort_unstable();
        ids.into_iter()
            .filter_map(|g| self.distinguished_name(Target::Group(g)))
            .collect()
    }

    /// `DirectReports`: the recipients whose manager is this one (AD keeps `directReports` as the back link of `manager`).
    pub fn direct_reports(&self, t: Target) -> Vec<Target> {
        let map = self.reports.get_or_init(|| {
            let mut m: HashMap<Target, Vec<Target>> = HashMap::new();
            let mut all: Vec<Target> = self.accounts.keys().map(|i| Target::Account(*i)).collect();
            all.sort_by_key(|t| match t {
                Target::Account(i) => *i,
                _ => 0,
            });
            let mut contacts: Vec<Target> = self.contacts.keys().map(|i| Target::Contact(*i)).collect();
            contacts.sort_by_key(|t| match t {
                Target::Contact(i) => *i,
                _ => 0,
            });
            all.extend(contacts);
            for r in all {
                let mgr = match r {
                    Target::Account(i) => self.accounts.get(&i).and_then(|a| a.attr(attrs::MANAGER)),
                    Target::Contact(i) => self.contact_attrs.get(&i).and_then(|a| a.get(attrs::MANAGER)).map(String::as_str),
                    _ => None,
                };
                if let Some(mt) = mgr.and_then(|a| self.index.get(&crate::snapshot::key(a)).copied()) {
                    m.entry(mt).or_default().push(r);
                }
            }
            m
        });
        map.get(&t).cloned().unwrap_or_default()
    }
}

fn hex16(s: &str) -> Option<[u8; 16]> {
    if s.len() != 32 || !s.is_ascii() {
        return None;
    }
    let mut b = [0u8; 16];
    for (i, o) in b.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn organizational_unit_follows_the_parent_containers_top_down() {
        assert_eq!(organizational_unit("CN=bob,CN=Users,DC=contoso,DC=com"), "contoso.com/Users");
        assert_eq!(
            organizational_unit("CN=Bob Q,OU=Sales,OU=East,DC=Contoso,DC=Com"),
            "contoso.com/East/Sales"
        );
        assert_eq!(organizational_unit("CN=bob,DC=contoso,DC=com"), "contoso.com");
        assert_eq!(organizational_unit("CN=bob,CN=Users"), "");
        assert_eq!(organizational_unit("CN=x\\,y,OU=a\\,b,DC=e,DC=f"), "e.f/a,b");
    }

    #[test]
    fn a_unit_is_found_by_either_name_and_gives_its_domain() {
        let dn = "CN=Bob\\, Q,OU=People,OU=East,DC=ad,DC=Contoso,DC=com";
        let find = |g: &str| unit_domain_of(dn, &g.to_lowercase(), &normalize_dn(g));
        for unit in [
            "ad.contoso.com/East/People",
            "AD.contoso.com/east",
            "ad.contoso.com",
            "OU=People,OU=East,DC=ad,DC=contoso,DC=com",
            "ou=East, dc=ad, dc=contoso, dc=com",
        ] {
            assert_eq!(find(unit).as_deref(), Some("ad.contoso.com"), "{unit}");
        }
        for unit in ["ad.contoso.com/People", "contoso.com", "People", "", "DC=contoso,DC=com", "ad.contoso.com/East/People/Bob, Q"] {
            assert_eq!(find(unit), None, "{unit}");
        }
    }

    #[test]
    fn an_ad_object_guid_is_read_little_endian() {
        let b = hex16("00112233445566778899aabbccddeeff").unwrap();
        assert_eq!(Uuid::from_bytes_le(b).to_string(), "33221100-5544-7766-8899-aabbccddeeff");
        assert!(hex16("0011").is_none());
    }

    #[test]
    fn dns_compare_without_case_and_spacing() {
        assert_eq!(normalize_dn("CN=Bob, OU=Sales ,DC=x"), normalize_dn("cn=bob,ou=sales,dc=X"));
    }
}
