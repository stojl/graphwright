use super::{
    adapter::{Shape, Slots, domain_error},
    *,
};
use crate::{
    build,
    value::{Registry, ValueComparison, downcast},
};
use serde::de::DeserializeOwned;
use std::{
    any::type_name,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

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
    validator: Option<Arc<Validator>>,
    arguments: Vec<Slots>,
    operation: Option<Arc<Operation>>,
    configuration_signature: Option<blake3::Hash>,
    callable_type: Option<TypeId>,
}

struct PendingPort {
    id: PortId,
    path: String,
    module: ModuleId,
    name: String,
    binding: Option<usize>,
}

enum Pending {
    Node(Box<PendingNode>),
    Port(PendingPort),
}

struct TypedEntry {
    type_id: TypeId,
    rust_type: &'static str,
    entry: Pending,
}

impl TypedEntry {
    fn path(&self) -> &str {
        match &self.entry {
            Pending::Node(node) => &node.metadata.path,
            Pending::Port(port) => &port.path,
        }
    }
}

pub struct GraphBuilder {
    owner: u64,
    root: Option<ModuleId>,
    modules: BTreeMap<ModuleId, ModuleDescription>,
    module_keys: BTreeMap<ModuleId, BTreeSet<String>>,
    port_names: BTreeMap<ModuleId, BTreeSet<String>>,
    entries: Vec<TypedEntry>,
    registry: Registry,
    build_version: Option<String>,
}

impl Default for GraphBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl GraphBuilder {
    pub fn new() -> Self {
        Self {
            owner: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
            root: None,
            modules: BTreeMap::new(),
            module_keys: BTreeMap::new(),
            port_names: BTreeMap::new(),
            entries: Vec::new(),
            registry: Registry::default(),
            build_version: None,
        }
    }

