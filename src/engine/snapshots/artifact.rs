use super::{Engine, ModelDefinition, ModelLineageId, Retired, Scenario, ScenarioId};
use crate::identity::occurrence;
use crate::{
    Graph, InputState, ModuleId, NodeId, Result, engine::scenario::InputValue, graph::Description,
    state,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value as Json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    sync::Arc,
};

const FORMAT: u32 = 1;

/// One committed input and its registered semantic schema.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InputRecord {
    pub id: NodeId,
    pub schema: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub state: InputRecordState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum InputRecordState {
    Missing,
    Present(Json),
}

/// Identity and provenance of externally acquired immutable bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalArtifact {
    pub source: String,
    pub format: String,
    pub schema: String,
    pub blake3: String,
}

impl ExternalArtifact {
    pub fn from_bytes(
        source: impl Into<String>,
        format: impl Into<String>,
        schema: impl Into<String>,
        bytes: &[u8],
    ) -> Self {
        Self {
            source: source.into(),
            format: format.into(),
            schema: schema.into(),
            blake3: blake3::hash(bytes).to_hex().to_string(),
        }
    }

    /// Validate content supplied by an application or artifact store.
    pub fn verify(&self, mut contents: impl Read) -> Result<()> {
        self.check_identity()?;
        let mut hasher = blake3::Hasher::new();
        std::io::copy(&mut contents, &mut hasher)?;
        let expected = blake3::Hash::from_hex(&self.blake3).expect("fingerprint validated");
        if hasher.finalize() != expected {
            return Err(state(format!(
                "external artifact fingerprint mismatch for {}",
                self.source
            )));
        }
        Ok(())
    }

    pub(super) fn check_identity(&self) -> Result<()> {
        if self.source.is_empty()
            || self.format.is_empty()
            || self.schema.is_empty()
            || blake3::Hash::from_hex(&self.blake3).is_err()
        {
            return Err(state(
                "external artifact needs a source, format, schema and valid BLAKE3 fingerprint",
            ));
        }
        Ok(())
    }
}

/// Versioned authoritative state. Computed values and runtime handles belong
/// to separate execution evidence.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScenarioArtifact {
    pub format_version: u32,
    pub model_definition: String,
    pub model_schema_version: u32,
    pub configuration_schema: String,
    pub lineage: ModelLineageId,
    pub saved_scenario: ScenarioId,
    pub implementation: String,
    pub configuration: Json,
    pub modules: Vec<ModuleRecord>,
    pub inputs: Vec<InputRecord>,
    #[serde(default)]
    pub external_artifacts: BTreeMap<NodeId, ExternalArtifact>,
    #[serde(default)]
    retired: Retired,
    #[serde(default)]
    pub migrations: Vec<(u32, u32)>,
    #[serde(default)]
    pub module_migrations: Vec<ModuleUpgrade>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleRecord {
    pub id: ModuleId,
    pub definition: String,
    pub schema_version: u32,
    pub members: Option<Vec<ModuleId>>,
}

fn module_records(graph: &Graph) -> Vec<ModuleRecord> {
    graph
        .description()
        .modules
        .iter()
        .map(|(id, module)| ModuleRecord {
            id: id.clone(),
            definition: module.definition.clone(),
            schema_version: module.schema_version,
            members: module.members.clone(),
        })
        .collect()
}

/// A reviewable manifest for one representative compiled configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelManifest {
    pub format_version: u32,
    pub model_definition: String,
    pub model_schema_version: u32,
    pub configuration_schema: String,
    pub topology: Description,
}

impl<M: ModelDefinition> Scenario<M> {
    pub fn manifest(&self) -> ModelManifest {
        ModelManifest {
            format_version: FORMAT,
            model_definition: definition(self.graph()).into(),
            model_schema_version: M::SCHEMA_VERSION,
            configuration_schema: M::CONFIG_SCHEMA.into(),
            topology: self.graph().description().clone(),
        }
    }
}

