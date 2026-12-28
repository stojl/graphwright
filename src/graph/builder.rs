use super::{
    adapter::{Shape, Slots, domain_error, foreign_error},
    *,
};
use crate::identity::occurrence;
use crate::{
    build,
    value::{ErasedCodec, Registry, downcast},
};
use std::{any::type_name, cmp::Reverse, collections::BinaryHeap};

fn child_id(parent: &str, kind: char, key: &str) -> String {
    format!("{parent}/{kind}{}:{key}", key.len())
}

/// The identity of a param or node with this key.
pub(crate) fn node_id(module: &ModuleId, key: &str) -> NodeId {
    NodeId::new(child_id(module.as_str(), 'n', key))
}

fn child_path(parent: &str, name: &str) -> String {
    let mut chars = name.chars();
    if chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
        && chars.all(|c| c == '_' || c.is_alphanumeric())
    {
        if parent.is_empty() {
            name.into()
        } else {
            format!("{parent}.{name}")
        }
    } else {
        format!("{parent}[{}]", serde_json::to_string(name).unwrap())
    }
}

struct PendingNode {
    id: NodeId,
    /// Position of the owning module.
    module: usize,
    metadata: NodeDescription,
    default: Option<Erased>,
    constant: Option<Erased>,
    arguments: Vec<Slots>,
    operation: Option<Computation>,
    configuration_signature: Option<String>,
    callable: Option<(TypeId, bool)>,
    cutoff: Option<Interchangeable>,
}

struct PendingModule {
    id: ModuleId,
    metadata: ModuleDescription,
    parent: Option<usize>,
    /// Positions of a collection's members, in order.
    members: Vec<usize>,
    publishers: Vec<Publisher>,
    keys: BTreeSet<String>,
    ports: BTreeSet<String>,
}

enum Source {
    Computed,
    Param(ParamDescription, Option<Erased>),
    Constant(Erased),
}

struct PendingPort {
    id: PortId,
    path: String,
    module: ModuleId,
    name: String,
    binding: Option<usize>,
    alias: bool,
    public: bool,
}

enum Pending {
    Node(Box<PendingNode>),
    Port(PendingPort),
}

struct TypedEntry {
    type_id: TypeId,
    rust_type: &'static str,
    entry: Pending,
    location: Option<SourceLocation>,
}

#[derive(Clone, Copy)]
struct SourceLocation {
    file: &'static str,
    line: u32,
    column: u32,
}

impl fmt::Display for SourceLocation {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}:{}:{}", self.file, self.line, self.column)
    }
}

impl TypedEntry {
    fn path(&self) -> &str {
        match &self.entry {
            Pending::Node(node) => &node.metadata.path,
            Pending::Port(port) => &port.path,
        }
    }
}

/// Finite limits for externally sized module expansion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildLimits {
    /// Combined count of modules, canonical nodes, ports, aliases and rules.
    pub entries: usize,
    /// Number of module levels, including the root.
    pub depth: usize,
}

impl Default for BuildLimits {
    fn default() -> Self {
        Self {
            entries: 1_000_000,
            depth: 128,
        }
    }
}

pub struct GraphBuilder {
    owner: GraphRevisionId,
    context: crate::ExecutionContext,
    /// Modules in declaration order, so parents precede their children.
    modules: Vec<PendingModule>,
    entries: Vec<TypedEntry>,
    registry: Registry,
    types: Vec<fn(&mut Registry) -> Result<()>>,
    build_version: Option<String>,
    build_identity: Option<String>,
    limits: BuildLimits,
}

impl Default for GraphBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl GraphBuilder {
    pub fn new() -> Self {
        Self::with_context(crate::ExecutionContext::new())
    }

    pub fn with_context(context: crate::ExecutionContext) -> Self {
        Self {
            owner: GraphRevisionId(occurrence()),
            context,
            modules: Vec::new(),
            entries: Vec::new(),
            registry: Registry::default(),
            types: Vec::new(),
            build_version: None,
            build_identity: None,
            limits: BuildLimits::default(),
        }
    }

    /// Access application bindings while wiring an operation.
    pub fn context(&self) -> &crate::ExecutionContext {
        &self.context
    }

    pub fn set_limits(&mut self, limits: BuildLimits) -> Result<()> {
        if !self.modules.is_empty() {
            return Err(build("configure graph limits before declaring the root"));
        }
        self.limits = limits;
        Ok(())
    }

    fn check_entry_limit(&self, path: &str) -> Result<()> {
        let count = self.modules.len() + self.entries.len();
        if count >= self.limits.entries {
            return Err(build(format!(
                "graph entry limit {} exceeded at {path}",
                self.limits.entries
            )));
        }
        Ok(())
    }

    fn check_depth(&self, depth: usize, path: &str) -> Result<()> {
        if depth > self.limits.depth {
            return Err(build(format!(
                "graph depth limit {} exceeded at {path}",
                self.limits.depth
            )));
        }
        Ok(())
    }

    /// Set the human-readable release label for this model.
    pub fn build_version(&mut self, version: impl Into<String>) {
        self.build_version = Some(version.into());
    }

    /// Record a build identity from the application's release process. The
    /// identity must cover model and helper code, transitive dependencies,
    /// toolchain, target, features and build options relevant to analysis.
    /// Package names and versions alone are release labels.
    pub fn build_identity(&mut self, identity: impl Into<String>) -> Result<()> {
        let identity = identity.into();
        if identity.trim().is_empty() {
            return Err(build("build identity must not be empty"));
        }
        self.build_identity = Some(identity);
        Ok(())
    }

