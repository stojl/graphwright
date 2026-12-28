#![doc = include_str!("../README.md")]
#![doc = include_str!("../docs/testing.md")]
extern crate self as graphwright;

pub mod audit;
pub mod engine;
pub mod graph;
mod identity;
pub mod persistence;
pub mod publish;
pub mod value;

pub use engine::{
    Engine, Execution, ExecutionContext, ExecutionId, InvalidationGeneration, ModelDefinition,
    ModelLineageId, Scenario, ScenarioId, Targets, Transaction, ValueVersionId,
};
pub use graph::{
    Computed, Diagnostic, Graph, GraphBuilder, GraphRevisionId, KeyedList, ModuleCollection,
    ModuleDefinition, ModuleEntry, ModuleId, Node, NodeId, Param,
};
pub use graphwright_macros::{Publish, PublishKey, Value};
pub use publish::{
    Publish, PublishKey, PublishedField, PublishedPath, PublishedShape, PublishedValue, ScalarKind,
};
pub use value::{Codec, Value};

/// Errors in construction, state management, and querying a model.
/// Domain failures are recorded in an execution snapshot.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Build(String),
    #[error("{0}")]
    State(String),
    #[error("no default for {path}")]
    MissingDefault { path: String },
    #[error("incomplete scenario (missing params: {missing:?})")]
    Incomplete { missing: Vec<NodeId> },
    #[error(
        "saved models have no value for {}. In a migration, convert an older param, accept the default or leave it missing",
        slots.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
    )]
    MigrationUnresolved { slots: Vec<NodeId> },
    #[error("handle belongs to another graph")]
    ForeignHandle {
        expected: GraphRevisionId,
        actual: GraphRevisionId,
    },
    #[error("incompatible handle schema for {path}")]
    IncompatibleHandle { path: String },
    #[error("{path} is not an param")]
    ReadOnlyHandle { path: String },
    #[error("{path} is not a computed node")]
    NotComputed { path: String },
    #[error("missing required param {path}")]
    MissingParam { path: String },
    #[error("{0}")]
    Query(String),
    #[error("{path} has no retained result ({state:?})")]
    ResultUnavailable {
        path: String,
        state: engine::ResultState,
    },
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Serialization(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

pub(crate) fn build(message: impl Into<String>) -> Error {
    Error::Build(message.into())
}

pub(crate) fn state(message: impl Into<String>) -> Error {
    Error::State(message.into())
}

pub(crate) fn query(message: impl Into<String>) -> Error {
    Error::Query(message.into())
}

/// Define a reusable computational module.
///
/// Computed nodes need explicit result types. Dependencies must match the
/// ordinary Rust function's borrowed argument types.
///
/// ```compile_fail
/// use graphwright::module;
/// fn text(value: &String) -> usize { value.len() }
/// module! {
///     WrongType() {
///         param value: u32 = 1;
///         pub node length: usize = text(value);
///     }
/// }
/// ```
///
/// Distinct domain types remain incompatible even with identical representations.
///
/// ```compile_fail
/// use graphwright::{module, Value};
/// struct DiscountRate(f64);
/// struct Probability(f64);
/// impl Value for DiscountRate {}
/// impl Value for Probability {}
/// fn discount(rate: &DiscountRate) -> f64 { 1.0 / (1.0 + rate.0) }
/// module! {
///     WrongDomainType() {
///         param probability: Probability = Probability(0.05);
///         pub node factor: f64 = discount(probability);
///     }
/// }
/// ```
///
/// ```compile_fail
/// use graphwright::{module, Engine, Value};
/// struct DiscountRate(f64);
/// impl Value for DiscountRate {}
/// module! {
///     Rates() {
///         pub param discount: DiscountRate = DiscountRate(0.05);
///     }
/// }
/// let engine = Engine::new();
/// let scenario = engine.create::<Rates>(()).unwrap();
/// engine.edit(&scenario, |tx| tx.set(tx.model().discount, 0.04)).unwrap();
/// ```
///
////// Private computations are part of the inspectable graph but are inaccessible
/// as typed members from another module.
///
/// ```compile_fail
/// use graphwright::module;
/// fn identity(value: &u32) -> u32 { *value }
/// module! {
///     Child() {
///         param base: u32 = 4;
///         node private: u32 = identity(base);
///     }
/// }
/// module! {
///     Parent() {
///         module child = Child();
///         pub node value: u32 = identity(child.private);
///     }
/// }
/// ```
///
/// Thread-safe mutable types still require explicit value opt-in.
///
/// ```compile_fail
/// use graphwright::{module, Engine};
/// use std::sync::atomic::AtomicU32;
/// module! {
///     InvalidValue() {
///         pub param counter: AtomicU32 = AtomicU32::new(0);
///     }
/// }
/// let _ = Engine::new().create::<InvalidValue>(());
/// ```
///
/// An alias to an param only exposes a read handle.
///
/// ```compile_fail
/// use graphwright::{module, Engine};
/// module! {
///     AliasedParam() {
///         param source: u32 = 1;
///         pub alias value: u32 = source;
///     }
/// }
/// let engine = Engine::new();
/// let initial = engine.create::<AliasedParam>(()).unwrap();
/// engine.edit(&initial, |tx| tx.set(tx.model().value, 3)).unwrap();
/// ```
///
/// Domain rules live in Rust types, application commands or fallible operations.
/// The former `validate` declaration is no longer accepted.
///
/// ```compile_fail
/// use graphwright::module;
/// fn positive(value: &i64) -> Result<(), &'static str> {
///     (*value > 0).then_some(()).ok_or("expected a positive quantity")
/// }
/// module! {
///     Quantity() {
///         param value: i64 = 3;
///         validate positive_value = positive(value);
///     }
/// }
/// ```
///
/// Use a module's `publish { ... }` block for explicit results. The old
/// output option is rejected.
///
/// ```compile_fail
/// use graphwright::module;
/// fn price() -> u32 { 3 }
/// module! {
///     Old() {
///         #[graph(output = true)]
///         pub node result: u32 = price();
///     }
/// }
/// ```
pub use graphwright_macros::module;
