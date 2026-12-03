//! Heterogeneous values, persistent schemas, and type-specific comparison.

use crate::{Result, query};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value as Json;
use std::{
    any::{Any, TypeId, type_name},
    collections::HashMap,
    sync::Arc,
};

/// Opt in for a type whose observable computational contents stay immutable
/// after publication. Thread safety alone does not satisfy this contract.
pub trait Value: Any + Send + Sync {}

macro_rules! values {
    ($($ty:ty),+ $(,)?) => {$(impl Value for $ty {})+};
}

values!(
    (),
    bool,
    char,
    String,
    &'static str,
    Json,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    f32,
    f64,
);

impl<T: Value> Value for Vec<T> {}
impl<T: Value> Value for Option<T> {}
impl<T: Value, E: Value> Value for std::result::Result<T, E> {}
impl<T: Value> Value for Box<T> {}
impl<T: Value> Value for Arc<T> {}
impl<T: Value> Value for Arc<[T]> {}
impl<T: Value, const N: usize> Value for [T; N] {}
impl<K: Value, V: Value> Value for std::collections::BTreeMap<K, V> {}
impl<T: Value> Value for std::collections::BTreeSet<T> {}
impl<A: Value, B: Value> Value for (A, B) {}
impl<A: Value, B: Value, C: Value> Value for (A, B, C) {}

pub(crate) type Erased = Arc<dyn Any + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub absolute: f64,
    pub relative: f64,
    pub equal_nan: bool,
}

impl Policy {
    pub const EXACT: Self = Self {
        absolute: 0.0,
        relative: 0.0,
        equal_nan: true,
    };

    pub const fn tolerance(absolute: f64, relative: f64) -> Self {
        Self {
            absolute,
            relative,
            equal_nan: true,
        }
    }

    pub(crate) fn valid(self) -> bool {
        self.absolute.is_finite()
            && self.absolute >= 0.0
            && self.relative.is_finite()
            && self.relative >= 0.0
    }

    pub fn compare_f64(self, baseline: f64, candidate: f64) -> ValueComparison {
        if baseline == candidate || (self.equal_nan && baseline.is_nan() && candidate.is_nan()) {
            return ValueComparison::Equal;
        }
        let delta = (baseline - candidate).abs();
        if baseline.is_finite() && candidate.is_finite() {
            let scale = baseline.abs().max(candidate.abs());
            let relative = if delta.is_finite() {
                delta / scale
            } else {
                (baseline / scale - candidate / scale).abs()
            };
            if delta <= self.absolute || (self.relative > 0.0 && relative <= self.relative) {
                return ValueComparison::WithinTolerance(
                    serde_json::json!({ "absolute_delta": delta }),
                );
            }
        }
        ValueComparison::Different(serde_json::json!({ "absolute_delta": delta }))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ValueComparison {
    Equal,
    WithinTolerance(Json),
    Different(Json),
}

type Encode = dyn Fn(&Erased) -> Result<Json> + Send + Sync;
type Decode = dyn Fn(&Json) -> Result<Erased> + Send + Sync;
pub(crate) type Compare = dyn Fn(&Erased, &Erased, Policy) -> Result<ValueComparison> + Send + Sync;

#[derive(Clone)]
pub(crate) struct Codec {
    pub schema: String,
    encode: Arc<Encode>,
    decode: Arc<Decode>,
}

impl Codec {
    pub fn encode(&self, value: &Erased) -> Result<Json> {
        (self.encode)(value)
    }

    pub fn decode(&self, value: &Json) -> Result<Erased> {
        (self.decode)(value)
    }
}

pub(crate) fn downcast<T: Value>(value: &Erased) -> Result<&T> {
    value
        .downcast_ref()
        .ok_or_else(|| query(format!("expected {}", type_name::<T>())))
}

pub(crate) fn serde_compare(a: &Json, b: &Json, policy: Policy) -> ValueComparison {
    if a == b {
        return ValueComparison::Equal;
    }
    match (a, b) {
        (Json::Number(a), Json::Number(b)) if a.is_f64() && b.is_f64() => {
            policy.compare_f64(a.as_f64().unwrap(), b.as_f64().unwrap())
        }
        (Json::Array(a), Json::Array(b)) if a.len() == b.len() => compare_children(
            a.iter()
                .zip(b)
                .enumerate()
                .map(|(i, (a, b))| (i.to_string(), a, b)),
            policy,
        ),
        (Json::Object(a), Json::Object(b)) if a.keys().eq(b.keys()) => compare_children(
            a.iter().map(|(key, value)| (key.clone(), value, &b[key])),
            policy,
        ),
        _ => ValueComparison::Different(serde_json::json!({ "baseline": a, "candidate": b })),
    }
}

fn compare_children<'a>(
    children: impl Iterator<Item = (String, &'a Json, &'a Json)>,
    policy: Policy,
) -> ValueComparison {
    let mut details = serde_json::Map::new();
    let mut material = false;
    for (name, a, b) in children {
        match serde_compare(a, b, policy) {
            ValueComparison::Equal => {}
            ValueComparison::WithinTolerance(diff) => {
                details.insert(name, diff);
            }
            ValueComparison::Different(diff) => {
                material = true;
                details.insert(name, diff);
            }
        }
    }
    if material {
        ValueComparison::Different(details.into())
    } else if details.is_empty() {
        ValueComparison::Equal
    } else {
        ValueComparison::WithinTolerance(details.into())
    }
}

pub(crate) struct Registry {
    pub codecs: HashMap<TypeId, Codec>,
    pub comparators: HashMap<TypeId, Arc<Compare>>,
}

impl Default for Registry {
    fn default() -> Self {
        let mut registry = Self {
            codecs: HashMap::new(),
            comparators: HashMap::new(),
        };
        macro_rules! ordinary {
            ($($ty:ty => $schema:literal),+ $(,)?) => {$(
                registry.register::<$ty>($schema);
            )+};
        }
        ordinary! {
            () => "unit@1", bool => "bool@1", String => "string@1", char => "char@1",
            Json => "json@1",
            u8 => "u8@1", u16 => "u16@1", u32 => "u32@1", u64 => "u64@1", usize => "usize@1",
            i8 => "i8@1", i16 => "i16@1", i32 => "i32@1", i64 => "i64@1", isize => "isize@1",
        }
        macro_rules! wide_integer {
            ($ty:ty, $schema:literal) => {
                registry.insert::<$ty>(
                    $schema,
                    |value| Ok(Json::String(value.to_string())),
                    |json| {
                        json.as_str()
                            .and_then(|value| value.parse().ok())
                            .ok_or_else(|| query("invalid wide integer encoding"))
                    },
                    |a, b, _| {
                        serde_compare(
                            &Json::String(a.to_string()),
                            &Json::String(b.to_string()),
                            Policy::EXACT,
                        )
                    },
                );
            };
        }
        wide_integer!(i128, "i128@1");
        wide_integer!(u128, "u128@1");
        macro_rules! float {
            ($ty:ty, $bits:ty, $schema:literal) => {
                registry.insert::<$ty>(
                    $schema,
                    |value| {
                        if value.is_finite() {
                            Ok(serde_json::to_value(value)?)
                        } else {
                            Ok(Json::String(format!("{:x}", value.to_bits())))
                        }
                    },
                    |json| match json {
                        Json::String(bits) => <$bits>::from_str_radix(bits, 16)
                            .map(<$ty>::from_bits)
                            .map_err(|error| {
                                query(format!("invalid floating-point encoding: {error}"))
                            }),
                        _ => Ok(serde_json::from_value(json.clone())?),
                    },
                    |a, b, policy| policy.compare_f64(f64::from(*a), f64::from(*b)),
                );
            };
        }
        float!(f32, u32, "f32@1");
        float!(f64, u64, "f64@1");
        registry
    }
}

impl Registry {
    pub fn register<T: Value + Serialize + DeserializeOwned>(&mut self, schema: &str) {
        self.codecs.insert(
            TypeId::of::<T>(),
            Codec {
                schema: schema.into(),
                encode: Arc::new(|value| Ok(serde_json::to_value(downcast::<T>(value)?)?)),
                decode: Arc::new(|value| Ok(Arc::new(serde_json::from_value::<T>(value.clone())?))),
            },
        );
        self.comparators
            .entry(TypeId::of::<T>())
            .or_insert_with(|| {
                Arc::new(|a, b, policy| {
                    Ok(serde_compare(
                        &serde_json::to_value(downcast::<T>(a)?)?,
                        &serde_json::to_value(downcast::<T>(b)?)?,
                        policy,
                    ))
                })
            });
    }

