use super::{
    EvaluationScope, Execution, ExecutionContext, ExecutionSettings, Migration, ParamState,
    RetainedCache, Retention, RunRequest, ScopedEvaluation, StructureChange,
    execution::{Cache, CacheKey, Cached, Prepared},
    memory::{ActiveRequests, EngineMemoryUsage, Payloads},
    reconcile::{self, Retired},
    scenario::{ParamEdit, ParamMigrationHistory},
    scope::{Interrupted, ScopedRun},
};
use crate::{
    Graph, GraphBuilder, Node, NodeId, Param, Result, Value,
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
    EntryKind, EntryRecord, IdentityMigration, MigrationDraft, MigrationRegistry, ModelManifest,
    ModuleMigration, ModuleRecord, ModuleUpgrade, ParamRecord, ParamRecordState, RestorePolicy,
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
runtime_id!(InvalidationGeneration);

/// Known and possible missing params reachable without evaluating a node.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Readiness {
    pub missing: BTreeSet<NodeId>,
    pub potential_missing: BTreeSet<NodeId>,
    pub unresolved_conditionals: BTreeSet<NodeId>,
    pub conditional: bool,
}

/// Changes in committed params and structural configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScenarioComparison {
    pub configuration_changed: bool,
    pub topology_changed: bool,
    pub params: BTreeMap<NodeId, ParamDifference>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParamDifference {
    Added(Option<ValueVersionId>),
    Removed(Option<ValueVersionId>),
    Changed {
        baseline: Option<ValueVersionId>,
        candidate: Option<ValueVersionId>,
    },
    Incompatible,
}

/// An immutable graph, interface, configuration, and committed param snapshot.
/// Tombstones follow this snapshot's ancestry. Applications allocate dynamic
/// stable keys across the entire lineage and reuse a key only for the same entity.
pub struct Scenario<M: ModelDefinition> {
    graph: Graph,
    model: Arc<M>,
    config: Arc<M::Config>,
    pub(super) params: ParamState,
    retired: Arc<Retired>,
    structure_change: Option<Arc<StructureChange>>,
    migrations: Arc<[(u32, u32)]>,
    module_migrations: Arc<[ModuleUpgrade]>,
    identity_migrations: Arc<[IdentityMigration]>,
    param_migration_history: Arc<ParamMigrationHistory>,
    restored_implementation: Option<BuildCompatibility>,
}

impl<M: ModelDefinition> Clone for Scenario<M> {
    fn clone(&self) -> Self {
        Self {
            graph: self.graph.clone(),
            model: self.model.clone(),
            config: self.config.clone(),
            params: self.params.clone(),
            retired: self.retired.clone(),
            structure_change: self.structure_change.clone(),
            migrations: self.migrations.clone(),
            module_migrations: self.module_migrations.clone(),
            identity_migrations: self.identity_migrations.clone(),
            param_migration_history: self.param_migration_history.clone(),
            restored_implementation: self.restored_implementation,
        }
    }
}

impl<M: ModelDefinition> Scenario<M> {
    pub fn id(&self) -> ScenarioId {
        ScenarioId(self.params.revision())
    }

