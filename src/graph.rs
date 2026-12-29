//! Typed graph construction, immutable topology, and graph inspection.

mod adapter;
mod builder;
mod inspect;
mod keyed;

pub use adapter::{Arguments, Dependency, KeyedProjection, Projection};
pub use builder::{BuildLimits, GraphBuilder};
pub use inspect::Inspection;
pub use keyed::{KeyedEntry, KeyedList};

use builder::check_names;
pub(crate) use builder::node_id;

use crate::{
    Result, query,
    value::{Erased, ErasedCodec, Value},
};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::{
    any::TypeId,
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    marker::PhantomData,
    sync::Arc,
};

macro_rules! id {
    ($name:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Arc<str>);

        impl $name {
            fn new(id: String) -> Self {
                Self(id.into())
            }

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
pub struct Param<T>(Node<T>);
impl<T> Copy for Param<T> {}
impl<T> Clone for Param<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> fmt::Debug for Param<T> {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt.debug_tuple("Param").field(&self.0).finish()
    }
}
impl<T> Param<T> {
    pub fn node(self) -> Node<T> {
        self.0
    }
}
impl<T> From<Param<T>> for Node<T> {
    fn from(value: Param<T>) -> Self {
        value.node()
    }
}

#[derive(Clone, Debug)]
pub struct Module {
    owner: GraphRevisionId,
    /// Position in declaration order.
    index: usize,
    id: ModuleId,
    root: bool,
    path: String,
    depth: usize,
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
    fn bind(builder: &mut GraphBuilder, interface: &Self, params: Self::Bindings) -> Result<()>;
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

/// A structural collection addressed by stable member keys.
///
/// Each member has a unique, nonempty key within its collection. Declaration
/// order determines traversal and projection order. Use the key to follow a
/// member across renames and reordering.
#[derive(Debug)]
pub struct ModuleCollection<M> {
    owner: GraphRevisionId,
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

    /// Traverse in compiled order with names from the same graph as the
    /// member interfaces.
    pub fn entries<'a>(
        &'a self,
        graph: &'a Graph,
    ) -> Result<impl ExactSizeIterator<Item = ModuleEntry<'a, M>> + DoubleEndedIterator + 'a> {
        let members = self.compiled_members(graph)?;
        Ok(members
            .iter()
            .take(self.len())
            .enumerate()
            .map(move |(position, id)| self.entry_at(graph, position, id)))
    }

    /// Look up a compiled member by stable key, returning `None` if it is absent.
    ///
    /// Returns a foreign-handle error when the collection belongs to a
    /// different graph revision.
    pub fn entry<'a>(&'a self, graph: &'a Graph, key: &str) -> Result<Option<ModuleEntry<'a, M>>> {
        let members = self.compiled_members(graph)?;
        Ok(self
            .index
            .get(key)
            .map(|&position| self.entry_at(graph, position, &members[position])))
    }

    fn compiled_members<'a>(&self, graph: &'a Graph) -> Result<&'a [ModuleId]> {
        if self.owner != graph.revision_id() {
            return Err(crate::Error::ForeignHandle {
                expected: graph.revision_id(),
                actual: self.owner,
            });
        }
        Ok(graph.description().modules[&self.id]
            .members
            .as_deref()
            .expect("compiled collection"))
    }

    fn entry_at<'a>(
        &'a self,
        graph: &'a Graph,
        position: usize,
        id: &'a ModuleId,
    ) -> ModuleEntry<'a, M> {
        ModuleEntry {
            position,
            module: &self.members[position].1,
            id,
            metadata: &graph.description().modules[id],
        }
    }

    pub fn project<T: Value>(&self, select: impl Fn(&M) -> Node<T>) -> Projection<T> {
        Projection::new(
            self.iter()
                .map(|(key, member)| (key.to_owned(), select(member))),
        )
    }

    fn new(module: &Module) -> Self {
        Self {
            owner: module.owner,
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

/// A member's typed interface and descriptive metadata in a compiled graph.
pub struct ModuleEntry<'a, M> {
    position: usize,
    module: &'a M,
    id: &'a ModuleId,
    metadata: &'a ModuleDescription,
}

impl<'a, M> ModuleEntry<'a, M> {
    pub fn key(&self) -> &'a str {
        &self.metadata.local_key
    }

    pub fn name(&self) -> &'a str {
        &self.metadata.name
    }

    /// The member's zero-based position in this graph revision. Use
    /// [`key`](Self::key) for identity across revisions.
    pub fn position(&self) -> usize {
        self.position
    }

    pub fn module_id(&self) -> &'a ModuleId {
        self.id
    }

    pub fn module(&self) -> &'a M {
        self.module
    }
}

