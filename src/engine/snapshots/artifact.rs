use super::{Engine, ModelDefinition, ModelLineageId, Scenario, reconcile::Retired};
use crate::engine::reconcile::IdChanges;
use crate::identity::occurrence;
use crate::{
    Graph, ModuleId, NodeId, Result,
    engine::{
        ParamMigrationKind, ParamMigrationOrigin, SavedResults, SourceKind,
        scenario::{ParamMigrationHistory, ParamState, ParamValue},
    },
    graph::{BuildCompatibility, Description},
    state,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value as Json;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

const FORMAT: u32 = 2;
const MANIFEST_FORMAT: u32 = 2;

/// One committed param and its registered semantic schema.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParamRecord {
    pub id: NodeId,
    pub schema: String,
    pub state: ParamRecordState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum ParamRecordState {
    Missing,
    Present(Json),
}

/// Versioned authoritative state. Runtime handles and complete execution
/// evidence are kept separately.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioArtifact {
    pub format_version: u32,
    pub model_definition: String,
    pub model_schema_version: u32,
    pub configuration_schema: String,
    pub lineage: ModelLineageId,
    pub implementation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_identity: Option<String>,
    pub configuration: Json,
    pub modules: Vec<ModuleRecord>,
    pub params: Vec<ParamRecord>,
    /// Identities and schemas of canonical constants and computed nodes.
    pub entries: Vec<EntryRecord>,
    #[serde(default)]
    retired: Retired,
    #[serde(default)]
    pub migrations: Vec<(u32, u32)>,
    #[serde(default)]
    pub module_migrations: Vec<ModuleUpgrade>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identity_migrations: Vec<IdentityMigration>,
    /// An absent inventory means the writer did not record per-parameter history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param_migration_history: Option<BTreeMap<NodeId, Vec<ParamMigrationOrigin>>>,
    /// What the model gave when it was saved, if the writer chose to keep it.
    /// Restoring ignores it, and it is not part of the model's revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results: Option<SavedResults>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleRecord {
    pub id: ModuleId,
    pub definition: String,
    pub schema_version: u32,
    pub members: Option<Vec<ModuleId>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryRecord {
    pub id: NodeId,
    pub kind: EntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Constant,
    Computed,
}

impl EntryKind {
    fn of(constant: bool) -> Self {
        if constant {
            Self::Constant
        } else {
            Self::Computed
        }
    }
}

#[derive(PartialEq, Eq)]
enum EntryIdentity {
    Param(String),
    Other(EntryKind, Option<String>),
}

fn entry_records(graph: &Graph) -> Vec<EntryRecord> {
    graph
        .description()
        .nodes
        .iter()
        .filter(|(_, node)| node.param.is_none())
        .map(|(id, node)| EntryRecord {
            id: id.clone(),
            kind: EntryKind::of(node.constant),
            schema: node.schema.clone(),
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RestorePolicy {
    #[default]
    Strict,
    HistoricalImplementation,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpgradePolicy {
    #[default]
    AllowIncomplete,
    RequireComplete,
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

impl ModelManifest {
    /// Compare operation and dependency information recorded in review manifests.
    pub fn compare_topology(&self, candidate: &Self) -> Result<UpgradeTopology> {
        if self.model_definition != candidate.model_definition {
            return Err(state(
                "manifest comparison requires the same model definition",
            ));
        }
        let build = BuildCompatibility::compare(
            &self.topology.build,
            self.topology.build_identity.as_deref(),
            &candidate.topology.build,
            candidate.topology.build_identity.as_deref(),
        );
        Ok(UpgradeTopology::between(
            &self.topology,
            &candidate.topology,
            build,
        ))
    }
}

impl<M: ModelDefinition> Scenario<M> {
    pub fn manifest(&self) -> ModelManifest {
        let mut topology = self.graph().description().clone();
        topology.resource_context = None;
        ModelManifest {
            format_version: MANIFEST_FORMAT,
            model_definition: definition(self.graph()).into(),
            model_schema_version: M::SCHEMA_VERSION,
            configuration_schema: M::CONFIG_SCHEMA.into(),
            topology,
        }
    }
}

impl ScenarioArtifact {
    /// Content identity of this saved model, including its lineage, state,
    /// topology and schema. Read/write round trips preserve the identity.
    pub fn revision(&self) -> Result<String> {
        // JSON object ordering inside application codecs is not significant.
        // Serializing through Value also gives a canonical order for fields
        // supplied by the artifact format.
        let mut canonical = serde_json::to_value(self)?;
        if let Some(artifact) = canonical.as_object_mut() {
            artifact.remove("results");
        }
        canonical.sort_all_objects();
        Ok(blake3::hash(&serde_json::to_vec(&canonical)?)
            .to_hex()
            .to_string())
    }

    fn entry_index(&self) -> Result<BTreeMap<NodeId, EntryIdentity>> {
        let mut entries = BTreeMap::new();
        for param in &self.params {
            if entries
                .insert(param.id.clone(), EntryIdentity::Param(param.schema.clone()))
                .is_some()
            {
                return Err(state(format!("duplicate saved param {}", param.id)));
            }
        }
        for entry in &self.entries {
            if entries
                .insert(
                    entry.id.clone(),
                    EntryIdentity::Other(entry.kind, entry.schema.clone()),
                )
                .is_some()
            {
                return Err(state(format!(
                    "duplicate saved entry in identity inventory: {}",
                    entry.id
                )));
            }
        }
        self.retired
            .check_inventory(entries.keys(), self.modules.iter().map(|module| &module.id))?;
        Ok(entries)
    }

    fn check_entry_kinds(&self, graph: &Graph) -> Result<()> {
        for entry in &self.entries {
            if let Some(node) = graph.description().nodes.get(&entry.id)
                && (node.param.is_some() || entry.kind != EntryKind::of(node.constant))
            {
                return Err(state(format!(
                    "{} changes kind at a saved identity; use a new key",
                    node.path
                )));
            }
        }
        Ok(())
    }

    fn retired_after(&self, graph: &Graph) -> Retired {
        let mut retired = self.retired.clone();
        retired.record_removals(
            graph,
            self.params
                .iter()
                .map(|record| record.id.clone())
                .chain(self.entries.iter().map(|entry| entry.id.clone())),
            self.modules.iter().map(|record| record.id.clone()),
        );
        retired
    }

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
            || self
                .build_identity
                .as_ref()
                .is_some_and(|id| id.trim().is_empty())
        {
            return Err(state("invalid scenario artifact identity or schema"));
        }
        Ok(())
    }

    fn param_index(&self) -> Result<BTreeMap<NodeId, ParamRecord>> {
        let mut params = BTreeMap::new();
        for record in &self.params {
            if params.insert(record.id.clone(), record.clone()).is_some() {
                return Err(state(format!("duplicate saved param {}", record.id)));
            }
        }
        if let Some(history) = &self.param_migration_history
            && let Some(id) = history.keys().find(|id| !params.contains_key(*id))
        {
            return Err(state(format!(
                "migration history references unknown saved param {id}"
            )));
        }
        Ok(params)
    }

    fn parameter_history(&self) -> ParamMigrationHistory {
        self.param_migration_history.clone().unwrap_or_else(|| {
            self.params
                .iter()
                .map(|record| {
                    (
                        record.id.clone(),
                        vec![ParamMigrationOrigin {
                            source: record.id.clone(),
                            kind: ParamMigrationKind::Unavailable,
                        }],
                    )
                })
                .collect()
        })
    }

    /// Every other module is nested in the root, whose identity starts theirs.
    fn root(&self) -> Result<ModuleId> {
        let modules = self.modules.iter().map(|module| &module.id);
        let root = modules.min_by_key(|id| id.as_str().len());
        root.cloned()
            .ok_or_else(|| state("the saved scenario has no modules"))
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
            implementation: graph.description().build.clone(),
            build_identity: graph.description().build_identity.clone(),
            configuration: M::encode_configuration(scenario.config())?,
            modules: module_records(graph),
            entries: entry_records(graph),
            params: graph
                .description()
                .nodes
                .iter()
                .filter(|(_, node)| node.param.is_some())
                .map(|(id, node)| {
                    let codec = graph.compiled(id).codec.as_ref().ok_or_else(|| {
                        state(format!(
                            "{} cannot be saved: derive `graphwright::Value` for {} with #[graph(schema = \"…\")]",
                            node.path, node.rust_type
                        ))
                    })?;
                    let state = match scenario.params.values().get(id) {
                        Some(param) => ParamRecordState::Present(codec.encode(&param.value)?),
                        None => ParamRecordState::Missing,
                    };
                    Ok(ParamRecord {
                        id: id.clone(),
                        schema: codec.schema.clone(),
                        state,
                    })
                })
                .collect::<Result<_>>()?,
            retired: (*scenario.retired).clone(),
            migrations: scenario.migrations.to_vec(),
            module_migrations: scenario.module_migrations.to_vec(),
            identity_migrations: scenario.identity_migrations.to_vec(),
            param_migration_history: Some((*scenario.param_migration_history).clone()),
            results: None,
        };
        artifact.check_header()?;
        artifact.entry_index()?;
        Ok(artifact)
    }

    /// Strictly restore the saved configuration, identities and committed slots.
    /// Values and the scenario receive fresh runtime versions on import.
    pub fn restore<M: ModelDefinition>(&self, artifact: &ScenarioArtifact) -> Result<Scenario<M>>
    where
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        self.restore_with_policy(artifact, RestorePolicy::Strict)
    }

    /// Require the declared historical build when requested. Numerical
    /// settings and exactness depend on the accompanying execution evidence.
    pub fn restore_with_policy<M: ModelDefinition>(
        &self,
        artifact: &ScenarioArtifact,
        policy: RestorePolicy,
    ) -> Result<Scenario<M>>
    where
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        artifact.check_header()?;
        artifact.entry_index()?;
        let (graph, model, config) = self.compile_artifact::<M>(artifact)?;
        artifact.check_entry_kinds(&graph)?;
        artifact.retired.validate(&graph)?;
        let current = graph.description();
        let implementation = BuildCompatibility::compare(
            &artifact.implementation,
            artifact.build_identity.as_deref(),
            &current.build,
            current.build_identity.as_deref(),
        );
        if policy == RestorePolicy::HistoricalImplementation
            && implementation != BuildCompatibility::Same
        {
            return Err(state(format!(
                "historical implementation identity is {implementation:?}"
            )));
        }
        let params = restore_params(&graph, artifact)?;
        let retired = artifact.retired_after(&graph);
        Ok(Scenario {
            graph,
            model: Arc::new(model),
            config: Arc::new(config),
            params,
            retired: Arc::new(retired),
            structure_change: None,
            migrations: Arc::from(artifact.migrations.clone()),
            module_migrations: Arc::from(artifact.module_migrations.clone()),
            identity_migrations: Arc::from(artifact.identity_migrations.clone()),
            param_migration_history: Arc::new(artifact.parameter_history()),
            restored_implementation: Some(implementation),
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
        self.upgrade_with_policy::<M>(saved, registry, UpgradePolicy::AllowIncomplete)
    }

    pub fn upgrade_with_policy<M: ModelDefinition>(
        &self,
        saved: &ScenarioArtifact,
        registry: &MigrationRegistry,
        policy: UpgradePolicy,
    ) -> Result<Upgrade>
    where
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        saved.check_header()?;
        let saved_entries = saved.entry_index()?;
        let original = saved.param_index()?;
        let path = registry.path(
            &saved.model_definition,
            saved.model_schema_version,
            M::SCHEMA_VERSION,
        )?;
        let mut draft = MigrationDraft {
            configuration: saved.configuration.clone(),
            root: saved.root()?,
            params: original.clone(),
            param_history: saved.parameter_history(),
            changed: BTreeSet::new(),
            defaults: BTreeSet::new(),
            mappings: BTreeMap::new(),
            origins: original
                .keys()
                .map(|id| (id.clone(), BTreeSet::from([id.clone()])))
                .collect(),
            module_mappings: BTreeMap::new(),
            restore_nodes: BTreeSet::new(),
            restore_modules: BTreeSet::new(),
        };
        for step in &path {
            (registry.steps[&saved.model_definition][step])(&mut draft)?;
        }
        let mut scenario = saved.clone();
        // The older version calculated these.
        scenario.results = None;
        scenario.model_schema_version = M::SCHEMA_VERSION;
        if !path.is_empty() {
            scenario.configuration_schema = M::CONFIG_SCHEMA.into();
        }
        scenario.configuration = draft.configuration.clone();
        scenario.migrations.extend(path.iter().copied());
        let (graph, _, _) = self.compile_artifact::<M>(&scenario)?;
        saved.check_entry_kinds(&graph)?;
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
                &module.definition,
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
        scenario
            .module_migrations
            .extend(local_steps.iter().cloned());
        if let Some(node) = original
            .keys()
            .filter(|id| draft.params.contains_key(*id))
            .filter_map(|id| graph.description().nodes.get(id))
            .find(|node| node.param.is_none())
        {
            return Err(state(format!(
                "{} changes kind at a saved param identity; use a new key or explicitly migrate or remove the saved param",
                node.path
            )));
        }
        for id in &draft.defaults {
            let node = graph
                .description()
                .nodes
                .get(id)
                .filter(|node| node.param.is_some())
                .ok_or_else(|| state(format!("migration default references unknown param {id}")))?;
            let compiled = graph.compiled(id);
            let value = compiled
                .default
                .as_ref()
                .ok_or_else(|| state(format!("no approved default for {}", node.path)))?;
            let codec = compiled
                .codec
                .as_ref()
                .ok_or_else(|| state(format!("no codec for {}", node.path)))?;
            draft.params.insert(
                id.clone(),
                ParamRecord {
                    id: id.clone(),
                    schema: codec.schema.clone(),
                    state: ParamRecordState::Present(codec.encode(value)?),
                },
            );
        }
        let current_modules = scenario.module_index()?;
        if draft.module_mappings.iter().any(|(source, targets)| {
            !saved_modules.contains_key(source)
                || targets.iter().any(|id| !current_modules.contains_key(id))
        }) {
            return Err(state(
                "migration module mapping references an unknown identity",
            ));
        }
        let approved_compatible =
            registry.apply_approvals(&saved.model_definition, &graph, &mut draft.params);
        for id in &approved_compatible {
            note_param_migration(
                &mut draft.param_history,
                id,
                id,
                ParamMigrationKind::ApprovedCompatible,
            );
        }
        let missing_records: Vec<_> = graph
            .description()
            .nodes
            .iter()
            .filter(|(id, node)| node.param.is_some() && !draft.params.contains_key(*id))
            .map(|(id, _)| id.clone())
            .collect();
        if !missing_records.is_empty() {
            return Err(crate::Error::MigrationUnresolved {
                slots: missing_records,
            });
        }
        let unresolved: BTreeSet<_> = draft
            .params
            .iter()
            .filter(|(_, record)| matches!(record.state, ParamRecordState::Missing))
            .map(|(id, _)| id.clone())
            .collect();
        if policy == UpgradePolicy::RequireComplete && !unresolved.is_empty() {
            return Err(crate::Error::MigrationUnresolved {
                slots: unresolved.into_iter().collect(),
            });
        }
        let owned_keys = |records: &[ModuleRecord]| -> BTreeMap<_, _> {
            records
                .iter()
                .map(|record| (record.id.clone(), record.clone()))
                .collect()
        };
        let modules =
            IdChanges::between(&owned_keys(&saved.modules), &owned_keys(&scenario.modules));
        let identities = draft.identity_changes();
        let mappings = draft
            .mappings
            .keys()
            .filter_map(|source| {
                let destinations = identities.params.get(source)?;
                (destinations.len() == 1)
                    .then(|| (source.clone(), destinations.first().unwrap().clone()))
            })
            .collect();
        if identities != IdentityMigration::default() {
            scenario.identity_migrations.push(identities.clone());
        }
        scenario.implementation = graph.description().build.clone();
        scenario.build_identity = graph.description().build_identity.clone();
        scenario.params = draft.params.values().cloned().collect();
        for (id, record) in &draft.params {
            if original.get(id) == Some(record)
                && !draft.changed.contains(id)
                && draft
                    .param_history
                    .get(id)
                    .and_then(|history| history.last())
                    .is_none_or(|last| last.kind != ParamMigrationKind::Retained)
            {
                note_param_migration(
                    &mut draft.param_history,
                    id,
                    id,
                    ParamMigrationKind::Retained,
                );
            }
        }
        scenario.param_migration_history = Some(draft.param_history);
        scenario.retired = saved.retired_after(&graph);
        scenario
            .retired
            .restore_active(&graph, &draft.restore_nodes, &draft.restore_modules)?;
        scenario.entries = entry_records(&graph);
        let entries = IdChanges::between(&saved_entries, &scenario.entry_index()?);
        restore_params(&graph, &scenario)?;
        let implementation = BuildCompatibility::compare(
            &saved.implementation,
            saved.build_identity.as_deref(),
            &scenario.implementation,
            scenario.build_identity.as_deref(),
        );
        let report = UpgradeReport {
            steps: path,
            module_steps: local_steps,
            retained: original
                .iter()
                .filter(|(id, record)| draft.params.get(*id) == Some(*record))
                .map(|(id, _)| id.clone())
                .collect(),
            transformed: draft
                .params
                .iter()
                .filter(|(id, new)| {
                    original.get(*id) != Some(*new)
                        && !draft.defaults.contains(*id)
                        && !approved_compatible.contains(*id)
                })
                .map(|(id, _)| id.clone())
                .collect(),
            defaulted: draft.defaults,
            obsolete: original
                .keys()
                .filter(|id| !draft.params.contains_key(*id))
                .cloned()
                .collect(),
            mappings,
            implementation_changed: implementation == BuildCompatibility::Changed,
            implementation,
            approved_compatible,
            unresolved,
            modules,
            entries,
            identities,
        };
        Ok(Upgrade { scenario, report })
    }

    fn compile_artifact<M: ModelDefinition>(
        &self,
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
        let config = M::decode_configuration(&artifact.configuration)?;
        let (graph, model) = self.compile::<M>(config.clone())?;
        if definition(&graph) != artifact.model_definition {
            return Err(state(
                "saved scenario belongs to a different model definition",
            ));
        }
        Ok((graph, model, config))
    }
}

fn restore_params(graph: &Graph, artifact: &ScenarioArtifact) -> Result<ParamState> {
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
    let mut records = artifact.param_index()?;
    let mut values = BTreeMap::new();
    let revision = occurrence();
    for (id, node) in &graph.description().nodes {
        if node.param.is_none() {
            continue;
        }
        let record = records
            .remove(id)
            .ok_or_else(|| state(format!("missing saved record for {}", node.path)))?;
        let codec = graph
            .compiled(id)
            .codec
            .as_ref()
            .filter(|codec| codec.schema == record.schema)
            .ok_or_else(|| state(format!("incompatible saved param schema for {}", node.path)))?;
        if let ParamRecordState::Present(encoded) = record.state {
            values.insert(
                id.clone(),
                ParamValue::new(
                    codec.decode(&encoded)?,
                    id,
                    revision,
                    SourceKind::Restore,
                    [],
                ),
            );
        }
    }
    if let Some(id) = records.keys().next() {
        return Err(state(format!("unknown saved param {id}")));
    }
    Ok(ParamState::attached(
        graph.clone(),
        values,
        revision,
        artifact.lineage,
    ))
}

type VersionStep = (u32, u32);
type MigrationFn = dyn Fn(&mut MigrationDraft) -> Result<()> + Send + Sync;
type ModuleMigrationFn = dyn Fn(&mut ModuleMigration<'_>) -> Result<()> + Send + Sync;
type Steps<F> = BTreeMap<String, BTreeMap<VersionStep, Box<F>>>;

/// How saved models of older versions become models of the current one.
///
/// Raise a model's `model_schema_version` when its params change, and register
/// what the change means for models saved before it. A saved run needs no
/// migration, since it is only read.
///
/// ```
/// use graphwright::{Engine, module, persistence::MigrationRegistry};
///
/// # fn price(rate: &f64) -> f64 { 100.0 * rate }
/// # fn price_with_fee(rate: &f64, fee: &f64) -> f64 { 100.0 * rate + fee }
/// module! {
///     #[graph(definition = "pricing", model_schema_version = 1)]
///     Old @ "pricing"() {
///         pub param percent: f64 = 5.0;
///         pub node price: f64 = price(percent);
///     }
/// }
///
/// module! {
///     #[graph(definition = "pricing", model_schema_version = 2)]
///     Pricing @ "pricing"() {
///         pub param rate: f64 = 0.05;
///         pub param fee: f64 = 0.0;
///         pub node price: f64 = price_with_fee(rate, fee);
///     }
/// }
///
/// let engine = Engine::new();
/// let saved = engine.save(&engine.create::<Old>(())?)?;
///
/// let mut migrations = MigrationRegistry::default();
/// migrations.register("pricing", 1, 2, |draft| {
///     draft.convert("percent", "rate", |percent: f64| percent / 100.0)?;
///     draft.accept_default("fee")
/// })?;
/// let upgrade = engine.upgrade::<Pricing>(&saved, &migrations)?;
/// let model = engine.restore::<Pricing>(&upgrade.scenario)?;
/// assert_eq!(model.get(model.model().rate)?, &0.05);
/// # Ok::<_, graphwright::Error>(())
/// ```
#[derive(Default)]
pub struct MigrationRegistry {
    steps: Steps<MigrationFn>,
    module_steps: Steps<ModuleMigrationFn>,
    compatible_values: BTreeSet<(String, NodeId, String, String)>,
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
        migration_path(self.steps.get(model), model, from, to)
    }

    /// Approve decoding the existing wire representation using the new
    /// schema at this logical param. Upgrade still runs the target codec.
    pub fn approve_value_schema(
        &mut self,
        model: &str,
        id: NodeId,
        from: &str,
        to: &str,
    ) -> Result<()> {
        if model.is_empty() || from.is_empty() || to.is_empty() || from == to {
            return Err(state(
                "schema approval requires a model and two distinct schemas",
            ));
        }
        if !self
            .compatible_values
            .insert((model.into(), id, from.into(), to.into()))
        {
            return Err(state("duplicate value schema approval"));
        }
        Ok(())
    }

    fn apply_approvals(
        &self,
        model: &str,
        graph: &Graph,
        params: &mut BTreeMap<NodeId, ParamRecord>,
    ) -> BTreeSet<NodeId> {
        let mut approved = BTreeSet::new();
        for (model_key, id, from, to) in &self.compatible_values {
            if model_key == model
                && graph
                    .description()
                    .nodes
                    .get(id)
                    .is_some_and(|node| node.param.is_some() && node.schema.as_ref() == Some(to))
                && let Some(param) = params.get_mut(id)
                && param.schema == *from
            {
                param.schema = to.clone();
                approved.insert(id.clone());
            }
        }
        approved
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
    definition: &str,
    from: u32,
    to: u32,
) -> Result<Vec<VersionStep>> {
    if from == to {
        return Ok(Vec::new());
    }
    let missing = || {
        state(format!(
            "no registered migration path for {definition} from version {from} to {to}"
        ))
    };
    let steps = steps.ok_or_else(missing)?;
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
        None => Err(missing()),
    }
}

/// Access to the directly owned param records of one module instance.
pub struct ModuleMigration<'a> {
    pub(super) id: &'a ModuleId,
    graph: &'a Graph,
    pub(super) draft: &'a mut MigrationDraft,
}

impl ModuleMigration<'_> {
    pub fn module_id(&self) -> &ModuleId {
        self.id
    }

    pub fn candidate(&self) -> &Graph {
        self.graph
    }

    pub fn param(&self, id: &NodeId) -> Result<Option<&ParamRecord>> {
        self.check_id(id)?;
        Ok(self.draft.param(id))
    }

    pub fn add(&mut self, param: ParamRecord) -> Result<()> {
        self.check_id(&param.id)?;
        self.draft.add(param)
    }

    pub fn replace(&mut self, param: ParamRecord) -> Result<()> {
        self.check_id(&param.id)?;
        self.draft.replace(param)
    }

    pub fn remove(&mut self, id: &NodeId) -> Result<ParamRecord> {
        self.check_id(id)?;
        self.draft.remove(id)
    }

    pub fn move_param(&mut self, from: &NodeId, to: NodeId) -> Result<()> {
        self.check_id(from)?;
        self.check_id(&to)?;
        self.draft.move_param(from, to)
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
            Err(state(format!("param {id} is outside module {}", self.id)))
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
    pub(super) root: ModuleId,
    params: BTreeMap<NodeId, ParamRecord>,
    param_history: ParamMigrationHistory,
    changed: BTreeSet<NodeId>,
    defaults: BTreeSet<NodeId>,
    mappings: BTreeMap<NodeId, NodeId>,
    origins: BTreeMap<NodeId, BTreeSet<NodeId>>,
    module_mappings: BTreeMap<ModuleId, BTreeSet<ModuleId>>,
    restore_nodes: BTreeSet<NodeId>,
    restore_modules: BTreeSet<ModuleId>,
}

fn note_param_migration(
    history: &mut ParamMigrationHistory,
    destination: &NodeId,
    source: &NodeId,
    kind: ParamMigrationKind,
) {
    history
        .entry(destination.clone())
        .or_default()
        .push(ParamMigrationOrigin {
            source: source.clone(),
            kind,
        });
}

impl MigrationDraft {
    /// Permit deliberate restoration of a recorded tombstone.
    pub fn restore_node(&mut self, id: NodeId) {
        self.restore_nodes.insert(id);
    }

    /// Permit deliberate restoration of a retired module and its subtree.
    /// Committed param values still require explicit records.
    pub fn restore_module(&mut self, id: ModuleId) {
        self.restore_modules.insert(id);
    }

    fn identity_changes(&self) -> IdentityMigration {
        let mut params: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
        for (destination, sources) in &self.origins {
            for source in sources.iter().filter(|source| *source != destination) {
                params
                    .entry(source.clone())
                    .or_default()
                    .insert(destination.clone());
            }
        }
        IdentityMigration {
            params,
            modules: self.module_mappings.clone(),
            restored_nodes: self.restore_nodes.clone(),
            restored_modules: self.restore_modules.clone(),
        }
    }

    /// The keys of the params which a module owns directly.
    pub(super) fn keys(&self, module: &ModuleId) -> Vec<&str> {
        let ids = self.params.keys();
        let local = ids.filter_map(|id| id.as_str().strip_prefix(module.as_str()));
        local
            .filter_map(|tail| tail.strip_prefix("/n")?.split_once(':'))
            .map(|(_, key)| key)
            .collect()
    }

    pub fn param(&self, id: &NodeId) -> Option<&ParamRecord> {
        self.params.get(id)
    }

    pub fn add(&mut self, param: ParamRecord) -> Result<()> {
        self.require_vacant(&param.id)?;
        note_param_migration(
            &mut self.param_history,
            &param.id,
            &param.id,
            ParamMigrationKind::Added,
        );
        self.changed.insert(param.id.clone());
        self.params.insert(param.id.clone(), param);
        Ok(())
    }

    pub fn replace(&mut self, param: ParamRecord) -> Result<()> {
        let current = self
            .params
            .get_mut(&param.id)
            .ok_or_else(|| state(format!("unknown migration param {}", param.id)))?;
        note_param_migration(
            &mut self.param_history,
            &param.id,
            &param.id,
            ParamMigrationKind::Transformed,
        );
        self.changed.insert(param.id.clone());
        *current = param;
        Ok(())
    }

    pub fn remove(&mut self, id: &NodeId) -> Result<ParamRecord> {
        let removed = self
            .params
            .remove(id)
            .ok_or_else(|| state(format!("unknown migration param {id}")))?;
        self.origins.remove(id);
        self.param_history.remove(id);
        self.changed.remove(id);
        Ok(removed)
    }

    pub fn move_param(&mut self, from: &NodeId, to: NodeId) -> Result<()> {
        self.require_vacant(&to)?;
        if self.mappings.contains_key(from) || self.mappings.values().any(|id| id == &to) {
            return Err(state("conflicting migration identity mapping"));
        }
        let origins = self.origins.get(from).cloned();
        let history = self.param_history.get(from).cloned();
        let mut param = self.remove(from)?;
        param.id = to.clone();
        self.params.insert(to.clone(), param);
        if let Some(origins) = origins {
            self.origins.insert(to.clone(), origins);
        }
        if let Some(history) = history {
            self.param_history.insert(to.clone(), history);
        }
        note_param_migration(
            &mut self.param_history,
            &to,
            from,
            ParamMigrationKind::Moved,
        );
        self.changed.insert(to.clone());
        self.mappings.insert(from.clone(), to);
        Ok(())
    }

    /// Replace old records with explicit transformed records. Every source
    /// identity is linked to every output, including for splits and merges.
    pub fn transform_params(&mut self, from: &[NodeId], to: Vec<ParamRecord>) -> Result<()> {
        let sources: BTreeSet<_> = from.iter().collect();
        let destinations: BTreeSet<_> = to.iter().map(|record| &record.id).collect();
        if sources.is_empty()
            || destinations.is_empty()
            || sources.len() != from.len()
            || destinations.len() != to.len()
        {
            return Err(state(
                "param transform requires distinct sources and destinations",
            ));
        }
        for id in from {
            if !self.params.contains_key(id) {
                return Err(state(format!("unknown migration param {id}")));
            }
        }
        for id in destinations {
            self.require_vacant(id)?;
        }
        let origins: BTreeSet<_> = from
            .iter()
            .filter_map(|id| self.origins.get(id))
            .flatten()
            .cloned()
            .collect();
        let history: Vec<_> = from
            .iter()
            .filter_map(|id| self.param_history.get(id))
            .flatten()
            .cloned()
            .collect();
        for id in from {
            self.remove(id)?;
        }
        for record in to {
            self.param_history
                .insert(record.id.clone(), history.clone());
            for source in from {
                note_param_migration(
                    &mut self.param_history,
                    &record.id,
                    source,
                    ParamMigrationKind::Transformed,
                );
            }
            self.changed.insert(record.id.clone());
            self.origins.insert(record.id.clone(), origins.clone());
            self.params.insert(record.id.clone(), record);
        }
        Ok(())
    }

    /// Record a deliberate module move, split or merge. Param values are
    /// migrated separately using explicit param records.
    pub fn map_modules(&mut self, from: &[ModuleId], to: &[ModuleId]) -> Result<()> {
        let sources: BTreeSet<_> = from.iter().cloned().collect();
        let destinations: BTreeSet<_> = to.iter().cloned().collect();
        if sources.is_empty()
            || destinations.is_empty()
            || sources.len() != from.len()
            || destinations.len() != to.len()
            || sources
                .iter()
                .any(|id| self.module_mappings.contains_key(id) || destinations.contains(id))
            || self
                .module_mappings
                .values()
                .any(|prior| !prior.is_disjoint(&destinations))
        {
            return Err(state("conflicting migration module mapping"));
        }
        let mut unmapped = sources.clone();
        for targets in self.module_mappings.values_mut() {
            if !targets.is_disjoint(&sources) {
                for intermediate in targets.intersection(&sources) {
                    unmapped.remove(intermediate);
                }
                targets.retain(|id| !sources.contains(id));
                targets.extend(destinations.iter().cloned());
            }
        }
        self.module_mappings
            .extend(unmapped.into_iter().map(|id| (id, destinations.clone())));
        Ok(())
    }

    pub fn initialize_default(&mut self, id: NodeId) -> Result<()> {
        self.require_vacant(&id)?;
        note_param_migration(
            &mut self.param_history,
            &id,
            &id,
            ParamMigrationKind::Defaulted,
        );
        self.changed.insert(id.clone());
        self.defaults.insert(id);
        Ok(())
    }

    fn require_vacant(&self, id: &NodeId) -> Result<()> {
        if self.params.contains_key(id) || self.defaults.contains(id) {
            return Err(state(format!("duplicate migration destination {id}")));
        }
        Ok(())
    }
}

pub struct Upgrade {
    pub scenario: ScenarioArtifact,
    pub report: UpgradeReport,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityMigration {
    #[serde(alias = "inputs")]
    pub params: BTreeMap<NodeId, BTreeSet<NodeId>>,
    pub modules: BTreeMap<ModuleId, BTreeSet<ModuleId>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub restored_nodes: BTreeSet<NodeId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub restored_modules: BTreeSet<ModuleId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeTopology {
    pub nodes: IdChanges<NodeId>,
    pub rewired: BTreeSet<NodeId>,
    pub schema_changed: BTreeSet<NodeId>,
    pub implementation_changed: BTreeSet<NodeId>,
}

impl UpgradeTopology {
    fn between(old: &Description, new: &Description, build: BuildCompatibility) -> Self {
        let nodes = IdChanges::between(&old.nodes, &new.nodes);
        let mut rewired = BTreeSet::new();
        let mut schema_changed = BTreeSet::new();
        let mut implementation_changed = BTreeSet::new();
        for id in &nodes.retained {
            let a = &old.nodes[id];
            let b = &new.nodes[id];
            if a.arguments != b.arguments
                || a.incoming != b.incoming
                || a.conditional != b.conditional
                || !crate::graph::same_bindings(old, new, &a.incoming)
            {
                rewired.insert(id.clone());
            }
            if !new.compatible_node(old, id) {
                schema_changed.insert(id.clone());
            }
            if a.callable.is_some()
                && b.callable.is_some()
                && (build == BuildCompatibility::Changed
                    || a.implementation != b.implementation
                    || a.callable != b.callable
                    || a.binding != b.binding
                    || a.fallible != b.fallible
                    || a.configuration.as_ref().map(ToString::to_string)
                        != b.configuration.as_ref().map(ToString::to_string))
            {
                implementation_changed.insert(id.clone());
            }
        }
        Self {
            nodes,
            rewired,
            schema_changed,
            implementation_changed,
        }
    }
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
    #[serde(default)]
    pub implementation: BuildCompatibility,
    pub approved_compatible: BTreeSet<NodeId>,
    pub unresolved: BTreeSet<NodeId>,
    pub modules: IdChanges<ModuleId>,
    pub entries: IdChanges<NodeId>,
    pub identities: IdentityMigration,
}
