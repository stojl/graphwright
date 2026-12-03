use super::{
    Execution, ExecutionSettings, InputState, Migration, Retention, RunRequest, StructureChange,
    execution::{Cache, CacheKey, Cached, Prepared},
    reconcile::{self, Retired},
    scenario::InputEdit,
};
use crate::{
    Graph, GraphBuilder, Input, Node, NodeId, Result, Value,
    graph::{BuildCompatibility, Target},
    query, state,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

mod artifact;
mod sweep;
pub use artifact::{
    ExternalArtifact, IdentityMigration, InputRecord, InputRecordState, MigrationDraft,
    MigrationRegistry, ModelManifest, ModuleMigration, ModuleRecord, ModuleUpgrade, RestorePolicy,
    ScenarioArtifact, Upgrade, UpgradePolicy, UpgradeReport, UpgradeTopology,
};
pub use sweep::{SweepCase, SweepEvaluation};

/// A root model's typed interface and construction protocol. Implement this
/// trait for builder-authored models. The module macro implements it for
/// modules without incoming ports.
pub trait ModelDefinition: Sized {
    type Config;

    /// Stable version of the configured model's persisted state contract.
    const SCHEMA_VERSION: u32 = 1;
    /// Schema of the serialized configuration, versioned separately from values.
    const CONFIG_SCHEMA: &'static str = "configuration@1";

    /// Encode configuration losslessly under [Self::CONFIG_SCHEMA]. Override
    /// this and [Self::decode_configuration] together for a custom format. The
    /// default Serde codec rejects non-finite floats and options that encode a
    /// present value as null. Custom Serde implementations must preserve all
    /// configuration state that affects compilation or analysis.
    fn encode_configuration(config: &Self::Config) -> Result<serde_json::Value>
    where
        Self::Config: Serialize,
    {
        Ok(crate::persistence::checked_json::encode(config)?)
    }

    /// Decode configuration under [Self::CONFIG_SCHEMA], including domain
    /// validation. Strict restore and upgrade use the same decoder.
    fn decode_configuration(data: &serde_json::Value) -> Result<Self::Config>
    where
        Self::Config: serde::de::DeserializeOwned,
    {
        Ok(serde_json::from_value(data.clone())?)
    }

    fn build(builder: &mut GraphBuilder, config: Self::Config) -> Result<Self>;
}

/// Namespace shared by one configured model and its branches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModelLineageId(Uuid);

impl ModelLineageId {
    pub(super) fn new() -> Self {
        Self(crate::identity::occurrence())
    }
}

macro_rules! runtime_id {
    ($name:ident) => {
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub(super) Uuid);
    };
}

runtime_id!(ScenarioId);
runtime_id!(ValueVersionId);
runtime_id!(ExecutionId);

/// Known and possible missing inputs reachable without evaluating a node.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Readiness {
    pub missing: BTreeSet<NodeId>,
    pub potential_missing: BTreeSet<NodeId>,
    pub unresolved_conditionals: BTreeSet<NodeId>,
    pub conditional: bool,
}

/// Changes in committed inputs and structural configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScenarioComparison {
    pub configuration_changed: bool,
    pub topology_changed: bool,
    pub inputs: BTreeMap<NodeId, InputDifference>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputDifference {
    Added(Option<ValueVersionId>),
    Removed(Option<ValueVersionId>),
    Changed {
        baseline: Option<ValueVersionId>,
        candidate: Option<ValueVersionId>,
    },
    Incompatible,
}

/// An immutable graph, interface, configuration, and committed input snapshot.
pub struct Scenario<M: ModelDefinition> {
    graph: Graph,
    model: Arc<M>,
    config: Arc<M::Config>,
    inputs: InputState,
    retired: Arc<Retired>,
    structure_change: Option<Arc<StructureChange>>,
    migrations: Arc<[(u32, u32)]>,
    module_migrations: Arc<[ModuleUpgrade]>,
    identity_migrations: Arc<[IdentityMigration]>,
    external_artifacts: Arc<BTreeMap<NodeId, ExternalArtifact>>,
    restored_implementation: Option<BuildCompatibility>,
}

