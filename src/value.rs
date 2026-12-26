//! Heterogeneous values, persistent schemas, and type-specific comparison.

use crate::{Result, query};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value as Json;
use std::{
    any::{Any, TypeId, type_name},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{Arc, LazyLock},
};

/// Opt in for a type whose observable computational contents stay immutable
/// after publication. Thread safety alone does not satisfy this contract.
///
/// Derive it with `#[derive(graphwright::Value)]`. Add
/// `#[graph(schema = "my-value@1")]` to a Serde type to make it persistent.
/// Parameters need a persistent type. Computed values and constants do not,
/// but only persistent ones can be archived.
///
/// Implement [`codec`](Self::codec) yourself for a generic type, whose
/// instances need distinct schemas, or for an encoding other than Serde's.
///
/// ```
/// use graphwright::{Codec, Value};
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Serialize, Deserialize)]
/// struct Money<const DECIMALS: u32>(i64);
///
/// impl<const DECIMALS: u32> Value for Money<DECIMALS> {
///     fn codec() -> Option<Codec<Self>> {
///         Some(Codec::serde(format!("money-{DECIMALS}@1")))
///     }
/// }
/// ```
///
/// The derive rejects one schema for every instance of a generic type.
///
/// ```compile_fail
/// #[derive(serde::Serialize, serde::Deserialize, graphwright::Value)]
/// #[graph(schema = "money@1")]
/// struct Money<const DECIMALS: u32>(i64);
/// ```
pub trait Value: Any + Send + Sync {
    /// The type's schema and encoding, or `None` if it cannot be persisted.
    fn codec() -> Option<Codec<Self>>
    where
        Self: Sized,
    {
        None
    }
}

type EncodeFn<T> = dyn Fn(&T) -> Result<Json> + Send + Sync;
type DecodeFn<T> = dyn Fn(&Json) -> Result<T> + Send + Sync;

/// A type's stable schema identity and its JSON encoding.
///
/// Change the schema whenever the encoding or meaning changes. Decoding must
/// enforce the type's invariants.
pub struct Codec<T> {
    schema: String,
    encode: Arc<EncodeFn<T>>,
    decode: Arc<DecodeFn<T>>,
}

impl<T> Clone for Codec<T> {
    fn clone(&self) -> Self {
        Self {
            schema: self.schema.clone(),
            encode: self.encode.clone(),
            decode: self.decode.clone(),
        }
    }
}

impl<T: 'static> Codec<T> {
    pub fn new(
        schema: impl Into<String>,
        encode: impl Fn(&T) -> Result<Json> + Send + Sync + 'static,
        decode: impl Fn(&Json) -> Result<T> + Send + Sync + 'static,
    ) -> Self {
        Self {
            schema: schema.into(),
            encode: Arc::new(encode),
            decode: Arc::new(decode),
        }
    }

    /// Encode with Serde.
    pub fn serde(schema: impl Into<String>) -> Self
    where
        T: Serialize + DeserializeOwned,
    {
        Self::new(
            schema,
            |value| Ok(crate::persistence::checked_json::encode(value)?),
            |json| Ok(serde_json::from_value(json.clone())?),
        )
    }

    pub fn schema(&self) -> &str {
        &self.schema
    }

    pub fn encode(&self, value: &T) -> Result<Json> {
        (self.encode)(value)
    }

    pub fn decode(&self, json: &Json) -> Result<T> {
        (self.decode)(json)
    }

    fn encode_all<'a>(&self, values: impl IntoIterator<Item = &'a T>) -> Result<Json> {
        values.into_iter().map(|value| self.encode(value)).collect()
    }

    fn decode_all<C: FromIterator<T>>(&self, json: &Json) -> Result<C> {
        elements(json)?
            .iter()
            .map(|json| self.decode(json))
            .collect()
    }
}

fn elements(json: &Json) -> Result<&[Json]> {
    json.as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| query("expected an encoded list"))
}

fn fixed<const N: usize>(json: &Json) -> Result<&[Json; N]> {
    elements(json)?
        .try_into()
        .map_err(|_| query(format!("expected a list of {N} encoded values")))
}