impl ScenarioArtifact {
    fn check_header(&self) -> Result<()> {
        if self.format_version != FORMAT {
            return Err(state(format!(
                "unsupported scenario artifact format {}",
                self.format_version
            )));
        }
        if self.model_definition.is_empty()
            || self.configuration_schema.is_empty()
            || self.model_schema_version == 0
        {
            return Err(state("invalid scenario artifact identity or schema"));
        }
        Ok(())
    }

    fn input_index(&self) -> Result<BTreeMap<NodeId, InputRecord>> {
        let mut inputs = BTreeMap::new();
        for record in &self.inputs {
            if inputs.insert(record.id.clone(), record.clone()).is_some() {
                return Err(state(format!("duplicate saved input {}", record.id)));
            }
        }
        for (id, artifact) in &self.external_artifacts {
            artifact.check_identity()?;
            if !inputs
                .get(id)
                .is_some_and(|input| matches!(input.state, InputRecordState::Present(_)))
            {
                return Err(state(format!(
                    "external artifact references an absent committed input {id}"
                )));
            }
        }
        Ok(inputs)
    }

    fn module_index(&self) -> Result<BTreeMap<&ModuleId, &ModuleRecord>> {
        let mut modules = BTreeMap::new();
        for module in &self.modules {
            if module.definition.is_empty()
                || module.schema_version == 0
                || modules.insert(&module.id, module).is_some()
            {
                return Err(state(format!(
                    "invalid or duplicate saved module {}",
                    module.id
                )));
            }
        }
        Ok(modules)
    }
}

fn definition(graph: &Graph) -> &str {
    let desc = graph.description();
    &desc.modules[&desc.root].definition
}

impl Engine {
    pub fn save<M: ModelDefinition>(&self, scenario: &Scenario<M>) -> Result<ScenarioArtifact>
    where
        M::Config: Serialize,
    {
        let graph = scenario.graph();
        let artifact = ScenarioArtifact {
            format_version: FORMAT,
            model_definition: definition(graph).into(),
            model_schema_version: M::SCHEMA_VERSION,
            configuration_schema: M::CONFIG_SCHEMA.into(),
            lineage: scenario.lineage(),
            saved_scenario: scenario.id(),
            implementation: graph.description().build.clone(),
            configuration: serde_json::to_value(scenario.config())?,
            modules: module_records(graph),
            inputs: graph
                .description()
                .nodes
                .iter()
                .filter(|(_, node)| node.input.is_some())
                .map(|(id, node)| {
                    let codec = graph.compiled(id).codec.as_ref().ok_or_else(|| {
                        state(format!("no registered schema and codec for {}", node.path))
                    })?;
                    let state = match scenario.inputs.values().get(id) {
                        Some(input) => InputRecordState::Present(codec.encode(&input.value)?),
                        None => InputRecordState::Missing,
                    };
                    Ok(InputRecord {
                        id: id.clone(),
                        schema: codec.schema.clone(),
                        unit: node.input.as_ref().and_then(|input| input.unit.clone()),
                        state,
                    })
                })
                .collect::<Result<_>>()?,
            retired: (*scenario.retired).clone(),
            external_artifacts: (*scenario.external_artifacts).clone(),
            migrations: scenario.migrations.to_vec(),
            module_migrations: scenario.module_migrations.to_vec(),
        };
        artifact.check_header()?;
        Ok(artifact)
    }

