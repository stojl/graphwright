//! Typed graph construction, immutable topology, and graph inspection.

mod adapter;
mod builder;
mod inspect;

pub use adapter::{Arguments, Dependency, KeyedProjection, Projection};
pub use builder::GraphBuilder;
pub(crate) use builder::validate_input;
pub use inspect::Inspection;

use crate::{
    Result, query,
    value::{Codec, Erased, Policy, Value},
};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::{
    any::TypeId,
    collections::{BTreeMap, BTreeSet},
    fmt,
    marker::PhantomData,
    sync::Arc,
};

macro_rules! id {
    ($name:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(out)
            }
        }
    };
}

id!(NodeId);
id!(ModuleId);
id!(PortId);
id!(GraphRevision);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Slot {
    owner: u64,
    index: usize,
}

/// A read-only typed handle scoped to one compiled graph.
pub struct Node<T> {
    raw: Slot,
    marker: PhantomData<fn() -> T>,
}

impl<T> Copy for Node<T> {}
impl<T> Clone for Node<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> fmt::Debug for Node<T> {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt.debug_tuple("Node").field(&self.raw).finish()
    }
}

impl<T> Node<T> {
    fn new(raw: Slot) -> Self {
        Self {
            raw,
            marker: PhantomData,
        }
    }
}

/// A typed handle that can be used to set writable scenario state.
pub struct Input<T>(Node<T>);
impl<T> Copy for Input<T> {}
impl<T> Clone for Input<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> fmt::Debug for Input<T> {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt.debug_tuple("Input").field(&self.0).finish()
    }
}
impl<T> Input<T> {
    pub fn node(self) -> Node<T> {
        self.0
    }
}
impl<T> From<Input<T>> for Node<T> {
    fn from(value: Input<T>) -> Self {
        value.node()
    }
}

#[derive(Clone, Debug)]
pub struct Module {
    owner: u64,
    id: ModuleId,
    root: bool,
}
impl Module {
    pub fn module_id(&self) -> &ModuleId {
        &self.id
    }
    pub fn is_root(&self) -> bool {
        self.root
    }
}

/// A collection member's stable key and readable name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionKey {
    pub key: String,
    pub name: String,
}

impl CollectionKey {
    pub fn named(key: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            name: name.into(),
        }
    }
}

impl From<String> for CollectionKey {
    fn from(key: String) -> Self {
        Self {
            name: key.clone(),
            key,
        }
    }
}

impl From<&str> for CollectionKey {
    fn from(key: &str) -> Self {
        key.to_owned().into()
    }
}

/// An ordered collection of module interfaces with lookup by stable key.
#[derive(Debug)]
pub struct ModuleCollection<M> {
    id: ModuleId,
    members: Vec<(String, M)>,
    index: BTreeMap<String, usize>,
}
impl<M> ModuleCollection<M> {
    pub fn module_id(&self) -> &ModuleId {
        &self.id
    }
    pub fn len(&self) -> usize {
        self.members.len()
    }
    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    pub fn get(&self, key: &str) -> Result<&M> {
        self.index
            .get(key)
            .map(|&index| &self.members[index].1)
            .ok_or_else(|| query(format!("unknown collection member {key:?}")))
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &M)> + DoubleEndedIterator {
        self.members
            .iter()
            .map(|(key, member)| (key.as_str(), member))
    }

    pub fn project<T: Value>(&self, select: impl Fn(&M) -> Node<T>) -> Projection<T> {
        Projection::new(
            self.iter()
                .map(|(key, member)| (key.to_owned(), select(member))),
        )
    }

    #[doc(hidden)]
    pub fn __new(module: &Module) -> Self {
        Self {
            id: module.id.clone(),
            members: Vec::new(),
            index: BTreeMap::new(),
        }
    }

    #[doc(hidden)]
    pub fn __push(&mut self, key: String, member: M) {
        self.index.insert(key.clone(), self.members.len());
        self.members.push((key, member));
    }
}