impl<M: ModelDefinition> Clone for Scenario<M> {
    fn clone(&self) -> Self {
        Self {
            graph: self.graph.clone(),
            model: self.model.clone(),
            config: self.config.clone(),
            inputs: self.inputs.clone(),
            retired: self.retired.clone(),
            structure_change: self.structure_change.clone(),
            migrations: self.migrations.clone(),
            module_migrations: self.module_migrations.clone(),
            identity_migrations: self.identity_migrations.clone(),
            external_artifacts: self.external_artifacts.clone(),
            restored_implementation: self.restored_implementation,
        }
    }
}

impl<M: ModelDefinition> Scenario<M> {
    pub fn id(&self) -> ScenarioId {
        ScenarioId(self.inputs.revision())
    }

    pub fn lineage(&self) -> ModelLineageId {
        self.inputs.lineage()
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }

    pub fn model(&self) -> &M {
        &self.model
    }

    pub fn config(&self) -> &M::Config {
        &self.config
    }

    pub fn get<T: Value>(&self, input: Input<T>) -> Result<&T> {
        self.inputs.get(input)
    }

    /// An absent version denotes a missing input. A present `Option::None`
    /// has a version, like any other committed value.
    pub fn input_version<T: Value>(&self, input: Input<T>) -> Result<Option<ValueVersionId>> {
        Ok(self.inputs.input_revision(input)?.map(ValueVersionId))
    }

    pub fn pending_validations(&self) -> &[String] {
        self.inputs.pending_validations()
    }

    /// Require every committed input and every validation rule to be resolved.
    pub fn check_complete(&self) -> Result<()> {
        let missing: Vec<_> = self
            .graph
            .description()
            .nodes
            .iter()
            .filter(|(id, node)| node.input.is_some() && !self.inputs.values().contains_key(*id))
            .map(|(id, _)| id.clone())
            .collect();
        let pending = self.pending_validations();
        if missing.is_empty() && pending.is_empty() {
            return Ok(());
        }
        Err(crate::Error::Incomplete {
            missing,
            pending: pending.to_vec(),
        })
    }

    pub fn structure_change(&self) -> Option<&StructureChange> {
        self.structure_change.as_deref()
    }

    pub fn external_artifacts(&self) -> &BTreeMap<NodeId, ExternalArtifact> {
        &self.external_artifacts
    }

    /// Implementation compatibility reported at the last restore boundary.
    pub fn restored_implementation(&self) -> Option<BuildCompatibility> {
        self.restored_implementation
    }

    /// Refresh a typed handle from a compatible scenario in this lineage.
    pub fn refresh<T: Value>(&self, previous: &Self, node: impl Into<Node<T>>) -> Result<Node<T>> {
        if self.lineage() != previous.lineage() {
            return Err(query("handle refresh requires a common model lineage"));
        }
        self.graph.refresh(&previous.graph, node)
    }

    pub fn refresh_input<T: Value>(&self, previous: &Self, input: Input<T>) -> Result<Input<T>> {
        if self.lineage() != previous.lineage() {
            return Err(query("handle refresh requires a common model lineage"));
        }
        self.graph.refresh_input(&previous.graph, input)
    }

    pub fn readiness(&self, targets: Targets) -> Result<Readiness> {
        let mut stack: Vec<_> = targets
            .resolve(self.graph())?
            .into_iter()
            .map(|id| (id, true))
            .collect();
        let mut readiness = Readiness::default();
        let mut seen = BTreeSet::new();
        while let Some((id, required)) = stack.pop() {
            if !seen.insert((id.clone(), required)) {
                continue;
            }
            let node = &self.graph.description().nodes[&id];
            let compiled = self.graph.compiled(&id);
            if node.input.is_some() && !self.inputs.values().contains_key(&id) {
                if required {
                    readiness.missing.insert(id);
                } else {
                    readiness.potential_missing.insert(id);
                }
            } else if let Some(crate::graph::Computation::Conditional {
                select,
                inspectable,
            }) = &compiled.operation
            {
                readiness.conditional = true;
                let (selector, alternatives) = compiled
                    .argument_nodes
                    .split_first()
                    .expect("conditional has a selector");
                stack.push((selector.clone(), required));
                let source = self
                    .inputs
                    .values()
                    .get(selector)
                    .map(|input| &input.value)
                    .or_else(|| {
                        self.graph
                            .compiled(selector)
                            .constant
                            .as_ref()
                            .map(|(value, _)| value)
                    });
                if let Some(value) = source.filter(|_| *inspectable) {
                    stack.push((alternatives[select(value)?].clone(), required));
                } else {
                    readiness.unresolved_conditionals.insert(id);
                    stack.extend(alternatives.iter().cloned().map(|id| (id, false)));
                }
            } else {
                stack.extend(node.dependencies.iter().cloned().map(|id| (id, required)));
            }
        }
        readiness
            .potential_missing
            .retain(|id| !readiness.missing.contains(id));
        Ok(readiness)
    }