    #[doc(hidden)]
    pub fn __default_build_version(&mut self, version: &str) {
        self.build_version.get_or_insert_with(|| version.into());
    }

    #[doc(hidden)]
    pub fn __check_template(&self, module: &Module) -> Result<()> {
        let instance = self.check_module(module)?;
        let mut parent = instance.parent;
        while let Some(index) = parent {
            let ancestor = &self.modules[index];
            if ancestor.metadata.definition == instance.metadata.definition {
                return Err(build(format!(
                    "recursive module instantiation at {}",
                    instance.metadata.path
                )));
            }
            parent = ancestor.parent;
        }
        Ok(())
    }

    pub fn root(&mut self, key: &str, name: &str, definition: &str) -> Result<Module> {
        if !self.modules.is_empty() {
            return Err(build("graph already has a root module"));
        }
        check_names(key, name)?;
        self.check_entry_limit(name)?;
        self.check_depth(1, name)?;
        if definition.is_empty() {
            return Err(build("module definition identity must be nonempty"));
        }
        let id = ModuleId::new(child_id("", 'm', key));
        let metadata = module_description(String::new(), key, name, definition, None, false);
        Ok(self.push_module(id, metadata, None, 1))
    }

    fn push_module(
        &mut self,
        id: ModuleId,
        metadata: ModuleDescription,
        parent: Option<usize>,
        depth: usize,
    ) -> Module {
        let module = Module {
            owner: self.owner,
            index: self.modules.len(),
            id: id.clone(),
            root: parent.is_none(),
            path: metadata.path.clone(),
            depth,
        };
        self.modules.push(PendingModule {
            id,
            metadata,
            parent,
            members: Vec::new(),
            publishers: Vec::new(),
            keys: BTreeSet::new(),
            ports: BTreeSet::new(),
        });
        module
    }

    pub fn module(
        &mut self,
        parent: &Module,
        key: &str,
        name: &str,
        definition: &str,
    ) -> Result<Module> {
        self.add_module(parent, key, name, definition, false)
    }

    pub fn collection(&mut self, parent: &Module, key: &str, name: &str) -> Result<Module> {
        self.add_module(parent, key, name, "collection@1", true)
    }

    /// Attach one typed interface per declared member, using its stable key.
    /// Pairs may arrive in any order. Iteration and projections follow module
    /// declaration order. Unknown, repeated and missing keys are build errors.
    pub fn collection_interfaces<M, K: AsRef<str>>(
        &self,
        collection: &Module,
        interfaces: impl IntoIterator<Item = (K, M)>,
    ) -> Result<ModuleCollection<M>> {
        let declared = self.check_module(collection)?;
        let metadata = &declared.metadata;
        if metadata.members.is_none() {
            return Err(build(format!("{} is not a collection", metadata.path)));
        }
        let keys = declared
            .members
            .iter()
            .map(|&member| self.modules[member].metadata.local_key.as_str());
        let mut by_key: HashMap<_, _> = keys.clone().map(|key| (key, None)).collect();
        for (key, interface) in interfaces {
            let key = key.as_ref();
            let slot = by_key
                .get_mut(key)
                .ok_or_else(|| build(format!("unknown member key {key:?} at {}", metadata.path)))?;
            if slot.replace(interface).is_some() {
                return Err(build(format!(
                    "duplicate interface for key {key:?} at {}",
                    metadata.path
                )));
            }
        }
        let mut typed = ModuleCollection::new(collection);
        for key in keys {
            let interface = by_key.remove(key).flatten().ok_or_else(|| {
                build(format!(
                    "missing interface for key {key:?} at {}",
                    metadata.path
                ))
            })?;
            typed.push(key.to_owned(), interface);
        }
        Ok(typed)
    }

    fn add_module(
        &mut self,
        parent: &Module,
        key: &str,
        name: &str,
        definition: &str,
        collection: bool,
    ) -> Result<Module> {
        if definition.is_empty() {
            return Err(build("module definition identity must be nonempty"));
        }
        let owner = self.check_module(parent)?;
        if let Some(&first) = owner.members.first()
            && self.modules[first].metadata.definition != definition
        {
            return Err(build(format!(
                "collection {} requires one module definition",
                owner.metadata.path
            )));
        }
        let depth = parent.depth + 1;
        self.check_depth(depth, &child_path(&parent.path, name))?;
        let path = self.check_child(parent, key, name, "module")?;
        let id = ModuleId::new(child_id(parent.id.as_str(), 'm', key));
        let index = self.modules.len();
        let owner = &mut self.modules[parent.index];
        owner
            .metadata
            .entries
            .insert(name.into(), Entry::Module(id.clone()));
        if let Some(members) = &mut owner.metadata.members {
            members.push(id.clone());
            owner.members.push(index);
        }
        let parent_id = Some(parent.id.clone());
        let metadata = module_description(path, key, name, definition, parent_id, collection);
        Ok(self.push_module(id, metadata, Some(parent.index), depth))
    }

    fn check_module(&self, module: &Module) -> Result<&PendingModule> {
        self.modules
            .get(module.index)
            .filter(|_| module.owner == self.owner)
            .ok_or_else(|| build("module belongs to another builder"))
    }

