//! Discoverable, read-only views of typed results. Publication neither runs
//! operations nor requires a persistence codec for the domain value.
use crate::{
    Execution, Graph, KeyedList, NodeId, Result, Targets, engine::Snapshot, graph::Description,
    query,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    sync::Arc,
};

/// Describe a result before evaluation and extract its public representation.
/// Implementations must be deterministic and side-effect free. The derive
/// exposes only named fields marked `#[publish]`, and all enum variants.
///
/// A published node needs a representation for its type.
///
/// ```compile_fail
/// use graphwright::{Value, module};
///
/// #[derive(Value)]
/// struct Opaque;
///
/// fn hidden() -> Opaque { Opaque }
///
/// module! {
///     Example() {
///         node result: Opaque = hidden();
///         publish { result }
///     }
/// }
/// ```
///
/// A vector cannot be declared as a keyed collection.
///
/// ```compile_fail
/// #[derive(graphwright::Publish)]
/// struct Wrong {
///     #[publish(collection)]
///     values: Vec<f64>,
/// }
/// ```
///
/// Field keys must be unambiguous.
///
/// ```compile_fail
/// #[derive(graphwright::Publish)]
/// struct Duplicate {
///     #[publish(key = "price")]
///     amount: u64,
///     #[publish]
///     price: u64,
/// }
/// ```
pub trait Publish {
    fn shape() -> PublishedShape;
    fn publish(&self) -> Result<PublishedValue>;
}

/// A stable, nonempty, injective encoding of keys within one collection.
/// Display names and iteration positions are independent of this encoding.
pub trait PublishKey {
    fn publish_key(&self) -> String;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScalarKind {
    Bool,
    Signed,
    Unsigned,
    Float,
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedField {
    pub key: String,
    pub label: String,
    pub shape: PublishedShape,
}

/// Static structure, available even when a collection is empty, an option is
/// absent, or a variant has never occurred.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PublishedShape {
    Scalar(ScalarKind),
    Record(Vec<PublishedField>),
    Union(Vec<PublishedField>),
    Optional(Box<Self>),
    Series(Box<Self>),
    Collection(Box<Self>),
}

/// A portable projection, independent of the domain type's persistence format.
/// Keyed entries retain the order supplied by their collection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PublishedValue {
    Bool(bool),
    Signed(i64),
    Unsigned(u64),
    Float(#[serde(with = "float")] f64),
    Text(String),
    Record(Vec<(String, Self)>),
    Variant(String, Box<Self>),
    Series(Vec<Self>),
    Collection(Vec<(String, Self)>),
    /// An absent option.
    Empty,
    /// A property on an inactive variant.
    NotApplicable,
}

/// A persistable selection relative to a published node. Keys are opaque and
/// can contain punctuation. Each preserves the surrounding sequence or map.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Segment {
    Field(String),
    Variant(String),
    Discriminant,
    Key(String),
    Index(usize),
    Each,
}

/// A saved column or property selection. Resolve it against the current
/// catalogue before requesting its node, including when a series is empty.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedPath {
    pub node: NodeId,
    pub segments: Vec<Segment>,
}

impl PublishedPath {
    /// Resolve stable field and variant keys against a live or saved graph.
    pub fn shape(&self, graph: &Description) -> Result<PublishedShape> {
        let shape = graph
            .nodes
            .get(&self.node)
            .and_then(|node| node.published_shape.as_ref())
            .ok_or_else(|| query(format!("unpublished node {}", self.node)))?;
        shape.project(&self.segments)
    }

    /// The enclosing result is the unit of computation, even for one field.
    pub fn targets(&self, graph: &Graph) -> Result<Targets> {
        self.shape(graph.description())?;
        graph.published_target(&self.node)
    }

    pub fn read(&self, run: &Execution) -> Result<PublishedValue> {
        self.shape(run.graph().description())?;
        run.published_value(&self.node)?.project(&self.segments)
    }

    /// Read the saved presentation, without attempting to run current code.
    pub fn archived(&self, snapshot: &Snapshot) -> Result<PublishedValue> {
        snapshot.check_format()?;
        self.shape(&snapshot.graph)?;
        let record = snapshot
            .records
            .get(&self.node)
            .ok_or_else(|| query(format!("missing record for {}", self.node)))?;
        if let Some(message) = &record.publication_error {
            return Err(query(message.clone()));
        }
        let value = record.published.as_deref().ok_or_else(|| {
            query(format!(
                "published value unavailable for {} ({:?})",
                self.node, record.outcome
            ))
        })?;
        value.project(&self.segments)
    }
}

