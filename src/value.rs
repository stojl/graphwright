//! Heterogeneous values, persistent schemas, and type-specific comparison.

use crate::{Result, query};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value as Json;
use std::{
    any::{Any, TypeId, type_name},
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock},
};

/// Opt in for a type whose observable computational contents stay immutable
/// after publication. Thread safety alone does not satisfy this contract.
///
/// Derive it with `#[derive(graphwright::Value)]`. Add
/// `#[graph(schema = "my-value@1")]` to a Serde type to make it persistent. Every
/// graph that declares the type then has its codec. Serde decoding must enforce
/// the value's domain invariants.
pub trait Value: Any + Send + Sync {
    /// Contribute the type's persistence codec to a graph that declares it.
    #[doc(hidden)]
    fn describe(_types: &mut Registry) -> Result<()>
    where
        Self: Sized,
    {
        Ok(())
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

// These containers are persistent whenever their contents are.
impl<T: Value> Value for Vec<T> {
    fn describe(types: &mut Registry) -> Result<()> {
        types.compose::<Self, T>(
            "vec",
            |values, codec| values.iter().map(|value| codec.encode_ref(value)).collect(),
            |json, codec| {
                json.as_array()
                    .ok_or_else(|| query("expected an encoded list"))?
                    .iter()
                    .map(|value| codec.decode_owned(value))
                    .collect()
            },
        )
    }
}

impl<T: Value> Value for Option<T> {
    fn describe(types: &mut Registry) -> Result<()> {
        types.compose::<Self, T>(
            "option",
            |value, codec| match value {
                None => Ok(Json::Null),
                Some(value) => match codec.encode_ref(value)? {
                    Json::Null => Err(query("a present option cannot be encoded as null")),
                    encoded => Ok(encoded),
                },
            },
            |json, codec| match json {
                Json::Null => Ok(None),
                _ => codec.decode_owned(json).map(Some),
            },
        )
    }
}

impl<T: Value, E: Value> Value for std::result::Result<T, E> {}

impl<T: Value> Value for Box<T> {
    fn describe(types: &mut Registry) -> Result<()> {
        types.compose::<Self, T>(
            "box",
            |value, codec| codec.encode_ref(&**value),
            |json, codec| codec.decode_owned(json).map(Box::new),
        )
    }
}

impl<T: Value> Value for Arc<T> {
    fn describe(types: &mut Registry) -> Result<()> {
        types.compose::<Self, T>(
            "arc",
            |value, codec| codec.encode_ref(&**value),
            |json, codec| codec.decode_owned(json).map(Arc::new),
        )
    }
}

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

impl ValueComparison {
    /// Compare canonical encodings of a type without its own comparator.
    pub(crate) fn of_encoded(baseline: &Json, candidate: &Json) -> Self {
        if baseline == candidate {
            Self::Equal
        } else {
            Self::Different(serde_json::json!({ "baseline": baseline, "candidate": candidate }))
        }
    }
}

type Encode = dyn Fn(&dyn Any) -> Result<Json> + Send + Sync;
type Decode = dyn Fn(&Json) -> Result<Erased> + Send + Sync;
pub(crate) type Compare = dyn Fn(&Erased, &Erased) -> Result<ValueComparison> + Send + Sync;

#[derive(Clone)]
pub(crate) struct Codec {
    pub schema: String,
    encode: Arc<Encode>,
    decode: Arc<Decode>,
}

impl Codec {
    pub fn encode(&self, value: &Erased) -> Result<Json> {
        (self.encode)(value.as_ref())
    }

    fn encode_ref<T: Value>(&self, value: &T) -> Result<Json> {
        (self.encode)(value)
    }

    fn decode_owned<T: Value>(&self, json: &Json) -> Result<T> {
        self.decode(json)?
            .downcast::<T>()
            .ok()
            .and_then(Arc::into_inner)
            .ok_or_else(|| query(format!("expected {}", type_name::<T>())))
    }

    pub fn decode(&self, value: &Json) -> Result<Erased> {
        (self.decode)(value)
    }
}

pub(crate) fn downcast<T: Value>(value: &Erased) -> Result<&T> {
    downcast_any(value.as_ref())
}

fn downcast_any<T: Value>(value: &dyn Any) -> Result<&T> {
    value
        .downcast_ref()
        .ok_or_else(|| query(format!("expected {}", type_name::<T>())))
}

/// The schemas, codecs and comparators known to one graph.
#[doc(hidden)]
#[derive(Clone)]
pub struct Registry {
    pub(crate) schemas: HashMap<TypeId, String>,
    pub(crate) codecs: HashMap<TypeId, Codec>,
    pub(crate) comparators: HashMap<TypeId, Arc<Compare>>,
    described: HashSet<TypeId>,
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
            described: HashSet::new(),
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

    /// Add a type's own codec unless the application supplied one explicitly.
    pub fn persisted<T: Value + Serialize + DeserializeOwned>(
        &mut self,
        schema: &str,
    ) -> Result<()> {
        if !self.schemas.contains_key(&TypeId::of::<T>()) {
            self.check_schema::<T>(schema)?;
            self.register::<T>(schema);
        }
        Ok(())
    }

    pub(crate) fn describe<T: Value>(&mut self) -> Result<()> {
        if self.described.insert(TypeId::of::<T>()) {
            T::describe(self)?;
        }
        Ok(())
    }

    /// Derive a container's codec from the codec of its contents, if any.
    fn compose<C: Value, T: Value>(
        &mut self,
        container: &str,
        encode: fn(&C, &Codec) -> Result<Json>,
        decode: fn(&Json, &Codec) -> Result<C>,
    ) -> Result<()> {
        self.describe::<T>()?;
        if self.schemas.contains_key(&TypeId::of::<C>()) {
            return Ok(());
        }
        let Some(codec) = self.codecs.get(&TypeId::of::<T>()).cloned() else {
            return Ok(());
        };
        let schema = format!("{container}<{}>", codec.schema);
        self.check_schema::<C>(&schema)?;
        let decoder = codec.clone();
        self.insert(
            &schema,
            move |value| encode(value, &codec),
            move |json| decode(json, &decoder),
        );
        Ok(())
    }

    pub(crate) fn check_schema<T: Value>(&self, schema: &str) -> Result<()> {
        if schema.trim().is_empty() {
            return Err(crate::build("schema identity must be nonempty"));
        }
        let type_id = TypeId::of::<T>();
        if self
            .schemas
            .iter()
            .any(|(registered, name)| *registered == type_id || name == schema)
        {
            return Err(crate::build(format!(
                "duplicate schema {schema} for {}",
                type_name::<T>()
            )));
        }
        Ok(())
    }

    pub(crate) fn register<T: Value + Serialize + DeserializeOwned>(&mut self, schema: &str) {
        self.insert::<T>(
            schema,
            |value| Ok(crate::persistence::checked_json::encode(value)?),
            |value| Ok(serde_json::from_value(value.clone())?),
        );
    }

    pub(crate) fn insert<T: Value>(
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
                encode: Arc::new(move |value| encode(downcast_any::<T>(value)?)),
                decode: Arc::new(move |json| Ok(Arc::new(decode(json)?))),
            },
        );
    }

    pub(crate) fn register_comparator<T: Value>(
        &mut self,
        compare: impl Fn(&T, &T) -> ValueComparison + Send + Sync + 'static,
    ) {
        self.comparators.insert(
            TypeId::of::<T>(),
            Arc::new(move |a, b| Ok(compare(downcast(a)?, downcast(b)?))),
        );
    }

    pub(crate) fn builtin_comparison(schema: &str) -> Option<(&'static Codec, &'static Compare)> {
        let (ty, codec) = BUILTINS
            .codecs
            .iter()
            .find(|(_, codec)| codec.schema == schema)?;
        Some((codec, BUILTINS.comparators.get(ty)?.as_ref()))
    }
}
