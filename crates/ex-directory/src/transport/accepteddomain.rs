//! Accepted domains (`Get-/New-/Set-/Remove-AcceptedDomain`): the domains the organization accepts mail for.
//!
//! The domains of `[server] domains` (the config file) are the domains of a fresh organization: the first one is the
//! default. They seed the stored list once (`prime`); the stored list is the single source of every component afterwards
//! (`AppState::accepted_domains`).

use ex_store::{Loaded, Shape};
use ex_store::Store;
pub use ex_store::accepted_domains::{AcceptedDomain, DOMAIN_TYPES, DomainSet, Stored, bare, conflicts};
use ex_store::accepted_domains::{KEY, seed};
use std::sync::Arc;

fn parse(json: &str) -> ex_store::Result<Stored> {
    serde_json::from_str(json).map_err(|e| ex_store::Error::Invalid(format!("accepted domains: {e}")))
}

/// The accepted domains, in the order they were created (AD returns them so). The domains of the config file that the
/// store does not know yet and the administrator did not remove are added (`InstallDefaultAcceptedDomain`: the first
/// domain of a store without a list is the default). The result is also the set the mail flow reads.
pub async fn load_all(store: &Store, config_domains: &[String]) -> ex_store::Result<Vec<AcceptedDomain>> {
    Ok(edit(store, config_domains).await?.into_inner().domains)
}

/// The stored list, seeded as [`load_all`] says, to be changed and given to [`save`].
pub async fn edit(store: &Store, config_domains: &[String]) -> ex_store::Result<Loaded<Stored>> {
    let mut stored = Stored::default();
    let raw = store.dir_meta(KEY).await?;
    if let Some(json) = &raw {
        stored = parse(json)?;
    }
    if raw.is_none() || add_configured(&mut stored, config_domains) {
        let mut json = String::new();
        store
            .update_dir_meta(KEY, |current| {
                stored = current.as_deref().map(parse).transpose()?.unwrap_or_default();
                let added = add_configured(&mut stored, config_domains);
                json = serde_json::to_string(&stored)?;
                Ok((added || current.is_none()).then(|| Some(json.clone())))
            })
            .await?;
        store.set_accepted_domains(DomainSet::new(stored.domains.clone(), json));
    } else if let Some(json) = raw {
        store.set_accepted_domains(DomainSet::new(stored.domains.clone(), json));
    }
    Ok(Loaded::read(stored))
}

/// Adds the domains of the config file the list does not have and never removed; whether there were any.
fn add_configured(stored: &mut Stored, config_domains: &[String]) -> bool {
    let mut added = false;
    for fresh in seed(config_domains) {
        let known = stored.domains.iter().any(|x| x.domain_name.eq_ignore_ascii_case(&fresh.domain_name));
        if !known && !stored.removed.iter().any(|x| x.eq_ignore_ascii_case(&fresh.domain_name)) {
            let mut a = fresh;
            a.default = stored.domains.is_empty();
            stored.domains.push(a);
            added = true;
        }
    }
    added
}

pub async fn save(store: &Store, changed: &Loaded<Stored>) -> ex_store::Result<()> {
    let shape = Shape::Record(&[("domains", Shape::Objects { id: "guid", name: Some("name"), item: &Shape::Record(&[]) })]);
    let check = |current: Option<&Stored>, merged: &mut Stored| {
        // Made the default by another administrator after this one read it.
        if let Some(current) = current
            && current.domains.iter().any(|c| c.default && !merged.domains.iter().any(|d| d.guid == c.guid))
        {
            return Err(ex_store::Error::Refused("The default accepted domain can't be removed.".into()));
        }
        // One default (`Set-AcceptedDomain -MakeDefault` takes it from the other): the writer that saves last has it.
        crate::single_default(&mut merged.domains, changed.domains.iter().find(|d| d.default).map(|d| d.guid.as_str()), |d| &d.guid, |d| &mut d.default);
        Ok(())
    };
    let stored = store.save_dir_meta_checked(KEY, changed, shape, None, check).await?;
    let json = serde_json::to_string(&stored)?;
    // The change is in force for the mail flow of this process at once.
    store.set_accepted_domains(DomainSet::new(stored.domains, json));
    Ok(())
}

/// The domains removed from the config file's list.
pub async fn removed(store: &Store) -> ex_store::Result<Vec<String>> {
    Ok(match store.dir_meta(KEY).await? {
        Some(json) => parse(&json).map(|s| s.removed).unwrap_or_default(),
        None => Vec::new(),
    })
}

/// Start of a process: seeds the store from the config file where it has no list, merges later additions of the
/// config file, and caches the set.
pub async fn prime(store: &Store, config_domains: &[String]) -> ex_store::Result<Arc<DomainSet>> {
    load_all(store, config_domains).await?;
    Ok(store.accepted_domains_cached().unwrap_or_default())
}

/// Picks up a change another process made (the command line, a second server): one row read, the set is rebuilt only
/// when the stored list differs from the cached one.
pub async fn refresh(store: &Store) -> ex_store::Result<()> {
    let Some(json) = store.dir_meta(KEY).await? else { return Ok(()) };
    if store.accepted_domains_cached().is_some_and(|s| s.revision == json) {
        return Ok(());
    }
    let stored = parse(&json)?;
    store.set_accepted_domains(DomainSet::new(stored.domains, json));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicts_ignore_star_and_case() {
        assert!(conflicts("zz1.example.test", "ZZ1.Example.TEST"));
        assert!(conflicts("*.zz1.example.test", "zz1.example.test"));
        assert!(!conflicts("sub.zz1.example.test", "zz1.example.test"));
    }

    #[test]
    fn new_follows_type() {
        assert!(AcceptedDomain::new("a", "a.test", "Authoritative").address_book_enabled);
        assert!(!AcceptedDomain::new("a", "a.test", "InternalRelay").address_book_enabled);
    }
}
