//! Read, change and write of a stored setting without losing what another writer (another cmdlet, the server, the
//! command line beside it) changed meanwhile. Everything here runs in one `BEGIN IMMEDIATE` transaction with no other
//! await and no second connection inside it.
//!
//! Where the caller reads first and validates before it writes, [`Loaded`] keeps what was read and the save applies only
//! the difference to what is stored now, as Exchange saves an AD object: only the changed properties are written, a
//! single value replaced, a multivalued one by removing the removed values and adding the added ones.

use std::ops::{Deref, DerefMut};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use crate::{Error, Result, Store};

/// A value as it was read, with what [`Store::save_dir_meta`] / [`Store::save_config`] need to tell the changes apart.
#[derive(Debug, Clone)]
pub struct Loaded<T> {
    base: Value,
    absent: Value,
    value: T,
}

impl<T: Serialize> Loaded<T> {
    /// `value` as read from the store; `absent` is what a missing setting means.
    pub fn new(value: T, absent: &T) -> Self {
        Self { base: to_json(&value), absent: to_json(absent), value }
    }

    /// Like [`Loaded::new`] for a value whose missing setting means `T::default()`.
    pub fn read(value: T) -> Self
    where
        T: Default,
    {
        Self::new(value, &T::default())
    }
}

impl<T: Serialize + DeserializeOwned> Loaded<T> {
    /// `current` with the changes made to this value, for a setting stored in another form than it is edited in (to be
    /// called inside [`Store::update_dir_meta`]).
    pub fn merged_with(&self, current: T, shape: Shape) -> Result<T> {
        merged(self, Some(to_json(&current)), shape)
    }
}

impl<T> Loaded<T> {
    /// The property at `pointer` (a JSON pointer into the value: `/links`, `/3/links`) was given as a whole new list
    /// (`-Param a,b`, not `@{Add=..;Remove=..}`): it replaces what is stored (`MultiValuedPropertyBase.WasCleared`).
    pub fn replaced(&mut self, pointer: &str) {
        if let Some(old) = self.base.pointer_mut(pointer) {
            *old = Value::Null;
        }
    }

    /// Sets what the value was when it was read, where the value was built before it could be wrapped.
    pub(crate) fn read_as(&mut self, base: Value) {
        self.base = base;
    }

    pub fn into_inner(self) -> T {
        self.value
    }
}

impl<T> Deref for Loaded<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for Loaded<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}

impl<T: IntoIterator> IntoIterator for Loaded<T> {
    type Item = T::Item;
    type IntoIter = T::IntoIter;
    fn into_iter(self) -> T::IntoIter {
        self.value.into_iter()
    }
}