    /// Record the semantic state schema of a module template instance.
    pub fn module_schema_version(&mut self, module: &Module, version: u32) -> Result<()> {
        self.check_module(module)?;
        if version == 0 {
            return Err(build("module schema version must be positive"));
        }
        self.modules[module.index].metadata.schema_version = version;
        Ok(())
    }

    /// Attach reporting annotations to a module or collection.
    pub fn annotate_module(
        &mut self,
        module: &Module,
        label: &str,
        description: &str,
    ) -> Result<()> {
        self.check_module(module)?;
        let metadata = &mut self.modules[module.index].metadata;
        metadata.label = label.into();
        metadata.description = description.into();
        Ok(())
    }

    /// Attach reporting annotations to a canonical value.
    pub fn annotate_node<T: Value>(
        &mut self,
        node: impl Into<Node<T>>,
        label: &str,
        description: &str,
    ) -> Result<()> {
        let metadata = &mut self.pending_node(node.into().raw)?.metadata;
        let label = if label.is_empty() {
            default_label(&metadata.name)
        } else {
            label.into()
        };
        if let Some(param) = &mut metadata.param {
            param.label = label;
            param.description = description.into();
        } else {
            metadata.label = label;
            metadata.description = description.into();
        }
        Ok(())
    }

    fn check_child(
        &mut self,
        module: &Module,
        key: &str,
        name: &str,
        kind: &str,
    ) -> Result<String> {
        check_names(key, name)?;
        let path = self.check_child_name(module, name, kind)?;
        if !self.modules[module.index].keys.insert(key.into()) {
            return Err(build(format!("duplicate key {key:?} at {path}")));
        }
        Ok(path)
    }

    fn check_child_name(&self, module: &Module, name: &str, kind: &str) -> Result<String> {
        let parent = self.check_module(module)?;
        let path = child_path(&parent.metadata.path, name);
        self.check_entry_limit(&path)?;
        let existing = match parent.metadata.entries.get(name) {
            Some(Entry::Module(_)) => Some("module"),
            Some(Entry::Param(_)) => Some("param"),
            Some(Entry::Constant(_)) => Some("constant"),
            Some(Entry::Computation(_)) => Some("computation"),
            Some(Entry::Alias(_)) => Some("alias"),
            None if parent.ports.contains(name) => Some("incoming port"),
            None => None,
        };
        if let Some(existing) = existing {
            return Err(build(format!(
                "duplicate name at {path}: {kind} conflicts with {existing}"
            )));
        }
        Ok(path)
    }

    fn push<T: Value>(&mut self, entry: Pending) -> Node<T> {
        let raw = Slot {
            owner: self.owner,
            index: self.entries.len(),
        };
        self.types.push(Registry::describe::<T>);
        self.entries.push(TypedEntry {
            type_id: TypeId::of::<T>(),
            rust_type: type_name::<T>(),
            entry,
            location: None,
        });
        Node::new(raw)
    }

    #[doc(hidden)]
    pub fn __source_location<T: Value>(
        &mut self,
        node: impl Into<Node<T>>,
        file: &'static str,
        line: u32,
        column: u32,
    ) -> Result<()> {
        let index = self.slot(node.into().raw)?;
        self.entries[index].location = Some(SourceLocation { file, line, column });
        Ok(())
    }

    pub fn incoming<T: Value>(&mut self, module: &Module, name: &str) -> Result<Node<T>> {
        check_names(name, name)?;
        let path = self.check_child_name(module, name, "incoming port")?;
        self.modules[module.index].ports.insert(name.into());
        Ok(self.push(Pending::Port(PendingPort {
            id: PortId::new(child_id(module.id.as_str(), 'p', name)),
            path,
            module: module.id.clone(),
            name: name.into(),
            binding: None,
            alias: false,
            public: false,
        })))
    }

    /// Reserve a read-only alias. Bind it to a typed handle before compiling.
    pub fn alias<T: Value>(
        &mut self,
        module: &Module,
        key: &str,
        name: &str,
        public: bool,
    ) -> Result<Node<T>> {
        let path = self.check_child(module, key, name, "alias")?;
        let id = PortId::new(child_id(module.id.as_str(), 'a', key));
        self.modules[module.index]
            .metadata
            .entries
            .insert(name.into(), Entry::Alias(id.clone()));
        Ok(self.push(Pending::Port(PendingPort {
            id,
            path,
            module: module.id.clone(),
            name: name.into(),
            binding: None,
            alias: true,
            public,
        })))
    }

    fn slot(&self, slot: Slot) -> Result<usize> {
        if slot.owner == self.owner && slot.index < self.entries.len() {
            Ok(slot.index)
        } else {
            Err(build("handle belongs to another builder"))
        }
    }

    pub fn bind<T: Value>(&mut self, port: Node<T>, target: impl Into<Node<T>>) -> Result<()> {
        let index = self.slot(port.raw)?;
        let target = self.slot(target.into().raw)?;
        let Pending::Port(port) = &mut self.entries[index].entry else {
            return Err(build("only incoming dependencies and aliases can be bound"));
        };
        if port.binding.is_some() {
            return Err(build(format!(
                "incoming dependency {} is already bound",
                port.path
            )));
        }
        port.binding = Some(target);
        Ok(())
    }

    pub fn reserve<T: Value>(
        &mut self,
        module: &Module,
        key: &str,
        name: &str,
        options: NodeOptions<'_>,
    ) -> Result<Node<T>> {
        self.add_node(module, key, name, options, Source::Computed)
    }

