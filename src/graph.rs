//! Typed graph construction, immutable topology, and graph inspection.

mod adapter;
mod builder;
mod inspect;

pub use adapter::{Arguments, Dependency, KeyedProjection, Projection};
pub use builder::GraphBuilder;
pub use inspect::Inspection;

use crate::{
    Result, query,
    value::{Codec, Compare, Erased, Value},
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

/// Type-erased identity of a checked typed handle, for heterogeneous requests.
#[derive(Clone, Copy)]
pub(crate) struct Target(Slot, TypeId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Slot {
    owner: GraphRevisionId,
    index: usize,
}

/// A read-only typed handle scoped to one compiled graph.
pub struct Node<T> {
    raw: Slot,
    marker: PhantomData<fn(T) -> T>,
}

/// Unique identity of one in-memory graph compilation, even if its description
/// has the same fingerprint as another compilation.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct GraphRevisionId(uuid::Uuid);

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

impl<T: Value> Node<T> {
    pub(crate) fn target(self) -> Target {
        Target(self.raw, TypeId::of::<T>())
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
    owner: GraphRevisionId,
    id: ModuleId,
    root: bool,
    path: String,
}
impl Module {
    pub fn module_id(&self) -> &ModuleId {
        &self.id
    }
    pub fn is_root(&self) -> bool {
        self.root
    }
}

/// Construction protocol for a reusable module. A declaration reserves its
/// interface and incoming ports. Bindings may refer to later declarations or
/// other members of the same collection.
pub trait ModuleDefinition: Sized {
    /// Construction arguments, with `()` in positions reserved for ports.
    type Construction;
    /// Typed dependency bindings, with `()` in construction argument positions.
    type Bindings;
    const DEFINITION: &'static str;
    const SCHEMA_VERSION: u32 = 1;

    fn declare(
        builder: &mut GraphBuilder,
        scope: Module,
        config: Self::Construction,
    ) -> Result<Self>;
    fn bind(builder: &mut GraphBuilder, interface: &Self, inputs: Self::Bindings) -> Result<()>;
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
    path: String,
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
            .ok_or_else(|| {
                query(format!(
                    "unknown collection member {key:?} in {}",
                    self.path
                ))
            })
    }

    #[doc(hidden)]
    pub fn __build_member(&self, key: &str) -> Result<&M> {
        self.get(key)
            .map_err(|error| crate::build(error.to_string()))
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

    fn new(module: &Module) -> Self {
        Self {
            id: module.id.clone(),
            path: module.path.clone(),
            members: Vec::new(),
            index: BTreeMap::new(),
        }
    }

    fn push(&mut self, key: String, member: M) {
        self.index.insert(key.clone(), self.members.len());
        self.members.push((key, member));
    }
}

#[derive(Clone, Copy, Debug)]
pub struct NodeOptions<'a> {
    pub implementation: &'a str,
    pub public: bool,
    pub output: bool,
}
impl<'a> NodeOptions<'a> {
    pub const fn new(implementation: &'a str) -> Self {
        Self {
            implementation,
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
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Argument {
    Scalar(NodeId),
    Ordered(#[serde(deserialize_with = "decode_ordered_members")] Vec<(String, NodeId)>),
    Keyed(Vec<(String, NodeId)>),
}

fn decode_ordered_members<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<(String, NodeId)>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum RecordedMembers {
        WithKeys(Vec<(String, NodeId)>),
        Legacy(Vec<NodeId>),
    }

    match RecordedMembers::deserialize(deserializer)? {
        RecordedMembers::WithKeys(members) => Ok(members),
        RecordedMembers::Legacy(nodes) => {
            Ok(nodes.into_iter().map(|id| (String::new(), id)).collect())
        }
    }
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
    pub public: bool,
    pub output: bool,
    pub input: Option<InputDescription>,
    #[serde(default)]
    pub constant: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::persistence::optional_json"
    )]
    pub constant_value: Option<Json>,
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
    #[serde(default)]
    pub conditional: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Entry {
    Module(ModuleId),
    Input(NodeId),
    Constant(NodeId),
    Computation(NodeId),
    Alias(PortId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleDescription {
    pub path: String,
    pub name: String,
    pub local_key: String,
    pub definition: String,
    #[serde(
        default = "initial_schema_version",
        skip_serializing_if = "is_initial_schema"
    )]
    pub schema_version: u32,
    pub parent: Option<ModuleId>,
    pub entries: BTreeMap<String, Entry>,
    pub members: Option<Vec<ModuleId>>,
}

fn initial_schema_version() -> u32 {
    1
}

fn is_initial_schema(version: &u32) -> bool {
    *version == initial_schema_version()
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
    #[serde(default)]
    pub alias: bool,
    #[serde(default)]
    pub public: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Description {
    pub revision: GraphRevision,
    pub build: String,
    pub root: ModuleId,
    pub modules: BTreeMap<ModuleId, ModuleDescription>,
    pub nodes: BTreeMap<NodeId, NodeDescription>,
    pub ports: BTreeMap<PortId, PortDescription>,
    #[serde(default)]
    pub validations: BTreeMap<String, Vec<Argument>>,
}

impl Description {
    pub(crate) fn fingerprint(&mut self) -> Result<GraphRevision> {
        // The serialized description also carries annotations for inspection.
        // Leave those out of the content hashed for graph matching.
        let revision = std::mem::take(&mut self.revision.0);
        let annotations: Vec<_> = self
            .nodes
            .values_mut()
            .filter_map(|node| node.input.as_mut())
            .map(|input| {
                (
                    std::mem::take(&mut input.label),
                    std::mem::take(&mut input.description),
                )
            })
            .collect();
        let encoded = serde_json::to_vec(self);
        self.revision.0 = revision;
        for (input, (label, description)) in self
            .nodes
            .values_mut()
            .filter_map(|node| node.input.as_mut())
            .zip(annotations)
        {
            input.label = label;
            input.description = description;
        }
        Ok(GraphRevision(blake3::hash(&encoded?).to_hex().to_string()))
    }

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

/// A domain observation that accompanies a successful value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub code: String,
    pub message: String,
    pub details: Option<Json>,
}

/// A successful computation with optional domain observations.
pub struct Computed<T> {
    pub value: T,
    pub diagnostics: Vec<Diagnostic>,
}

impl<T> Computed<T> {
    pub fn new(value: T) -> Self {
        Self {
            value,
            diagnostics: Vec::new(),
        }
    }

    fn erase(self) -> ComputedValue
    where
        T: Value,
    {
        ComputedValue {
            value: Arc::new(self.value),
            diagnostics: self.diagnostics,
        }
    }
}

#[doc(hidden)]
pub struct ComputedValue {
    pub(crate) value: Erased,
    pub(crate) diagnostics: Vec<Diagnostic>,
}

type Operation =
    dyn Fn(&[&Erased]) -> std::result::Result<ComputedValue, OperationFailure> + Send + Sync;
type BranchSelector = dyn Fn(&Erased) -> Result<usize> + Send + Sync;

#[derive(Clone)]
pub(crate) enum Computation {
    Apply(Arc<Operation>),
    Conditional(Arc<BranchSelector>),
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct OperationSignature {
    build: String,
    module_definition: String,
    module_schema_version: u32,
    implementation: String,
    callable: Option<TypeId>,
    output_type: TypeId,
    output_schema: Option<String>,
    configuration: Option<String>,
    fallible: bool,
    conditional: bool,
    arguments: Vec<Argument>,
}

impl OperationSignature {
    fn new(
        build: &str,
        module: &ModuleDescription,
        node: &NodeDescription,
        callable: Option<TypeId>,
        output_type: TypeId,
        configuration: Option<String>,
    ) -> Self {
        Self {
            build: build.into(),
            module_definition: module.definition.clone(),
            module_schema_version: module.schema_version,
            implementation: node.implementation.clone(),
            callable,
            output_type,
            output_schema: node.schema.clone(),
            configuration,
            fallible: node.fallible,
            conditional: node.conditional,
            arguments: node.arguments.clone(),
        }
    }

    pub(crate) fn same_implementation(&self, candidate: &Self) -> bool {
        self.build == candidate.build
            && self.module_definition == candidate.module_definition
            && self.module_schema_version == candidate.module_schema_version
            && self.implementation == candidate.implementation
            && self.callable == candidate.callable
            && self.configuration == candidate.configuration
            && self.fallible == candidate.fallible
            && self.conditional == candidate.conditional
    }
}

pub(crate) struct CompiledNode {
    pub type_id: TypeId,
    pub codec: Option<Codec>,
    pub default: Option<Erased>,
    pub constant: Option<(Erased, uuid::Uuid)>,
    pub operation: Option<Computation>,
    pub signature: Option<Arc<OperationSignature>>,
    pub argument_nodes: Vec<NodeId>,
}

pub(crate) struct CandidateValidator {
    pub path: String,
    pub dependencies: Vec<NodeId>,
    pub operation: Arc<Operation>,
}

#[derive(Clone)]
pub struct Graph(Arc<Compiled>);
struct Compiled {
    owner: GraphRevisionId,
    description: Arc<Description>,
    order: Vec<NodeId>,
    by_slot: Vec<NodeId>,
    by_id: BTreeMap<NodeId, usize>,
    nodes: BTreeMap<NodeId, CompiledNode>,
    consumers: BTreeMap<NodeId, BTreeSet<NodeId>>,
    registry: crate::value::Registry,
    validations: Vec<CandidateValidator>,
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
    /// Fingerprint of the recorded model structure, excluding input labels and descriptions.
    pub fn revision(&self) -> &GraphRevision {
        &self.description().revision
    }

    pub fn revision_id(&self) -> GraphRevisionId {
        self.0.owner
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

    /// Return all transitive potential dependencies, excluding the node itself.
    pub fn upstream<T: Value>(&self, node: impl Into<Node<T>>) -> Result<BTreeSet<NodeId>> {
        let id = self.node_id(node)?;
        let mut required = self.required([id.clone()])?;
        required.remove(id);
        Ok(required)
    }

    /// Inspect one organizational module by persistent identity.
    pub fn inspect_module(&self, id: &ModuleId) -> Result<&ModuleDescription> {
        self.description()
            .modules
            .get(id)
            .ok_or_else(|| query(format!("unknown module {id}")))
    }

    pub fn node_id<T: Value>(&self, node: impl Into<Node<T>>) -> Result<&NodeId> {
        self.target_id(node.into().target())
    }

    pub(crate) fn target_id(&self, Target(slot, expected): Target) -> Result<&NodeId> {
        let id = self
            .0
            .by_slot
            .get(slot.index)
            .filter(|_| slot.owner == self.0.owner)
            .ok_or_else(|| query("handle belongs to another graph"))?;
        if self.compiled(id).type_id != expected {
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
        if next.schema != descriptor.schema
            || next.input.is_some() != descriptor.input.is_some()
            || next.constant != descriptor.constant
        {
            return Err(query(format!("incompatible schema for {}", next.path)));
        }
        Ok(refreshed)
    }

    pub fn refresh_input<T: Value>(&self, previous: &Graph, input: Input<T>) -> Result<Input<T>> {
        Ok(Input(self.refresh(previous, input)?))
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

    pub(crate) fn comparator(&self, id: TypeId) -> Option<&Compare> {
        self.0.registry.comparators.get(&id).map(Arc::as_ref)
    }

    pub(crate) fn validations(&self) -> &[CandidateValidator] {
        &self.0.validations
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