    /// Strictly restore the saved configuration, identities and committed slots.
    /// Values and the scenario receive fresh runtime versions on import.
    pub fn restore<M: ModelDefinition>(&self, artifact: &ScenarioArtifact) -> Result<Scenario<M>>
    where
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        self.restore_verified(artifact, |reference| {
            Err(state(format!(
                "external artifact {} requires verification during restore",
                reference.source
            )))
        })
    }

    /// Restore a scenario after the application verifies referenced artifacts.
    /// A verifier can read from a local store and call `ExternalArtifact::verify`.
    pub fn restore_verified<M: ModelDefinition>(
        &self,
        artifact: &ScenarioArtifact,
        mut verify: impl FnMut(&ExternalArtifact) -> Result<()>,
    ) -> Result<Scenario<M>>
    where
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        let (graph, model, config) = compile_artifact::<M>(artifact)?;
        let inputs = restore_inputs(&graph, artifact)?;
        for reference in artifact.external_artifacts.values() {
            verify(reference)?;
        }
        Ok(Scenario {
            graph,
            model: Arc::new(model),
            config: Arc::new(config),
            inputs,
            lineage: artifact.lineage,
            retired: Arc::new(artifact.retired.clone()),
            structure_change: None,
            migrations: Arc::from(artifact.migrations.clone()),
            module_migrations: Arc::from(artifact.module_migrations.clone()),
            external_artifacts: Arc::new(artifact.external_artifacts.clone()),
        })
    }

    /// Apply registered migrations and validate the resulting artifact against a
    /// candidate graph. The original artifact remains available for audit.
    pub fn upgrade<M: ModelDefinition>(
        &self,
        saved: &ScenarioArtifact,
        registry: &MigrationRegistry,
    ) -> Result<Upgrade>
    where
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        saved.check_header()?;
        let original = saved.input_index()?;
        let path = registry.path(
            &saved.model_definition,
            saved.model_schema_version,
            M::SCHEMA_VERSION,
        )?;
        let mut draft = MigrationDraft {
            configuration: saved.configuration.clone(),
            inputs: original.clone(),
            defaults: BTreeSet::new(),
            mappings: BTreeMap::new(),
            external_artifacts: saved.external_artifacts.clone(),
        };
        for step in &path {
            (registry.steps[&saved.model_definition][step])(&mut draft)?;
        }
        let mut scenario = saved.clone();
        scenario.model_schema_version = M::SCHEMA_VERSION;
        if !path.is_empty() {
            scenario.configuration_schema = M::CONFIG_SCHEMA.into();
        }
        scenario.configuration = draft.configuration.clone();
        scenario.migrations.extend(path.iter().copied());
        let (graph, _, _) = compile_artifact::<M>(&scenario)?;
        let saved_modules = saved.module_index()?;
        scenario.modules = module_records(&graph);
        let mut local_steps = Vec::new();
        for module in &scenario.modules {
            let Some(previous) = saved_modules.get(&module.id) else {
                continue;
            };
            if previous.definition != module.definition {
                return Err(state(format!(
                    "module {} requires a new key after a definition change",
                    module.id
                )));
            }
            let migrations = migration_path(
                registry.module_steps.get(&module.definition),
                previous.schema_version,
                module.schema_version,
            )?;
            for step in migrations {
                let mut local = ModuleMigration {
                    id: &module.id,
                    graph: &graph,
                    draft: &mut draft,
                };
                registry.module_steps[&module.definition][&step](&mut local)?;
                local_steps.push(ModuleUpgrade {
                    module: module.id.clone(),
                    definition: module.definition.clone(),
                    from: step.0,
                    to: step.1,
                });
            }
        }
        if !path.is_empty() || !local_steps.is_empty() || saved.modules != scenario.modules {
            scenario.saved_scenario = ScenarioId(occurrence());
        }
        scenario
            .module_migrations
            .extend(local_steps.iter().cloned());
        for id in &draft.defaults {
            let node = graph
                .description()
                .nodes
                .get(id)
                .filter(|node| node.input.is_some())
                .ok_or_else(|| state(format!("migration default references unknown input {id}")))?;
            let compiled = graph.compiled(id);
            let value = compiled
                .default
                .as_ref()
                .ok_or_else(|| state(format!("no approved default for {}", node.path)))?;
            let codec = compiled
                .codec
                .as_ref()
                .ok_or_else(|| state(format!("no codec for {}", node.path)))?;
            draft.inputs.insert(
                id.clone(),
                InputRecord {
                    id: id.clone(),
                    schema: codec.schema.clone(),
                    unit: node.input.as_ref().and_then(|input| input.unit.clone()),
                    state: InputRecordState::Present(codec.encode(value)?),
                },
            );
        }
        scenario.implementation = graph.description().build.clone();
        scenario.inputs = draft.inputs.values().cloned().collect();
        scenario.external_artifacts = draft.external_artifacts;
        restore_inputs(&graph, &scenario)?;
        let report = UpgradeReport {
            steps: path,
            module_steps: local_steps,
            retained: original
                .iter()
                .filter(|(id, record)| draft.inputs.get(*id) == Some(*record))
                .map(|(id, _)| id.clone())
                .collect(),
            transformed: draft
                .inputs
                .iter()
                .filter(|(id, new)| {
                    original.get(*id) != Some(*new) && !draft.defaults.contains(*id)
                })
                .map(|(id, _)| id.clone())
                .collect(),
            defaulted: draft.defaults,
            obsolete: original
                .keys()
                .filter(|id| !draft.inputs.contains_key(*id))
                .cloned()
                .collect(),
            mappings: draft.mappings,
            implementation_changed: saved.implementation != scenario.implementation,
        };
        Ok(Upgrade { scenario, report })
    }
}