#[derive(Clone, Copy, Debug)]
pub struct NodeOptions<'a> {
    pub implementation: &'a str,
    pub policy: Policy,
    pub public: bool,
    pub output: bool,
}
impl<'a> NodeOptions<'a> {
    pub const fn new(implementation: &'a str) -> Self {
        Self {
            implementation,
            policy: Policy::EXACT,
            public: true,
            output: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct InputOptions<'a> {
    pub node: NodeOptions<'a>,
    pub label: &'a str,
    pub description: &'a str,
}
impl Default for InputOptions<'_> {
    fn default() -> Self {
        Self {
            node: NodeOptions::new("input@1"),
            label: "",
            description: "",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InputDescription {
    pub label: String,
    pub description: String,
    pub has_default: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::persistence::optional_json"
    )]
    pub default: Option<Json>,
    pub validation: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Argument {
    Scalar(NodeId),
    Ordered(Vec<NodeId>),
    Keyed(Vec<(String, NodeId)>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeDescription {
    pub path: String,
    pub name: String,
    pub local_key: String,
    pub module: ModuleId,
    pub schema: Option<String>,
    pub rust_type: String,
    pub implementation: String,
    pub callable: Option<String>,
    pub policy: Policy,
    pub public: bool,
    pub output: bool,
    pub input: Option<InputDescription>,
    pub dependencies: Vec<NodeId>,
    pub arguments: Vec<Argument>,
    pub incoming: Vec<PortId>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::persistence::optional_json"
    )]
    pub configuration: Option<Json>,
    pub fallible: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Entry {
    Module(ModuleId),
    Input(NodeId),
    Computation(NodeId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleDescription {
    pub path: String,
    pub name: String,
    pub local_key: String,
    pub definition: String,
    pub parent: Option<ModuleId>,
    pub entries: BTreeMap<String, Entry>,
    pub members: Option<Vec<ModuleId>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Binding {
    Node(NodeId),
    Port(PortId),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortDescription {
    pub path: String,
    pub module: ModuleId,
    pub name: String,
    pub schema: Option<String>,
    pub rust_type: String,
    pub binding: Binding,
    pub resolved: NodeId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Description {
    pub revision: GraphRevision,
    pub build: String,
    pub root: ModuleId,
    pub modules: BTreeMap<ModuleId, ModuleDescription>,
    pub nodes: BTreeMap<NodeId, NodeDescription>,
    pub ports: BTreeMap<PortId, PortDescription>,
}

impl Description {
    pub fn find(&self, path: &str) -> Option<&NodeId> {
        self.nodes
            .iter()
            .find(|(_, node)| node.path == path)
            .map(|(id, _)| id)
    }

    pub fn find_module(&self, path: &str) -> Option<&ModuleId> {
        self.modules
            .iter()
            .find(|(_, module)| module.path == path)
            .map(|(id, _)| id)
    }
}

#[doc(hidden)]
pub struct OperationFailure {
    pub(crate) message: String,
    pub(crate) diagnostic: Option<Erased>,
    pub(crate) rust_type: Option<&'static str>,
}

impl From<String> for OperationFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            diagnostic: None,
            rust_type: None,
        }
    }
}

type Operation = dyn Fn(&[&Erased]) -> std::result::Result<Erased, OperationFailure> + Send + Sync;
type Validator = dyn Fn(&Erased) -> Result<()> + Send + Sync;

pub(crate) struct CompiledNode {
    pub type_id: TypeId,
    pub codec: Option<Codec>,
    pub default: Option<Erased>,
    pub validator: Option<Arc<Validator>>,
    pub operation: Option<Arc<Operation>>,
    pub configuration_signature: Option<blake3::Hash>,
    pub callable_type: Option<TypeId>,
}

#[derive(Clone)]
pub struct Graph(Arc<Compiled>);
struct Compiled {
    owner: u64,
    description: Arc<Description>,
    order: Vec<NodeId>,
    by_slot: Vec<NodeId>,
    by_id: BTreeMap<NodeId, usize>,
    nodes: BTreeMap<NodeId, CompiledNode>,
    consumers: BTreeMap<NodeId, BTreeSet<NodeId>>,
    registry: crate::value::Registry,
}

impl Graph {
    pub fn build<M>(define: impl FnOnce(&mut GraphBuilder) -> Result<M>) -> Result<(Self, M)> {
        let mut builder = GraphBuilder::new();
        let interface = define(&mut builder)?;
        Ok((builder.compile()?, interface))
    }

    pub fn description(&self) -> &Description {
        &self.0.description
    }
    pub fn revision(&self) -> &GraphRevision {
        &self.description().revision
    }
    pub fn order(&self) -> &[NodeId] {
        &self.0.order
    }

    pub fn dependencies<T: Value>(&self, node: impl Into<Node<T>>) -> Result<&[NodeId]> {
        Ok(&self.description().nodes[self.node_id(node)?].dependencies)
    }

    /// Return all transitive consumers of a node, excluding the node itself.
    pub fn downstream<T: Value>(&self, node: impl Into<Node<T>>) -> Result<BTreeSet<NodeId>> {
        let id = self.node_id(node)?;
        let mut affected = self.affected([id.clone()]);
        affected.remove(id);
        Ok(affected)
    }

    pub fn node_id<T: Value>(&self, node: impl Into<Node<T>>) -> Result<&NodeId> {
        let slot = node.into().raw;
        let id = self
            .0
            .by_slot
            .get(slot.index)
            .filter(|_| slot.owner == self.0.owner)
            .ok_or_else(|| query("handle belongs to another graph"))?;
        if self.compiled(id).type_id != TypeId::of::<T>() {
            return Err(query("incompatible handle schema"));
        }
        Ok(id)
    }

    pub fn rebind<T: Value>(&self, id: &NodeId) -> Result<Node<T>> {
        let &index = self
            .0
            .by_id
            .get(id)
            .ok_or_else(|| query(format!("unknown node {id}")))?;
        if self.compiled(id).type_id != TypeId::of::<T>() {
            return Err(query(format!(
                "incompatible schema for {}",
                self.description().nodes[id].path
            )));
        }
        Ok(Node::new(Slot {
            owner: self.0.owner,
            index,
        }))
    }

    pub fn rebind_input<T: Value>(&self, id: &NodeId) -> Result<Input<T>> {
        let node = self.rebind(id)?;
        if self.description().nodes[id].input.is_none() {
            return Err(query(format!(
                "{} is not an input",
                self.description().nodes[id].path
            )));
        }
        Ok(Input(node))
    }

    /// Rebind using a previous graph's handle and persistent schema.
    pub fn refresh<T: Value>(&self, previous: &Graph, node: impl Into<Node<T>>) -> Result<Node<T>> {
        let id = previous.node_id(node)?;
        let descriptor = &previous.description().nodes[id];
        let refreshed = self.rebind(id)?;
        let next = &self.description().nodes[id];
        if next.schema != descriptor.schema || next.input.is_some() != descriptor.input.is_some() {
            return Err(query(format!("incompatible schema for {}", next.path)));
        }
        Ok(refreshed)
    }

    pub fn refresh_input<T: Value>(&self, previous: &Graph, input: Input<T>) -> Result<Input<T>> {
        Ok(Input(self.refresh(previous, input)?))
    }

    pub(crate) fn owner(&self) -> u64 {
        self.0.owner
    }
    pub(crate) fn description_arc(&self) -> Arc<Description> {
        self.0.description.clone()
    }
    pub(crate) fn compiled(&self, id: &NodeId) -> &CompiledNode {
        &self.0.nodes[id]
    }
    pub(crate) fn codec(&self, id: TypeId) -> Option<&Codec> {
        self.0.registry.codecs.get(&id)
    }

    pub(crate) fn affected(&self, seeds: impl IntoIterator<Item = NodeId>) -> BTreeSet<NodeId> {
        let mut affected = BTreeSet::new();
        let mut stack: Vec<_> = seeds.into_iter().collect();
        while let Some(id) = stack.pop() {
            if affected.insert(id.clone()) {
                stack.extend(self.0.consumers.get(&id).into_iter().flatten().cloned());
            }
        }
        affected
    }

    pub(crate) fn required(
        &self,
        seeds: impl IntoIterator<Item = NodeId>,
    ) -> Result<BTreeSet<NodeId>> {
        let mut required = BTreeSet::new();
        let mut stack: Vec<_> = seeds.into_iter().collect();
        while let Some(id) = stack.pop() {
            let node = self
                .description()
                .nodes
                .get(&id)
                .ok_or_else(|| query(format!("unknown node {id}")))?;
            if required.insert(id) {
                stack.extend(node.dependencies.iter().cloned());
            }
        }
        Ok(required)
    }
}