    pub fn param<T: Value>(
        &mut self,
        module: &Module,
        key: &str,
        name: &str,
        default: Option<T>,
        options: ParamOptions<'_>,
    ) -> Result<Param<T>> {
        let metadata = ParamDescription {
            label: if options.label.is_empty() {
                default_label(name)
            } else {
                options.label.into()
            },
            description: options.description.into(),
            has_default: default.is_some(),
            default: None,
        };
        Ok(Param(self.add_node(
            module,
            key,
            name,
            options.node,
            Source::Param(metadata, default.map(|value| Arc::new(value) as Erased)),
        )?))
    }

    /// Record immutable construction-time data as a graph-owned source.
    pub fn constant<T: Value>(
        &mut self,
        module: &Module,
        key: &str,
        name: &str,
        value: T,
        options: NodeOptions<'_>,
    ) -> Result<Node<T>> {
        self.add_node(
            module,
            key,
            name,
            options,
            Source::Constant(Arc::new(value)),
        )
    }

    fn add_node<T: Value>(
        &mut self,
        module: &Module,
        key: &str,
        name: &str,
        options: NodeOptions<'_>,
        source: Source,
    ) -> Result<Node<T>> {
        if options.implementation.is_empty() {
            return Err(build(format!("empty implementation identity for {name}")));
        }
        if self.check_module(module)?.metadata.members.is_some() {
            return Err(build("collections contain only module instances"));
        }
        let kind = match &source {
            Source::Param(..) => "param",
            Source::Constant(_) => "constant",
            Source::Computed => "computation",
        };
        let path = self.check_child(module, key, name, kind)?;
        let id = node_id(&module.id, key);
        let (entry, param, default, constant) = match source {
            Source::Computed => (Entry::Computation(id.clone()), None, None, None),
            Source::Param(param, default) => (Entry::Param(id.clone()), Some(param), default, None),
            Source::Constant(value) => (Entry::Constant(id.clone()), None, None, Some(value)),
        };
        self.modules[module.index]
            .metadata
            .entries
            .insert(name.into(), entry);
        Ok(self.push(Pending::Node(Box::new(PendingNode {
            id,
            module: module.index,
            metadata: NodeDescription {
                path,
                name: name.into(),
                label: if param.is_none() {
                    default_label(name)
                } else {
                    String::new()
                },
                description: String::new(),
                local_key: key.into(),
                module: module.id.clone(),
                schema: None,
                rust_type: type_name::<T>().into(),
                implementation: options.implementation.into(),
                callable: None,
                binding: None,
                local_binding: false,
                public: options.public,
                published_shape: None,
                param,
                constant: constant.is_some(),
                constant_value: None,
                source_encoding_error: None,
                dependencies: Vec::new(),
                arguments: Vec::new(),
                incoming: Vec::new(),
                configuration: None,
                fallible: false,
                conditional: false,
            },
            default,
            constant,
            arguments: Vec::new(),
            operation: None,
            configuration_signature: None,
            callable: None,
            cutoff: None,
        }))))
    }

    /// Attach the JSON representation of construction-time data that affects an
    /// operation. Supply an encoding that distinguishes all meaningful values,
    /// such as bit patterns for non-finite floating-point numbers. Changes to
    /// the encoding invalidate the node and its consumers.
    pub fn operation_configuration<T: Value>(
        &mut self,
        node: Node<T>,
        configuration: impl Serialize,
    ) -> Result<()> {
        let data = crate::persistence::checked_json::encode(&configuration)?;
        let signature = serde_json::to_string(&data)?;
        let pending = self.operation_node(node.raw)?;
        pending.metadata.configuration = Some(data);
        pending.configuration_signature = Some(signature);
        Ok(())
    }

    /// Identify a dynamically selected callable for reuse across compilations.
    /// Equal binding IDs for the same operation must select the same code.
    /// Record every additional immutable captured parameter separately with
    /// [Self::operation_configuration]. When that contract cannot be supplied,
    /// leave the binding unset to restrict reuse to this compiled graph.
    pub fn operation_binding<T: Value>(&mut self, node: Node<T>, binding: &str) -> Result<()> {
        if binding.is_empty() {
            return Err(build("operation binding ID must not be empty"));
        }
        self.operation_node(node.raw)?.metadata.binding = Some(binding.into());
        Ok(())
    }

    /// Stop a change at this node when it recomputes to an equal value. The
    /// result keeps the version of the earlier equal value, so consumers that
    /// already observed that version are reused.
    ///
    /// Equal values must be interchangeable for every consumer. Beware that
    /// `0.0 == -0.0`, and that a type may ignore some of its contents when
    /// compared. The node itself still runs, and earlier values are only
    /// compared while the engine's cache holds them.
    pub fn cutoff<T: Value + PartialEq>(&mut self, node: Node<T>) -> Result<()> {
        self.operation_node(node.raw)?.cutoff = Some(|a, b| {
            downcast::<T>(a)
                .ok()
                .zip(downcast::<T>(b).ok())
                .is_some_and(|(a, b)| a == b)
        });
        Ok(())
    }

    /// Name the function that a generated adapter closure calls.
    #[doc(hidden)]
    pub fn __callable<T: Value>(&mut self, node: Node<T>, name: &str) -> Result<()> {
        self.operation_node(node.raw)?.metadata.callable = Some(name.into());
        Ok(())
    }

