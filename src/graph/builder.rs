use super::{
    adapter::{Shape, Slots, domain_error, foreign_error},
    *,
};
use crate::identity::occurrence;
use crate::{
    build,
    value::{Registry, ValueComparison, downcast},
};
use serde::de::DeserializeOwned;
use std::any::type_name;

fn child_id(parent: &str, kind: char, key: &str) -> String {
    format!("{parent}/{kind}{}:{key}", key.len())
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
    metadata: NodeDescription,
    default: Option<Erased>,
    constant: Option<Erased>,
    arguments: Vec<Slots>,
    operation: Option<Computation>,
    configuration_signature: Option<String>,
    callable: Option<(TypeId, bool)>,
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

struct PendingValidator {
    arguments: Vec<Slots>,
    metadata: ValidationRule,
    operation: PendingValidation,
}

enum PendingValidation {
    Candidate(ValidatorOperation),
    Structural(Box<dyn FnOnce() -> Result<()>>),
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
    root: Option<ModuleId>,
    modules: BTreeMap<ModuleId, ModuleDescription>,
    module_keys: BTreeMap<ModuleId, BTreeSet<String>>,
    port_names: BTreeMap<ModuleId, BTreeSet<String>>,
    entries: Vec<TypedEntry>,
    registry: Registry,
    build_version: Option<String>,
    build_identity: Option<String>,
    validations: BTreeMap<String, PendingValidator>,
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
            root: None,
            modules: BTreeMap::new(),
            module_keys: BTreeMap::new(),
            port_names: BTreeMap::new(),
            entries: Vec::new(),
            registry: Registry::default(),
            build_version: None,
            build_identity: None,
            validations: BTreeMap::new(),
            limits: BuildLimits::default(),
        }
    }

    /// Access application bindings while wiring an operation.
    pub fn context(&self) -> &crate::ExecutionContext {
        &self.context
    }

    pub fn set_limits(&mut self, limits: BuildLimits) -> Result<()> {
        if self.root.is_some() {
            return Err(build("configure graph limits before declaring the root"));
        }
        self.limits = limits;
        Ok(())
    }

    fn check_entry_limit(&self, path: &str) -> Result<()> {
        let count = self.modules.len() + self.entries.len() + self.validations.len();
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
        let mut parent = instance.parent.as_ref();
        while let Some(id) = parent {
            let ancestor = &self.modules[id];
            if ancestor.definition == instance.definition {
                return Err(build(format!(
                    "recursive module instantiation at {}",
                    instance.path
                )));
            }
            parent = ancestor.parent.as_ref();
        }
        Ok(())
    }

    /// Declare a stable value schema without requiring a persistence codec.
    pub fn register_schema<T: Value>(&mut self, schema: &str) -> Result<()> {
        self.check_schema::<T>(schema)?;
        self.registry
            .schemas
            .insert(TypeId::of::<T>(), schema.into());
        Ok(())
    }

    /// Register a schema and Serde codec. Deserialization must enforce the type's invariants.
    pub fn register<T: Value + Serialize + DeserializeOwned>(
        &mut self,
        schema: &str,
    ) -> Result<()> {
        self.check_codec::<T>(schema)?;
        self.registry.register::<T>(schema);
        Ok(())
    }

    /// Register a schema and application-supplied codec for persisted values.
    pub fn register_codec<T: Value>(
        &mut self,
        schema: &str,
        encode: impl Fn(&T) -> Result<Json> + Send + Sync + 'static,
        decode: impl Fn(&Json) -> Result<T> + Send + Sync + 'static,
    ) -> Result<()> {
        self.check_codec::<T>(schema)?;
        self.registry.insert(schema, encode, decode);
        Ok(())
    }

    /// Register comparison independently of persistence support.
    pub fn register_comparator<T: Value>(
        &mut self,
        compare: impl Fn(&T, &T) -> ValueComparison + Send + Sync + 'static,
    ) {
        self.registry.register_comparator(compare);
    }

    /// Estimate heap storage owned by a value, in bytes. Graphwright adds the
    /// inline size of `T`. Keep the estimator cheap, deterministic and pure.
    pub fn register_size_estimator<T: Value>(
        &mut self,
        estimate: impl Fn(&T) -> usize + Send + Sync + 'static,
    ) {
        self.registry.register_size_estimator(estimate);
    }

    fn check_schema<T: Value>(&self, schema: &str) -> Result<()> {
        if schema.trim().is_empty() {
            return Err(build("schema identity must be nonempty"));
        }
        let type_id = TypeId::of::<T>();
        if self
            .registry
            .schemas
            .iter()
            .any(|(registered, name)| *registered == type_id || name == schema)
        {
            return Err(build(format!("duplicate schema registration for {schema}")));
        }
        Ok(())
    }

    fn check_codec<T: Value>(&self, schema: &str) -> Result<()> {
        let id = TypeId::of::<T>();
        if self.registry.codecs.contains_key(&id) {
            return Err(build(format!("duplicate codec registration for {schema}")));
        }
        if self
            .registry
            .schemas
            .get(&id)
            .is_some_and(|name| name == schema)
        {
            return Ok(());
        }
        self.check_schema::<T>(schema)
    }

    pub fn root(&mut self, key: &str, name: &str, definition: &str) -> Result<Module> {
        if self.root.is_some() {
            return Err(build("graph already has a root module"));
        }
        check_names(key, name)?;
        self.check_entry_limit(name)?;
        self.check_depth(1, name)?;
        if definition.is_empty() {
            return Err(build("module definition identity must be nonempty"));
        }
        let id = ModuleId(child_id("", 'm', key));
        self.modules.insert(
            id.clone(),
            ModuleDescription {
                path: String::new(),
                name: name.into(),
                label: String::new(),
                description: String::new(),
                local_key: key.into(),
                definition: definition.into(),
                schema_version: 1,
                parent: None,
                entries: BTreeMap::new(),
                members: None,
            },
        );
        self.root = Some(id.clone());
        Ok(Module {
            owner: self.owner,
            id,
            root: true,
            path: String::new(),
            depth: 1,
        })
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

    /// Attach typed interfaces to a collection's declared member keys and order.
    pub fn collection_interfaces<M>(
        &self,
        collection: &Module,
        interfaces: impl IntoIterator<Item = M>,
    ) -> Result<ModuleCollection<M>> {
        let metadata = self.check_module(collection)?;
        let members = metadata
            .members
            .as_ref()
            .ok_or_else(|| build(format!("{} is not a collection", metadata.path)))?;
        let count_error = || {
            build(format!(
                "interface count differs from membership at {}",
                metadata.path
            ))
        };
        let mut interfaces = interfaces.into_iter();
        let mut typed = ModuleCollection::new(collection);
        for id in members {
            let interface = interfaces.next().ok_or_else(count_error)?;
            typed.push(self.modules[id].local_key.clone(), interface);
        }
        if interfaces.next().is_some() {
            return Err(count_error());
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
        if let Some(first) = self
            .check_module(parent)?
            .members
            .as_ref()
            .and_then(|members| members.first())
            && self.modules[first].definition != definition
        {
            return Err(build(format!(
                "collection {} requires one module definition",
                self.modules[&parent.id].path
            )));
        }
        let depth = parent.depth + 1;
        self.check_depth(depth, &child_path(&parent.path, name))?;
        let path = self.check_child(parent, key, name, "module")?;
        let id = ModuleId(child_id(parent.id.as_str(), 'm', key));
        let owner = self.modules.get_mut(&parent.id).unwrap();
        owner.entries.insert(name.into(), Entry::Module(id.clone()));
        if let Some(members) = &mut owner.members {
            members.push(id.clone());
        }
        self.modules.insert(
            id.clone(),
            ModuleDescription {
                path: path.clone(),
                name: name.into(),
                label: String::new(),
                description: String::new(),
                local_key: key.into(),
                definition: definition.into(),
                schema_version: 1,
                parent: Some(parent.id.clone()),
                entries: BTreeMap::new(),
                members: collection.then(Vec::new),
            },
        );
        Ok(Module {
            owner: self.owner,
            id,
            root: false,
            path,
            depth,
        })
    }

    fn check_module(&self, module: &Module) -> Result<&ModuleDescription> {
        self.modules
            .get(&module.id)
            .filter(|_| module.owner == self.owner)
            .ok_or_else(|| build("module belongs to another builder"))
    }

    /// Record the semantic state schema of a module template instance.
    pub fn module_schema_version(&mut self, module: &Module, version: u32) -> Result<()> {
        self.check_module(module)?;
        if version == 0 {
            return Err(build("module schema version must be positive"));
        }
        self.modules.get_mut(&module.id).unwrap().schema_version = version;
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
        let metadata = self.modules.get_mut(&module.id).unwrap();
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
        if let Some(param) = &mut metadata.param {
            param.label = label.into();
            param.description = description.into();
        } else {
            metadata.label = label.into();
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
        if !self
            .module_keys
            .entry(module.id.clone())
            .or_default()
            .insert(key.into())
        {
            return Err(build(format!("duplicate key {key:?} at {path}")));
        }
        Ok(path)
    }

    fn check_child_name(&self, module: &Module, name: &str, kind: &str) -> Result<String> {
        let parent = self.check_module(module)?;
        let path = child_path(&parent.path, name);
        self.check_entry_limit(&path)?;
        let existing = match parent.entries.get(name) {
            Some(Entry::Module(_)) => Some("module"),
            Some(Entry::Param(_)) => Some("param"),
            Some(Entry::Constant(_)) => Some("constant"),
            Some(Entry::Computation(_)) => Some("computation"),
            Some(Entry::Alias(_)) => Some("alias"),
            None if self
                .port_names
                .get(&module.id)
                .is_some_and(|ports| ports.contains(name)) =>
            {
                Some("incoming port")
            }
            None if self.validations.contains_key(&path) => Some("validation rule"),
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
        self.port_names
            .entry(module.id.clone())
            .or_default()
            .insert(name.into());
        Ok(self.push(Pending::Port(PendingPort {
            id: PortId(child_id(module.id.as_str(), 'p', name)),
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
        let id = PortId(child_id(module.id.as_str(), 'a', key));
        self.modules
            .get_mut(&module.id)
            .unwrap()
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
                name.into()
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
        if matches!(source, Source::Param(..)) && options.output {
            return Err(build(format!("param {name} cannot be marked an output")));
        }
        self.check_module(module)?;
        if self.modules[&module.id].members.is_some() {
            return Err(build("collections contain only module instances"));
        }
        let kind = match &source {
            Source::Param(..) => "param",
            Source::Constant(_) => "constant",
            Source::Computed => "computation",
        };
        let path = self.check_child(module, key, name, kind)?;
        let id = NodeId(child_id(module.id.as_str(), 'n', key));
        let (entry, param, default, constant) = match source {
            Source::Computed => (Entry::Computation(id.clone()), None, None, None),
            Source::Param(param, default) => (Entry::Param(id.clone()), Some(param), default, None),
            Source::Constant(value) => (Entry::Constant(id.clone()), None, None, Some(value)),
        };
        self.modules
            .get_mut(&module.id)
            .unwrap()
            .entries
            .insert(name.into(), entry);
        Ok(self.push(Pending::Node(Box::new(PendingNode {
            id,
            metadata: NodeDescription {
                path,
                name: name.into(),
                label: String::new(),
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
                output: options.output,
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

    fn operation_node(&mut self, raw: Slot) -> Result<&mut PendingNode> {
        let node = self.pending_node(raw)?;
        if node.metadata.param.is_some() || node.metadata.constant {
            return Err(build("operation metadata requires a computational node"));
        }
        Ok(node)
    }

    /// Check relationships in the whole candidate using borrowed params and
    /// constants. Missing dependencies leave the rule pending. Computed
    /// dependencies are rejected at compile time.
    pub fn validate_candidate<F: 'static, E: fmt::Display + 'static>(
        &mut self,
        module: &Module,
        rule: &str,
        args: impl Arguments<F, (), std::result::Result<(), E>>,
        function: F,
    ) -> Result<()> {
        self.validate_candidate_versioned(module, rule, type_name::<F>(), args, function)
    }

    /// Register a named relationship rule with an explicit implementation version.
    pub fn validate_candidate_versioned<F: 'static, E: fmt::Display + 'static>(
        &mut self,
        module: &Module,
        rule: &str,
        implementation: &str,
        args: impl Arguments<F, (), std::result::Result<(), E>>,
        function: F,
    ) -> Result<()> {
        self.register_validator(
            module,
            rule,
            PendingValidator {
                arguments: args.slots(),
                metadata: validation_rule::<F>(
                    module,
                    rule,
                    implementation,
                    ValidationKind::RequirePresent,
                ),
                operation: PendingValidation::Candidate(ValidatorOperation::Present(
                    args.operation(function, |value| {
                        value
                            .map(Computed::new)
                            .map_err(|error| error.to_string().into())
                    }),
                )),
            },
        )
    }

    /// Validate declared sources, including slots whose values are missing.
    /// The rule receives a view restricted to these typed source handles.
    pub fn validate_absence<F>(
        &mut self,
        module: &Module,
        rule: &str,
        implementation: &str,
        sources: crate::Targets,
        function: F,
    ) -> Result<()>
    where
        F: Fn(&CandidateSources<'_>) -> Result<()> + Send + Sync + 'static,
    {
        let arguments = sources
            .0
            .into_iter()
            .map(|Target(slot, _)| Slots {
                shape: Shape::Scalar,
                slots: vec![slot],
            })
            .collect();
        self.register_validator(
            module,
            rule,
            PendingValidator {
                arguments,
                metadata: validation_rule::<F>(
                    module,
                    rule,
                    implementation,
                    ValidationKind::AbsenceAware,
                ),
                operation: PendingValidation::Candidate(ValidatorOperation::Optional(Box::new(
                    function,
                ))),
            },
        )
    }

    /// Validate typed, immutable construction facts once during compilation
    /// and record their encoding in the manifest.
    pub fn validate_structure<T, F>(
        &mut self,
        module: &Module,
        rule: &str,
        implementation: &str,
        facts: T,
        function: F,
    ) -> Result<()>
    where
        T: Value + Serialize,
        F: Fn(&T) -> Result<()> + Send + Sync + 'static,
    {
        let mut metadata =
            validation_rule::<F>(module, rule, implementation, ValidationKind::Structural);
        metadata.structural_facts = Some(crate::persistence::checked_json::encode(&facts)?);
        self.register_validator(
            module,
            rule,
            PendingValidator {
                arguments: Vec::new(),
                metadata,
                operation: PendingValidation::Structural(Box::new(move || function(&facts))),
            },
        )
    }

    fn register_validator(
        &mut self,
        module: &Module,
        rule: &str,
        validator: PendingValidator,
    ) -> Result<()> {
        for &slot in validator
            .arguments
            .iter()
            .flat_map(|argument| &argument.slots)
        {
            self.slot(slot)?;
        }
        if validator.metadata.implementation.trim().is_empty() {
            return Err(build(
                "validation implementation identity must not be empty",
            ));
        }
        let path = self.check_child(module, rule, rule, "validation rule")?;
        self.validations.insert(path, validator);
        Ok(())
    }

    pub fn define<T: Value, F: 'static>(
        &mut self,
        output: Node<T>,
        args: impl Arguments<F, T, T>,
        function: F,
    ) -> Result<()> {
        self.define_operation::<F>(
            output.raw,
            args.slots(),
            Computation::Apply(args.operation(function, |value| Ok(Computed::new(value)))),
            false,
        )
    }

    pub fn try_define<T: Value, F: 'static, E: Value + fmt::Display>(
        &mut self,
        output: Node<T>,
        args: impl Arguments<F, T, std::result::Result<T, E>>,
        function: F,
    ) -> Result<()> {
        self.define_operation::<F>(
            output.raw,
            args.slots(),
            Computation::Apply(args.operation(function, |value| {
                value.map(Computed::new).map_err(domain_error)
            })),
            true,
        )
    }

    /// Wire an ordinary Rust error, such as `std::io::Error`, by recording its
    /// type, message and source chain. Use `try_define` to retain a typed error.
    pub fn try_define_error<T: Value, F: 'static, E: std::error::Error + 'static>(
        &mut self,
        output: Node<T>,
        args: impl Arguments<F, T, std::result::Result<T, E>>,
        function: F,
    ) -> Result<()> {
        self.define_operation::<F>(
            output.raw,
            args.slots(),
            Computation::Apply(args.operation(function, |value| {
                value.map(Computed::new).map_err(foreign_error)
            })),
            true,
        )
    }

    pub fn compute<T: Value, F: 'static>(
        &mut self,
        module: &Module,
        key: &str,
        options: NodeOptions<'_>,
        args: impl Arguments<F, T, T>,
        function: F,
    ) -> Result<Node<T>> {
        let output = self.reserve(module, key, key, options)?;
        self.define(output, args, function)?;
        Ok(output)
    }

    /// Publish structured diagnostics alongside a successful computed value.
    pub fn define_report<T: Value, F: 'static>(
        &mut self,
        output: Node<T>,
        args: impl Arguments<F, T, Computed<T>>,
        function: F,
    ) -> Result<()> {
        self.define_operation::<F>(
            output.raw,
            args.slots(),
            Computation::Apply(args.operation(function, Ok)),
            false,
        )
    }

    /// Publish a successful value with diagnostics or preserve a domain failure.
    pub fn try_define_report<T: Value, F: 'static, E: Value + fmt::Display>(
        &mut self,
        output: Node<T>,
        args: impl Arguments<F, T, std::result::Result<Computed<T>, E>>,
        function: F,
    ) -> Result<()> {
        self.define_operation::<F>(
            output.raw,
            args.slots(),
            Computation::Apply(args.operation(function, |value| value.map_err(domain_error))),
            true,
        )
    }

    /// Publish structured success diagnostics or record an ordinary Rust error.
    pub fn try_define_error_report<T: Value, F: 'static, E: std::error::Error + 'static>(
        &mut self,
        output: Node<T>,
        args: impl Arguments<F, T, std::result::Result<Computed<T>, E>>,
        function: F,
    ) -> Result<()> {
        self.define_operation::<F>(
            output.raw,
            args.slots(),
            Computation::Apply(args.operation(function, |value| value.map_err(foreign_error))),
            true,
        )
    }

    /// Validate all possible predecessors, then demand only the selected branch
    /// during evaluation. The selector returns an index into `alternatives`.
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
        self.define_conditional_impl(output, selector, alternatives, select, false)
    }

    /// Define a conditional with a pure branch mapping that can be inspected
    /// by readiness checks when the selector is a committed param or constant.
    /// Use a simple match over the selector here. Put domain calculations in
    /// graph nodes, where only evaluation can run them.
    pub fn define_inspectable_conditional<S: Value, T: Value, F, const N: usize>(
        &mut self,
        output: Node<T>,
        selector: impl Into<Node<S>>,
        alternatives: [Node<T>; N],
        select: F,
    ) -> Result<()>
    where
        F: Fn(&S) -> usize + Send + Sync + 'static,
    {
        self.define_conditional_impl(output, selector, alternatives, select, true)
    }

    fn define_conditional_impl<S: Value, T: Value, F, const N: usize>(
        &mut self,
        output: Node<T>,
        selector: impl Into<Node<S>>,
        alternatives: [Node<T>; N],
        select: F,
        inspectable: bool,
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
            Computation::Conditional {
                select: Arc::new(move |value| {
                    let index = select(downcast(value)?);
                    if index >= N {
                        return Err(crate::state(format!(
                            "conditional selected unknown branch {index}"
                        )));
                    }
                    Ok(index)
                }),
                inspectable,
            },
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
        node.metadata.conditional = matches!(operation, Computation::Conditional { .. });
        node.metadata.callable = Some(type_name::<F>().into());
        node.callable = Some((TypeId::of::<F>(), std::mem::size_of::<F>() == 0));
        node.arguments = arguments;
        node.operation = Some(operation);
        Ok(())
    }

    pub fn compile(self) -> Result<Graph> {
        let root = self
            .root
            .clone()
            .ok_or_else(|| build("graph has no root module"))?;
        for collection in self.modules.values() {
            let Some(first) = collection
                .members
                .as_ref()
                .and_then(|members| members.first())
            else {
                continue;
            };
            let members = collection
                .members
                .as_ref()
                .expect("collection contains member");
            let expected = self.modules[first].schema_version;
            if members
                .iter()
                .any(|id| self.modules[id].schema_version != expected)
            {
                return Err(build(format!(
                    "collection {} requires one module schema version",
                    collection.path
                )));
            }
        }
        let build_version = self
            .build_version
            .unwrap_or_else(|| concat!("graphwright@", env!("CARGO_PKG_VERSION")).into());
        let resolved = resolve_ports(&self.entries)?;
        let mut descriptions = BTreeMap::new();
        let mut locations = BTreeMap::new();
        let mut ports = BTreeMap::new();
        let mut nodes = BTreeMap::new();
        let by_slot: Vec<_> = resolved
            .iter()
            .map(|&index| resolved_id(&self.entries, index).clone())
            .collect();
        let mut by_id = BTreeMap::new();

        for (index, typed) in self.entries.iter().enumerate() {
            let codec = self.registry.codecs.get(&typed.type_id).cloned();
            let schema = self.registry.schemas.get(&typed.type_id).cloned();
            let id = &by_slot[index];
            match &typed.entry {
                Pending::Port(port) => {
                    let binding = match &self.entries[port.binding.unwrap()].entry {
                        Pending::Port(port) => Binding::Port(port.id.clone()),
                        Pending::Node(node) => Binding::Node(node.id.clone()),
                    };
                    ports.insert(
                        port.id.clone(),
                        PortDescription {
                            path: port.path.clone(),
                            module: port.module.clone(),
                            name: port.name.clone(),
                            schema,
                            rust_type: typed.rust_type.into(),
                            binding,
                            resolved: id.clone(),
                            alias: port.alias,
                            public: port.public,
                        },
                    );
                }
                Pending::Node(node) => {
                    let mut metadata = node.metadata.clone();
                    if let Some(location) = typed.location {
                        locations.insert(id.clone(), location);
                    }
                    metadata.schema = schema;
                    if let Some(param) = &mut metadata.param {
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

                    let mut argument_nodes = Vec::new();
                    for argument in &node.arguments {
                        for slot in &argument.slots {
                            if let Pending::Port(port) = &self.entries[slot.index].entry {
                                metadata.incoming.push(port.id.clone());
                            }
                        }
                        let (params, descriptor) = resolve_argument(argument, &by_slot);
                        argument_nodes.extend(params.iter().cloned());
                        metadata.arguments.push(descriptor);
                    }
                    metadata.dependencies = argument_nodes
                        .iter()
                        .cloned()
                        .collect::<BTreeSet<_>>()
                        .into_iter()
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
                        Arc::new(OperationSignature::new(
                            &build_version,
                            self.build_identity.as_deref(),
                            &self.modules,
                            &metadata,
                            callable,
                            typed.type_id,
                            node.configuration_signature.clone(),
                        ))
                    });
                    descriptions.insert(id.clone(), metadata);
                    by_id.insert(id.clone(), index);
                    nodes.insert(
                        id.clone(),
                        CompiledNode {
                            type_id: typed.type_id,
                            codec,
                            default: node.default.clone(),
                            constant: node.constant.clone().map(|value| (value, occurrence())),
                            operation: node.operation.clone(),
                            signature,
                            argument_nodes,
                        },
                    );
                }
            }
        }

        let mut validations = Vec::new();
        let mut validation_descriptions = BTreeMap::new();
        let mut validation_rules = BTreeMap::new();
        for (path, pending) in self.validations {
            let (params, descriptors): (Vec<_>, Vec<_>) = pending
                .arguments
                .iter()
                .map(|argument| resolve_argument(argument, &by_slot))
                .unzip();
            let dependencies: Vec<_> = params.into_iter().flatten().collect();
            if let Some(node) = dependencies
                .iter()
                .map(|id| &descriptions[id])
                .find(|node| node.param.is_none() && !node.constant)
            {
                return Err(build(format!(
                    "validator {path} cannot use computed node {}",
                    node.path
                )));
            }
            validation_descriptions.insert(path.clone(), descriptors);
            let id = pending.metadata.id.clone();
            validation_rules.insert(path.clone(), pending.metadata);
            match pending.operation {
                PendingValidation::Candidate(operation) => validations.push(CandidateValidator {
                    path,
                    id,
                    dependencies,
                    operation,
                }),
                PendingValidation::Structural(check) => {
                    check()
                        .map_err(|error| build(format!("structural validator {path}: {error}")))?;
                }
            }
        }
        let (order, consumers) = topological(&descriptions, &locations)?;
        let mut description = Description {
            revision: GraphRevision(String::new()),
            build: build_version,
            build_identity: self.build_identity,
            resource_context: self.context.identity(),
            root,
            modules: self.modules,
            nodes: descriptions,
            ports,
            validations: validation_descriptions,
            validation_rules,
        };
        description.revision = description.fingerprint()?;
        Ok(Graph(Arc::new(Compiled {
            owner: self.owner,
            description: Arc::new(description),
            order,
            by_slot,
            by_id,
            nodes,
            consumers,
            registry: self.registry,
            validations,
        })))
    }
}

fn encode_source(value: &Erased, codec: Option<&Codec>) -> (Option<Json>, Option<String>) {
    let Some(codec) = codec else {
        return (None, Some("no registered codec for source value".into()));
    };
    match codec.encode(value) {
        Ok(encoded) => (Some(encoded), None),
        Err(error) => (None, Some(error.to_string())),
    }
}

fn validation_rule<F>(
    module: &Module,
    key: &str,
    implementation: &str,
    kind: ValidationKind,
) -> ValidationRule {
    ValidationRule {
        id: ValidationRuleId(child_id(module.id.as_str(), 'v', key)),
        implementation: implementation.into(),
        callable: type_name::<F>().into(),
        kind,
        structural_facts: None,
    }
}

fn resolve_argument(argument: &Slots, slots: &[NodeId]) -> (Vec<NodeId>, Argument) {
    let members: Vec<_> = argument
        .slots
        .iter()
        .map(|slot| slots[slot.index].clone())
        .collect();
    let descriptor = match &argument.shape {
        Shape::Scalar => Argument::Scalar(members[0].clone()),
        Shape::Ordered(keys) => {
            Argument::Ordered(keys.iter().cloned().zip(members.iter().cloned()).collect())
        }
        Shape::Keyed(keys) => {
            Argument::Keyed(keys.iter().cloned().zip(members.iter().cloned()).collect())
        }
    };
    (members, descriptor)
}

fn check_names(key: &str, name: &str) -> Result<()> {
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

type Consumers = BTreeMap<NodeId, BTreeSet<NodeId>>;

fn topological(
    nodes: &BTreeMap<NodeId, NodeDescription>,
    locations: &BTreeMap<NodeId, SourceLocation>,
) -> Result<(Vec<NodeId>, Consumers)> {
    let mut consumers = Consumers::new();
    let mut counts = BTreeMap::new();
    let mut ready = BTreeSet::new();
    for (id, node) in nodes {
        let dependencies: BTreeSet<_> = node.dependencies.iter().collect();
        if dependencies.is_empty() {
            ready.insert(id.clone());
        }
        counts.insert(id, dependencies.len());
        for dependency in dependencies {
            consumers
                .entry(dependency.clone())
                .or_default()
                .insert(id.clone());
        }
    }
    let mut order = Vec::with_capacity(nodes.len());
    while let Some(node) = ready.pop_first() {
        for dependent in consumers.get(&node).into_iter().flatten() {
            let count = counts.get_mut(dependent).unwrap();
            *count -= 1;
            if *count == 0 {
                ready.insert(dependent.clone());
            }
        }
        order.push(node);
    }
    if order.len() == nodes.len() {
        return Ok((order, consumers));
    }

    let mut current = *counts
        .iter()
        .filter(|(_, count)| **count != 0)
        .min_by_key(|(id, _)| &nodes[id].path)
        .unwrap()
        .0;
    let mut seen = BTreeMap::new();
    let mut chain: Vec<&NodeId> = Vec::new();
    loop {
        if let Some(&start) = seen.get(current) {
            let mut cycle = chain[start..].to_vec();
            let first = cycle
                .iter()
                .enumerate()
                .min_by_key(|(_, id)| &nodes[*id].path)
                .unwrap()
                .0;
            cycle.rotate_left(first);
            cycle.push(cycle[0]);
            let paths = cycle
                .iter()
                .map(|id| nodes[*id].path.as_str())
                .collect::<Vec<_>>()
                .join(" -> ");
            let location = cycle.iter().find_map(|id| locations.get(*id).copied());
            return Err(build(format!(
                "computational cycle detected (depends-on direction): {paths}{}",
                location_suffix(location)
            )));
        }
        seen.insert(current, chain.len());
        chain.push(current);
        current = nodes[current]
            .dependencies
            .iter()
            .filter(|id| counts[id] != 0)
            .min_by_key(|id| &nodes[*id].path)
            .unwrap();
    }
}
