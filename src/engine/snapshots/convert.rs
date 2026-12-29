//! Typed migrations of saved parameters, found by key within their module.

use super::artifact::{MigrationDraft, ModuleMigration, ParamRecord, ParamRecordState};
use crate::{Codec, ModuleId, NodeId, Result, Value, graph::node_id, state};
use std::fmt::Display;

/// One to four saved values which a conversion reads together.
pub trait SavedValues: Sized {
    /// `"key"` for one value, or an array with a key for each.
    type Keys<'a>;

    #[doc(hidden)]
    fn list(keys: Self::Keys<'_>) -> Vec<&str>;
    /// `None` if any of the values is missing.
    #[doc(hidden)]
    fn read(params: &[(&str, ParamRecord)]) -> Result<Option<Self>>;
}

/// A function of [`SavedValues`], which it takes as separate arguments.
pub trait Conversion<Old, New> {
    #[doc(hidden)]
    fn apply(self, old: Old) -> New;
}

macro_rules! saved_values {
    ($keys:ty, $list:expr; $($value:ident $name:ident),+) => {
        impl<$($value: Value),+> SavedValues for ($($value,)+) {
            type Keys<'a> = $keys;

            fn list(keys: Self::Keys<'_>) -> Vec<&str> {
                $list(keys)
            }

            fn read(params: &[(&str, ParamRecord)]) -> Result<Option<Self>> {
                let [$($name),+] = params else {
                    unreachable!("a record for each key");
                };
                // Check every schema, also when another value is missing.
                let ($($name,)+) = ($(read::<$value>($name)?,)+);
                Ok((|| Some(($($name?,)+)))())
            }
        }

        impl<$($value,)+ New, F> Conversion<($($value,)+), New> for F
        where
            F: FnOnce($($value),+) -> New,
        {
            fn apply(self, ($($name,)+): ($($value,)+)) -> New {
                self($($name),+)
            }
        }
    };
}

saved_values!(&'a str, |key| vec![key]; A a);
saved_values!([&'a str; 2], Vec::from; A a, B b);
saved_values!([&'a str; 3], Vec::from; A a, B b, C c);
saved_values!([&'a str; 4], Vec::from; A a, B b, C c, D d);

fn codec<T: Value>(key: &str) -> Result<Codec<T>> {
    T::codec().ok_or_else(|| {
        let kind = std::any::type_name::<T>();
        state(format!("{kind}, the type of {key}, has no schema"))
    })
}

fn read<T: Value>((key, record): &(&str, ParamRecord)) -> Result<Option<T>> {
    let codec = codec::<T>(key)?;
    let (saved, expected) = (&record.schema, codec.schema());
    if saved != expected {
        return Err(state(format!(
            "{key} is saved as {saved}, but the migration reads {expected}"
        )));
    }
    let ParamRecordState::Present(value) = &record.state else {
        return Ok(None);
    };
    let value = codec.decode(value);
    value
        .map(Some)
        .map_err(|error| state(format!("cannot read the saved {key}: {error}")))
}

fn convert<Old: SavedValues, New: Value, E: Display>(
    draft: &mut MigrationDraft,
    module: &ModuleId,
    from: Old::Keys<'_>,
    to: &str,
    convert: impl FnOnce(Old) -> std::result::Result<New, E>,
) -> Result<()> {
    let keys = Old::list(from);
    let sources: Vec<_> = keys.iter().map(|key| node_id(module, key)).collect();
    let find = |(key, id)| match draft.param(id) {
        Some(record) => Ok((key, record.clone())),
        None => Err(state(format!(
            "no saved param has the key {key:?} in {module}, only {:?}",
            draft.keys(module)
        ))),
    };
    let records = keys.into_iter().zip(&sources).map(find);
    let old = Old::read(&records.collect::<Result<Vec<_>>>()?)?;
    let codec = codec::<New>(to)?;
    let failed = |error: &dyn Display| state(format!("cannot convert to {to}: {error}"));
    let value = match old {
        None => ParamRecordState::Missing,
        Some(old) => {
            let new = convert(old).map_err(|error| failed(&error))?;
            let value = codec.encode(&new).map_err(|error| failed(&error))?;
            // Enforce the invariants which restoring the value checks.
            codec.decode(&value).map_err(|error| failed(&error))?;
            ParamRecordState::Present(value)
        }
    };
    let record = ParamRecord {
        id: node_id(module, to),
        schema: codec.schema().into(),
        state: value,
    };
    if sources == [record.id.clone()] {
        draft.replace(record)
    } else {
        draft.transform_params(&sources, vec![record])
    }
}

macro_rules! keyed_params {
    ($type:ty, $scope:literal, |$self:ident| $draft:expr, $module:expr) => {
        #[doc = concat!("Migrate the parameters ", $scope, " by their keys. A key is the\nparameter's name unless the model gives another, as in `rate @ \"interest\"`.")]
        impl $type {
            /// The identity of a parameter, which it has whether or not it
            /// still exists.
            pub fn param_id(&self, key: &str) -> NodeId {
                let $self = self;
                node_id(&$module, key)
            }

            /// Replace one to four saved values with a new one. The result is
            /// missing if any of them is, so nobody's answer is made up.
            ///
            /// Annotate the types the values had in the older version. Keep a
            /// copy of a type which has changed since, so that the migration
            /// keeps its meaning.
            /// [`MigrationRegistry`](crate::persistence::MigrationRegistry) has an
            /// example.
            pub fn convert<Old: SavedValues, New: Value>(
                &mut self,
                from: Old::Keys<'_>,
                to: &str,
                function: impl Conversion<Old, New>,
            ) -> Result<()> {
                let $self = self;
                let module = $module.clone();
                convert($draft, &module, from, to, |old| {
                    Ok::<_, std::convert::Infallible>(function.apply(old))
                })
            }

            /// Like [`convert`](Self::convert), for saved values which might
            /// not have a valid counterpart. An error refuses the upgrade.
            pub fn try_convert<Old: SavedValues, New: Value, E: Display>(
                &mut self,
                from: Old::Keys<'_>,
                to: &str,
                function: impl Conversion<Old, std::result::Result<New, E>>,
            ) -> Result<()> {
                let $self = self;
                let module = $module.clone();
                convert($draft, &module, from, to, |old| function.apply(old))
            }

            /// Keep a value under another key. A param which only gets a new name
            /// can keep its key instead, and needs no migration.
            pub fn rename(&mut self, from: &str, to: &str) -> Result<()> {
                let (from, to) = (self.param_id(from), self.param_id(to));
                self.move_param(&from, to)
            }

            /// Confirm that a new parameter's default is right for saved
            /// models. The upgraded model records that nobody chose it.
            pub fn accept_default(&mut self, key: &str) -> Result<()> {
                self.initialize_default(self.param_id(key))
            }

            /// Leave a new parameter for someone to answer. Results which
            /// need it are unavailable until then.
            pub fn leave_missing<T: Value>(&mut self, key: &str) -> Result<()> {
                self.add(ParamRecord {
                    id: self.param_id(key),
                    schema: codec::<T>(key)?.schema().into(),
                    state: ParamRecordState::Missing,
                })
            }
        }
    };
}

keyed_params!(
    MigrationDraft,
    "of the root module",
    |draft| draft,
    draft.root
);
keyed_params!(
    ModuleMigration<'_>,
    "of this module",
    |local| local.draft,
    local.id
);