    fn operation_node(&mut self, raw: Slot) -> Result<&mut PendingNode> {
        let node = self.pending_node(raw)?;
        if node.metadata.param.is_some() || node.metadata.constant {
            return Err(build("operation metadata requires a computational node"));
        }
        Ok(node)
    }

    /// Define a node with a function that returns its value, optionally with
    /// diagnostics in a [Computed].
    pub fn define<T: Value, R: Output<T>, F: 'static>(
        &mut self,
        output: Node<T>,
        args: impl Arguments<F, T, R>,
        function: F,
    ) -> Result<()> {
        self.define_operation::<F>(
            output.raw,
            args.slots(),
            Computation::Apply(args.operation(function, |value| Ok(value.computed()))),
            false,
        )
    }

    /// Define a node with a fallible function, retaining its typed error.
    pub fn try_define<T: Value, R: Output<T>, F: 'static, E: Value + fmt::Display>(
        &mut self,
        output: Node<T>,
        args: impl Arguments<F, T, std::result::Result<R, E>>,
        function: F,
    ) -> Result<()> {
        self.types.push(Registry::describe::<E>);
        self.define_operation::<F>(
            output.raw,
            args.slots(),
            Computation::Apply(args.operation(function, |result| {
                result.map(Output::computed).map_err(domain_error)
            })),
            true,
        )
    }

    /// Define a node whose errors are ordinary Rust errors, such as
    /// `std::io::Error`, recording their type, message and source chain.
    pub fn try_define_error<T: Value, R: Output<T>, F: 'static, E: std::error::Error + 'static>(
        &mut self,
        output: Node<T>,
        args: impl Arguments<F, T, std::result::Result<R, E>>,
        function: F,
    ) -> Result<()> {
        self.define_operation::<F>(
            output.raw,
            args.slots(),
            Computation::Apply(args.operation(function, |result| {
                result.map(Output::computed).map_err(foreign_error)
            })),
            true,
        )
    }

    /// Declare and define a node in one step.
    pub fn compute<T: Value, R: Output<T>, F: 'static>(
        &mut self,
        module: &Module,
        key: &str,
        options: NodeOptions<'_>,
        args: impl Arguments<F, T, R>,
        function: F,
    ) -> Result<Node<T>> {
        let output = self.reserve(module, key, key, options)?;
        self.define(output, args, function)?;
        Ok(output)
    }

    /// Validate all possible predecessors, then demand only the selected branch
    /// during evaluation. `select` returns an index into `alternatives`.
    /// Readiness checks also call it when the selector is a param or constant,
    /// so keep it a simple match and put domain calculations in graph nodes.
    pub fn define_conditional<S: Value, T: Value, F, const N: usize>(
        &mut self,
        output: Node<T>,
        selector: impl Into<Node<S>>,
        alternatives: [Node<T>; N],
        select: F,
    ) -> Result<()>
    where
        F: Fn(&S) -> usize + Send + Sync + 'static,
    {
        if N == 0 {
            return Err(build("a conditional requires at least one branch"));
        }
        let arguments = std::iter::once(selector.into().slots())
            .chain(alternatives.iter().map(Dependency::slots))
            .collect();
        self.define_operation::<F>(
            output.raw,
            arguments,
            Computation::Conditional(Arc::new(move |value| {
                let index = select(downcast(value)?);
                if index >= N {
                    return Err(crate::state(format!(
                        "conditional selected unknown branch {index}"
                    )));
                }
                Ok(index)
            })),
            false,
        )
    }

    fn pending_node(&mut self, raw: Slot) -> Result<&mut PendingNode> {
        let index = self.slot(raw)?;
        match &mut self.entries[index].entry {
            Pending::Node(node) => Ok(node),
            Pending::Port(_) => Err(build("cannot define an incoming dependency")),
        }
    }

    fn define_operation<F: 'static>(
        &mut self,
        raw: Slot,
        arguments: Vec<Slots>,
        operation: Computation,
        fallible: bool,
    ) -> Result<()> {
        for arg in &arguments {
            for &slot in &arg.slots {
                self.slot(slot)?;
            }
        }
        let node = self.pending_node(raw)?;
        if node.metadata.param.is_some() || node.metadata.constant || node.operation.is_some() {
            return Err(build(format!(
                "multiple definitions for {}",
                node.metadata.path
            )));
        }
        node.metadata.fallible = fallible;
        node.metadata.conditional = matches!(operation, Computation::Conditional(_));
        node.metadata.callable = Some(type_name::<F>().into());
        node.callable = Some((TypeId::of::<F>(), std::mem::size_of::<F>() == 0));
        node.arguments = arguments;
        node.operation = Some(operation);
        Ok(())
    }

    /// Explicitly expose a value in this module. This is a read-only reference
    /// and adds no operation, dependency or automatic evaluation.
    pub fn publish<T: Value + crate::Publish>(
        &mut self,
        module: &Module,
        node: impl Into<Node<T>>,
    ) -> Result<()> {
        self.check_module(module)?;
        let node = node.into();
        self.slot(node.raw)?;
        self.modules[module.index].publishers.push(Publisher {
            target: node.target(),
            binding: crate::engine::ResultBinding::typed::<T>(),
            shape: T::shape,
            read: |value| downcast::<T>(value)?.publish(),
        });
        Ok(())
    }

    /// Promote a collection projection in member order.
    pub fn publish_projection<T: Value + crate::Publish>(
        &mut self,
        module: &Module,
        projection: Projection<T>,
    ) -> Result<()> {
        self.check_module(module)?;
        for (_, node) in projection.iter() {
            self.slot(node.raw)?;
        }
        for (_, node) in projection.iter() {
            self.publish(module, node)?;
        }
        Ok(())
    }

    /// Capture this module's requests for the generated typed interface.
    pub fn published_targets(&self, module: &Module) -> Result<crate::Targets> {
        Ok(crate::Targets(
            self.check_module(module)?
                .publishers
                .iter()
                .map(|publisher| publisher.target)
                .collect(),
        ))
    }

    pub fn compile(mut self) -> Result<Graph> {
        // Explicit codecs are complete here and take precedence over derived ones.
        for describe in std::mem::take(&mut self.types) {
            describe(&mut self.registry)?;
        }
        let root = self
            .modules
            .first()
            .map(|root| root.id.clone())
            .ok_or_else(|| build("graph has no root module"))?;
        for collection in &self.modules {
            let version = |&member: &usize| self.modules[member].metadata.schema_version;
            let mut versions = collection.members.iter().map(version);
            if let Some(expected) = versions.next()
                && versions.any(|version| version != expected)
            {
                return Err(build(format!(
                    "collection {} requires one module schema version",
                    collection.metadata.path
                )));
            }
        }
        let build_version = self
            .build_version
            .unwrap_or_else(|| concat!("graphwright@", env!("CARGO_PKG_VERSION")).into());
        let origin = BuildOrigin::new(&build_version, self.build_identity.as_deref());
        let mut contracts: Vec<ModuleContract> = Vec::with_capacity(self.modules.len());
        for module in &self.modules {
            let own = (
                module.metadata.definition.clone(),
                module.metadata.schema_version,
            );
            let inherited = module
                .parent
                .map(|parent| contracts[parent].iter().cloned());
            let contract = std::iter::once(own).chain(inherited.into_iter().flatten());
            contracts.push(contract.collect());
        }

        // Work with ranks, the positions of nodes sorted by identity. Comparing
        // them is equivalent to comparing the identities.
        let resolved = resolve_ports(&self.entries)?;
        let mut by_rank: Vec<_> = (0..resolved.len())
            .filter(|&slot| resolved[slot] == slot)
            .collect();
        by_rank.sort_unstable_by_key(|&slot| resolved_id(&self.entries, slot));
        let names = Names {
            ids: by_rank
                .iter()
                .map(|&slot| resolved_id(&self.entries, slot).clone())
                .collect(),
            by_slot: {
                let mut ranks = vec![0; resolved.len()];
                for (rank, &slot) in (0..).zip(&by_rank) {
                    ranks[slot] = rank;
                }
                resolved.iter().map(|&slot| ranks[slot]).collect()
            },
        };
        let port_ids: Vec<_> = self
            .entries
            .iter()
            .map(|typed| match &typed.entry {
                Pending::Port(port) => Some(port.id.clone()),
                Pending::Node(_) => None,
            })
            .collect();

        let mut ports = Vec::new();
        let mut declared: Vec<Option<Declared>> = Vec::new();
        declared.resize_with(names.ids.len(), || None);
        for (slot, typed) in self.entries.into_iter().enumerate() {
            let codec = self.registry.codecs.get(&typed.type_id).cloned();
            let schema = codec.as_ref().map(|codec| codec.schema.clone());
            let rank = names.by_slot[slot];
            let node = match typed.entry {
                Pending::Node(node) => *node,
                Pending::Port(port) => {
                    let target = port.binding.expect("resolved port");
                    let resolved = &names.ids[rank as usize];
                    let binding = match &port_ids[target] {
                        Some(next) => Binding::Port(next.clone()),
                        None => Binding::Node(resolved.clone()),
                    };
                    ports.push((
                        port.id,
                        PortDescription {
                            path: port.path,
                            module: port.module,
                            name: port.name,
                            schema,
                            rust_type: typed.rust_type.into(),
                            binding,
                            resolved: resolved.clone(),
                            alias: port.alias,
                            public: port.public,
                        },
                    ));
                    continue;
                }
            };
            let mut metadata = node.metadata;
            metadata.schema = schema;
            if let Some(param) = &mut metadata.param {
                if codec.is_none() {
                    return Err(build(format!(
                        "param {} has type {}, which has no schema. Derive Value with \
                         #[graph(schema = \"…\")], or implement Value::codec",
                        metadata.path, typed.rust_type
                    )));
                }
                if let Some(default) = &node.default {
                    (param.default, metadata.source_encoding_error) =
                        encode_source(default, codec.as_ref());
                }
            } else if let Some(value) = &node.constant {
                (metadata.constant_value, metadata.source_encoding_error) =
                    encode_source(value, codec.as_ref());
            } else if node.operation.is_none() {
                return Err(build(format!(
                    "undefined node {}{}",
                    metadata.path,
                    location_suffix(typed.location)
                )));
            }

            let mut operands = Vec::new();
            for argument in node.arguments {
                for slot in &argument.slots {
                    if let Some(port) = &port_ids[slot.index] {
                        metadata.incoming.push(port.clone());
                    }
                    operands.push(names.by_slot[slot.index]);
                }
                metadata.arguments.push(names.describe(argument));
            }
            let mut dependencies = operands.clone();
            dependencies.sort_unstable();
            dependencies.dedup();
            metadata.dependencies = dependencies
                .iter()
                .map(|&rank| names.ids[rank as usize].clone())
                .collect();

            let signature = node.callable.map(|(ty, is_zero_sized)| {
                // Function items and captureless closures have one binding
                // per type. Function pointers and captures carry runtime data.
                let callable = match &metadata.binding {
                    Some(binding) => CallableBinding::Declared(ty, binding.clone()),
                    None if is_zero_sized => CallableBinding::Static(ty),
                    None => CallableBinding::Local(ty, self.owner),
                };
                metadata.local_binding = matches!(callable, CallableBinding::Local(..));
                Arc::new(OperationSignature {
                    origin: origin.clone(),
                    module_contract: contracts[node.module].clone(),
                    implementation: metadata.implementation.clone(),
                    callable,
                    output_type: typed.type_id,
                    output_schema: metadata.schema.clone(),
                    configuration: node.configuration_signature,
                    fallible: metadata.fallible,
                    conditional: metadata.conditional,
                    arguments: metadata.arguments.clone(),
                })
            });
            declared[rank as usize] = Some(Declared {
                node: CompiledNode {
                    slot,
                    id_hash: stable_hash(&names.ids[rank as usize]),
                    type_id: typed.type_id,
                    codec,
                    default: node.default,
                    constant: node.constant.map(|value| (value, occurrence())),
                    operation: node.operation,
                    signature,
                    arguments: operands,
                    cutoff: node.cutoff,
                },
                metadata,
                dependencies,
                location: typed.location,
            });
        }
        let mut declared: Vec<_> = declared
            .into_iter()
            .map(|node| node.expect("every canonical node is declared once"))
            .collect();

        let consumers = consumers(&declared);
        let order = topological(&declared, &consumers)?;
        let mut index = vec![0; order.len()];
        for (position, &rank) in (0..).zip(&order) {
            index[rank as usize] = position;
        }
        let mut nodes: Vec<Option<CompiledNode>> = Vec::new();
        nodes.resize_with(order.len(), || None);
        let mut consumers_at = vec![Vec::new(); order.len()];
        let mut descriptions = Vec::with_capacity(order.len());
        for (rank, (entry, mut consumers)) in declared.drain(..).zip(consumers).enumerate() {
            let mut node = entry.node;
            for operand in node.arguments.iter_mut().chain(&mut consumers) {
                *operand = index[*operand as usize];
            }
            nodes[index[rank] as usize] = Some(node);
            consumers_at[index[rank] as usize] = consumers;
            descriptions.push((names.ids[rank].clone(), entry.metadata));
        }
        let order: Vec<_> = order
            .iter()
            .map(|&rank| names.ids[rank as usize].clone())
            .collect();

        // Resolve aliases and incoming ports once, after all bindings are known.
        let mut publishers = HashMap::new();
        for module in &mut self.modules {
            let mut seen = BTreeSet::new();
            for publisher in module.publishers.drain(..) {
                let rank = names.by_slot[publisher.target.0.index] as usize;
                let (id, metadata) = &mut descriptions[rank];
                if seen.insert(id.clone()) {
                    module.metadata.published.push(id.clone());
                }
                metadata.published_shape.get_or_insert_with(publisher.shape);
                publishers.insert(id.clone(), publisher);
            }
        }
        let mut description = Description {
            revision: GraphRevision::new(String::new()),
            build: build_version,
            build_identity: self.build_identity,
            resource_context: self.context.identity(),
            root,
            modules: self
                .modules
                .into_iter()
                .map(|module| (module.id, module.metadata))
                .collect(),
            nodes: descriptions.into_iter().collect(),
            ports: ports.into_iter().collect(),
        };
        description.revision = description.fingerprint()?;
        Ok(Graph(Arc::new(Compiled {
            publishers,
            owner: self.owner,
            description: Arc::new(description),
            by_id: order.iter().cloned().zip(0..).collect(),
            order,
            nodes: nodes
                .into_iter()
                .map(|node| node.expect("the order covers every node"))
                .collect(),
            by_slot: names
                .by_slot
                .iter()
                .map(|&rank| index[rank as usize])
                .collect(),
            consumers: consumers_at,
            registry: self.registry,
        })))
    }
}