    pub fn compare(&self, candidate: &Self) -> Result<ScenarioComparison>
    where
        M::Config: PartialEq,
    {
        if self.lineage() != candidate.lineage() {
            return Err(query("scenario comparison requires a common model lineage"));
        }
        let old_nodes = &self.graph.description().nodes;
        let new_nodes = &candidate.graph.description().nodes;
        let ids: BTreeSet<_> = old_nodes.keys().chain(new_nodes.keys()).collect();
        let mut inputs = BTreeMap::new();
        for id in ids {
            let old = old_nodes.get(id).filter(|node| node.input.is_some());
            let new = new_nodes.get(id).filter(|node| node.input.is_some());
            let baseline = self
                .inputs
                .values()
                .get(id)
                .map(|input| ValueVersionId(input.revision));
            let next = candidate
                .inputs
                .values()
                .get(id)
                .map(|input| ValueVersionId(input.revision));
            let difference = match (old, new) {
                (Some(_), Some(_)) if !candidate.graph.compatible_node(&self.graph, id) => {
                    InputDifference::Incompatible
                }
                (Some(_), Some(_)) if baseline != next => InputDifference::Changed {
                    baseline,
                    candidate: next,
                },
                (Some(_), None) => InputDifference::Removed(baseline),
                (None, Some(_)) => InputDifference::Added(next),
                _ => continue,
            };
            inputs.insert(id.clone(), difference);
        }
        Ok(ScenarioComparison {
            configuration_changed: self.config() != candidate.config(),
            topology_changed: self.graph.revision() != candidate.graph.revision(),
            inputs,
        })
    }
}

/// Staged edits to a candidate scenario.
pub struct Transaction<M: ModelDefinition> {
    candidate: Scenario<M>,
}

impl<M: ModelDefinition> Transaction<M> {
    pub fn model(&self) -> &M {
        self.candidate.model()
    }

    pub fn get<T: Value>(&self, input: Input<T>) -> Result<&T> {
        self.candidate.get(input)
    }

    pub fn set<T: Value>(&mut self, input: Input<T>, value: T) -> Result<()> {
        self.stage(input, InputEdit::Set(value))
    }

    pub fn clear<T: Value>(&mut self, input: Input<T>) -> Result<()> {
        self.stage(input, InputEdit::Clear)
    }

    pub fn reset<T: Value>(&mut self, input: Input<T>) -> Result<()> {
        self.stage(input, InputEdit::Reset)
    }

    /// Stage a value produced by a caller's import or verification workflow.
    pub fn set_from_artifact<T: Value>(
        &mut self,
        input: Input<T>,
        value: T,
        source: ExternalArtifact,
    ) -> Result<()> {
        source.check_identity()?;
        let revision = self.candidate.inputs.revision();
        let id = self
            .candidate
            .inputs
            .stage(input, InputEdit::Import(value), revision)?;
        Arc::make_mut(&mut self.candidate.external_artifacts).insert(id, source);
        Ok(())
    }

    fn stage<T: Value>(&mut self, input: Input<T>, edit: InputEdit<T>) -> Result<()> {
        let revision = self.candidate.inputs.revision();
        let id = self.candidate.inputs.stage(input, edit, revision)?;
        Arc::make_mut(&mut self.candidate.external_artifacts).remove(&id);
        Ok(())
    }

    fn commit(mut self) -> Result<Scenario<M>> {
        self.candidate.inputs.validate(&self.candidate.graph)?;
        Ok(self.candidate)
    }
}