impl PublishedShape {
    /// Check a path without evaluating the node.
    pub fn project(&self, path: &[Segment]) -> Result<Self> {
        let Some((head, tail)) = path.split_first() else {
            return Ok(self.clone());
        };
        match (self, head) {
            (Self::Optional(inner), _) => Ok(Self::Optional(Box::new(inner.project(path)?))),
            (Self::Record(fields), Segment::Field(key))
            | (Self::Union(fields), Segment::Variant(key)) => fields
                .iter()
                .find(|f| f.key == *key)
                .ok_or_else(|| query(format!("unknown published field or variant {key:?}")))?
                .shape
                .project(tail),
            (Self::Union(_), Segment::Discriminant) => Self::Scalar(ScalarKind::Text).project(tail),
            (Self::Series(inner), Segment::Index(_))
            | (Self::Collection(inner), Segment::Key(_)) => inner.project(tail),
            (Self::Series(inner), Segment::Each) => {
                Ok(Self::Series(Box::new(inner.project(tail)?)))
            }
            (Self::Collection(inner), Segment::Each) => {
                Ok(Self::Collection(Box::new(inner.project(tail)?)))
            }
            _ => Err(query(format!("invalid published selection {head:?}"))),
        }
    }
}

impl PublishedValue {
    /// Project fields and elements without re-evaluation. An inactive variant
    /// leaves a gap. A removed key is unavailable and never selects a neighbor.
    pub fn project(&self, path: &[Segment]) -> Result<Self> {
        let Some((head, tail)) = path.split_first() else {
            return Ok(self.clone());
        };
        match (self, head) {
            (Self::Empty | Self::NotApplicable, _) => Ok(self.clone()),
            (Self::Record(fields), Segment::Field(key))
            | (Self::Collection(fields), Segment::Key(key)) => fields
                .iter()
                .find(|(k, _)| k == key)
                .ok_or_else(|| query(format!("missing published field or key {key:?}")))?
                .1
                .project(tail),
            (Self::Variant(key, value), Segment::Variant(wanted)) => {
                if key == wanted {
                    value.project(tail)
                } else {
                    Ok(Self::NotApplicable)
                }
            }
            (Self::Variant(key, _), Segment::Discriminant) => Self::Text(key.clone()).project(tail),
            (Self::Series(items), Segment::Index(i)) => items
                .get(*i)
                .ok_or_else(|| query(format!("missing series position {i}")))?
                .project(tail),
            (Self::Series(items), Segment::Each) => items
                .iter()
                .map(|item| item.project(tail))
                .collect::<Result<_>>()
                .map(Self::Series),
            (Self::Collection(items), Segment::Each) => items
                .iter()
                .map(|(key, item)| Ok((key.clone(), item.project(tail)?)))
                .collect::<Result<_>>()
                .map(Self::Collection),
            _ => Err(query(format!("invalid published selection {head:?}"))),
        }
    }
}

impl fmt::Display for PublishedValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(v) => v.fmt(f),
            Self::Signed(v) => v.fmt(f),
            Self::Unsigned(v) => v.fmt(f),
            Self::Float(v) => v.fmt(f),
            Self::Text(v) => v.fmt(f),
            Self::Record(fields) => write!(f, "{} fields", fields.len()),
            Self::Variant(key, _) => key.fmt(f),
            Self::Series(values) => write!(f, "{} observations", values.len()),
            Self::Collection(entries) => write!(f, "{} members", entries.len()),
            Self::Empty => f.write_str("Empty"),
            Self::NotApplicable => f.write_str("Not applicable"),
        }
    }
}

macro_rules! scalars {
    ($kind:ident, $ty:ty, $($t:ty),+) => {$(
        impl Publish for $t {
            fn shape() -> PublishedShape { PublishedShape::Scalar(ScalarKind::$kind) }
            fn publish(&self) -> Result<PublishedValue> { Ok(PublishedValue::$kind(*self as $ty)) }
        }
    )+};
}
scalars!(Signed, i64, i8, i16, i32, i64, isize);
scalars!(Unsigned, u64, u8, u16, u32, u64, usize);
scalars!(Float, f64, f32, f64);
scalars!(Bool, bool, bool);

macro_rules! text {
    ($($t:ty),+) => {$(
        impl Publish for $t {
            fn shape() -> PublishedShape { PublishedShape::Scalar(ScalarKind::Text) }
            fn publish(&self) -> Result<PublishedValue> { Ok(PublishedValue::Text(self.to_string())) }
        }
    )+};
}
text!(String, &str, char, uuid::Uuid);

