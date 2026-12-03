#![doc = include_str!("../README.md")]
extern crate self as graphwright;

pub mod audit;
pub mod engine;
pub mod graph;
mod identity;
pub mod persistence;
pub mod value;

pub use engine::{
    Engine, Execution, ExecutionId, InputState, LiveHistory, ModelDefinition, ModelLineageId,
    Scenario, ScenarioId, Session, Targets, Transaction, ValueVersionId,
};
pub use graph::{
    Computed, Diagnostic, Graph, GraphBuilder, GraphRevisionId, Input, ModuleCollection,
    ModuleDefinition, ModuleId, Node, NodeId,
};
pub use value::Value;

/// Errors in construction, state management, and querying a model.
/// Domain failures are recorded in an execution snapshot.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Build(String),
    #[error("{0}")]
    State(String),
    #[error("candidate validation failed: {0:?}")]
    Validation(Vec<engine::ValidationViolation>),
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

pub type Result<T> = std::result::Result<T, Error>;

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
/// Public computed nodes need explicit result types. Dependencies must match the
/// ordinary Rust function's borrowed argument types.
///
/// ```compile_fail
/// use graphwright::module;
/// fn text(value: &String) -> usize { value.len() }
/// module! {
///     WrongType() {
///         input value: u32 = 1;
///         pub node length: usize = text(value);
///     }
/// }
/// ```
///
/// Private computations are part of the inspectable graph but are inaccessible
/// as typed members from another module.
///
/// ```compile_fail
/// use graphwright::module;
/// fn identity(value: &u32) -> u32 { *value }
/// module! {
///     Child() {
///         input base: u32 = 4;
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
///         pub input counter: AtomicU32 = AtomicU32::new(0);
///     }
/// }
/// let _ = Engine::new().create::<InvalidValue>(());
/// ```
///
/// An alias to an input only exposes a read handle.
///
/// ```compile_fail
/// use graphwright::{module, Engine};
/// module! {
///     AliasedInput() {
///         input source: u32 = 1;
///         pub alias value: u32 = source;
///     }
/// }
/// let engine = Engine::new();
/// let initial = engine.create::<AliasedInput>(()).unwrap();
/// engine.edit(&initial, |tx| tx.set(tx.model().value, 3)).unwrap();
/// ```
pub use graphwright_macros::module;