fn compile_artifact<M: ModelDefinition>(
    artifact: &ScenarioArtifact,
) -> Result<(Graph, M, M::Config)>
where
    M::Config: DeserializeOwned + Clone,
{
    artifact.check_header()?;
    if artifact.model_schema_version != M::SCHEMA_VERSION
        || artifact.configuration_schema != M::CONFIG_SCHEMA
    {
        return Err(state("saved scenario needs an explicit schema upgrade"));
    }
    let config: M::Config = serde_json::from_value(artifact.configuration.clone())?;
    let (graph, model) = Graph::build(|builder| M::build(builder, config.clone()))?;
    if definition(&graph) != artifact.model_definition {
        return Err(state(
            "saved scenario belongs to a different model definition",
        ));
    }
    artifact.retired.validate(&graph)?;
    Ok((graph, model, config))
}

fn restore_inputs(graph: &Graph, artifact: &ScenarioArtifact) -> Result<InputState> {
    let saved_modules = artifact.module_index()?;
    let current_modules = module_records(graph);
    if saved_modules.len() != current_modules.len()
        || current_modules
            .iter()
            .any(|current| saved_modules.get(&current.id).copied() != Some(current))
    {
        return Err(state(
            "saved module membership or schema differs; an explicit upgrade is required",
        ));
    }
    let mut records = artifact.input_index()?;
    let mut values = BTreeMap::new();
    for (id, node) in &graph.description().nodes {
        if node.input.is_none() {
            continue;
        }
        let record = records
            .remove(id)
            .ok_or_else(|| state(format!("missing saved record for {}", node.path)))?;
        if record.unit != node.input.as_ref().and_then(|input| input.unit.clone()) {
            return Err(state(format!(
                "incompatible saved input unit for {}",
                node.path
            )));
        }
        let codec = graph
            .compiled(id)
            .codec
            .as_ref()
            .filter(|codec| codec.schema == record.schema)
            .ok_or_else(|| state(format!("incompatible saved input schema for {}", node.path)))?;
        if let InputRecordState::Present(encoded) = record.state {
            values.insert(
                id.clone(),
                InputValue {
                    value: codec.decode(&encoded)?,
                    revision: occurrence(),
                },
            );
        }
    }
    if let Some(id) = records.keys().next() {
        return Err(state(format!("unknown saved input {id}")));
    }
    let mut inputs = InputState::attached(graph.clone(), values, occurrence());
    inputs.validate(graph)?;
    Ok(inputs)
}

