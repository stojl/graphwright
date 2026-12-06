//! Heterogeneous values, persistent schemas, and type-specific comparison.

use crate::{Result, query};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value as Json;
use std::{
    any::{Any, TypeId, type_name},
    collections::HashMap,
    sync::{Arc, LazyLock},
};

/// Opt in for a type whose observable computational contents stay immutable
/// after publication. Thread safety alone does not satisfy this contract.
pub trait Value: Any + Send + Sync {}

/// Opt in to registration of an immutable value under a stable persisted
/// schema. Serde decoding must enforce the value's domain invariants.
pub trait PersistedValue: Value + Serialize + DeserializeOwned + Sized {
    const SCHEMA: &'static str;

    fn register(builder: &mut crate::GraphBuilder) -> Result<()> {
        builder.register::<Self>(Self::SCHEMA)
    }
}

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

/// The outcome of a domain or primitive comparison used for reporting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ValueComparison {
    Equal,
    WithinTolerance(Json),
    Different(Json),
}

type Encode = dyn Fn(&Erased) -> Result<Json> + Send + Sync;
type Decode = dyn Fn(&Json) -> Result<Erased> + Send + Sync;
pub(crate) type Compare = dyn Fn(&Erased, &Erased) -> Result<ValueComparison> + Send + Sync;
type EstimateHeap = dyn Fn(&Erased) -> usize + Send + Sync;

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

#[derive(Clone)]
pub(crate) struct Registry {
    pub schemas: HashMap<TypeId, String>,
    pub codecs: HashMap<TypeId, Codec>,
    pub comparators: HashMap<TypeId, Arc<Compare>>,
    heap_estimators: HashMap<TypeId, Arc<EstimateHeap>>,
}

static BUILTINS: LazyLock<Registry> = LazyLock::new(Registry::primitives);

impl Default for Registry {
    fn default() -> Self {
        BUILTINS.clone()
    }
}

impl Registry {
    fn primitives() -> Self {
        let mut registry = Self {
            schemas: HashMap::new(),
            codecs: HashMap::new(),
            comparators: HashMap::new(),
            heap_estimators: HashMap::new(),
        };
        macro_rules! ordinary {
            ($($ty:ty => $schema:literal),+ $(,)?) => {$(
                registry.register::<$ty>($schema);
                registry.register_primitive_comparison::<$ty>(PartialEq::eq);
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
                );
                registry.register_primitive_comparison::<$ty>(PartialEq::eq);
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
                );
                registry.register_primitive_comparison::<$ty>(|a, b| {
                    a == b || (a.is_nan() && b.is_nan())
                });
            };
        }
        float!(f32, u32, "f32@1");
        float!(f64, u64, "f64@1");
        registry.register_size_estimator::<String>(String::capacity);
        registry
    }

    fn register_primitive_comparison<T: Value>(&mut self, equal: fn(&T, &T) -> bool) {
        let key = TypeId::of::<T>();
        let codec = self.codecs[&key].clone();
        self.comparators.insert(
            key,
            Arc::new(move |a, b| {
                if equal(downcast(a)?, downcast(b)?) {
                    return Ok(ValueComparison::Equal);
                }
                Ok(ValueComparison::Different(serde_json::json!({
                    "baseline": codec.encode(a)?,
                    "candidate": codec.encode(b)?,
                })))
            }),
        );
    }

    pub fn register<T: Value + Serialize + DeserializeOwned>(&mut self, schema: &str) {
        self.insert::<T>(
            schema,
            |value| Ok(crate::persistence::checked_json::encode(value)?),
            |value| Ok(serde_json::from_value(value.clone())?),
        );
    }

    pub fn insert<T: Value>(
        &mut self,
        schema: &str,
        encode: impl Fn(&T) -> Result<Json> + Send + Sync + 'static,
        decode: impl Fn(&Json) -> Result<T> + Send + Sync + 'static,
    ) {
        self.schemas.insert(TypeId::of::<T>(), schema.into());
        self.codecs.insert(
            TypeId::of::<T>(),
            Codec {
                schema: schema.into(),
                encode: Arc::new(move |value| encode(downcast::<T>(value)?)),
                decode: Arc::new(move |json| Ok(Arc::new(decode(json)?))),
            },
        );
    }

    pub fn register_comparator<T: Value>(
        &mut self,
        compare: impl Fn(&T, &T) -> ValueComparison + Send + Sync + 'static,
    ) {
        self.comparators.insert(
            TypeId::of::<T>(),
            Arc::new(move |a, b| Ok(compare(downcast(a)?, downcast(b)?))),
        );
    }

    pub fn register_size_estimator<T: Value>(
        &mut self,
        estimate: impl Fn(&T) -> usize + Send + Sync + 'static,
    ) {
        self.heap_estimators.insert(
            TypeId::of::<T>(),
            Arc::new(move |value| {
                estimate(
                    value
                        .downcast_ref::<T>()
                        .expect("estimator type is registered"),
                )
            }),
        );
    }

    pub fn estimated_value_bytes(&self, value: &Erased) -> usize {
        let inline = std::mem::size_of_val(value.as_ref());
        let heap = self
            .heap_estimators
            .get(&value.as_ref().type_id())
            .map_or(0, |estimate| estimate(value));
        inline.saturating_add(heap)
    }

    pub(crate) fn builtin_comparison(schema: &str) -> Option<(&'static Codec, &'static Compare)> {
        let (ty, codec) = BUILTINS
            .codecs
            .iter()
            .find(|(_, codec)| codec.schema == schema)?;
        Some((codec, BUILTINS.comparators.get(ty)?.as_ref()))
    }
}