/// A heterogeneous request of revision-checked typed handles.
#[derive(Clone, Default)]
pub struct Targets(pub(crate) Vec<Target>);

impl Targets {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with<T: Value>(mut self, node: impl Into<Node<T>>) -> Self {
        self.0.push(node.into().target());
        self
    }

    fn resolve(self, graph: &Graph) -> Result<Vec<NodeId>> {
        let mut seen = BTreeSet::new();
        let mut ids = Vec::new();
        for target in self.0 {
            let id = graph.target_id(target)?;
            if seen.insert(id) {
                ids.push(id.clone());
            }
        }
        Ok(ids)
    }
}

/// Optional optimistic publication of a typed scenario.
pub struct Session<M: ModelDefinition> {
    current: Mutex<Scenario<M>>,
}

impl<M: ModelDefinition> Session<M> {
    pub fn new(initial: Scenario<M>) -> Self {
        Self {
            current: Mutex::new(initial),
        }
    }

    pub fn snapshot(&self) -> Result<Scenario<M>> {
        Ok(self
            .current
            .lock()
            .map_err(|_| state("session lock poisoned"))?
            .clone())
    }

    pub fn commit(&self, expected: ScenarioId, candidate: Scenario<M>) -> Result<()> {
        let mut current = self
            .current
            .lock()
            .map_err(|_| state("session lock poisoned"))?;
        if current.id() != expected {
            return Err(crate::Error::Conflict(
                "session scenario changed during the transaction".into(),
            ));
        }
        if candidate.lineage() != current.lineage() {
            return Err(state("candidate belongs to a different model lineage"));
        }
        let previous = std::mem::replace(&mut *current, candidate);
        drop(current);
        drop(previous);
        Ok(())
    }
}

struct RuntimeCache {
    partitions: BTreeMap<ModelLineageId, Arc<Cache>>,
    insertion_order: VecDeque<(ModelLineageId, CacheKey)>,
    capacity: usize,
}

impl RuntimeCache {
    fn new(capacity: usize) -> Self {
        Self {
            partitions: BTreeMap::new(),
            insertion_order: VecDeque::new(),
            capacity,
        }
    }

    fn insert(&mut self, lineage: ModelLineageId, computed: Cache) -> Vec<Cached> {
        let mut discarded = Vec::new();
        let partition = Arc::make_mut(self.partitions.entry(lineage).or_default());
        for (key, value) in computed {
            if let std::collections::btree_map::Entry::Vacant(entry) = partition.entry(key) {
                self.insertion_order
                    .push_back((lineage, entry.key().clone()));
                entry.insert(value);
            } else {
                discarded.push(value);
            }
        }
        while self.insertion_order.len() > self.capacity {
            let (lineage, key) = self
                .insertion_order
                .pop_front()
                .expect("cache exceeds capacity");
            let partition = Arc::make_mut(
                self.partitions
                    .get_mut(&lineage)
                    .expect("cache partition exists"),
            );
            if let Some(value) = partition.remove(&key) {
                discarded.push(value);
            }
            if partition.is_empty() {
                self.partitions.remove(&lineage);
            }
        }
        discarded
    }
}

/// Compiles and evaluates immutable scenarios, with an engine-owned cache.
/// An engine has no active scenario. A new engine provides an empty cache
/// against which an existing scenario can be evaluated independently.
#[derive(Clone)]
pub struct Engine {
    cache: Arc<Mutex<RuntimeCache>>,
}

impl Default for Engine {
    fn default() -> Self {
        Self::with_cache_capacity(16_384)
    }
}