/// A canonical node on its way into the compiled graph.
struct Declared {
    node: CompiledNode,
    metadata: NodeDescription,
    /// Distinct ranks of the arguments, in order.
    dependencies: Vec<u32>,
    location: Option<SourceLocation>,
}

/// Identities by rank, and the rank each handle slot resolves to.
struct Names {
    ids: Vec<NodeId>,
    by_slot: Vec<u32>,
}

impl Names {
    fn describe(&self, argument: Slots) -> Argument {
        let mut ids = argument
            .slots
            .iter()
            .map(|slot| self.ids[self.by_slot[slot.index] as usize].clone());
        match argument.shape {
            Shape::Scalar => Argument::Scalar(ids.next().expect("scalar argument")),
            Shape::Ordered(keys) => Argument::Ordered(keys.into_iter().zip(ids).collect()),
            Shape::Keyed(keys) => Argument::Keyed(keys.into_iter().zip(ids).collect()),
        }
    }
}

fn module_description(
    path: String,
    key: &str,
    name: &str,
    definition: &str,
    parent: Option<ModuleId>,
    collection: bool,
) -> ModuleDescription {
    ModuleDescription {
        path,
        name: name.into(),
        label: String::new(),
        description: String::new(),
        local_key: key.into(),
        definition: definition.into(),
        schema_version: 1,
        parent,
        entries: BTreeMap::new(),
        members: collection.then(Vec::new),
        published: Vec::new(),
    }
}