type VersionStep = (u32, u32);
type MigrationFn = dyn Fn(&mut MigrationDraft) -> Result<()> + Send + Sync;
type ModuleMigrationFn = dyn Fn(&mut ModuleMigration<'_>) -> Result<()> + Send + Sync;
type Steps<F> = BTreeMap<String, BTreeMap<VersionStep, Box<F>>>;

#[derive(Default)]
pub struct MigrationRegistry {
    steps: Steps<MigrationFn>,
    module_steps: Steps<ModuleMigrationFn>,
}

impl MigrationRegistry {
    pub fn register(
        &mut self,
        model: &str,
        from: u32,
        to: u32,
        migrate: impl Fn(&mut MigrationDraft) -> Result<()> + Send + Sync + 'static,
    ) -> Result<()> {
        register_step(&mut self.steps, model, from, to, Box::new(migrate))
    }

    fn path(&self, model: &str, from: u32, to: u32) -> Result<Vec<VersionStep>> {
        migration_path(self.steps.get(model), from, to)
    }

    /// Register a schema transform applied separately to each surviving
    /// instance after the candidate configuration has been compiled.
    pub fn register_module(
        &mut self,
        definition: &str,
        from: u32,
        to: u32,
        migrate: impl Fn(&mut ModuleMigration<'_>) -> Result<()> + Send + Sync + 'static,
    ) -> Result<()> {
        register_step(
            &mut self.module_steps,
            definition,
            from,
            to,
            Box::new(migrate),
        )
    }
}

fn register_step<F: ?Sized>(
    registry: &mut Steps<F>,
    definition: &str,
    from: u32,
    to: u32,
    migrate: Box<F>,
) -> Result<()> {
    if definition.is_empty() || from == 0 || from >= to {
        return Err(state(
            "a migration needs a definition identity and increasing schema versions",
        ));
    }
    let table = registry.entry(definition.into()).or_default();
    let std::collections::btree_map::Entry::Vacant(entry) = table.entry((from, to)) else {
        return Err(state("duplicate migration registration"));
    };
    entry.insert(migrate);
    Ok(())
}

fn migration_path<F: ?Sized>(
    steps: Option<&BTreeMap<VersionStep, Box<F>>>,
    from: u32,
    to: u32,
) -> Result<Vec<VersionStep>> {
    if from == to {
        return Ok(Vec::new());
    }
    let Some(steps) = steps else {
        return Err(state("no registered migration path"));
    };
    let mut paths = BTreeMap::from([(to, Some(Vec::new()))]);
    for &(start, end) in steps.keys().rev() {
        if start < from || end > to {
            continue;
        }
        if let Some(tail) = paths.get(&end) {
            let path = tail.as_ref().map(|tail| {
                let mut path = vec![(start, end)];
                path.extend_from_slice(tail);
                path
            });
            paths
                .entry(start)
                .and_modify(|path| *path = None)
                .or_insert(path);
        }
    }
    match paths.remove(&from) {
        Some(Some(path)) => Ok(path),
        Some(None) => Err(state("ambiguous migration path")),
        None => Err(state("no registered migration path")),
    }
}

/// Access to the directly owned input records of one module instance.
pub struct ModuleMigration<'a> {
    id: &'a ModuleId,
    graph: &'a Graph,
    draft: &'a mut MigrationDraft,
}

impl ModuleMigration<'_> {
    pub fn module_id(&self) -> &ModuleId {
        self.id
    }

    pub fn candidate(&self) -> &Graph {
        self.graph
    }

    pub fn input(&self, id: &NodeId) -> Result<Option<&InputRecord>> {
        self.check_id(id)?;
        Ok(self.draft.input(id))
    }

    pub fn add(&mut self, input: InputRecord) -> Result<()> {
        self.check_id(&input.id)?;
        self.draft.add(input)
    }

    pub fn replace(&mut self, input: InputRecord) -> Result<()> {
        self.check_id(&input.id)?;
        self.draft.replace(input)
    }

    pub fn remove(&mut self, id: &NodeId) -> Result<InputRecord> {
        self.check_id(id)?;
        self.draft.remove(id)
    }

    pub fn move_input(&mut self, from: &NodeId, to: NodeId) -> Result<()> {
        self.check_id(from)?;
        self.check_id(&to)?;
        self.draft.move_input(from, to)
    }

    pub fn initialize_default(&mut self, id: NodeId) -> Result<()> {
        self.check_id(&id)?;
        self.draft.initialize_default(id)
    }

    fn check_id(&self, id: &NodeId) -> Result<()> {
        if id
            .as_str()
            .strip_prefix(self.id.as_str())
            .is_some_and(|tail| tail.starts_with("/n"))
        {
            Ok(())
        } else {
            Err(state(format!("input {id} is outside module {}", self.id)))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleUpgrade {
    pub module: ModuleId,
    pub definition: String,
    pub from: u32,
    pub to: u32,
}

/// An isolated candidate for a registered migration. Moves and additions
/// reject an existing destination. Replace an existing record explicitly.
pub struct MigrationDraft {
    pub configuration: Json,
    inputs: BTreeMap<NodeId, InputRecord>,
    defaults: BTreeSet<NodeId>,
    mappings: BTreeMap<NodeId, NodeId>,
    external_artifacts: BTreeMap<NodeId, ExternalArtifact>,
}

impl MigrationDraft {
    pub fn input(&self, id: &NodeId) -> Option<&InputRecord> {
        self.inputs.get(id)
    }

    pub fn add(&mut self, input: InputRecord) -> Result<()> {
        self.require_vacant(&input.id)?;
        self.inputs.insert(input.id.clone(), input);
        Ok(())
    }

    pub fn replace(&mut self, input: InputRecord) -> Result<()> {
        let current = self
            .inputs
            .get_mut(&input.id)
            .ok_or_else(|| state(format!("unknown migration input {}", input.id)))?;
        self.external_artifacts.remove(&input.id);
        *current = input;
        Ok(())
    }

    pub fn remove(&mut self, id: &NodeId) -> Result<InputRecord> {
        let removed = self
            .inputs
            .remove(id)
            .ok_or_else(|| state(format!("unknown migration input {id}")))?;
        self.external_artifacts.remove(id);
        Ok(removed)
    }

    pub fn move_input(&mut self, from: &NodeId, to: NodeId) -> Result<()> {
        self.require_vacant(&to)?;
        if self.mappings.contains_key(from) || self.mappings.values().any(|id| id == &to) {
            return Err(state("conflicting migration identity mapping"));
        }
        let artifact = self.external_artifacts.get(from).cloned();
        let mut input = self.remove(from)?;
        input.id = to.clone();
        self.inputs.insert(to.clone(), input);
        if let Some(artifact) = artifact {
            self.external_artifacts.insert(to.clone(), artifact);
        }
        self.mappings.insert(from.clone(), to);
        Ok(())
    }

    pub fn initialize_default(&mut self, id: NodeId) -> Result<()> {
        self.require_vacant(&id)?;
        self.defaults.insert(id);
        Ok(())
    }

    fn require_vacant(&self, id: &NodeId) -> Result<()> {
        if self.inputs.contains_key(id) || self.defaults.contains(id) {
            return Err(state(format!("duplicate migration destination {id}")));
        }
        Ok(())
    }
}

pub struct Upgrade {
    pub scenario: ScenarioArtifact,
    pub report: UpgradeReport,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeReport {
    pub steps: Vec<(u32, u32)>,
    pub module_steps: Vec<ModuleUpgrade>,
    pub retained: BTreeSet<NodeId>,
    pub transformed: BTreeSet<NodeId>,
    pub defaulted: BTreeSet<NodeId>,
    pub obsolete: BTreeSet<NodeId>,
    pub mappings: BTreeMap<NodeId, NodeId>,
    pub implementation_changed: bool,
}
