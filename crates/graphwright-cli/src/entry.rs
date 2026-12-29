//! Changes to one entry of a map. The type of the map still checks the whole
//! value, and nothing connects the entries of a map, so no rule is skipped.

use crate::{command::error, path::Key};
use graphwright::{ModelDefinition, NodeId, Result, Transaction, graph::NodeDescription};
use serde_json::Value as Json;

/// The core encodes a map as a list of pairs, since a key can have any type.
pub(crate) fn is_map(node: &NodeDescription) -> bool {
    let schema = node.schema.as_ref();
    schema.is_some_and(|schema| schema.starts_with("map<"))
}

pub(crate) fn required(key: Option<Key>, command: &str, path: &str) -> Result<Key> {
    key.ok_or_else(|| error(format!("{command} needs an entry, as in {path}[KEY]")))
}

impl Key {
    /// What the key can be in JSON. `[2026]` is a number or text, depending on
    /// the type of the map.
    fn forms(&self) -> Vec<Json> {
        let other = serde_json::from_str(&self.text).ok();
        let other = other.filter(|json: &Json| !self.quoted && !json.is_string());
        other
            .into_iter()
            .chain([Json::String(self.text.clone())])
            .collect()
    }
}

struct Entries {
    path: String,
    /// Whether keys are encoded as text, if the schema or an entry shows it.
    text_keys: Option<bool>,
    pairs: Vec<Json>,
}

impl Entries {
    fn load<M: ModelDefinition>(tx: &Transaction<M>, id: &NodeId) -> Result<Self> {
        let node = &tx.graph().description().nodes[id];
        let path = node.path.clone();
        if !is_map(node) {
            return Err(error(format!("{path} is not a map, so it has no entries")));
        }
        let pairs = match tx.get_json(id)? {
            Some(Json::Array(pairs)) => pairs,
            _ => Vec::new(),
        };
        const NUMBERS: [&str; 10] = [
            "u8@", "u16@", "u32@", "u64@", "usize@", "i8@", "i16@", "i32@", "i64@", "isize@",
        ];
        let schema = node.schema.as_deref().unwrap_or_default();
        let key = schema.strip_prefix("map<").unwrap_or_default();
        let text_keys = if key.starts_with("string@") {
            Some(true)
        } else if NUMBERS.iter().any(|number| key.starts_with(number)) {
            Some(false)
        } else {
            pairs.first().map(|pair| pair[0].is_string())
        };
        Ok(Self {
            path,
            text_keys,
            pairs,
        })
    }

    fn position(&self, key: &Key) -> Option<usize> {
        let forms = key.forms();
        self.pairs.iter().position(|pair| forms.contains(&pair[0]))
    }

    fn existing(&self, key: &Key, hint: &str) -> Result<usize> {
        self.position(key).ok_or_else(|| {
            const LISTED: usize = 10;
            let keys = self
                .pairs
                .iter()
                .take(LISTED)
                .map(|pair| pair[0].to_string());
            let mut keys = keys.collect::<Vec<_>>().join(", ");
            if self.pairs.len() > LISTED {
                keys.push_str(", …");
            }
            let has = if keys.is_empty() {
                "It is empty".into()
            } else {
                format!("It has {keys}")
            };
            error(format!(
                "{} has no entry {:?}. {has}{hint}",
                self.path, key.text
            ))
        })
    }
}

pub(crate) fn set<M: ModelDefinition>(
    tx: &mut Transaction<M>,
    id: &NodeId,
    key: &Key,
    value: &Json,
) -> Result<()> {
    let mut entries = Entries::load(tx, id)?;
    let at = entries.existing(key, ". Use add for a new one")?;
    entries.pairs[at][1] = value.clone();
    tx.set_json(id, &Json::Array(entries.pairs))
}

pub(crate) fn add<M: ModelDefinition>(
    tx: &mut Transaction<M>,
    id: &NodeId,
    key: &Key,
    value: &Json,
) -> Result<()> {
    let mut entries = Entries::load(tx, id)?;
    if entries.position(key).is_some() {
        let (path, key) = (entries.path, &key.text);
        return Err(error(format!(
            "{path} already has an entry {key:?}. Use set to change it"
        )));
    }
    let mut forms = key.forms();
    if let Some(text) = entries.text_keys
        && forms.iter().any(|form| form.is_string() == text)
    {
        forms.retain(|form| form.is_string() == text);
    }
    let mut result = Ok(());
    for form in forms {
        entries.pairs.push(Json::Array(vec![form, value.clone()]));
        result = tx.set_json(id, &Json::Array(entries.pairs.clone()));
        if result.is_ok() {
            break;
        }
        entries.pairs.pop();
    }
    result
}

pub(crate) fn remove<M: ModelDefinition>(
    tx: &mut Transaction<M>,
    id: &NodeId,
    key: &Key,
) -> Result<()> {
    let mut entries = Entries::load(tx, id)?;
    let at = entries.existing(key, "")?;
    entries.pairs.remove(at);
    tx.set_json(id, &Json::Array(entries.pairs))
}
