//! Named properties: the definitions from MS-OXPROPS ([`crate::named_defs`]) and the per-mailbox
//! id map ([`NamedMap`], backed by `ex_store`'s `named_property_*` calls).
//!
//! A property is "named" when its id is in 0x8000..=0xFFFE; what the id means is private to the mailbox. All
//! protocol logic therefore refers to named properties by [`NamedDef`] and resolves the id through the map.
//!
//! Exchange registers a name on first use (`NamedPropertyMap.GetNumberFromName` with `create`); a mailbox that
//! never used a named property has no entry for it. The map is shared (`Arc`) by the session and its request
//! snapshots, and updates in place so an id created by one ROP is visible to the ROPs that follow it and to
//! server-side writes in the same request.

use crate::named_defs;
use crate::props::PropTag;
use ex_store::{NamedPropKey, Store};
use std::collections::HashMap;
use std::sync::{LazyLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use uuid::Uuid;

pub use crate::named_defs::set;
/// Alias used by the generated definitions.
pub type Set = Uuid;

/// A well-known named property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamedDef {
    pub canonical: &'static str,
    pub set: Uuid,
    pub lid: Option<u32>,
    pub name: Option<&'static str>,
    /// Data type of the property (multi-value flag included).
    pub ptype: u16,
}

impl NamedDef {
    pub const fn lid(canonical: &'static str, set: Uuid, lid: u32, ptype: u16) -> Self {
        Self { canonical, set, lid: Some(lid), name: None, ptype }
    }

    pub const fn name(canonical: &'static str, set: Uuid, name: &'static str, ptype: u16) -> Self {
        Self { canonical, set, lid: None, name: Some(name), ptype }
    }

    pub fn key(&self) -> NamedPropKey {
        match (self.lid, self.name) {
            (Some(lid), _) => NamedPropKey::Lid { guid: self.set, lid },
            (None, name) => NamedPropKey::Name { guid: self.set, name: name.unwrap_or_default().to_owned() },
        }
    }
}

/// Definitions by key, for `GetNamesFromPropertyIds`-style reverse lookups.
type DefKey = (Uuid, Option<u32>, Option<String>);
static BY_KEY: LazyLock<HashMap<DefKey, &'static NamedDef>> = LazyLock::new(|| {
    named_defs::ALL.iter().map(|d| ((d.set, d.lid, d.name.map(str::to_owned)), d)).collect()
});

/// The well-known definition for a name, if any.
pub fn definition(key: &NamedPropKey) -> Option<&'static NamedDef> {
    let k = match key {
        NamedPropKey::Lid { guid, lid } => (*guid, Some(*lid), None),
        NamedPropKey::Name { guid, name } => (*guid, None, Some(name.clone())),
    };
    BY_KEY.get(&k).copied()
}

/// The id map of one mailbox, shared by the session and its request snapshots.
#[derive(Debug, Default)]
pub struct NamedMap {
    inner: RwLock<Inner>,
    /// The kinds of PIM item whose names are registered in the mailbox (`pim::ensure_names`).
    pim_ready: std::sync::Mutex<std::collections::HashSet<&'static str>>,
}

#[derive(Debug, Default)]
struct Inner {
    by_id: HashMap<u16, NamedPropKey>,
    by_key: HashMap<NamedPropKey, u16>,
    /// Ids whose key is a well-known definition.
    defs: HashMap<u16, &'static NamedDef>,
    loaded: bool,
}

impl NamedMap {
    fn read(&self) -> RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, Inner> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_loaded(&self) -> bool {
        self.read().loaded
    }

    /// Loads the named property map of the mailbox (once; Exchange caches it per mailbox).
    pub async fn load(&self, store: &Store, account_id: i64) {
        if self.is_loaded() {
            return;
        }
        match store.named_properties(account_id).await {
            Ok(all) => {
                let mut inner = self.write();
                for (id, key) in all {
                    insert(&mut inner, id, key);
                }
                inner.loaded = true;
            }
            Err(e) => tracing::error!(error = %e, "named property map unavailable"),
        }
    }

    /// The id of a name, if the mailbox registered it.
    pub fn id_of_key(&self, key: &NamedPropKey) -> Option<u16> {
        self.read().by_key.get(&normalise(key)).copied()
    }

    /// The property id of a well-known property in this mailbox.
    pub fn id_of(&self, def: &NamedDef) -> Option<u16> {
        self.id_of_key(&def.key())
    }