fn stable_hash(id: &NodeId) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

fn encode_source(value: &Erased, codec: Option<&ErasedCodec>) -> (Option<Json>, Option<String>) {
    let Some(codec) = codec else {
        return (None, Some("the source value's type has no schema".into()));
    };
    match codec.encode(value) {
        Ok(encoded) => (Some(encoded), None),
        Err(error) => (None, Some(error.to_string())),
    }
}

fn default_label(name: &str) -> String {
    let words = name
        .split('_')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut characters = words.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().collect::<String>() + characters.as_str(),
        None => name.into(),
    }
}

pub(super) fn check_names(key: &str, name: &str) -> Result<()> {
    if key.is_empty() || name.is_empty() {
        return Err(build("stable keys and names must be nonempty"));
    }
    Ok(())
}

fn location_suffix(location: Option<SourceLocation>) -> String {
    location.map_or_else(String::new, |location| format!(" (declared at {location})"))
}

fn resolved_id(entries: &[TypedEntry], index: usize) -> &NodeId {
    let Pending::Node(node) = &entries[index].entry else {
        unreachable!()
    };
    &node.id
}

fn resolve_ports(entries: &[TypedEntry]) -> Result<Vec<usize>> {
    let mut resolved = vec![None; entries.len()];
    let mut seen = vec![None; entries.len()];
    for root in 0..entries.len() {
        let mut current = root;
        let mut chain = Vec::new();
        let target = loop {
            if let Some(target) = resolved[current] {
                break target;
            }
            if seen[current] == Some(root) {
                let start = chain.iter().position(|&entry| entry == current).unwrap();
                let paths = chain[start..]
                    .iter()
                    .chain([&current])
                    .map(|&entry| entries[entry].path())
                    .collect::<Vec<_>>()
                    .join(" -> ");
                let location = chain[start..]
                    .iter()
                    .find_map(|&entry| entries[entry].location);
                return Err(build(format!(
                    "incoming dependency alias cycle: {paths}{}",
                    location_suffix(location)
                )));
            }
            seen[current] = Some(root);
            chain.push(current);
            match &entries[current].entry {
                Pending::Node(_) => break current,
                Pending::Port(port) => {
                    let target = port.binding.ok_or_else(|| {
                        let kind = if port.alias {
                            "alias"
                        } else {
                            "incoming dependency"
                        };
                        build(format!(
                            "unbound {kind} {}{}",
                            port.path,
                            location_suffix(entries[current].location)
                        ))
                    })?;
                    if entries[current].type_id != entries[target].type_id {
                        return Err(build(format!(
                            "incompatible types at incoming dependency {}",
                            port.path
                        )));
                    }
                    current = target;
                }
            }
        };
        for index in chain {
            resolved[index] = Some(target);
        }
    }
    Ok(resolved.into_iter().map(Option::unwrap).collect())
}