/// How the parts of a value are merged when both writers changed it.
#[derive(Debug, Clone, Copy)]
pub enum Shape {
    /// A property: an array is multivalued (removed values are removed, added ones added), anything else is replaced.
    Value,
    /// Always replaced as a whole (an array whose order or content is one property).
    Whole,
    /// An object merged property by property; the properties not named are [`Shape::Value`].
    Record(&'static [(&'static str, Shape)]),
    /// An object whose members are objects of their own.
    Map(&'static Shape),
    /// A list of objects, told apart by the member `id`; no two may end up with the same `name`.
    Objects { id: &'static str, name: Option<&'static str>, item: &'static Shape },
}

fn to_json<T: Serialize + ?Sized>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// The value to store: `current` with the changes that lead from `base` to `new`.
pub fn merge(base: &Value, current: &Value, new: &Value, shape: Shape) -> Result<Value> {
    if new == base || current == new {
        return Ok(current.clone());
    }
    if current == base {
        return Ok(new.clone());
    }
    match shape {
        Shape::Whole => Ok(new.clone()),
        Shape::Value => match (current, new, base.as_array()) {
            (Value::Array(c), Value::Array(n), Some(b)) => {
                let mut out: Vec<Value> = c.iter().filter(|x| !b.contains(x) || n.contains(x)).cloned().collect();
                let added: Vec<Value> = n.iter().filter(|x| !b.contains(x) && !out.contains(x)).cloned().collect();
                out.extend(added);
                Ok(Value::Array(out))
            }
            _ => Ok(new.clone()),
        },
        Shape::Record(props) => members(base, current, new, |k| props.iter().find(|(n, _)| *n == k).map_or(Shape::Value, |(_, s)| *s)),
        Shape::Map(item) => {
            // Two new objects under one key are two objects of the same name (`ADObjectAlreadyExistsException`).
            if let (Some(c), Some(n)) = (current.as_object(), new.as_object()) {
                for (k, v) in n {
                    let both_new = base.get(k).is_none() && c.get(k).is_some_and(|x| x != v);
                    if both_new && v.get("guid") != c[k].get("guid") {
                        return Err(Error::Conflict(k.clone()));
                    }
                }
            }
            members(base, current, new, |_| *item)
        }
        Shape::Objects { id, name, item } => objects(base, current, new, id, name, *item),
    }
}

fn members(base: &Value, current: &Value, new: &Value, shape: impl Fn(&str) -> Shape) -> Result<Value> {
    let (Some(c), Some(n)) = (current.as_object(), new.as_object()) else { return Ok(new.clone()) };
    let empty = Map::new();
    let b = base.as_object().unwrap_or(&empty);
    let mut out = c.clone();
    for (k, v) in n {
        match (b.get(k), c.get(k)) {
            (Some(old), _) if old == v => {}
            (Some(old), Some(cur)) => {
                out.insert(k.clone(), merge(old, cur, v, shape(k))?);
            }
            // Changed here, removed there: a property is written again, an object that was deleted is gone.
            (Some(_), None) if v.is_object() => return Err(Error::NotFound),
            (None, Some(cur)) => {
                // Added by both: two multivalued values are united.
                let before = if cur.is_array() && v.is_array() { Value::Array(Vec::new()) } else { Value::Null };
                out.insert(k.clone(), merge(&before, cur, v, shape(k))?);
            }
            _ => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    for k in b.keys().filter(|k| !n.contains_key(*k)) {
        out.remove(k);
    }
    Ok(Value::Object(out))
}

fn objects(base: &Value, current: &Value, new: &Value, id: &str, name: Option<&str>, item: Shape) -> Result<Value> {
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let (base, current, new) = (list(base), list(current), list(new));
    let key = |v: &Value| match v.get(id) {
        Some(Value::String(s)) => s.to_lowercase(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    let find = |l: &[Value], k: &str| l.iter().position(|x| key(x) == k);
    let label = |v: &Value| name.and_then(|n| v.get(n)).and_then(Value::as_str).map(str::to_lowercase);

    let mut out: Vec<Value> = current.iter().filter(|x| find(&base, &key(x)).is_none() || find(&new, &key(x)).is_some()).cloned().collect();
    // The objects this writer added or renamed: their names must still be free.
    let mut named = Vec::new();
    for v in &new {
        let k = key(v);
        match (find(&base, &k).map(|i| &base[i]), find(&out, &k)) {
            (Some(old), _) if old == v => {}
            (Some(old), Some(i)) => {
                if label(old) != label(v) {
                    named.push(k);
                }
                out[i] = merge(old, &out[i], v, item)?;
            }
            (Some(_), None) => return Err(Error::NotFound),
            (None, Some(i)) if &out[i] != v => return Err(Error::Conflict(label(v).unwrap_or(k))),
            (None, Some(_)) => {}
            (None, None) => {
                // After the object it follows in this writer's list.
                let at = find(&new, &k)
                    .and_then(|i| new[..i].iter().rev().find_map(|p| find(&out, &key(p))))
                    .map_or(0, |i| i + 1);
                out.insert(at, v.clone());
                named.push(k);
            }
        }
    }
    for k in &named {
        let Some(mine) = find(&out, k).and_then(|i| label(&out[i])) else { continue };
        if out.iter().any(|x| &key(x) != k && label(x).as_deref() == Some(mine.as_str())) {
            return Err(Error::Conflict(mine));
        }
    }
    // A changed order (a rule's priority) is a change of its own: the last writer's order holds.
    let order = |l: &[Value], other: &[Value]| l.iter().map(key).filter(|k| find(other, k).is_some()).collect::<Vec<_>>();
    if order(&new, &base) != order(&base, &new) {
        let mut ranked: Vec<(usize, usize, Value)> = Vec::with_capacity(out.len());
        let mut rank = 0;
        for (i, v) in out.into_iter().enumerate() {
            rank = find(&new, &key(&v)).map_or(rank, |r| r + 1);
            ranked.push((rank, i, v));
        }
        ranked.sort_by_key(|(r, i, _)| (*r, *i));
        out = ranked.into_iter().map(|(_, _, v)| v).collect();
    }
    Ok(Value::Array(out))
}

impl Store {
    /// Changes an organization-wide setting. `change` gets the stored text and answers `None` to leave it, or the new
    /// text (`Some(None)` removes the setting). It runs with the write lock held, so it cannot wait for anything.
    pub async fn update_dir_meta(&self, key: &str, change: impl FnOnce(Option<String>) -> Result<Option<Option<String>>>) -> Result<()> {
        if key == "gen" {
            return Err(Error::Invalid("reserved key".into()));
        }
        let mut tx = self.begin_write().await?;
        let current: Option<String> = sqlx::query_scalar("SELECT value FROM dir_meta WHERE key = ?").bind(key).fetch_optional(&mut *tx).await?;
        match change(current)? {
            None => return Ok(()),
            Some(Some(v)) => {
                sqlx::query("INSERT INTO dir_meta (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value")
                    .bind(key)
                    .bind(v)
                    .execute(&mut *tx)
                    .await?;
            }
            Some(None) => {
                sqlx::query("DELETE FROM dir_meta WHERE key = ?").bind(key).execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Writes `value` where the setting is missing (a first use, by whichever process comes first) and answers what is
    /// stored.
    pub async fn seed_dir_meta(&self, key: &str, value: String) -> Result<String> {
        let mut stored = String::new();
        self.update_dir_meta(key, |current| {
            stored = current.clone().unwrap_or_else(|| value.clone());
            Ok(current.is_none().then_some(Some(value)))
        })
        .await?;
        Ok(stored)
    }

    /// [`Store::update_dir_meta`] for a per-mailbox setting.
    pub async fn update_config(&self, account_id: i64, key: &str, change: impl FnOnce(Option<Value>) -> Result<Option<Option<Value>>>) -> Result<()> {
        self.update_config_as(account_id, key, false, change).await
    }

    /// [`Store::update_config`] for a setting that must not be replaced when it cannot be read: a stored value that is no
    /// JSON is an error, not "unset".
    pub async fn update_config_strict(&self, account_id: i64, key: &str, change: impl FnOnce(Option<Value>) -> Result<Option<Option<Value>>>) -> Result<()> {
        self.update_config_as(account_id, key, true, change).await
    }

    async fn update_config_as(&self, account_id: i64, key: &str, strict: bool, change: impl FnOnce(Option<Value>) -> Result<Option<Option<Value>>>) -> Result<()> {
        let mut tx = self.begin_write().await?;
        let current: Option<String> = sqlx::query_scalar("SELECT value FROM account_config WHERE account_id = ? AND key = ?")
            .bind(account_id)
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?;
        let current = match current.map(|v| serde_json::from_str(&v)) {
            Some(Err(e)) if strict => return Err(e.into()),
            v => v.and_then(std::result::Result::ok),
        };
        let Some(new) = change(current)? else { return Ok(()) };
        crate::store::write_config_tx(&mut tx, account_id, key, new.as_ref()).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Stores the changes made to a loaded organization-wide setting and answers what is stored now. A result equal to
    /// `unset` removes the setting.
    pub async fn save_dir_meta<T: Serialize + DeserializeOwned>(&self, key: &str, loaded: &Loaded<T>, shape: Shape, unset: Option<&T>) -> Result<T> {
        self.save_dir_meta_checked(key, loaded, shape, unset, |_, _| Ok(())).await
    }

    /// [`Store::save_dir_meta`] with the rules that hold for the whole value, which the writer's own check cannot vouch
    /// for once another one changed it: `check` gets what is stored now (if anything) and the merged value, inside the
    /// transaction, and may adjust the latter or refuse.
    pub async fn save_dir_meta_checked<T: Serialize + DeserializeOwned>(
        &self,
        key: &str,
        loaded: &Loaded<T>,
        shape: Shape,
        unset: Option<&T>,
        check: impl FnOnce(Option<&T>, &mut T) -> Result<()>,
    ) -> Result<T> {
        let unset = unset.map(to_json);
        let mut stored = None;
        self.update_dir_meta(key, |current| {
            let current = current.and_then(|s| serde_json::from_str::<T>(&s).ok());
            let mut merged = merged(loaded, current.as_ref().map(to_json), shape)?;
            check(current.as_ref(), &mut merged)?;
            let text = serde_json::to_string(&merged)?;
            let remove = unset.as_ref() == Some(&to_json(&merged));
            stored = Some(merged);
            Ok(Some((!remove).then_some(text)))
        })
        .await?;
        stored.ok_or(Error::NotFound)
    }

    /// [`Store::save_dir_meta`] for a per-mailbox setting.
    pub async fn save_config<T: Serialize + DeserializeOwned>(&self, account_id: i64, key: &str, loaded: &Loaded<T>, shape: Shape, unset: Option<&T>) -> Result<()> {
        let unset = unset.map(to_json);
        self.update_config(account_id, key, |current| {
            let current = current.and_then(|v| serde_json::from_value::<T>(v).ok());
            let merged = to_json(&merged(loaded, current.as_ref().map(to_json), shape)?);
            Ok(Some((unset.as_ref() != Some(&merged)).then_some(merged)))
        })
        .await
    }
}

/// `current` (as far as it could be read) with the changes of `loaded`.
fn merged<T: Serialize + DeserializeOwned>(loaded: &Loaded<T>, current: Option<Value>, shape: Shape) -> Result<T> {
    let current = current.unwrap_or_else(|| loaded.absent.clone());
    Ok(serde_json::from_value(merge(&loaded.base, &current, &to_json(&loaded.value), shape)?)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const LIST: Shape = Shape::Objects { id: "guid", name: Some("name"), item: &Shape::Record(&[("rule", Shape::Whole)]) };

    #[test]
    fn two_writers_keep_each_others_changes() {
        let base = json!([{"guid": "a", "name": "A", "on": true, "links": [1], "rule": [1]}]);
        let theirs = json!([{"guid": "a", "name": "A", "on": false, "links": [1, 2], "rule": [2]}, {"guid": "t", "name": "T"}]);
        let ours = json!([{"guid": "a", "name": "A2", "on": true, "links": [3], "rule": [1]}, {"guid": "o", "name": "O"}]);
        let out = merge(&base, &theirs, &ours, LIST).unwrap();
        assert_eq!(out, json!([{"guid": "a", "name": "A2", "on": false, "links": [2, 3], "rule": [2]}, {"guid": "o", "name": "O"}, {"guid": "t", "name": "T"}]));
    }

    #[test]
    fn a_name_taken_or_an_object_removed_meanwhile_is_refused() {
        let base = json!([{"guid": "a", "name": "A"}]);
        let ours = json!([{"guid": "a", "name": "A"}, {"guid": "o", "name": "new"}]);
        let theirs = json!([{"guid": "a", "name": "A"}, {"guid": "t", "name": "NEW"}]);
        assert!(matches!(merge(&base, &theirs, &ours, LIST), Err(Error::Conflict(_))));
        let edited = json!([{"guid": "a", "name": "B"}]);
        assert!(matches!(merge(&base, &json!([]), &edited, LIST), Err(Error::NotFound)));
        assert_eq!(merge(&base, &edited, &json!([]), LIST).unwrap(), json!([]));
    }

    #[test]
    fn a_new_order_is_kept_with_the_objects_added_meanwhile() {
        let one = |g: &str| json!({"guid": g, "name": g});
        let base = Value::Array(vec![one("a"), one("b")]);
        let theirs = Value::Array(vec![one("a"), one("b"), one("c")]);
        let ours = Value::Array(vec![one("b"), one("a")]);
        assert_eq!(merge(&base, &theirs, &ours, LIST).unwrap(), Value::Array(vec![one("b"), one("c"), one("a")]));
    }

    #[tokio::test]
    async fn a_strict_update_does_not_replace_what_it_cannot_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        store.create_account("a@example.test", "A", None).await.unwrap();
        let id = store.account_by_address("a@example.test").await.unwrap().unwrap().id;
        store.set_config(id, "k", Some(&json!([1]))).await.unwrap();
        sqlx::query("UPDATE account_config SET value = 'not json' WHERE key = 'k'").execute(store.pool()).await.unwrap();
        assert!(store.update_config_strict(id, "k", |_| Ok(Some(Some(json!([]))))).await.is_err());
        assert!(store.get_config(id, "k").await.is_err());
    }
}