impl Engine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Limit cached successful results across all lineages. Zero disables
    /// reuse across requests. Executions retain their own references.
    pub fn with_cache_capacity(entries: usize) -> Self {
        Self {
            cache: Arc::new(Mutex::new(RuntimeCache::new(entries))),
        }
    }

    pub fn cached_entry_count(&self) -> Result<usize> {
        self.cache
            .lock()
            .map(|cache| cache.insertion_order.len())
            .map_err(|_| state("cache lock poisoned"))
    }

    pub fn create<M: ModelDefinition>(&self, config: M::Config) -> Result<Scenario<M>>
    where
        M::Config: Clone + Send + Sync + 'static,
    {
        let (graph, model) = Graph::build(|builder| M::build(builder, config.clone()))?;
        let inputs = InputState::with_defaults(&graph)?;
        Ok(Scenario {
            graph,
            model: Arc::new(model),
            config: Arc::new(config),
            inputs,
            retired: Arc::default(),
            structure_change: None,
            migrations: Arc::default(),
            module_migrations: Arc::default(),
            identity_migrations: Arc::default(),
            external_artifacts: Arc::default(),
            restored_implementation: None,
        })
    }

    pub fn edit<M: ModelDefinition>(
        &self,
        base: &Scenario<M>,
        edit: impl FnOnce(&mut Transaction<M>) -> Result<()>,
    ) -> Result<Scenario<M>> {
        let mut tx = Transaction {
            candidate: base.clone(),
        };
        tx.candidate
            .inputs
            .set_revision(crate::identity::occurrence());
        edit(&mut tx)?;
        tx.commit()
    }

    /// Compile a candidate topology and stage edits using its new typed handles.
    /// Compatible surviving inputs retain their committed state.
    pub fn reconfigure<M: ModelDefinition>(
        &self,
        base: &Scenario<M>,
        configure: impl FnOnce(&mut M::Config) -> Result<()>,
        initialize: impl FnOnce(&mut Transaction<M>) -> Result<()>,
    ) -> Result<Scenario<M>>
    where
        M::Config: Clone + Send + Sync + 'static,
    {
        self.reconfigure_with(base, configure, |_| Ok(()), initialize)
    }

    /// Supply explicit migrations for incompatible or retired identities.
    pub fn reconfigure_with<M: ModelDefinition>(
        &self,
        base: &Scenario<M>,
        configure: impl FnOnce(&mut M::Config) -> Result<()>,
        migrate: impl FnOnce(&mut Migration<'_>) -> Result<()>,
        initialize: impl FnOnce(&mut Transaction<M>) -> Result<()>,
    ) -> Result<Scenario<M>>
    where
        M::Config: Clone + Send + Sync + 'static,
    {
        let mut config = base.config().clone();
        configure(&mut config)?;
        let (graph, model) = Graph::build(|builder| M::build(builder, config.clone()))?;
        let model = Arc::new(model);
        let config = Arc::new(config);
        let mut external_artifacts = Arc::default();
        let plan = reconcile::prepare(
            base.graph(),
            &base.inputs,
            &graph,
            (*base.retired).clone(),
            migrate,
            |inputs| {
                let mut tx = Transaction {
                    candidate: Scenario {
                        graph: graph.clone(),
                        model: model.clone(),
                        config: config.clone(),
                        inputs: inputs.clone(),
                        retired: base.retired.clone(),
                        structure_change: None,
                        migrations: base.migrations.clone(),
                        module_migrations: base.module_migrations.clone(),
                        identity_migrations: base.identity_migrations.clone(),
                        restored_implementation: base.restored_implementation,
                        external_artifacts: Arc::new(
                            base.external_artifacts
                                .iter()
                                .filter(|(id, _)| {
                                    inputs
                                        .values()
                                        .get(*id)
                                        .zip(base.inputs.values().get(*id))
                                        .is_some_and(|(next, prior)| {
                                            next.revision == prior.revision
                                        })
                                })
                                .map(|(id, artifact)| (id.clone(), artifact.clone()))
                                .collect(),
                        ),
                    },
                };
                initialize(&mut tx)?;
                *inputs = tx.candidate.inputs;
                external_artifacts = tx.candidate.external_artifacts;
                Ok(())
            },
        )?;
        for (old, new) in &plan.change.remapped_inputs {
            if let Some(artifact) = base.external_artifacts.get(old)
                && base
                    .inputs
                    .values()
                    .get(old)
                    .zip(plan.scenario.values().get(new))
                    .is_some_and(|(prior, next)| prior.revision == next.revision)
            {
                Arc::make_mut(&mut external_artifacts).insert(new.clone(), artifact.clone());
            }
        }
        let mut identity_migrations = base.identity_migrations.to_vec();
        let identities = IdentityMigration {
            inputs: plan
                .change
                .remapped_inputs
                .iter()
                .map(|(old, new)| (old.clone(), BTreeSet::from([new.clone()])))
                .collect(),
            restored_nodes: plan.change.restored_nodes.clone(),
            restored_modules: plan.change.restored_modules.clone(),
            ..IdentityMigration::default()
        };
        if identities != IdentityMigration::default() {
            identity_migrations.push(identities);
        }
        Ok(Scenario {
            graph,
            model,
            config,
            inputs: plan.scenario,
            retired: Arc::new(plan.retired),
            structure_change: Some(Arc::new(plan.change)),
            migrations: base.migrations.clone(),
            module_migrations: base.module_migrations.clone(),
            identity_migrations: identity_migrations.into(),
            external_artifacts,
            restored_implementation: base.restored_implementation,
        })
    }

    pub fn evaluate<M: ModelDefinition, T: Value>(
        &self,
        scenario: &Scenario<M>,
        target: impl Into<Node<T>>,
    ) -> Result<Execution> {
        self.evaluate_targets(scenario, Targets::new().with(target))
    }

    pub fn evaluate_targets<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
        targets: Targets,
    ) -> Result<Execution> {
        self.evaluate_with_settings(scenario, targets, ExecutionSettings::default())
    }

    pub fn evaluate_with_settings<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
        targets: Targets,
        settings: ExecutionSettings,
    ) -> Result<Execution> {
        self.evaluate_with(scenario, targets, settings, Retention::Targets)
    }

    pub fn evaluate_with<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
        targets: Targets,
        settings: ExecutionSettings,
        retention: Retention,
    ) -> Result<Execution> {
        let ids = targets.resolve(scenario.graph())?;
        self.execute(scenario, RunRequest::Nodes(ids), settings, retention)
    }

    pub fn run_all<M: ModelDefinition>(&self, scenario: &Scenario<M>) -> Result<Execution> {
        self.execute(
            scenario,
            RunRequest::All,
            ExecutionSettings::default(),
            Retention::All,
        )
    }

    /// Evaluate historical session inputs on a compatible graph with a fresh
    /// cache. Typed scenarios use `evaluate` and `run_all` instead.
    pub fn evaluate_inputs(
        &self,
        graph: &Graph,
        inputs: &InputState,
        request: RunRequest,
        settings: ExecutionSettings,
    ) -> Result<Execution> {
        let inputs = inputs.clone().restore(graph)?;
        Ok(
            Prepared::new(graph.clone(), inputs, request, settings, None)?
                .execute()
                .0,
        )
    }

    /// Drop engine-owned cache references. Retained executions own their values.
    pub fn clear_cache(&self) -> Result<()> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| state("cache lock poisoned"))?;
        let capacity = cache.capacity;
        let previous = std::mem::replace(&mut *cache, RuntimeCache::new(capacity));
        drop(cache);
        drop(previous);
        Ok(())
    }

    fn execute<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
        request: RunRequest,
        settings: ExecutionSettings,
        retention: Retention,
    ) -> Result<Execution> {
        let cache = self.capture_cache(scenario.lineage())?;
        let mut prepared = Prepared::new(
            scenario.graph.clone(),
            scenario.inputs.clone(),
            request,
            settings,
            cache,
        )?;
        prepared.external_artifacts = scenario.external_artifacts.clone();
        prepared.migrations = scenario.migrations.clone();
        prepared.module_migrations = scenario.module_migrations.clone();
        prepared.identity_migrations = scenario.identity_migrations.clone();
        prepared.retention = retention;
        let (execution, computed) = prepared.execute();
        self.store_cache(scenario.lineage(), computed)?;
        Ok(execution)
    }

    pub(super) fn capture_cache(&self, lineage: ModelLineageId) -> Result<Option<Arc<Cache>>> {
        Ok(self
            .cache
            .lock()
            .map_err(|_| state("cache lock poisoned"))?
            .partitions
            .get(&lineage)
            .cloned())
    }

    pub(super) fn store_cache(&self, lineage: ModelLineageId, computed: Cache) -> Result<()> {
        if !computed.is_empty() {
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| state("cache lock poisoned"))?;
            if cache.capacity != 0 {
                let discarded = cache.insert(lineage, computed);
                drop(cache);
                drop(discarded);
            }
        }
        Ok(())
    }
}