/// The consumers of each node, by rank and in order.
fn consumers(nodes: &[Declared]) -> Vec<Vec<u32>> {
    let mut consumers = vec![Vec::new(); nodes.len()];
    for (rank, node) in (0..).zip(nodes) {
        for &dependency in &node.dependencies {
            consumers[dependency as usize].push(rank);
        }
    }
    consumers
}

/// Order nodes after their dependencies, by identity among those available.
fn topological(nodes: &[Declared], consumers: &[Vec<u32>]) -> Result<Vec<u32>> {
    let mut counts: Vec<_> = nodes.iter().map(|node| node.dependencies.len()).collect();
    let mut ready: BinaryHeap<_> = (0..)
        .zip(&counts)
        .filter(|(_, count)| **count == 0)
        .map(|(rank, _)| Reverse(rank))
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some(Reverse(rank)) = ready.pop() {
        for &dependent in &consumers[rank as usize] {
            let count = &mut counts[dependent as usize];
            *count -= 1;
            if *count == 0 {
                ready.push(Reverse(dependent));
            }
        }
        order.push(rank);
    }
    if order.len() == nodes.len() {
        return Ok(order);
    }

    let path = |rank: u32| &nodes[rank as usize].metadata.path;
    let mut current = (0..nodes.len() as u32)
        .filter(|&rank| counts[rank as usize] != 0)
        .min_by_key(|&rank| path(rank))
        .expect("unordered nodes remain");
    let mut chain = Vec::new();
    loop {
        if let Some(start) = chain.iter().position(|&seen| seen == current) {
            let mut cycle = chain[start..].to_vec();
            let first = (0..cycle.len())
                .min_by_key(|&position| path(cycle[position]))
                .expect("cycles are not empty");
            cycle.rotate_left(first);
            cycle.push(cycle[0]);
            let paths = cycle
                .iter()
                .map(|&rank| path(rank).as_str())
                .collect::<Vec<_>>()
                .join(" -> ");
            let location = cycle.iter().find_map(|&rank| nodes[rank as usize].location);
            return Err(build(format!(
                "computational cycle detected (depends-on direction): {paths}{}",
                location_suffix(location)
            )));
        }
        chain.push(current);
        current = nodes[current as usize]
            .dependencies
            .iter()
            .copied()
            .filter(|&rank| counts[rank as usize] != 0)
            .min_by_key(|&rank| path(rank))
            .expect("an unordered node has an unordered dependency");
    }
}