#[derive(Clone, Copy, Debug)]
pub struct NodeOptions<'a> {
    pub implementation: &'a str,
    pub public: bool,
}
impl<'a> NodeOptions<'a> {
    pub const fn new(implementation: &'a str) -> Self {
        Self {
            implementation,
            public: true,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ParamOptions<'a> {
    pub node: NodeOptions<'a>,
    pub label: &'a str,
    pub description: &'a str,
}
impl Default for ParamOptions<'_> {
    fn default() -> Self {
        Self {
            node: NodeOptions::new("param@1"),
            label: "",
            description: "",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParamDescription {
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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub local_key: String,
    pub module: ModuleId,
    pub schema: Option<String>,
    pub rust_type: String,
    pub implementation: String,
    pub callable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<String>,
    /// Binding is conservatively scoped to this in-memory compilation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_binding: bool,
    pub public: bool,
    /// Present if any module publishes this canonical node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_shape: Option<crate::PublishedShape>,
    #[serde(alias = "input")]
    pub param: Option<ParamDescription>,
    #[serde(default)]
    pub constant: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::persistence::optional_json"
    )]
    pub constant_value: Option<Json>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_encoding_error: Option<String>,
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

impl NodeDescription {
    /// Both describe the same kind of value in the same module.
    pub(crate) fn matches_value(&self, old: &Self) -> bool {
        self.module == old.module
            && self.schema == old.schema
            && (self.schema.is_some() || self.rust_type == old.rust_type)
            && self.param.is_some() == old.param.is_some()
            && self.constant == old.constant
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Entry {
    Module(ModuleId),
    #[serde(alias = "Input")]
    Param(NodeId),
    Constant(NodeId),
    Computation(NodeId),
    Alias(PortId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleDescription {
    pub path: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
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
    /// Explicit local results in declaration order. Child modules keep their own lists.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub published: Vec<NodeId>,
}

impl ModuleDescription {
    pub(crate) fn matches_contract(
        &self,
        definition: &str,
        schema_version: u32,
        parent: Option<&ModuleId>,
        collection: bool,
    ) -> bool {
        self.definition == definition
            && self.schema_version == schema_version
            && self.parent.as_ref() == parent
            && self.members.is_some() == collection
    }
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

impl PortDescription {
    pub(crate) fn same_binding(&self, other: &Self) -> bool {
        self.binding == other.binding
            && self.schema == other.schema
            && self.rust_type == other.rust_type
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Description {
    pub revision: GraphRevision,
    pub build: String,
    /// Application-provided identity covering the relevant transitive build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_identity: Option<String>,
    /// Opaque identity of the application resource bindings used to compile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_context: Option<uuid::Uuid>,
    pub root: ModuleId,
    pub modules: BTreeMap<ModuleId, ModuleDescription>,
    pub nodes: BTreeMap<NodeId, NodeDescription>,
    pub ports: BTreeMap<PortId, PortDescription>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuildCompatibility {
    Same,
    Changed,
    #[default]
    Unverified,
}

impl BuildCompatibility {
    pub(crate) fn compare(
        a_label: &str,
        a_identity: Option<&str>,
        b_label: &str,
        b_identity: Option<&str>,
    ) -> Self {
        match (a_identity, b_identity) {
            (Some(a), Some(b)) if a == b => Self::Same,
            (Some(_), Some(_)) => Self::Changed,
            _ if a_label != b_label => Self::Changed,
            _ => Self::Unverified,
        }
    }
}

impl Description {
    pub(crate) fn compatible_node(&self, previous: &Self, id: &NodeId) -> bool {
        let Some((old, new)) = previous.nodes.get(id).zip(self.nodes.get(id)) else {
            return false;
        };
        if !new.matches_value(old) {
            return false;
        }
        self.owner_ancestry_matches(&new.module, |id, new| {
            previous.modules.get(id).is_some_and(|old| {
                new.matches_contract(
                    &old.definition,
                    old.schema_version,
                    old.parent.as_ref(),
                    old.members.is_some(),
                )
            })
        })
    }

    pub(crate) fn owner_ancestry_matches(
        &self,
        owner: &ModuleId,
        mut matches: impl FnMut(&ModuleId, &ModuleDescription) -> bool,
    ) -> bool {
        let mut current = Some(owner);
        let mut seen = BTreeSet::new();
        while let Some(id) = current {
            if !seen.insert(id) {
                return false;
            }
            let Some(module) = self.modules.get(id) else {
                return false;
            };
            if !matches(id, module) {
                return false;
            }
            current = module.parent.as_ref();
        }
        true
    }

    pub(crate) fn fingerprint(&mut self) -> Result<GraphRevision> {
        #[derive(Serialize)]
        struct Fingerprint<'a> {
            #[serde(flatten)]
            graph: &'a Description,
            // Preserve the graph fingerprint of models that never declared a rule.
            validations: serde_json::Map<String, Json>,
        }

        // The serialized description also carries annotations for inspection.
        // Leave those out of the content hashed for graph matching.
        let revision = std::mem::take(&mut self.revision.0);
        let module_annotations: Vec<_> = self
            .modules
            .values_mut()
            .map(|module| {
                (
                    std::mem::take(&mut module.label),
                    std::mem::take(&mut module.description),
                )
            })
            .collect();
        let node_annotations: Vec<_> = self
            .nodes
            .values_mut()
            .map(|node| {
                (
                    std::mem::take(&mut node.label),
                    std::mem::take(&mut node.description),
                )
            })
            .collect();
        let annotations: Vec<_> = self
            .nodes
            .values_mut()
            .filter_map(|node| node.param.as_mut())
            .map(|param| {
                (
                    std::mem::take(&mut param.label),
                    std::mem::take(&mut param.description),
                )
            })
            .collect();
        let context = self.resource_context.take();
        // Hash in chunks instead of holding the whole encoded graph.
        let mut encoded = std::io::BufWriter::with_capacity(1 << 16, blake3::Hasher::new());
        let written = serde_json::to_writer(
            &mut encoded,
            &Fingerprint {
                graph: self,
                validations: serde_json::Map::new(),
            },
        );
        self.resource_context = context;
        self.revision.0 = revision;
        for (module, (label, description)) in self.modules.values_mut().zip(module_annotations) {
            module.label = label;
            module.description = description;
        }
        for (node, (label, description)) in self.nodes.values_mut().zip(node_annotations) {
            node.label = label;
            node.description = description;
        }
        for (param, (label, description)) in self
            .nodes
            .values_mut()
            .filter_map(|node| node.param.as_mut())
            .zip(annotations)
        {
            param.label = label;
            param.description = description;
        }
        written?;
        let hash = encoded
            .into_inner()
            .map_err(|error| error.into_error())?
            .finalize();
        Ok(GraphRevision(hash.to_hex().as_str().into()))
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
#[derive(Clone)]
pub struct OperationFailure {
    pub(crate) message: String,
    pub(crate) sources: Vec<String>,
    pub(crate) diagnostic: Option<Erased>,
    pub(crate) rust_type: Option<&'static str>,
}

impl From<String> for OperationFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            sources: Vec::new(),
            diagnostic: None,
            rust_type: None,
        }
    }
}

/// What an operation may return for a `Node<T>`: a value, or a value with
/// diagnostics in [Computed].
pub trait Output<T>: 'static {
    #[doc(hidden)]
    fn computed(self) -> Computed<T>;
}

impl<T: Value> Output<T> for T {
    fn computed(self) -> Computed<T> {
        Computed::new(self)
    }
}

impl<T: Value> Output<T> for Computed<T> {
    fn computed(self) -> Computed<T> {
        self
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
/// Whether two values of one node are interchangeable for its consumers.
pub(crate) type Interchangeable = fn(&Erased, &Erased) -> bool;

#[derive(Clone)]
pub(crate) enum Computation {
    Apply(Arc<Operation>),
    Conditional(Arc<BranchSelector>),
}

#[derive(PartialEq, Eq)]
enum CallableBinding {
    Static(TypeId),
    Declared(TypeId, String),
    Local(TypeId, GraphRevisionId),
}

#[derive(PartialEq, Eq)]
pub(crate) struct OperationSignature {
    origin: Arc<BuildOrigin>,
    module_contract: ModuleContract,
    implementation: String,
    callable: CallableBinding,
    pub(crate) output_type: TypeId,
    pub(crate) output_schema: Option<String>,
    configuration: Option<String>,
    fallible: bool,
    conditional: bool,
    arguments: Vec<Argument>,
}

/// The code release that every signature in a graph shares.
#[derive(PartialEq, Eq)]
struct BuildOrigin {
    build: String,
    identity: Option<String>,
}

impl BuildOrigin {
    fn new(build: &str, identity: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            build: build.into(),
            identity: identity.map(str::to_owned),
        })
    }
}

/// Definitions and schema versions of a module and its ancestors.
type ModuleContract = Arc<[(String, u32)]>;

impl OperationSignature {
    pub(crate) fn same_implementation(&self, candidate: &Self) -> bool {
        self.origin == candidate.origin
            && self.module_contract == candidate.module_contract
            && self.implementation == candidate.implementation
            && self.callable == candidate.callable
            && self.configuration == candidate.configuration
            && self.fallible == candidate.fallible
            && self.conditional == candidate.conditional
    }
}

pub(crate) struct CompiledNode {
    /// Handle slot of the declaration.
    pub slot: usize,
    /// Hash of the stable identity, shared by every compilation.
    pub id_hash: u64,
    pub type_id: TypeId,
    pub codec: Option<ErasedCodec>,
    pub default: Option<Erased>,
    pub constant: Option<(Erased, uuid::Uuid)>,
    pub operation: Option<Computation>,
    pub signature: Option<Arc<OperationSignature>>,
    /// Indices of the operation's arguments, including repeats.
    pub arguments: Vec<u32>,
    pub cutoff: Option<Interchangeable>,
}

impl CompiledNode {
    pub fn is_conditional(&self) -> bool {
        matches!(self.operation, Some(Computation::Conditional(_)))
    }

    /// Arguments the operation observes. A conditional observes its selector
    /// and, once an arm is chosen, that arm's value.
    pub fn operands(&self, branch: Option<u32>) -> impl Iterator<Item = u32> + Clone {
        let arm = branch.map(|arm| self.arguments[arm as usize + 1]);
        let known = if self.is_conditional() {
            &self.arguments[..1]
        } else {
            &self.arguments[..]
        };
        known.iter().copied().chain(arm)
    }
}

#[derive(Clone)]
pub struct Graph(Arc<Compiled>);
#[derive(Clone, Copy)]
pub(crate) struct Publisher {
    target: Target,
    binding: crate::engine::ResultBinding,
    shape: fn() -> crate::PublishedShape,
    pub read: fn(&Erased) -> Result<crate::PublishedValue>,
}

struct Compiled {
    publishers: HashMap<NodeId, Publisher>,
    owner: GraphRevisionId,
    description: Arc<Description>,
    /// Topological order. A node's index is its position here.
    order: Vec<NodeId>,
    nodes: Vec<CompiledNode>,
    by_slot: Vec<u32>,
    by_id: HashMap<NodeId, u32>,
    /// Immediate potential consumers of each node, in identity order.
    consumers: Vec<Vec<u32>>,
    registry: crate::value::Registry,
}

impl Graph {
    pub fn build<M>(define: impl FnOnce(&mut GraphBuilder) -> Result<M>) -> Result<(Self, M)> {
        Self::build_with_context(crate::ExecutionContext::new(), define)
    }

    pub fn build_with_context<M>(
        context: crate::ExecutionContext,
        define: impl FnOnce(&mut GraphBuilder) -> Result<M>,
    ) -> Result<(Self, M)> {
        let mut builder = GraphBuilder::with_context(context);
        let interface = define(&mut builder)?;
        Ok((builder.compile()?, interface))
    }

    /// Discover a module's own results without requesting them.
    pub fn published(&self, module: &ModuleId) -> Result<&[NodeId]> {
        Ok(&self.inspect_module(module)?.published)
    }

    pub fn published_targets(&self, module: &ModuleId) -> Result<crate::Targets> {
        Ok(crate::Targets(
            self.published(module)?
                .iter()
                .map(|id| self.0.publishers[id].target)
                .collect(),
        ))
    }

    /// Request what every module publishes, including inner modules whose
    /// results the root's own list leaves out.
    pub fn all_published(&self) -> crate::Targets {
        let modules = self.description().modules.values();
        let published = modules.flat_map(|module| &module.published);
        crate::Targets(published.map(|id| self.0.publishers[id].target).collect())
    }

    /// Request just one published result, selected at runtime.
    pub fn published_target(&self, id: &NodeId) -> Result<crate::Targets> {
        Ok(crate::Targets(vec![self.publisher(id)?.target]))
    }

    pub(crate) fn publisher(&self, id: &NodeId) -> Result<&Publisher> {
        self.0
            .publishers
            .get(id)
            .ok_or_else(|| query(format!("unpublished node {id}")))
    }

    #[doc(hidden)]
    pub fn published_binding(&self, id: &NodeId) -> Result<crate::engine::ResultBinding> {
        Ok(self.publisher(id)?.binding)
    }

    pub fn description(&self) -> &Description {
        &self.0.description
    }
    /// Fingerprint of the recorded model structure, excluding labels and descriptions.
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

    /// Return the immediate potential consumers of this handle.
    pub fn consumers<T: Value>(
        &self,
        node: impl Into<Node<T>>,
    ) -> Result<impl Iterator<Item = &NodeId>> {
        let consumers = &self.0.consumers[self.node_index(node)? as usize];
        Ok(consumers.iter().map(|&index| self.id_at(index)))
    }

    /// Return all transitive consumers of a node, excluding the node itself.
    pub fn downstream<T: Value>(&self, node: impl Into<Node<T>>) -> Result<BTreeSet<NodeId>> {
        let index = self.node_index(node)?;
        let mut affected = BTreeSet::new();
        let mut stack = vec![index];
        while let Some(index) = stack.pop() {
            for &consumer in &self.0.consumers[index as usize] {
                if affected.insert(consumer) {
                    stack.push(consumer);
                }
            }
        }
        Ok(affected
            .into_iter()
            .map(|index| self.id_at(index).clone())
            .collect())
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

    /// Inspect a canonical value's declaration using a checked typed handle.
    pub fn inspect_node<T: Value>(&self, node: impl Into<Node<T>>) -> Result<&NodeDescription> {
        Ok(&self.description().nodes[self.node_id(node)?])
    }

    pub(crate) fn node_index<T: Value>(&self, node: impl Into<Node<T>>) -> Result<u32> {
        self.target_index(node.into().target())
    }

    pub(crate) fn target_id(&self, target: Target) -> Result<&NodeId> {
        Ok(self.id_at(self.target_index(target)?))
    }

    fn target_index(&self, Target(slot, expected): Target) -> Result<u32> {
        if slot.owner != self.0.owner {
            return Err(crate::Error::ForeignHandle {
                expected: self.0.owner,
                actual: slot.owner,
            });
        }
        let &index = self
            .0
            .by_slot
            .get(slot.index)
            .ok_or_else(|| query("invalid graph handle slot"))?;
        if self.node_at(index).type_id != expected {
            return Err(crate::Error::IncompatibleHandle {
                path: self.description().nodes[self.id_at(index)].path.clone(),
            });
        }
        Ok(index)
    }

    /// Resolve a relative ID inside this graph, with a Rust type check. Use
    /// [Self::refresh] when the ID came from another graph revision.
    pub fn rebind<T: Value>(&self, id: &NodeId) -> Result<Node<T>> {
        let node = self
            .index(id)
            .map(|index| self.node_at(index))
            .ok_or_else(|| query(format!("unknown node {id}")))?;
        if node.type_id != TypeId::of::<T>() {
            return Err(crate::Error::IncompatibleHandle {
                path: self.description().nodes[id].path.clone(),
            });
        }
        Ok(Node::new(Slot {
            owner: self.0.owner,
            index: node.slot,
        }))
    }

    pub fn rebind_param<T: Value>(&self, id: &NodeId) -> Result<Param<T>> {
        let node = self.rebind(id)?;
        if self.description().nodes[id].param.is_none() {
            return Err(crate::Error::ReadOnlyHandle {
                path: self.description().nodes[id].path.clone(),
            });
        }
        Ok(Param(node))
    }

    /// Rebind using a previous graph's handle and declared schemas. At a
    /// scenario boundary, use `Scenario::refresh` to also check lineage.
    pub fn refresh<T: Value>(&self, previous: &Graph, node: impl Into<Node<T>>) -> Result<Node<T>> {
        let id = previous.node_id(node)?;
        let refreshed = self.rebind(id)?;
        if !self.compatible_node(previous, id) {
            return Err(crate::Error::IncompatibleHandle {
                path: self.description().nodes[id].path.clone(),
            });
        }
        Ok(refreshed)
    }

    pub fn refresh_param<T: Value>(&self, previous: &Graph, param: Param<T>) -> Result<Param<T>> {
        Ok(Param(self.refresh(previous, param)?))
    }

    pub(crate) fn compatible_node(&self, previous: &Graph, id: &NodeId) -> bool {
        self.description()
            .compatible_node(previous.description(), id)
            && previous.compiled(id).type_id == self.compiled(id).type_id
    }

    pub(crate) fn description_arc(&self) -> Arc<Description> {
        self.0.description.clone()
    }
    pub(crate) fn compiled(&self, id: &NodeId) -> &CompiledNode {
        self.node_at(self.0.by_id[id])
    }
    pub(crate) fn index(&self, id: &NodeId) -> Option<u32> {
        self.0.by_id.get(id).copied()
    }
    pub(crate) fn id_at(&self, index: u32) -> &NodeId {
        &self.0.order[index as usize]
    }
    pub(crate) fn node_at(&self, index: u32) -> &CompiledNode {
        &self.0.nodes[index as usize]
    }
    pub(crate) fn codec(&self, id: TypeId) -> Option<&ErasedCodec> {
        self.0.registry.codecs.get(&id)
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

pub(crate) fn same_bindings(a: &Description, b: &Description, ports: &[PortId]) -> bool {
    let mut pending: Vec<_> = ports.iter().collect();
    let mut seen = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if seen.insert(id) {
            let Some((a, b)) = a.ports.get(id).zip(b.ports.get(id)) else {
                return false;
            };
            if !a.same_binding(b) {
                return false;
            }
            if let Binding::Port(next) = &a.binding {
                pending.push(next);
            }
        }
    }
    true
}