    /// The full tag (id and the definition's type) of a well-known property.
    pub fn tag_of(&self, def: &NamedDef) -> Option<PropTag> {
        self.id_of(def).map(|id| PropTag::new(id, def.ptype))
    }

    /// The well-known definition behind a property id, if the id is a named property we know.
    pub fn def_of(&self, id: u16) -> Option<&'static NamedDef> {
        self.read().defs.get(&id).copied()
    }

    pub fn key_of(&self, id: u16) -> Option<NamedPropKey> {
        self.read().by_id.get(&id).cloned()
    }

    /// Resolves names to ids, creating missing ones when `create` is set (RopGetPropertyIdsFromNames).
    ///
    pub async fn ids_for(&self, store: &Store, account_id: i64, keys: &[NamedPropKey], create: bool) -> Vec<Option<u16>> {
        self.load(store, account_id).await;
        let missing: Vec<NamedPropKey> =
            keys.iter().filter(|k| !self.read().by_key.contains_key(&normalise(k))).cloned().collect();
        if create && !missing.is_empty()
            && let Ok(ids) = store.named_property_ids(account_id, &missing, true).await
        {
            let mut inner = self.write();
            for (k, id) in missing.into_iter().zip(ids) {
                if let Some(id) = id {
                    insert(&mut inner, id, k);
                }
            }
        }
        let inner = self.read();
        keys.iter().map(|k| inner.by_key.get(&normalise(k)).copied()).collect()
    }

    /// A map that knows every well-known definition under a made-up id: what a PIM projection is run against to find
    /// out which names an item needs (the ids mean nothing outside that run).
    pub fn every_definition() -> &'static NamedMap {
        static ALL: std::sync::LazyLock<NamedMap> = std::sync::LazyLock::new(|| {
            let m = NamedMap::default();
            {
                let mut inner = m.write();
                for (i, d) in named_defs::ALL.iter().enumerate() {
                    insert(&mut inner, 0x8000 + i as u16, d.key());
                }
                inner.loaded = true;
            }
            m
        });
        &ALL
    }

    pub fn pim_ready(&self, kind: &'static str) -> bool {
        self.pim_ready.lock().unwrap_or_else(|e| e.into_inner()).contains(kind)
    }

    pub fn set_pim_ready(&self, kind: &'static str) {
        self.pim_ready.lock().unwrap_or_else(|e| e.into_inner()).insert(kind);
    }

    /// Every named property known to the mailbox, by id.
    pub fn all(&self) -> Vec<(u16, NamedPropKey)> {
        let inner = self.read();
        let mut v: Vec<_> = inner.by_id.iter().map(|(i, k)| (*i, k.clone())).collect();
        v.sort_by_key(|(i, _)| *i);
        v
    }
}

fn insert(inner: &mut Inner, id: u16, key: NamedPropKey) {
    if let Some(d) = definition(&key) {
        inner.defs.insert(id, d);
    }
    inner.by_key.insert(normalise(&key), id);
    inner.by_id.insert(id, key);
}

/// The key a name is stored and looked up under.
fn normalise(k: &NamedPropKey) -> NamedPropKey {
    k.clone()
}

/// Is `id` in the named property range?
pub fn is_named_id(id: u16) -> bool {
    (0x8000..=0xFFFE).contains(&id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_names_are_case_sensitive() {
        let guid = Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
        let m = NamedMap::default();
        {
            let mut inner = m.write();
            insert(&mut inner, 0x8001, NamedPropKey::Name { guid, name: "Keywords".into() });
            insert(&mut inner, 0x8002, NamedPropKey::Name { guid, name: "keywords".into() });
        }
        assert_eq!(m.id_of_key(&NamedPropKey::Name { guid, name: "Keywords".into() }), Some(0x8001));
        assert_eq!(m.id_of_key(&NamedPropKey::Name { guid, name: "keywords".into() }), Some(0x8002));
    }

    #[test]
    fn well_known_string_names_are_bare_names() {
        for d in named_defs::ALL {
            if let Some(name) = d.name {
                assert!(!name.contains(' ') && !name.contains("MS-OXPROPS"), "{}: {name:?}", d.canonical);
            }
        }
        let last_author = NamedPropKey::Name { guid: named_defs::NAME_LAST_AUTHOR.set, name: "LastAuthor".into() };
        assert_eq!(definition(&last_author).map(|d| d.canonical), Some("PidNameLastAuthor"));
    }
}
