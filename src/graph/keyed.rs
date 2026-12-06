use super::{CollectionKey, check_names};
use crate::{Error, Result, query};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;

/// One configured member. The key stays stable when its name or payload changes.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyedEntry<T> {
    key: String,
    name: String,
    value: T,
}

impl<T> KeyedEntry<T> {
    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn value(&self) -> &T {
        &self.value
    }

    pub fn into_value(self) -> T {
        self.value
    }

    pub fn collection_key(&self) -> CollectionKey {
        CollectionKey::named(&self.key, &self.name)
    }
}

/// Ordered configuration entries with unique stable keys. Preserve keys across
/// edits and branches. Explicit insertion must respect the model lineage's
/// retired identities, which the engine checks when reconfiguring a scenario.
#[derive(Clone, Debug, Serialize)]
#[serde(transparent)]
pub struct KeyedList<T>(Vec<KeyedEntry<T>>);

impl<T> Default for KeyedList<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> KeyedList<T> {
    /// Build a list from keyed, named payloads in the given order.
    pub fn try_from_entries<K: Into<String>, N: Into<String>>(
        entries: impl IntoIterator<Item = (K, N, T)>,
    ) -> Result<Self> {
        Self::checked(
            entries
                .into_iter()
                .map(|(key, name, value)| KeyedEntry {
                    key: key.into(),
                    name: name.into(),
                    value,
                })
                .collect(),
        )
    }

    fn checked(entries: Vec<KeyedEntry<T>>) -> Result<Self> {
        let mut keys = BTreeSet::new();
        for entry in &entries {
            check_names(entry.key(), entry.name())?;
            if !keys.insert(entry.key()) {
                return Err(duplicate(entry.key()));
            }
        }
        Ok(Self(entries))
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = &KeyedEntry<T>> + DoubleEndedIterator {
        self.0.iter()
    }

    pub fn insert(
        &mut self,
        key: impl Into<String>,
        name: impl Into<String>,
        value: T,
    ) -> Result<()> {
        let (key, name) = (key.into(), name.into());
        check_names(&key, &name)?;
        if self.position(&key).is_ok() {
            return Err(duplicate(&key));
        }
        self.0.push(KeyedEntry { key, name, value });
        Ok(())
    }

    /// Allocate a key for a new logical entity. Independent writers must
    /// coordinate lineage-wide changes before combining their work.
    pub fn add(&mut self, name: impl Into<String>, value: T) -> Result<String> {
        self.add_named(|_| name.into(), value)
    }

    /// Allocate a key and use it to choose the display name for the new entry.
    pub fn add_named(&mut self, name: impl FnOnce(&str) -> String, value: T) -> Result<String> {
        let key = uuid::Uuid::new_v4().simple().to_string();
        self.insert(key.clone(), name(&key), value)?;
        Ok(key)
    }

    pub fn get(&self, key: &str) -> Result<&T> {
        Ok(&self.0[self.position(key)?].value)
    }

    pub fn get_mut(&mut self, key: &str) -> Result<&mut T> {
        let index = self.position(key)?;
        Ok(&mut self.0[index].value)
    }

    pub fn remove(&mut self, key: &str) -> Result<T> {
        let index = self.position(key)?;
        Ok(self.0.remove(index).value)
    }

    pub fn move_by(&mut self, key: &str, offset: isize) -> Result<()> {
        let index = self.position(key)?;
        let destination = index
            .checked_add_signed(offset)
            .filter(|&index| index < self.0.len())
            .ok_or_else(|| query(format!("cannot move collection member {key:?} by {offset}")))?;
        let entry = self.0.remove(index);
        self.0.insert(destination, entry);
        Ok(())
    }

    pub fn rename(&mut self, key: &str, name: impl Into<String>) -> Result<()> {
        let index = self.position(key)?;
        let name = name.into();
        check_names(key, &name)?;
        self.0[index].name = name;
        Ok(())
    }

    fn position(&self, key: &str) -> Result<usize> {
        self.0
            .iter()
            .position(|entry| entry.key() == key)
            .ok_or_else(|| query(format!("unknown configured member {key:?}")))
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for KeyedList<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        Self::checked(Vec::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl<T> IntoIterator for KeyedList<T> {
    type Item = KeyedEntry<T>;
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

fn duplicate(key: &str) -> Error {
    query(format!("duplicate configured member key {key:?}"))
}