macro_rules! serde_values {
    ($($ty:ty => $schema:literal),+ $(,)?) => {$(
        impl Value for $ty {
            fn codec() -> Option<Codec<Self>> {
                Some(Codec::serde($schema))
            }
        }
    )+};
}

serde_values! {
    () => "unit@1", bool => "bool@1", String => "string@1", char => "char@1", Json => "json@1",
    u8 => "u8@1", u16 => "u16@1", u32 => "u32@1", u64 => "u64@1", usize => "usize@1",
    i8 => "i8@1", i16 => "i16@1", i32 => "i32@1", i64 => "i64@1", isize => "isize@1",
}

macro_rules! wide_integers {
    ($($ty:ty => $schema:literal),+ $(,)?) => {$(
        impl Value for $ty {
            fn codec() -> Option<Codec<Self>> {
                Some(Codec::new(
                    $schema,
                    |value: &Self| Ok(Json::String(value.to_string())),
                    |json| {
                        json.as_str()
                            .and_then(|value| value.parse().ok())
                            .ok_or_else(|| query("invalid wide integer encoding"))
                    },
                ))
            }
        }
    )+};
}

wide_integers! { i128 => "i128@1", u128 => "u128@1" }

macro_rules! floats {
    ($($ty:ty, $bits:ty => $schema:literal),+ $(,)?) => {$(
        impl Value for $ty {
            fn codec() -> Option<Codec<Self>> {
                Some(Codec::new(
                    $schema,
                    |value: &Self| {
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
                ))
            }
        }
    )+};
}

floats! { f32, u32 => "f32@1", f64, u64 => "f64@1" }

// Borrowed text cannot be decoded, so it is limited to computed values.
impl Value for &'static str {}

// These containers are persistent whenever their contents are.
impl<T: Value> Value for Vec<T> {
    fn codec() -> Option<Codec<Self>> {
        let item = T::codec()?;
        let decoder = item.clone();
        Some(Codec::new(
            format!("vec<{}>", item.schema),
            move |values: &Self| item.encode_all(values),
            move |json| decoder.decode_all(json),
        ))
    }
}

impl<T: Value> Value for Arc<[T]> {
    fn codec() -> Option<Codec<Self>> {
        let item = T::codec()?;
        let decoder = item.clone();
        Some(Codec::new(
            format!("slice<{}>", item.schema),
            move |values: &Self| item.encode_all(values.iter()),
            move |json| decoder.decode_all(json),
        ))
    }
}

impl<T: Value, const N: usize> Value for [T; N] {
    fn codec() -> Option<Codec<Self>> {
        let item = T::codec()?;
        let decoder = item.clone();
        Some(Codec::new(
            format!("array<{};{N}>", item.schema),
            move |values: &Self| item.encode_all(values),
            move |json| {
                let values: Vec<T> = decoder.decode_all(json)?;
                values
                    .try_into()
                    .map_err(|_| query(format!("expected a list of {N} encoded values")))
            },
        ))
    }
}

impl<T: Value + Ord> Value for BTreeSet<T> {
    fn codec() -> Option<Codec<Self>> {
        let item = T::codec()?;
        let decoder = item.clone();
        Some(Codec::new(
            format!("set<{}>", item.schema),
            move |values: &Self| item.encode_all(values),
            move |json| {
                let set: Self = decoder.decode_all(json)?;
                if set.len() != elements(json)?.len() {
                    return Err(query("an encoded set repeats a value"));
                }
                Ok(set)
            },
        ))
    }
}

/// Encoded as a list of pairs, so keys can have any persistent type.
impl<K: Value + Ord, V: Value> Value for BTreeMap<K, V> {
    fn codec() -> Option<Codec<Self>> {
        let (key, value) = (K::codec()?, V::codec()?);
        let (key_decoder, value_decoder) = (key.clone(), value.clone());
        Some(Codec::new(
            format!("map<{},{}>", key.schema, value.schema),
            move |entries: &Self| {
                entries
                    .iter()
                    .map(|(k, v)| Ok(Json::Array(vec![key.encode(k)?, value.encode(v)?])))
                    .collect()
            },
            move |json| {
                let mut map = Self::new();
                for entry in elements(json)? {
                    let [k, v] = fixed(entry)?;
                    if map
                        .insert(key_decoder.decode(k)?, value_decoder.decode(v)?)
                        .is_some()
                    {
                        return Err(query("an encoded map repeats a key"));
                    }
                }
                Ok(map)
            },
        ))
    }
}

impl<T: Value> Value for Option<T> {
    fn codec() -> Option<Codec<Self>> {
        let some = T::codec()?;
        let decoder = some.clone();
        Some(Codec::new(
            format!("option<{}>", some.schema),
            move |value: &Self| match value {
                None => Ok(Json::Null),
                Some(value) => match some.encode(value)? {
                    Json::Null => Err(query("a present option cannot be encoded as null")),
                    encoded => Ok(encoded),
                },
            },
            move |json| match json {
                Json::Null => Ok(None),
                _ => decoder.decode(json).map(Some),
            },
        ))
    }
}

impl<T: Value, E: Value> Value for std::result::Result<T, E> {
    fn codec() -> Option<Codec<Self>> {
        let (ok, err) = (T::codec()?, E::codec()?);
        let (ok_decoder, err_decoder) = (ok.clone(), err.clone());
        Some(Codec::new(
            format!("result<{},{}>", ok.schema, err.schema),
            move |value: &Self| {
                Ok(match value {
                    Ok(value) => serde_json::json!({ "ok": ok.encode(value)? }),
                    Err(error) => serde_json::json!({ "err": err.encode(error)? }),
                })
            },
            move |json| {
                let entry = json.as_object().filter(|object| object.len() == 1);
                let entry = entry.and_then(|object| object.iter().next());
                match entry.map(|(key, value)| (key.as_str(), value)) {
                    Some(("ok", value)) => ok_decoder.decode(value).map(Ok),
                    Some(("err", error)) => err_decoder.decode(error).map(Err),
                    _ => Err(query("expected an encoded result")),
                }
            },
        ))
    }
}

impl<T: Value> Value for Box<T> {
    fn codec() -> Option<Codec<Self>> {
        let inner = T::codec()?;
        let decoder = inner.clone();
        Some(Codec::new(
            format!("box<{}>", inner.schema),
            move |value: &Self| inner.encode(value),
            move |json| decoder.decode(json).map(Box::new),
        ))
    }
}

impl<T: Value> Value for Arc<T> {
    fn codec() -> Option<Codec<Self>> {
        let inner = T::codec()?;
        let decoder = inner.clone();
        Some(Codec::new(
            format!("arc<{}>", inner.schema),
            move |value: &Self| inner.encode(value),
            move |json| decoder.decode(json).map(Arc::new),
        ))
    }
}

impl<A: Value, B: Value> Value for (A, B) {
    fn codec() -> Option<Codec<Self>> {
        let encoders = (A::codec()?, B::codec()?);
        let decoders = encoders.clone();
        Some(Codec::new(
            format!("tuple<{},{}>", encoders.0.schema, encoders.1.schema),
            move |(a, b): &Self| {
                Ok(Json::Array(vec![
                    encoders.0.encode(a)?,
                    encoders.1.encode(b)?,
                ]))
            },
            move |json| {
                let [a, b] = fixed(json)?;
                Ok((decoders.0.decode(a)?, decoders.1.decode(b)?))
            },
        ))
    }
}

impl<A: Value, B: Value, C: Value> Value for (A, B, C) {
    fn codec() -> Option<Codec<Self>> {
        let encoders = (A::codec()?, B::codec()?, C::codec()?);
        let decoders = encoders.clone();
        Some(Codec::new(
            format!(
                "tuple<{},{},{}>",
                encoders.0.schema, encoders.1.schema, encoders.2.schema
            ),
            move |(a, b, c): &Self| {
                Ok(Json::Array(vec![
                    encoders.0.encode(a)?,
                    encoders.1.encode(b)?,
                    encoders.2.encode(c)?,
                ]))
            },
            move |json| {
                let [a, b, c] = fixed(json)?;
                Ok((
                    decoders.0.decode(a)?,
                    decoders.1.decode(b)?,
                    decoders.2.decode(c)?,
                ))
            },
        ))
    }
}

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

pub(crate) type Compare = dyn Fn(&Erased, &Erased) -> Result<ValueComparison> + Send + Sync;

/// A codec for a value whose type is known only to its graph.
#[derive(Clone)]
pub(crate) struct ErasedCodec {
    pub schema: String,
    encode: Arc<EncodeFn<Erased>>,
    decode: Arc<DecodeFn<Erased>>,
}

impl ErasedCodec {
    fn new<T: Value>(codec: Codec<T>) -> Self {
        let Codec {
            schema,
            encode,
            decode,
        } = codec;
        Self {
            schema,
            encode: Arc::new(move |value| encode(downcast(value)?)),
            decode: Arc::new(move |json| Ok(Arc::new(decode(json)?))),
        }
    }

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

/// The codecs and comparators of the types used in one graph.
#[derive(Clone)]
pub(crate) struct Registry {
    pub(crate) codecs: HashMap<TypeId, ErasedCodec>,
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
            codecs: HashMap::new(),
            comparators: HashMap::new(),
            described: HashSet::new(),
        };
        macro_rules! exact {
            ($($ty:ty),+ $(,)?) => {$(registry.primitive::<$ty>(PartialEq::eq);)+};
        }
        exact!(
            (),
            bool,
            String,
            char,
            Json,
            u8,
            u16,
            u32,
            u64,
            u128,
            usize,
            i8,
            i16,
            i32,
            i64,
            i128,
            isize,
        );
        registry.primitive::<f32>(|a, b| a == b || (a.is_nan() && b.is_nan()));
        registry.primitive::<f64>(|a, b| a == b || (a.is_nan() && b.is_nan()));
        registry
    }

    fn primitive<T: Value>(&mut self, equal: fn(&T, &T) -> bool) {
        let codec = T::codec().expect("primitives are persistent");
        self.described.insert(TypeId::of::<T>());
        self.codecs
            .insert(TypeId::of::<T>(), ErasedCodec::new(codec.clone()));
        self.register_comparator(move |a: &T, b: &T| {
            if equal(a, b) {
                return Ok(ValueComparison::Equal);
            }
            Ok(ValueComparison::Different(serde_json::json!({
                "baseline": codec.encode(a)?,
                "candidate": codec.encode(b)?,
            })))
        });
    }

    /// Add the codec of a type used in the graph. Schemas identify a type, so
    /// two types in one graph cannot share one.
    pub(crate) fn describe<T: Value>(&mut self) -> Result<()> {
        if !self.described.insert(TypeId::of::<T>()) {
            return Ok(());
        }
        let Some(codec) = T::codec() else {
            return Ok(());
        };
        let schema = codec.schema();
        if schema.trim().is_empty() {
            return Err(crate::build(format!(
                "{} has an empty schema identity",
                type_name::<T>()
            )));
        }
        if self.codecs.values().any(|known| known.schema == schema) {
            return Err(crate::build(format!(
                "duplicate schema {schema} for {}",
                type_name::<T>()
            )));
        }
        self.codecs
            .insert(TypeId::of::<T>(), ErasedCodec::new(codec));
        Ok(())
    }

    pub(crate) fn register_comparator<T: Value>(
        &mut self,
        compare: impl Fn(&T, &T) -> Result<ValueComparison> + Send + Sync + 'static,
    ) {
        self.comparators.insert(
            TypeId::of::<T>(),
            Arc::new(move |a, b| compare(downcast(a)?, downcast(b)?)),
        );
    }

    pub(crate) fn builtin_comparison(
        schema: &str,
    ) -> Option<(&'static ErasedCodec, &'static Compare)> {
        let (ty, codec) = BUILTINS
            .codecs
            .iter()
            .find(|(_, codec)| codec.schema == schema)?;
        Some((codec, BUILTINS.comparators.get(ty)?.as_ref()))
    }
}
