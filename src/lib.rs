#![doc = include_str!("../README.md")]
extern crate self as graphwright;

pub mod audit;
pub mod engine;
pub mod graph;
pub mod persistence;
pub mod value;

pub use engine::{Engine, Execution, Scenario};
pub use graph::{Graph, GraphBuilder, Input, ModuleCollection, ModuleId, Node, NodeId};
pub use value::Value;

/// Errors in construction, state management, and querying a model.
/// Domain failures are recorded in an execution snapshot.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Build(String),
    #[error("{0}")]
    State(String),
    #[error("{0}")]
    Query(String),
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
///         node private = identity(base);
///     }
/// }
/// module! {
///     Parent() {
///         module child = Child();
///         pub node value: u32 = identity(child.private);
///     }
/// }
/// ```
pub use graphwright_macros::module;