    pub fn lineage(&self) -> ModelLineageId {
        self.params.lineage()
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

    pub fn get<T: Value>(&self, param: Param<T>) -> Result<&T> {
        self.params.get(param)
    }

    /// An absent version denotes a missing param. A present `Option::None`
    /// has a version, like any other committed value.
    pub fn param_version<T: Value>(&self, param: Param<T>) -> Result<Option<ValueVersionId>> {
        Ok(self.params.param_revision(param)?.map(ValueVersionId))
    }

    /// Require a committed value for every parameter.
    pub fn check_complete(&self) -> Result<()> {
        let missing: Vec<_> = self
            .graph
            .description()
            .nodes
            .iter()
            .filter(|(id, node)| node.param.is_some() && !self.params.values().contains_key(*id))
            .map(|(id, _)| id.clone())
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        Err(crate::Error::Incomplete { missing })
    }

    pub fn structure_change(&self) -> Option<&StructureChange> {
        self.structure_change.as_deref()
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

    pub fn refresh_param<T: Value>(&self, previous: &Self, param: Param<T>) -> Result<Param<T>> {
        if self.lineage() != previous.lineage() {
            return Err(query("handle refresh requires a common model lineage"));
        }
        self.graph.refresh_param(&previous.graph, param)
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
            if node.param.is_some() && !self.params.values().contains_key(&id) {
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
                    .params
                    .values()
                    .get(selector)
                    .map(|param| &param.value)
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
        let mut params = BTreeMap::new();
        for id in ids {
            let old = old_nodes.get(id).filter(|node| node.param.is_some());
            let new = new_nodes.get(id).filter(|node| node.param.is_some());
            let baseline = self
                .params
                .values()
                .get(id)
                .map(|param| ValueVersionId(param.revision));
            let next = candidate
                .params
                .values()
                .get(id)
                .map(|param| ValueVersionId(param.revision));
            let difference = match (old, new) {
                (Some(_), Some(_)) if !candidate.graph.compatible_node(&self.graph, id) => {
                    ParamDifference::Incompatible
                }
                (Some(_), Some(_)) if baseline != next => ParamDifference::Changed {
                    baseline,
                    candidate: next,
                },
                (Some(_), None) => ParamDifference::Removed(baseline),
                (None, Some(_)) => ParamDifference::Added(next),
                _ => continue,
            };
            params.insert(id.clone(), difference);
        }
        Ok(ScenarioComparison {
            configuration_changed: self.config() != candidate.config(),
            topology_changed: self.graph.revision() != candidate.graph.revision(),
            params,
        })
    }
}

/// Staged edits to a candidate scenario.
pub struct Transaction<M: ModelDefinition> {
    candidate: Scenario<M>,
    edited_params: BTreeSet<NodeId>,
    invalidated: BTreeSet<NodeId>,
}

impl<M: ModelDefinition> Transaction<M> {
    /// Inspect the candidate graph before publishing a transaction.
    pub fn graph(&self) -> &Graph {
        self.candidate.graph()
    }

    /// Inspect the configuration that produced the candidate graph.
    pub fn config(&self) -> &M::Config {
        self.candidate.config()
    }

    pub fn model(&self) -> &M {
        self.candidate.model()
    }

    pub fn get<T: Value>(&self, param: Param<T>) -> Result<&T> {
        self.candidate.get(param)
    }

    pub fn refresh_param<T: Value>(
        &self,
        previous: &Scenario<M>,
        param: Param<T>,
    ) -> Result<Param<T>> {
        self.candidate.refresh_param(previous, param)
    }

    pub fn refresh<T: Value>(&self, previous: &Scenario<M>, node: Node<T>) -> Result<Node<T>> {
        self.candidate.refresh(previous, node)
    }

    pub fn param_version<T: Value>(&self, param: Param<T>) -> Result<Option<ValueVersionId>> {
        self.candidate.param_version(param)
    }

    pub fn set<T: Value>(&mut self, param: Param<T>, value: T) -> Result<()> {
        self.stage(param, ParamEdit::Set(value))
    }

    pub fn clear<T: Value>(&mut self, param: Param<T>) -> Result<()> {
        self.stage(param, ParamEdit::Clear)
    }

    pub fn reset<T: Value>(&mut self, param: Param<T>) -> Result<()> {
        self.stage(param, ParamEdit::Reset)
    }

    /// Request a fresh result for this computed node when it is next demanded.
    pub fn invalidate<T: Value>(&mut self, node: impl Into<Node<T>>) -> Result<()> {
        let id = self.candidate.graph.node_id(node)?.clone();
        self.invalidate_id(&id)
    }

    /// Invalidate a canonical computed node by its identity in the candidate graph.
    pub fn invalidate_id(&mut self, id: &NodeId) -> Result<()> {
        if !self.invalidated.contains(id) {
            self.candidate.params.invalidate(id)?;
            self.invalidated.insert(id.clone());
        }
        Ok(())
    }

    fn stage<T: Value>(&mut self, param: Param<T>, edit: ParamEdit<T>) -> Result<()> {
        let revision = self.candidate.params.revision();
        let id = self.candidate.params.stage(param, edit, revision)?;
        self.edited_params.insert(id);
        Ok(())
    }
}

/// A heterogeneous request of revision-checked typed handles.
#[derive(Clone, Default)]
pub struct Targets(Vec<Target>);

impl Targets {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with<T: Value>(mut self, node: impl Into<Node<T>>) -> Self {
        self.0.push(node.into().target());
        self
    }

    pub(super) fn resolve(self, graph: &Graph) -> Result<Vec<NodeId>> {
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

impl<T: Value> From<Node<T>> for Targets {
    fn from(node: Node<T>) -> Self {
        Self::new().with(node)
    }
}

impl<T: Value> From<Param<T>> for Targets {
    fn from(param: Param<T>) -> Self {
        Self::from(param.node())
    }
}

impl<T: Value> From<&crate::graph::Projection<T>> for Targets {
    fn from(projection: &crate::graph::Projection<T>) -> Self {
        Self(projection.iter().map(|(_, node)| node.target()).collect())
    }
}

macro_rules! target_tuples {
    ($(($($handle:ident : $index:tt),+)),+ $(,)?) => {$(
        impl<$($handle: Into<Targets>),+> From<($($handle,)+)> for Targets {
            fn from(selection: ($($handle,)+)) -> Self {
                let mut targets = Self::new();
                $(targets.0.extend(selection.$index.into().0);)+
                targets
            }
        }
    )+};
}

target_tuples!(
    (A:0, B:1),
    (A:0, B:1, C:2),
    (A:0, B:1, C:2, D:3),
    (A:0, B:1, C:2, D:3, E:4),
    (A:0, B:1, C:2, D:3, E:4, F:5)
);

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

pub(super) struct RuntimeCache {
    partitions: BTreeMap<ModelLineageId, Arc<Cache>>,
    insertion_order: VecDeque<(ModelLineageId, CacheKey)>,
    capacity: usize,
}

impl RuntimeCache {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            partitions: BTreeMap::new(),
            insertion_order: VecDeque::new(),
            capacity,
        }
    }

    pub(super) fn get(&self, lineage: ModelLineageId, key: &CacheKey) -> Option<&Cached> {
        self.partitions.get(&lineage)?.get(key)
    }

    pub(super) fn insert(&mut self, lineage: ModelLineageId, computed: Cache) -> Vec<Cached> {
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
    active_requests: Arc<ActiveRequests>,
    context: ExecutionContext,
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

    /// Supply typed application resources for model compilation and restore.
    pub fn with_context(context: ExecutionContext) -> Self {
        Self::with_context_and_cache_capacity(context, 16_384)
    }

    /// Limit cached successful results across all lineages. Zero disables
    /// reuse across requests. Executions retain their own references.
    pub fn with_cache_capacity(entries: usize) -> Self {
        Self::with_context_and_cache_capacity(ExecutionContext::new(), entries)
    }

    /// Supply construction resources and limit cache entries across lineages.
    pub fn with_context_and_cache_capacity(context: ExecutionContext, entries: usize) -> Self {
        Self {
            cache: Arc::new(Mutex::new(RuntimeCache::new(entries))),
            active_requests: Arc::default(),
            context,
        }
    }

    fn compile<M: ModelDefinition>(&self, config: M::Config) -> Result<(Graph, M)> {
        Graph::build_with_context(self.context.clone(), |builder| M::build(builder, config))
    }

    pub fn cached_entry_count(&self) -> Result<usize> {
        self.cache
            .lock()
            .map(|cache| cache.insertion_order.len())
            .map_err(|_| state("cache lock poisoned"))
    }

    /// Sample cache and active request payloads. Each category deduplicates
    /// shared outer allocations. The sample omits metadata, allocator overhead,
    /// and heap sizes unavailable to Graphwright.
    pub fn memory_usage(&self) -> Result<EngineMemoryUsage> {
        let (cache_entries, cache) = {
            let cache = self
                .cache
                .lock()
                .map_err(|_| state("cache lock poisoned"))?;
            let mut payloads = Payloads::default();
            payloads.add_cached(
                cache
                    .partitions
                    .values()
                    .flat_map(|partition| partition.values()),
            );
            (cache.insertion_order.len(), payloads.usage())
        };
        let (active_requests, active) = self.active_requests.measure()?;
        Ok(EngineMemoryUsage {
            cache_entries,
            active_requests,
            cache,
            active,
        })
    }

    pub fn create<M: ModelDefinition>(&self, config: M::Config) -> Result<Scenario<M>>
    where
        M::Config: Clone + Send + Sync + 'static,
    {
        let (graph, model) = self.compile::<M>(config.clone())?;
        let params = ParamState::with_defaults(&graph)?;
        Ok(Scenario {
            graph,
            model: Arc::new(model),
            config: Arc::new(config),
            params,
            retired: Arc::default(),
            structure_change: None,
            migrations: Arc::default(),
            module_migrations: Arc::default(),
            identity_migrations: Arc::default(),
            param_migration_history: Arc::default(),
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
            edited_params: BTreeSet::new(),
            invalidated: BTreeSet::new(),
        };
        tx.candidate
            .params
            .set_revision(crate::identity::occurrence());
        edit(&mut tx)?;
        Ok(tx.candidate)
    }

    /// Compile a candidate topology and stage edits using its new typed handles.
    /// Compatible surviving params retain their committed state.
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
        let (graph, model) = self.compile::<M>(config.clone())?;
        let model = Arc::new(model);
        let config = Arc::new(config);
        let plan = reconcile::prepare(
            base.graph(),
            &base.params,
            &graph,
            (*base.retired).clone(),
            migrate,
            |params| {
                let mut tx = Transaction {
                    edited_params: BTreeSet::new(),
                    invalidated: BTreeSet::new(),
                    candidate: Scenario {
                        graph: graph.clone(),
                        model: model.clone(),
                        config: config.clone(),
                        params: params.clone(),
                        retired: base.retired.clone(),
                        structure_change: None,
                        migrations: base.migrations.clone(),
                        module_migrations: base.module_migrations.clone(),
                        identity_migrations: base.identity_migrations.clone(),
                        param_migration_history: base.param_migration_history.clone(),
                        restored_implementation: base.restored_implementation,
                    },
                };
                initialize(&mut tx)?;
                *params = tx.candidate.params;
                Ok(tx.edited_params)
            },
        )?;
        let mut identity_migrations = base.identity_migrations.to_vec();
        let identities = IdentityMigration {
            params: plan
                .change
                .remapped_params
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
        let mut param_migration_history = (*base.param_migration_history).clone();
        param_migration_history.retain(|id, _| {
            graph
                .description()
                .nodes
                .get(id)
                .is_some_and(|node| node.param.is_some())
        });
        for (from, to) in &plan.change.remapped_params {
            if let Some(history) = base.param_migration_history.get(from) {
                param_migration_history.insert(to.clone(), history.clone());
            }
        }
        Ok(Scenario {
            graph,
            model,
            config,
            params: plan.scenario,
            retired: Arc::new(plan.retired),
            structure_change: Some(Arc::new(plan.change)),
            migrations: base.migrations.clone(),
            module_migrations: base.module_migrations.clone(),
            identity_migrations: identity_migrations.into(),
            param_migration_history: Arc::new(param_migration_history),
            restored_implementation: base.restored_implementation,
        })
    }

    /// Evaluate a handle, tuple of handles, or a programmatically built
    /// selection in one coherent execution. Domain failures are recorded in
    /// the execution and leave successful independent targets available.
    pub fn evaluate<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
        targets: impl Into<Targets>,
    ) -> Result<Execution> {
        self.evaluate_with(
            scenario,
            targets,
            ExecutionSettings::default(),
            Retention::Targets,
        )
    }

    pub fn evaluate_with<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
        targets: impl Into<Targets>,
        settings: ExecutionSettings,
        retention: Retention,
    ) -> Result<Execution> {
        let ids = targets.into().resolve(scenario.graph())?;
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

    /// Evaluate with verified realizations pinned to this scenario, retaining
    /// runtime evidence for verifying those realizations against later edits.
    pub fn evaluate_retaining<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
        targets: Targets,
        retained: &RetainedCache,
    ) -> Result<Execution> {
        let ids = targets.resolve(scenario.graph())?;
        let mut prepared = Self::prepare(
            scenario,
            RunRequest::Nodes(ids),
            ExecutionSettings::default(),
            Retention::Targets,
            self.capture_cache(scenario.lineage())?,
        )?;
        prepared.retained = Some(retained.for_scenario(scenario)?);
        self.finish(scenario.lineage(), prepared)
    }

    /// Resolve targets with shared, authoritative realizations within the
    /// supplied scope. An occupied dependency yields the calling worker.
    pub fn evaluate_in_scope<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
        targets: Targets,
        scope: &EvaluationScope,
        retry_after: Option<u64>,
        started: impl Fn(&NodeId),
        progressed: impl Fn(),
    ) -> Result<ScopedEvaluation> {
        let ids = targets.resolve(scenario.graph())?;
        let mut prepared = Self::prepare(
            scenario,
            RunRequest::Nodes(ids),
            ExecutionSettings::default(),
            Retention::Targets,
            None,
        )?;
        prepared.retained = Some(scope.pins(scenario)?);
        self.track_request(&prepared)?;
        let run = ScopedRun {
            scope,
            retry_after,
            started: &started,
            progressed: &progressed,
        };
        Ok(match prepared.run(Some(&run)) {
            Ok((completed, _)) => ScopedEvaluation::Complete(completed),
            Err(Interrupted::Pending(waiting)) => ScopedEvaluation::Pending(waiting),
            Err(Interrupted::Superseded) => ScopedEvaluation::Superseded,
        })
    }

    /// Evaluate historical session params on a compatible graph with a fresh
    /// cache. Typed scenarios use `evaluate` and `run_all` instead.
    pub fn evaluate_params(
        &self,
        graph: &Graph,
        params: &ParamState,
        request: RunRequest,
        settings: ExecutionSettings,
    ) -> Result<Execution> {
        let params = params.clone().restore(graph)?;
        let prepared = Prepared::new(graph.clone(), params, request, settings, None)?;
        self.track_request(&prepared)?;
        Ok(prepared.execute().0)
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

    pub(super) fn execute<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
        request: RunRequest,
        settings: ExecutionSettings,
        retention: Retention,
    ) -> Result<Execution> {
        let prepared = Self::prepare(
            scenario,
            request,
            settings,
            retention,
            self.capture_cache(scenario.lineage())?,
        )?;
        self.finish(scenario.lineage(), prepared)
    }

    fn prepare<M: ModelDefinition>(
        scenario: &Scenario<M>,
        request: RunRequest,
        settings: ExecutionSettings,
        retention: Retention,
        cache: Option<Arc<Cache>>,
    ) -> Result<Prepared> {
        if let Retention::Selected(ids) = &retention
            && let Some(id) = ids
                .iter()
                .find(|id| !scenario.graph.description().nodes.contains_key(*id))
        {
            return Err(crate::query(format!("unknown retention node {id}")));
        }
        let mut prepared = Prepared::new(
            scenario.graph.clone(),
            scenario.params.clone(),
            request,
            settings,
            cache,
        )?;
        prepared.migrations = scenario.migrations.clone();
        prepared.module_migrations = scenario.module_migrations.clone();
        prepared.identity_migrations = scenario.identity_migrations.clone();
        prepared.param_migration_history = scenario.param_migration_history.clone();
        prepared.retention = retention;
        Ok(prepared)
    }

    fn finish(&self, lineage: ModelLineageId, prepared: Prepared) -> Result<Execution> {
        self.track_request(&prepared)?;
        let (execution, computed) = prepared.execute();
        self.store_cache(lineage, computed)?;
        Ok(execution)
    }

    pub(super) fn track_request(&self, prepared: &Prepared) -> Result<()> {
        self.active_requests.track(&prepared.request)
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