macro_rules! keys {
    ($($t:ty),+) => {$(
        impl PublishKey for $t {
            fn publish_key(&self) -> String { self.to_string() }
        }
    )+};
}
keys!(
    String,
    &str,
    char,
    uuid::Uuid,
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
    usize
);

impl<A: PublishKey, B: PublishKey> PublishKey for (A, B) {
    fn publish_key(&self) -> String {
        let a = self.0.publish_key();
        format!("{}:{a}{}", a.len(), self.1.publish_key())
    }
}

impl<T: Publish> Publish for Option<T> {
    fn shape() -> PublishedShape {
        PublishedShape::Optional(Box::new(T::shape()))
    }
    fn publish(&self) -> Result<PublishedValue> {
        self.as_ref()
            .map_or(Ok(PublishedValue::Empty), Publish::publish)
    }
}

impl<T: Publish + ?Sized> Publish for Box<T> {
    fn shape() -> PublishedShape {
        T::shape()
    }
    fn publish(&self) -> Result<PublishedValue> {
        (**self).publish()
    }
}

impl<T: Publish + ?Sized> Publish for Arc<T> {
    fn shape() -> PublishedShape {
        T::shape()
    }
    fn publish(&self) -> Result<PublishedValue> {
        (**self).publish()
    }
}

impl<T: Publish> Publish for [T] {
    fn shape() -> PublishedShape {
        PublishedShape::Series(Box::new(T::shape()))
    }
    fn publish(&self) -> Result<PublishedValue> {
        self.iter()
            .map(Publish::publish)
            .collect::<Result<_>>()
            .map(PublishedValue::Series)
    }
}

impl<T: Publish> Publish for Vec<T> {
    fn shape() -> PublishedShape {
        <[T]>::shape()
    }
    fn publish(&self) -> Result<PublishedValue> {
        self.as_slice().publish()
    }
}

impl<T: Publish, const N: usize> Publish for [T; N] {
    fn shape() -> PublishedShape {
        <[T]>::shape()
    }
    fn publish(&self) -> Result<PublishedValue> {
        self.as_slice().publish()
    }
}

fn collection<'a, T: Publish + 'a>(
    entries: impl Iterator<Item = (String, &'a T)>,
) -> Result<PublishedValue> {
    let mut keys = BTreeSet::new();
    let mut values = Vec::new();
    for (key, value) in entries {
        if key.is_empty() || !keys.insert(key.clone()) {
            return Err(query(format!(
                "empty or repeated published collection key {key:?}"
            )));
        }
        values.push((key, value.publish()?));
    }
    Ok(PublishedValue::Collection(values))
}

impl<K: PublishKey, T: Publish> Publish for BTreeMap<K, T> {
    fn shape() -> PublishedShape {
        PublishedShape::Collection(Box::new(T::shape()))
    }
    fn publish(&self) -> Result<PublishedValue> {
        collection(self.iter().map(|(k, v)| (k.publish_key(), v)))
    }
}

impl<K: PublishKey, T: Publish, S> Publish for HashMap<K, T, S> {
    fn shape() -> PublishedShape {
        PublishedShape::Collection(Box::new(T::shape()))
    }
    fn publish(&self) -> Result<PublishedValue> {
        let mut entries: Vec<_> = self.iter().map(|(k, v)| (k.publish_key(), v)).collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        collection(entries.into_iter())
    }
}

impl<T: Publish> Publish for KeyedList<T> {
    fn shape() -> PublishedShape {
        PublishedShape::Collection(Box::new(T::shape()))
    }
    fn publish(&self) -> Result<PublishedValue> {
        collection(
            self.iter()
                .map(|entry| (entry.key().to_owned(), entry.value())),
        )
    }
}

// JSON has no non-finite numbers. Preserve all IEEE bits for those observations.
mod float {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn serialize<S: Serializer>(value: &f64, s: S) -> Result<S::Ok, S::Error> {
        if value.is_finite() {
            s.serialize_f64(*value)
        } else {
            s.serialize_str(&format!("{:x}", value.to_bits()))
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Encoded {
            Number(f64),
            Bits(String),
        }
        match Encoded::deserialize(d)? {
            Encoded::Number(n) => Ok(n),
            Encoded::Bits(s) => u64::from_str_radix(&s, 16)
                .map(f64::from_bits)
                .map_err(D::Error::custom),
        }
    }
}