    /// Set the model build identity recorded in graph and execution records.
    /// Use a version that changes when compiled implementations change.
    pub fn build_version(&mut self, version: impl Into<String>) {
        self.build_version = Some(version.into());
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

    pub fn register<T: Value + Serialize + DeserializeOwned>(
        &mut self,
        schema: &str,
    ) -> Result<()> {
        self.check_schema::<T>(schema)?;
        self.registry.register::<T>(schema);
        Ok(())
    }

    pub fn register_codec<T: Value>(
        &mut self,
        schema: &str,
        encode: impl Fn(&T) -> Result<Json> + Send + Sync + 'static,
        decode: impl Fn(&Json) -> Result<T> + Send + Sync + 'static,
        compare: impl Fn(&T, &T, Policy) -> ValueComparison + Send + Sync + 'static,
    ) -> Result<()> {
        self.check_schema::<T>(schema)?;
        self.registry.insert(schema, encode, decode, compare);
        Ok(())
    }

    fn check_schema<T: Value>(&self, schema: &str) -> Result<()> {
        if schema.is_empty() {
            return Err(build("schema identity must be nonempty"));
        }
        let type_id = TypeId::of::<T>();
        for (registered, codec) in &self.registry.codecs {
            if *registered == type_id || codec.schema == schema {
                return Err(build(format!("duplicate codec registration for {schema}")));
            }
        }
        Ok(())
    }

    pub fn root(&mut self, key: &str, name: &str, definition: &str) -> Result<Module> {
        if self.root.is_some() {
            return Err(build("graph already has a root module"));
        }
        check_names(key, name)?;
        if definition.is_empty() {
            return Err(build("module definition identity must be nonempty"));
        }
        let id = ModuleId(child_id("", 'm', key));
        self.modules.insert(
            id.clone(),
            ModuleDescription {
                path: String::new(),
                name: name.into(),
                local_key: key.into(),
                definition: definition.into(),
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
        let path = self.check_child(parent, key, name)?;
        let id = ModuleId(child_id(parent.id.as_str(), 'm', key));
        let owner = self.modules.get_mut(&parent.id).unwrap();
        owner.entries.insert(name.into(), Entry::Module(id.clone()));
        if let Some(members) = &mut owner.members {
            members.push(id.clone());
        }
        self.modules.insert(
            id.clone(),
            ModuleDescription {
                path,
                name: name.into(),
                local_key: key.into(),
                definition: definition.into(),
                parent: Some(parent.id.clone()),
                entries: BTreeMap::new(),
                members: collection.then(Vec::new),
            },
        );
        Ok(Module {
            owner: self.owner,
            id,
            root: false,
        })
    }

    fn check_module(&self, module: &Module) -> Result<&ModuleDescription> {
        self.modules
            .get(&module.id)
            .filter(|_| module.owner == self.owner)
            .ok_or_else(|| build("module belongs to another builder"))
    }

    fn check_child(&mut self, module: &Module, key: &str, name: &str) -> Result<String> {
        check_names(key, name)?;
        let parent = self.check_module(module)?;
        let path = child_path(&parent.path, name);
        let port_exists = self
            .port_names
            .get(&module.id)
            .is_some_and(|ports| ports.contains(name));
        let keys = self.module_keys.entry(module.id.clone()).or_default();
        if keys.contains(key) {
            return Err(build(format!("duplicate key {key:?} at {path}")));
        }
        if self.modules[&module.id].entries.contains_key(name) || port_exists {
            return Err(build(format!("duplicate name at {path}")));
        }
        keys.insert(key.into());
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
        });
        Node::new(raw)
    }

    pub fn incoming<T: Value>(&mut self, module: &Module, name: &str) -> Result<Node<T>> {
        check_names(name, name)?;
        let owner = self.check_module(module)?;
        let path = child_path(&owner.path, name);
        if owner.entries.contains_key(name)
            || !self
                .port_names
                .entry(module.id.clone())
                .or_default()
                .insert(name.into())
        {
            return Err(build(format!("duplicate name at {path}")));
        }
        Ok(self.push(Pending::Port(PendingPort {
            id: PortId(child_id(module.id.as_str(), 'p', name)),
            path,
            module: module.id.clone(),
            name: name.into(),
            binding: None,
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
            return Err(build("only incoming dependencies can be bound"));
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
        self.add_node(module, key, name, options, None, None)
    }

    pub fn input<T: Value>(
        &mut self,
        module: &Module,
        key: &str,
        name: &str,
        default: Option<T>,
        options: InputOptions<'_>,
    ) -> Result<Input<T>> {
        let metadata = InputDescription {
            label: if options.label.is_empty() {
                name.into()
            } else {
                options.label.into()
            },
            description: options.description.into(),
            has_default: default.is_some(),
            default: None,
            validation: None,
        };
        Ok(Input(self.add_node(
            module,
            key,
            name,
            options.node,
            Some(metadata),
            default.map(|value| Arc::new(value) as Erased),
        )?))
    }

    fn add_node<T: Value>(
        &mut self,
        module: &Module,
        key: &str,
        name: &str,
        options: NodeOptions<'_>,
        input: Option<InputDescription>,
        default: Option<Erased>,
    ) -> Result<Node<T>> {
        if options.implementation.is_empty() || !options.policy.valid() {
            return Err(build(format!(
                "invalid implementation identity or comparison policy for {name}"
            )));
        }
        if input.is_some() && options.output {
            return Err(build(format!("input {name} cannot be marked an output")));
        }
        self.check_module(module)?;
        if self.modules[&module.id].members.is_some() {
            return Err(build("collections contain only module instances"));
        }
        let path = self.check_child(module, key, name)?;
        let id = NodeId(child_id(module.id.as_str(), 'n', key));
        let entry = if input.is_some() {
            Entry::Input(id.clone())
        } else {
            Entry::Computation(id.clone())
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
                local_key: key.into(),
                module: module.id.clone(),
                schema: None,
                rust_type: type_name::<T>().into(),
                implementation: options.implementation.into(),
                callable: None,
                policy: options.policy,
                public: options.public,
                output: options.output,
                input,
                dependencies: Vec::new(),
                arguments: Vec::new(),
                incoming: Vec::new(),
                configuration: None,
                fallible: false,
            },
            default,
            validator: None,
            arguments: Vec::new(),
            operation: None,
            configuration_signature: None,
            callable_type: None,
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
        let data = serde_json::to_value(configuration)?;
        let signature = blake3::hash(&serde_json::to_vec(&data)?);
        let pending = self.pending_node(node.raw)?;
        if pending.metadata.input.is_some() {
            return Err(build(
                "operation configuration requires a computational node",
            ));
        }
        pending.metadata.configuration = Some(data);
        pending.configuration_signature = Some(signature);
        Ok(())
    }

    pub fn validate_input<T: Value, E: fmt::Display>(
        &mut self,
        input: Input<T>,
        version: &str,
        validate: impl Fn(&T) -> std::result::Result<(), E> + Send + Sync + 'static,
    ) -> Result<()> {
        if version.is_empty() {
            return Err(build("validator identity must be nonempty"));
        }
        let node = self.pending_node(input.0.raw)?;
        node.metadata.input.as_mut().unwrap().validation = Some(version.into());
        node.validator = Some(Arc::new(move |value| {
            validate(downcast(value)?).map_err(|error| crate::state(error.to_string()))
        }));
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
            args.operation(function, Ok),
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
            args.operation(function, |value| value.map_err(domain_error)),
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
        operation: Arc<Operation>,
        fallible: bool,
    ) -> Result<()> {
        for arg in &arguments {
            for &slot in &arg.slots {
                self.slot(slot)?;
            }
        }
        let node = self.pending_node(raw)?;
        if node.metadata.input.is_some() || node.operation.is_some() {
            return Err(build(format!(
                "multiple definitions for {}",
                node.metadata.path
            )));
        }
        node.metadata.fallible = fallible;
        node.metadata.callable = Some(type_name::<F>().into());
        node.callable_type = Some(TypeId::of::<F>());
        node.arguments = arguments;
        node.operation = Some(operation);
        Ok(())
    }

    pub fn compile(self) -> Result<Graph> {
        let root = self
            .root
            .clone()
            .ok_or_else(|| build("graph has no root module"))?;
        let resolved = resolve_ports(&self.entries)?;
        let mut descriptions = BTreeMap::new();
        let mut ports = BTreeMap::new();
        let mut nodes = BTreeMap::new();
        let mut by_slot = Vec::with_capacity(self.entries.len());
        let mut by_id = BTreeMap::new();

        for (index, typed) in self.entries.iter().enumerate() {
            let codec = self.registry.codecs.get(&typed.type_id).cloned();
            let schema = codec.as_ref().map(|codec| codec.schema.clone());
            let id = resolved_id(&self.entries, resolved[index]);
            by_slot.push(id.clone());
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
                        },
                    );
                }
                Pending::Node(node) => {
                    let mut metadata = node.metadata.clone();
                    metadata.schema = schema;
                    if let Some(input) = &mut metadata.input {
                        if let Some(default) = &node.default {
                            validate_input(&metadata.path, node.validator.as_deref(), default)?;
                            if let Some(codec) = &codec {
                                input.default = Some(codec.encode(default)?);
                            }
                        }
                    } else if node.operation.is_none() {
                        return Err(build(format!("undefined node {}", metadata.path)));
                    }

                    for argument in &node.arguments {
                        let mut inputs = Vec::with_capacity(argument.slots.len());
                        for slot in &argument.slots {
                            inputs.push(resolved_id(&self.entries, resolved[slot.index]).clone());
                            if let Pending::Port(port) = &self.entries[slot.index].entry {
                                metadata.incoming.push(port.id.clone());
                            }
                        }
                        metadata.dependencies.extend(inputs.iter().cloned());
                        metadata.arguments.push(match &argument.shape {
                            Shape::Scalar => Argument::Scalar(inputs.pop().unwrap()),
                            Shape::Ordered => Argument::Ordered(inputs),
                            Shape::Keyed(keys) => {
                                Argument::Keyed(keys.iter().cloned().zip(inputs).collect())
                            }
                        });
                    }

                    descriptions.insert(id.clone(), metadata);
                    by_id.insert(id.clone(), index);
                    nodes.insert(
                        id.clone(),
                        CompiledNode {
                            type_id: typed.type_id,
                            codec,
                            default: node.default.clone(),
                            validator: node.validator.clone(),
                            operation: node.operation.clone(),
                            configuration_signature: node.configuration_signature,
                            callable_type: node.callable_type,
                        },
                    );
                }
            }
        }

        let (order, consumers) = topological(&descriptions)?;
        let mut description = Description {
            revision: GraphRevision(String::new()),
            build: self
                .build_version
                .unwrap_or_else(|| concat!("graphwright@", env!("CARGO_PKG_VERSION")).into()),
            root,
            modules: self.modules,
            nodes: descriptions,
            ports,
        };
        let digest = blake3::hash(&serde_json::to_vec(&description)?);
        description.revision = GraphRevision(digest.to_hex().to_string());
        Ok(Graph(Arc::new(Compiled {
            owner: self.owner,
            description: Arc::new(description),
            order,
            by_slot,
            by_id,
            nodes,
            consumers,
            registry: self.registry,
        })))
    }
}

fn check_names(key: &str, name: &str) -> Result<()> {
    if key.is_empty() || name.is_empty() {
        return Err(build("stable keys and names must be nonempty"));
    }
    Ok(())
}

pub(crate) fn validate_input(
    path: &str,
    validator: Option<&Validator>,
    value: &Erased,
) -> Result<()> {
    if let Some(validate) = validator {
        validate(value).map_err(|error| crate::state(format!("invalid input {path}: {error}")))?;
    }
    Ok(())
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
                return Err(build(format!("incoming dependency alias cycle: {paths}")));
            }
            seen[current] = Some(root);
            chain.push(current);
            match &entries[current].entry {
                Pending::Node(_) => break current,
                Pending::Port(port) => {
                    let target = port.binding.ok_or_else(|| {
                        build(format!("unbound incoming dependency {}", port.path))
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

fn topological(nodes: &BTreeMap<NodeId, NodeDescription>) -> Result<(Vec<NodeId>, Consumers)> {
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
            return Err(build(format!(
                "computational cycle detected (depends-on direction): {paths}"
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