    pub fn insert<T: Value>(
        &mut self,
        schema: &str,
        encode: impl Fn(&T) -> Result<Json> + Send + Sync + 'static,
        decode: impl Fn(&Json) -> Result<T> + Send + Sync + 'static,
        compare: impl Fn(&T, &T, Policy) -> ValueComparison + Send + Sync + 'static,
    ) {
        self.codecs.insert(
            TypeId::of::<T>(),
            Codec {
                schema: schema.into(),
                encode: Arc::new(move |value| encode(downcast::<T>(value)?)),
                decode: Arc::new(move |json| Ok(Arc::new(decode(json)?))),
            },
        );
        self.register_comparator(compare);
    }

    pub fn register_comparator<T: Value>(
        &mut self,
        compare: impl Fn(&T, &T, Policy) -> ValueComparison + Send + Sync + 'static,
    ) {
        self.comparators.insert(
            TypeId::of::<T>(),
            Arc::new(move |a, b, policy| Ok(compare(downcast(a)?, downcast(b)?, policy))),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Policy, ValueComparison};

    #[test]
    fn floating_comparison_handles_exact_boundaries_and_nonfinite_values() {
        let tolerance = Policy::tolerance(0.25, 0.0);
        assert!(matches!(
            tolerance.compare_f64(1.0, 1.25),
            ValueComparison::WithinTolerance(_)
        ));
        assert!(matches!(
            tolerance.compare_f64(1.0, 1.250_000_000_1),
            ValueComparison::Different(_)
        ));
        assert_eq!(Policy::EXACT.compare_f64(-0.0, 0.0), ValueComparison::Equal);
        assert_eq!(
            Policy::EXACT.compare_f64(f64::NAN, f64::NAN),
            ValueComparison::Equal
        );
        assert_eq!(
            Policy::EXACT.compare_f64(f64::INFINITY, f64::INFINITY),
            ValueComparison::Equal
        );
        assert!(matches!(
            tolerance.compare_f64(f64::INFINITY, f64::MAX),
            ValueComparison::Different(_)
        ));
        assert!(matches!(
            Policy::EXACT.compare_f64(1.0, f64::from_bits(1.0_f64.to_bits() + 1)),
            ValueComparison::Different(_)
        ));
        assert!(matches!(
            Policy::tolerance(0.0, 1.9).compare_f64(-f64::MAX, f64::MAX),
            ValueComparison::Different(_)
        ));
    }
}
