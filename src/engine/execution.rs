use super::memory::{ActiveRequest, MemoryUsage, Payloads, encoded_payload_bytes};
use super::reuse::Pinned;
use super::scope::{Interrupted, ScopedRun, WorkClaim};
use super::{
    ExecutionId, IdentityMigration, InvalidationGeneration, ModelLineageId, ModuleUpgrade,
    ParamState, ScenarioId, SourceKind, SourceOrigin,
    scenario::{ParamMigrationHistory, ParamValue},
};
use crate::identity::occurrence;
use crate::{
    Graph, ModuleId, Node, NodeId, Result, Value,
    audit::{self, Alignment, Report, RunComparison},
    graph::{
        Computation, ComputedValue, Description, Diagnostic, GraphRevision, GraphRevisionId,
        OperationFailure, OperationSignature,
    },
    query,
    value::{Codec, Compare, Erased, Registry, ValueComparison, downcast},
};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub enum RunRequest {
    All,
    Nodes(Vec<NodeId>),
}

impl RunRequest {
    pub fn node<T: Value>(graph: &Graph, node: impl Into<Node<T>>) -> Result<Self> {
        Ok(Self::Nodes(vec![graph.node_id(node)?.clone()]))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExecutionSettings {
    /// Seeds, environment, external snapshot identifiers, or other relevant context.
    pub context: BTreeMap<String, Json>,
}

impl ExecutionSettings {
    pub(super) fn cache_context(&self) -> Result<Arc<str>> {
        Ok(Arc::from(serde_json::to_string(self)?))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    #[serde(alias = "Input")]
    Param,
    Constant,
    #[serde(alias = "MissingInput")]
    MissingParam,
    Evaluated,
    Reused,
    Failed,
    Blocked,
    Skipped,
}

/// Content retention for the completed execution. All demanded nodes keep their
/// outcome and provenance regardless of this policy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Retention {
    #[default]
    Targets,
    All,
    Evidence,
    /// Also retain these values when observed during evaluation. This never
    /// adds targets or forces an unselected conditional branch.
    Selected(BTreeSet<NodeId>),
}

/// State of a typed result in a completed execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultState {
    NotRequested,
    MissingParam,
    Ready,
    Failed,
    Blocked,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DependencyRevision {
    pub node: NodeId,
    pub value_revision: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub node: NodeId,
    pub value_revision: Uuid,
    pub producer: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub execution: Uuid,
    pub graph: GraphRevision,
    #[serde(default)]
    pub graph_revision_id: GraphRevisionId,
    pub structure: Option<Uuid>,
    pub scenario: Uuid,
    pub value_revision: Uuid,
    pub dependencies: Vec<DependencyRevision>,
    /// Origin executions corresponding to the dependency versions above.
    #[serde(default)]
    pub dependency_producers: Vec<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeRecord {
    pub outcome: Outcome,
    /// Cache generation selected by this execution for a demanded operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalidation_generation: Option<InvalidationGeneration>,
    pub provenance: Option<Provenance>,
    pub duration: Duration,
    pub error: Option<String>,
    pub error_type: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub error_sources: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::persistence::optional_json"
    )]
    pub error_details: Option<Json>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_encoding_error: Option<String>,
    #[serde(default, skip_serializing_if = "<[SourceOrigin]>::is_empty")]
    pub source_history: Arc<[SourceOrigin]>,
    pub blocked_by: Vec<NodeId>,
    #[serde(default)]
    pub actual_dependencies: Vec<NodeId>,
    /// Available dependency versions, including for unsuccessful operations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observations: Vec<Observation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_branch: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Diagnostic>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::persistence::optional_json"
    )]
    pub value: Option<Json>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_fingerprint: Option<String>,
    pub encoding_error: Option<String>,
}

pub(crate) const SNAPSHOT_FORMAT: u32 = 3;

/// A serializable record of a run, including skipped and private nodes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub format_version: u32,
    pub id: Uuid,
    pub graph: Arc<Description>,
    #[serde(default)]
    pub graph_revision_id: GraphRevisionId,
    #[serde(default)]
    pub lineage: Option<ModelLineageId>,
    #[serde(default)]
    pub structure: Option<Uuid>,
    pub scenario: Uuid,
    pub started_at: SystemTime,
    pub duration: Duration,
    pub engine_version: String,
    /// Present on runs tied to a specific saved model revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_model: Option<super::SavedRun>,
    /// Whether a live run published when it completed. Standalone runs have no publication.
    pub published: Option<bool>,
    pub settings: ExecutionSettings,
    #[serde(default)]
    pub requested: Vec<NodeId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unavailable_producers: BTreeSet<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migrations: Vec<(u32, u32)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub module_migrations: Vec<ModuleUpgrade>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identity_migrations: Vec<IdentityMigration>,
    pub records: BTreeMap<NodeId, NodeRecord>,
}

impl Snapshot {
    /// Measure inline archived payloads without decoding them.
    pub fn memory_usage(&self) -> MemoryUsage {
        MemoryUsage {
            encoded_payload_bytes: encoded_payload_bytes(self),
            ..MemoryUsage::default()
        }
    }

    pub fn check_format(&self) -> Result<()> {
        if self.format_version > SNAPSHOT_FORMAT {
            return Err(query(format!(
                "unsupported execution evidence format {}",
                self.format_version
            )));
        }
        Ok(())
    }

    /// Origin executions referenced by this artifact whose records are external.
    pub fn external_producer_ids(&self) -> BTreeSet<Uuid> {
        self.records
            .values()
            .flat_map(|record| {
                record
                    .provenance
                    .iter()
                    .flat_map(|origin| {
                        std::iter::once(origin.execution)
                            .chain(origin.dependency_producers.iter().copied())
                    })
                    .chain(
                        record
                            .observations
                            .iter()
                            .map(|observation| observation.producer),
                    )
            })
            .chain(self.unavailable_producers.iter().copied())
            .filter(|id| *id != self.id)
            .collect()
    }

    /// One actual dependency path from the blocked node to each original
    /// failure or missing param, including both endpoints.
    pub fn blocked_paths(&self, id: &NodeId) -> Result<BTreeMap<NodeId, Vec<NodeId>>> {
        let record = self
            .records
            .get(id)
            .ok_or_else(|| query(format!("unknown node {id}")))?;
        let mut paths = BTreeMap::new();
        let mut parents = BTreeMap::from([(id, None)]);
        let mut pending = vec![id];
        while let Some(node) = pending.pop() {
            if let Some(record) = self.records.get(node) {
                for dependency in record.actual_dependencies.iter().rev() {
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        parents.entry(dependency)
                    {
                        entry.insert(Some(node));
                        pending.push(dependency);
                    }
                }
            }
        }
        for root in &record.blocked_by {
            if !parents.contains_key(root) {
                continue;
            }
            let mut path = vec![root.clone()];
            let mut next = root;
            while let Some(parent) = parents[next] {
                path.push(parent.clone());
                next = parent;
            }
            path.reverse();
            paths.insert(root.clone(), path);
        }
        Ok(paths)
    }

    /// Omit encoded values while preserving outcomes and provenance.
    pub fn evidence_only(&self) -> Self {
        let mut snapshot = self.clone();
        for record in snapshot.records.values_mut() {
            record.value = None;
        }
        snapshot
    }

    /// Read the verified inline payload of a recorded value under its schema.
    /// The caller can decode it using its historical domain codec.
    pub fn archived_value(&self, id: &NodeId, schema: &str) -> Result<Option<&Json>> {
        self.check_format()?;
        let node = self
            .graph
            .nodes
            .get(id)
            .ok_or_else(|| query(format!("unknown node {id}")))?;
        if node.schema.as_deref() != Some(schema) {
            return Err(query(format!("archive schema mismatch for {}", node.path)));
        }
        self.verified_value(id)
    }

    pub(crate) fn verified_value(&self, id: &NodeId) -> Result<Option<&Json>> {
        let record = self
            .records
            .get(id)
            .ok_or_else(|| query(format!("missing archive record for {id}")))?;
        let Some((value, fingerprint)) =
            record.value.as_ref().zip(record.value_fingerprint.as_ref())
        else {
            return Ok(None);
        };
        let origin = record
            .provenance
            .as_ref()
            .filter(|_| {
                matches!(
                    record.outcome,
                    Outcome::Param | Outcome::Constant | Outcome::Evaluated | Outcome::Reused
                )
            })
            .ok_or_else(|| query(format!("invalid archived value provenance for {id}")))?;
        let schema = self.graph.nodes[id]
            .schema
            .as_deref()
            .ok_or_else(|| query(format!("missing archive schema for {id}")))?;
        if value_fingerprint(self.id, id, origin, schema, value)? != *fingerprint {
            return Err(query(format!(
                "archived value fingerprint mismatch for {id}"
            )));
        }
        Ok(Some(value))
    }

    pub fn has_failures(&self) -> bool {
        self.records.values().any(|record| {
            matches!(
                record.outcome,
                Outcome::Failed | Outcome::Blocked | Outcome::MissingParam
            )
        })
    }

    pub fn count(&self, outcome: Outcome) -> usize {
        self.records
            .values()
            .filter(|record| record.outcome == outcome)
            .count()
    }

    /// Compare saved results using built-in value comparators. Use
    /// [Self::compare_using] for application-registered comparators.
    pub fn compare(&self, candidate: &Self) -> Result<Report> {
        self.compare_with(candidate, None, Alignment::Lineage)
    }

    /// Compare selected targets and their observed dependencies against an
    /// explicitly chosen baseline of the same original saved model revision.
    pub fn compare_run(&self, candidate: &Self, policy: RunComparison<'_>) -> Result<Report> {
        let (baseline, current) = self
            .saved_model
            .as_ref()
            .zip(candidate.saved_model.as_ref())
            .filter(|(old, new)| old.source_revision == new.source_revision)
            .ok_or_else(|| {
                query("run comparison requires the same original saved model revision")
            })?;
        if current.baseline.is_some_and(|id| id != self.id) {
            return Err(query("candidate run references a different baseline"));
        }
        let empty = BTreeMap::new();
        let (targets, mappings) = if current.baseline.is_some() {
            (current.targets.clone(), &current.node_mappings)
        } else {
            (
                baseline.targets.union(&current.targets).cloned().collect(),
                &empty,
            )
        };
        super::history::validate_mappings(&self.graph.nodes, &candidate.graph.nodes, mappings)?;
        super::history::validate_targets(
            &self.graph.nodes,
            &candidate.graph.nodes,
            mappings,
            &targets,
        )?;
        audit::compare_run(
            self,
            candidate,
            audit::Selected { targets, mappings },
            |old, new| self.compare_run_value(candidate, old, new, &policy),
        )
    }

    fn compare_run_value(
        &self,
        candidate: &Self,
        old: &NodeId,
        new: &NodeId,
        policy: &RunComparison<'_>,
    ) -> Result<Option<ValueComparison>> {
        let Some((before, after)) = self
            .verified_value(old)?
            .zip(candidate.verified_value(new)?)
        else {
            return Ok(None);
        };
        let schema = candidate.graph.nodes[new].schema.as_deref();
        let builtin = schema.and_then(Registry::builtin_comparison);
        let comparison = policy
            .graph
            .and_then(|graph| compatible_comparison(graph, candidate, new))
            .or(builtin);
        let raw = || serde_json::json!({ "baseline": before, "candidate": after });
        let Some((codec, compare)) = comparison else {
            return Ok(Some(if before == after {
                ValueComparison::Equal
            } else {
                ValueComparison::Different(raw())
            }));
        };
        let before = codec.decode(before)?;
        let after = codec.decode(after)?;
        let result = compare(&before, &after)?;
        if let Some(tolerance) = policy.float_tolerance
            && matches!(result, ValueComparison::Different(_))
        {
            let float = |value: &Erased| match schema {
                Some("f64@1") => value.downcast_ref::<f64>().copied(),
                Some("f32@1") => value.downcast_ref::<f32>().copied().map(f64::from),
                _ => None,
            };
            if float(&before)
                .zip(float(&after))
                .is_some_and(|(a, b)| tolerance.matches(a, b))
            {
                return Ok(Some(ValueComparison::WithinTolerance(raw())));
            }
        }
        Ok(Some(result))
    }

    pub fn compare_module(&self, candidate: &Self, module: &ModuleId) -> Result<Report> {
        self.compare_with(candidate, Some(module), Alignment::Lineage)
    }

    pub fn compare_with(
        &self,
        candidate: &Self,
        module: Option<&ModuleId>,
        alignment: Alignment,
    ) -> Result<Report> {
        audit::compare(self, candidate, module, alignment, |id, _| {
            let comparison = candidate.graph.nodes[id]
                .schema
                .as_deref()
                .and_then(Registry::builtin_comparison);
            self.compare_encoded(candidate, id, comparison)
        })
    }

    /// Compare saved results using codecs and comparators from a compatible graph.
    pub fn compare_using(
        &self,
        candidate: &Self,
        graph: &Graph,
        module: Option<&ModuleId>,
    ) -> Result<Report> {
        self.compare_using_with(candidate, graph, module, Alignment::Lineage)
    }

    /// Compare saved domain values under an explicit alignment policy.
    pub fn compare_using_with(
        &self,
        candidate: &Self,
        graph: &Graph,
        module: Option<&ModuleId>,
        alignment: Alignment,
    ) -> Result<Report> {
        audit::compare(self, candidate, module, alignment, |id, _| {
            self.compare_encoded(candidate, id, compatible_comparison(graph, candidate, id))
        })
    }

    fn compare_encoded(
        &self,
        candidate: &Self,
        id: &NodeId,
        comparison: Option<(&Codec, &Compare)>,
    ) -> Result<Option<ValueComparison>> {
        let Some((codec, compare)) = comparison else {
            return Ok(None);
        };
        let values = self.verified_value(id)?.zip(candidate.verified_value(id)?);
        values
            .map(|(a, b)| compare(&codec.decode(a)?, &codec.decode(b)?))
            .transpose()
    }
}

fn value_fingerprint(
    execution: Uuid,
    id: &NodeId,
    origin: &Provenance,
    schema: &str,
    value: &Json,
) -> Result<String> {
    let bytes = serde_json::to_vec(&(
        execution,
        id,
        origin.execution,
        origin.value_revision,
        schema,
        value,
    ))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn compatible_comparison<'a>(
    graph: &'a Graph,
    snapshot: &Snapshot,
    id: &NodeId,
) -> Option<(&'a Codec, &'a Compare)> {
    let schema = snapshot.graph.nodes[id].schema.as_ref()?;
    graph.description().nodes.get(id)?;
    let node = graph.compiled(id);
    let codec = node
        .codec
        .as_ref()
        .filter(|codec| &codec.schema == schema)?;
    Some((codec, graph.comparator(node.type_id)?))
}

#[derive(Clone)]
pub(super) struct Cached {
    pub(super) value: Erased,
    pub(super) estimated_bytes: usize,
    pub(super) provenance: Provenance,
    diagnostics: Vec<Diagnostic>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Clone)]
pub(super) struct CacheKey {
    node: NodeId,
    operation: Arc<OperationSignature>,
    dependencies: Vec<DependencyRevision>,
    context: Arc<str>,
    resource_context: Option<Uuid>,
    generation: InvalidationGeneration,
    selected_branch: Option<usize>,
}

/// One cache per model lineage. Every entry is validated by its complete key.
pub(super) type Cache = BTreeMap<CacheKey, Cached>;

impl CacheKey {
    pub(super) fn new(
        graph: &Graph,
        id: &NodeId,
        context: &Arc<str>,
        generation: InvalidationGeneration,
        selected_branch: Option<usize>,
        dependencies: Vec<DependencyRevision>,
    ) -> Self {
        Self {
            node: id.clone(),
            operation: graph
                .compiled(id)
                .signature
                .as_ref()
                .expect("computed node has an operation signature")
                .clone(),
            dependencies,
            context: context.clone(),
            resource_context: graph.description().resource_context,
            generation,
            selected_branch,
        }
    }
}

/// Values and audit records from one immutable graph/scenario pair.
#[derive(Clone)]
pub struct Execution {
    graph: Graph,
    pub(super) observed: Arc<Snapshot>,
    full_evidence: Arc<OnceLock<Arc<Snapshot>>>,
    archive: Arc<OnceLock<Arc<Snapshot>>>,
    values: Arc<BTreeMap<NodeId, Erased>>,
    errors: Arc<BTreeMap<NodeId, Erased>>,
    pub(super) reuse_evidence: Option<Arc<Cache>>,
}

impl Execution {
    /// Estimate payloads pinned by this execution, including graph constants and
    /// defaults. Sharing is counted once per outer allocation in this report.
    pub fn memory_usage(&self) -> MemoryUsage {
        let mut payloads = Payloads::default();
        payloads.add_graph_sources(&self.graph);
        for value in self.values.values().chain(self.errors.values()) {
            payloads.add_value(&self.graph, value);
        }
        if let Some(evidence) = &self.reuse_evidence {
            payloads.add_cached(evidence.values());
        }
        let mut usage = payloads.usage();
        if let Some(archive) = self.archive.get() {
            usage.encoded_payload_bytes = encoded_payload_bytes(archive);
        }
        usage
    }

    pub fn id(&self) -> ExecutionId {
        ExecutionId(self.observed.id)
    }

    pub fn scenario_id(&self) -> ScenarioId {
        ScenarioId(self.observed.scenario)
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }
    /// Recorded outcomes and provenance, without encoding retained contents.
    pub fn evidence(&self) -> &Snapshot {
        self.evidence_arc()
    }

    fn evidence_arc(&self) -> &Arc<Snapshot> {
        if self.observed.records.len() == self.graph.order().len() {
            return &self.observed;
        }
        // Per-target completions retain only visited records until an
        // inspection needs the full graph's evidence, including skipped nodes.
        self.full_evidence.get_or_init(|| {
            let mut snapshot = (*self.observed).clone();
            fill_skipped(&mut snapshot, &self.graph);
            Arc::new(snapshot)
        })
    }

    /// Materialize a portable snapshot from pinned values and errors. The result
    /// is shared by clones of this execution. Export never demands a node.
    pub fn archive(&self) -> &Snapshot {
        self.archive_snapshot()
    }

    fn archive_snapshot(&self) -> &Arc<Snapshot> {
        self.archive.get_or_init(|| {
            let mut snapshot = (*self.observed).clone();
            fill_skipped(&mut snapshot, &self.graph);
            for (id, value) in self.values.iter() {
                let Some(codec) = &self.graph.compiled(id).codec else {
                    continue;
                };
                let record = snapshot
                    .records
                    .get_mut(id)
                    .expect("retained value has record");
                let encoded = codec.encode(value).and_then(|value| {
                    let origin = record
                        .provenance
                        .as_ref()
                        .expect("retained value has provenance");
                    let fingerprint =
                        value_fingerprint(snapshot.id, id, origin, &codec.schema, &value)?;
                    Ok((value, fingerprint))
                });
                match encoded {
                    Ok((value, fingerprint)) => {
                        record.value = Some(value);
                        record.value_fingerprint = Some(fingerprint);
                    }
                    Err(error) => record.encoding_error = Some(error.to_string()),
                }
            }
            self.encode_errors(&mut snapshot);
            Arc::new(snapshot)
        })
    }

    fn encode_errors(&self, snapshot: &mut Snapshot) {
        for (id, error) in self.errors.iter() {
            let record = snapshot
                .records
                .get_mut(id)
                .expect("retained error has record");
            if let Some(codec) = self.graph.codec(error.as_ref().type_id()) {
                match codec.encode(error) {
                    Ok(details) => record.error_details = Some(details),
                    Err(error) => record.error_encoding_error = Some(error.to_string()),
                }
            } else {
                record.error_encoding_error = Some("no registered codec for typed error".into());
            }
        }
    }

    pub fn record<T: Value>(&self, node: impl Into<Node<T>>) -> Result<&NodeRecord> {
        Ok(self.record_id(self.graph.node_id(node)?))
    }

    fn record_id(&self, id: &NodeId) -> &NodeRecord {
        static SKIPPED: OnceLock<NodeRecord> = OnceLock::new();
        self.observed
            .records
            .get(id)
            .unwrap_or_else(|| SKIPPED.get_or_init(|| record(Outcome::Skipped)))
    }

    pub fn outcome<T: Value>(&self, node: impl Into<Node<T>>) -> Result<ResultState> {
        let id = self.graph.node_id(node)?;
        Ok(self.result_state(id))
    }

    fn result_state(&self, id: &NodeId) -> ResultState {
        match self.record_id(id).outcome {
            Outcome::Skipped => ResultState::NotRequested,
            Outcome::MissingParam => ResultState::MissingParam,
            Outcome::Failed => ResultState::Failed,
            Outcome::Blocked => ResultState::Blocked,
            _ if self.values.contains_key(id) => ResultState::Ready,
            _ => ResultState::Unavailable,
        }
    }

    pub fn is_for<M: super::ModelDefinition>(&self, scenario: &super::Scenario<M>) -> bool {
        self.scenario_id() == scenario.id()
            && self.observed.graph_revision_id == scenario.graph().revision_id()
    }
    pub(super) fn snapshot_arc(&self, archive: bool) -> Arc<Snapshot> {
        if archive {
            self.archive_snapshot().clone()
        } else {
            self.evidence_arc().clone()
        }
    }
    pub(super) fn set_publication(&mut self, published: bool) {
        Arc::make_mut(&mut self.observed).published = Some(published);
        if let Some(evidence) = Arc::get_mut(&mut self.full_evidence)
            .expect("publication precedes sharing the execution")
            .get_mut()
        {
            Arc::make_mut(evidence).published = Some(published);
        }
        if let Some(archive) = Arc::get_mut(&mut self.archive)
            .expect("publication precedes sharing the execution")
            .get_mut()
        {
            Arc::make_mut(archive).published = Some(published);
        }
    }

    pub fn get<T: Value>(&self, node: impl Into<Node<T>>) -> Result<&T> {
        downcast(self.retained_value(node)?)
    }

    /// Share a retained result independently of the execution without copying
    /// its contents.
    pub fn shared<T: Value>(&self, node: impl Into<Node<T>>) -> Result<Arc<T>> {
        self.retained_value(node)?
            .clone()
            .downcast::<T>()
            .map_err(|_| query("retained result type mismatch"))
    }

    fn retained_value<T: Value>(&self, node: impl Into<Node<T>>) -> Result<&Erased> {
        let id = self.graph.node_id(node)?;
        self.values
            .get(id)
            .ok_or_else(|| crate::Error::ResultUnavailable {
                path: self.graph.description().nodes[id].path.clone(),
                state: self.result_state(id),
            })
    }

    pub(super) fn set_saved_model(&mut self, model: super::SavedRun) {
        Arc::get_mut(&mut self.observed)
            .expect("record the saved model before sharing the execution")
            .saved_model = Some(model);
    }

    /// Return the original domain error for a failed fallible node.
    pub fn error<E: Value, T: Value>(&self, node: impl Into<Node<T>>) -> Result<&E> {
        let id = self.graph.node_id(node)?;
        downcast(self.errors.get(id).ok_or_else(|| {
            query(format!(
                "{} has no typed execution error",
                self.graph.description().nodes[id].path,
            ))
        })?)
    }

    pub fn compare(&self, candidate: &Self) -> Result<Report> {
        self.compare_with(candidate, None, Alignment::Lineage)
    }

    pub fn compare_module(&self, candidate: &Self, module: &ModuleId) -> Result<Report> {
        self.compare_with(candidate, Some(module), Alignment::Lineage)
    }

    pub fn compare_with(
        &self,
        candidate: &Self,
        module: Option<&ModuleId>,
        alignment: Alignment,
    ) -> Result<Report> {
        let baseline = self.comparison_evidence();
        let next = candidate.comparison_evidence();
        audit::compare(&baseline, &next, module, alignment, |id, _| {
            let before_type = self.graph.compiled(id).type_id;
            let after_type = candidate.graph.compiled(id).type_id;
            if before_type == after_type
                && let Some(compare) = candidate.graph.comparator(after_type)
                && let Some((a, b)) = self.values.get(id).zip(candidate.values.get(id))
            {
                return compare(a, b).map(Some);
            }
            let Some((codec, compare)) = compatible_comparison(&candidate.graph, &next, id) else {
                return Ok(None);
            };
            let Some((before, after)) = self.values.get(id).zip(candidate.values.get(id)) else {
                return Ok(None);
            };
            let Some(before_codec) = &self.graph.compiled(id).codec else {
                return Ok(None);
            };
            if before_codec.schema != codec.schema {
                return Ok(None);
            }
            let Ok((before, after)) = before_codec
                .encode(before)
                .and_then(|before| codec.encode(after).map(|after| (before, after)))
            else {
                return Ok(None);
            };
            compare(&codec.decode(&before)?, &codec.decode(&after)?).map(Some)
        })
    }

    fn comparison_evidence(&self) -> Arc<Snapshot> {
        if let Some(archive) = self.archive.get() {
            return archive.clone();
        }
        let mut snapshot = self.evidence_arc().clone();
        if !self.errors.is_empty() {
            self.encode_errors(Arc::make_mut(&mut snapshot));
        }
        snapshot
    }
}

pub(crate) struct Prepared {
    pub(super) request: Arc<ActiveRequest>,
    targets: Vec<NodeId>,
    settings: ExecutionSettings,
    context: Arc<str>,
    pub(super) structure: Option<Uuid>,
    pub(super) retention: Retention,
    pub(super) migrations: Arc<[(u32, u32)]>,
    pub(super) module_migrations: Arc<[ModuleUpgrade]>,
    pub(super) identity_migrations: Arc<[IdentityMigration]>,
    pub(super) param_migration_history: Arc<ParamMigrationHistory>,
    pub(super) retained: Option<Arc<Pinned>>,
}

impl Prepared {
    pub fn new(
        graph: Graph,
        scenario: ParamState,
        request: RunRequest,
        settings: ExecutionSettings,
        cache: Option<Arc<Cache>>,
    ) -> Result<Self> {
        let desc = graph.description();
        let targets = match request {
            RunRequest::All => graph.order().to_vec(),
            RunRequest::Nodes(nodes) => {
                if let Some(id) = nodes.iter().find(|id| !desc.nodes.contains_key(*id)) {
                    return Err(query(format!("unknown node {id}")));
                }
                nodes
            }
        };
        let context = settings.cache_context()?;
        Ok(Self {
            request: Arc::new(ActiveRequest::new(graph, scenario, cache)),
            targets,
            settings,
            context,
            structure: None,
            retention: Retention::All,
            migrations: Arc::default(),
            module_migrations: Arc::default(),
            identity_migrations: Arc::default(),
            param_migration_history: Arc::default(),
            retained: None,
        })
    }

    pub fn execute(self) -> (Execution, Cache) {
        match self.run(None) {
            Ok(completed) => completed,
            Err(_) => unreachable!("a sequential request has no shared work to wait for"),
        }
    }

    pub(super) fn run(
        self,
        scoped: Option<&ScopedRun<'_>>,
    ) -> std::result::Result<(Execution, Cache), Interrupted> {
        let graph = &self.request.graph;
        let scenario = &self.request.params;
        let instant = Instant::now();
        let mut run = Run {
            snapshot: Snapshot {
                format_version: SNAPSHOT_FORMAT,
                id: occurrence(),
                graph: graph.description_arc(),
                graph_revision_id: graph.revision_id(),
                lineage: Some(scenario.lineage()),
                structure: self.structure,
                scenario: scenario.revision(),
                started_at: SystemTime::now(),
                duration: Duration::ZERO,
                engine_version: env!("CARGO_PKG_VERSION").into(),
                saved_model: None,
                published: None,
                settings: self.settings,
                requested: self.targets.clone(),
                unavailable_producers: BTreeSet::new(),
                migrations: self.migrations.to_vec(),
                module_migrations: self.module_migrations.to_vec(),
                identity_migrations: self.identity_migrations.to_vec(),
                records: BTreeMap::new(),
            },
            values: BTreeMap::new(),
            errors: BTreeMap::new(),
            computed: BTreeMap::new(),
            context: self.context,
            request: &self.request,
            retained: self.retained.as_deref(),
            reuse_evidence: self.retained.as_ref().map(|_| Cache::new()),
            scoped,
        };

        for target in &self.targets {
            run.demand(target, graph, scenario, self.request.cache.as_deref())?;
        }
        for (id, history) in self.param_migration_history.iter() {
            if let Some(record) = run.snapshot.records.get_mut(id) {
                record.source_history = history
                    .iter()
                    .map(|origin| SourceOrigin {
                        node: origin.source.clone(),
                        scenario: None,
                        value_revision: None,
                        kind: SourceKind::OfflineMigration(origin.kind),
                    })
                    .chain(record.source_history.iter().cloned())
                    .collect();
            }
        }
        run.snapshot.unavailable_producers = run.snapshot.external_producer_ids();
        match self.retention {
            Retention::Targets | Retention::Selected(_) => {
                let targets: BTreeSet<_> = self.targets.iter().collect();
                run.values.retain(|id, _| {
                    targets.contains(id)
                        || matches!(&self.retention, Retention::Selected(ids) if ids.contains(id))
                });
            }
            Retention::All => {}
            Retention::Evidence => run.values.clear(),
        }
        if scoped.is_none() {
            fill_skipped(&mut run.snapshot, graph);
        }
        run.snapshot.duration = instant.elapsed();
        let execution = Execution {
            graph: graph.clone(),
            observed: Arc::new(run.snapshot),
            full_evidence: Arc::default(),
            archive: Arc::default(),
            values: Arc::new(run.values),
            errors: Arc::new(run.errors),
            reuse_evidence: run.reuse_evidence.map(Arc::new),
        };
        Ok((execution, run.computed))
    }
}

fn fill_skipped(snapshot: &mut Snapshot, graph: &Graph) {
    if snapshot.records.len() == graph.order().len() {
        return;
    }
    for id in graph.order() {
        snapshot
            .records
            .entry(id.clone())
            .or_insert_with(|| record(Outcome::Skipped));
    }
}

struct Run<'a> {
    snapshot: Snapshot,
    values: BTreeMap<NodeId, Erased>,
    errors: BTreeMap<NodeId, Erased>,
    computed: Cache,
    context: Arc<str>,
    request: &'a ActiveRequest,
    retained: Option<&'a Pinned>,
    reuse_evidence: Option<Cache>,
    scoped: Option<&'a ScopedRun<'a>>,
}

enum Work<'a> {
    Demand(&'a NodeId),
    Select(&'a NodeId),
    Apply(&'a NodeId, Option<usize>),
}

impl Run<'_> {
    fn demand(
        &mut self,
        target: &NodeId,
        graph: &Graph,
        scenario: &ParamState,
        cache: Option<&Cache>,
    ) -> std::result::Result<(), Interrupted> {
        let mut stack = vec![Work::Demand(target)];
        while let Some(work) = stack.pop() {
            if self.scoped.is_some_and(|run| run.scope.is_superseded()) {
                return Err(Interrupted::Superseded);
            }
            let (id, mut record) = match work {
                Work::Demand(id) => {
                    if self.snapshot.records.contains_key(id) {
                        continue;
                    }
                    let compiled = graph.compiled(id);
                    let record = if let Some(param) = scenario.values().get(id) {
                        self.param(id, param)
                    } else if let Some((value, version)) = &compiled.constant {
                        self.values.insert(id.clone(), value.clone());
                        NodeRecord {
                            provenance: Some(self.provenance(*version, Vec::new())),
                            source_history: Arc::from([SourceOrigin {
                                node: id.clone(),
                                scenario: None,
                                value_revision: Some(*version),
                                kind: SourceKind::Constant(graph.revision_id()),
                            }]),
                            ..record(Outcome::Constant)
                        }
                    } else if let Some(operation) = &compiled.operation {
                        let nodes = &compiled.argument_nodes;
                        match operation {
                            Computation::Apply(_) => {
                                stack.push(Work::Apply(id, None));
                                stack.extend(nodes.iter().rev().map(Work::Demand));
                            }
                            Computation::Conditional { .. } => {
                                stack.push(Work::Select(id));
                                stack.push(Work::Demand(&nodes[0]));
                            }
                        }
                        continue;
                    } else {
                        record(Outcome::MissingParam)
                    };
                    (id, record)
                }
                Work::Select(id) => {
                    let compiled = graph.compiled(id);
                    let selector = &compiled.argument_nodes[0];
                    let dependencies = std::slice::from_ref(selector);
                    if let Some(blocked) = self.blocked(dependencies) {
                        (id, blocked)
                    } else {
                        let Some(Computation::Conditional { select, .. }) = &compiled.operation
                        else {
                            unreachable!("only conditionals select branches");
                        };
                        let recorded = self.retained.and_then(|pins| pins.branches.get(id));
                        let choice = match recorded {
                            Some(&arm) => Ok(arm),
                            None => {
                                if let Some(scoped) = self.scoped {
                                    (scoped.started)(id);
                                }
                                select(&self.values[selector])
                            }
                        };
                        match choice {
                            Ok(index) => {
                                stack.push(Work::Apply(id, Some(index)));
                                stack.push(Work::Demand(&compiled.argument_nodes[index + 1]));
                                continue;
                            }
                            Err(error) => (
                                id,
                                NodeRecord {
                                    error: Some(error.to_string()),
                                    actual_dependencies: dependencies.to_vec(),
                                    ..record(Outcome::Failed)
                                },
                            ),
                        }
                    }
                }
                Work::Apply(id, branch) => {
                    let nodes = &graph.compiled(id).argument_nodes;
                    let active;
                    let dependencies = if let Some(index) = branch {
                        active = [nodes[0].clone(), nodes[index + 1].clone()];
                        &active[..]
                    } else {
                        nodes
                    };
                    (
                        id,
                        self.compute(
                            id,
                            dependencies,
                            branch,
                            graph,
                            cache,
                            scenario.generation(id),
                        )?,
                    )
                }
            };
            if graph.compiled(id).operation.is_some() {
                record.invalidation_generation = Some(scenario.generation(id));
            }
            if record.provenance.is_none() {
                record.observations = record
                    .actual_dependencies
                    .iter()
                    .filter_map(|dependency| {
                        let origin = self.snapshot.records.get(dependency)?.provenance.as_ref()?;
                        Some(Observation {
                            node: dependency.clone(),
                            value_revision: origin.value_revision,
                            producer: origin.execution,
                        })
                    })
                    .collect();
            }
            self.snapshot.records.insert(id.clone(), record);
        }
        Ok(())
    }

    fn provenance(
        &self,
        value_revision: Uuid,
        dependencies: Vec<DependencyRevision>,
    ) -> Provenance {
        Provenance {
            execution: self.snapshot.id,
            graph: self.snapshot.graph.revision.clone(),
            graph_revision_id: self.snapshot.graph_revision_id,
            structure: self.snapshot.structure,
            scenario: self.snapshot.scenario,
            value_revision,
            dependency_producers: dependencies
                .iter()
                .map(|dependency| {
                    self.snapshot.records[&dependency.node]
                        .provenance
                        .as_ref()
                        .expect("ready dependency has provenance")
                        .execution
                })
                .collect(),
            dependencies,
        }
    }

    fn param(&mut self, id: &NodeId, param: &ParamValue) -> NodeRecord {
        self.values.insert(id.clone(), param.value.clone());
        NodeRecord {
            provenance: Some(self.provenance(param.revision, Vec::new())),
            source_history: param.history.clone(),
            ..record(Outcome::Param)
        }
    }

    fn blocked(&self, dependencies: &[NodeId]) -> Option<NodeRecord> {
        let mut blocked_by = BTreeSet::new();
        for dependency in dependencies {
            let record = &self.snapshot.records[dependency];
            match record.outcome {
                Outcome::Failed | Outcome::MissingParam => {
                    blocked_by.insert(dependency.clone());
                }
                Outcome::Blocked => blocked_by.extend(record.blocked_by.iter().cloned()),
                _ => {}
            }
        }
        (!blocked_by.is_empty()).then(|| NodeRecord {
            blocked_by: blocked_by.into_iter().collect(),
            actual_dependencies: dependencies.to_vec(),
            ..record(Outcome::Blocked)
        })
    }

    fn compute(
        &mut self,
        id: &NodeId,
        dependencies: &[NodeId],
        selected_branch: Option<usize>,
        graph: &Graph,
        cache: Option<&Cache>,
        generation: InvalidationGeneration,
    ) -> std::result::Result<NodeRecord, Interrupted> {
        if let Some(mut blocked) = self.blocked(dependencies) {
            blocked.selected_branch = selected_branch;
            return Ok(blocked);
        }

        let dependencies_at: Vec<_> = dependencies
            .iter()
            .map(|dependency| DependencyRevision {
                node: dependency.clone(),
                value_revision: self.snapshot.records[dependency]
                    .provenance
                    .as_ref()
                    .unwrap()
                    .value_revision,
            })
            .collect();

        let key = CacheKey::new(
            graph,
            id,
            &self.context,
            generation,
            selected_branch,
            dependencies_at,
        );
        if let Some(cached) = self
            .retained
            .and_then(|retained| retained.cache.get(&key))
            .or_else(|| cache.and_then(|cache| cache.get(&key)))
        {
            return Ok(self.reused(id, key, cached, dependencies, selected_branch));
        }

        let claim = match self.scoped {
            Some(scoped) => {
                match scoped.claim(self.snapshot.lineage.expect("attached scope"), &key) {
                    WorkClaim::Reuse(cached) => {
                        return Ok(self.reused(id, key, &cached, dependencies, selected_branch));
                    }
                    WorkClaim::Failed(error) => {
                        return Ok(self.failed(
                            id,
                            error,
                            dependencies,
                            selected_branch,
                            Duration::ZERO,
                        ));
                    }
                    WorkClaim::Pending(pending) => return Err(Interrupted::Pending(pending)),
                    WorkClaim::Execute(claim) => Some(claim),
                }
            }
            None => None,
        };
        let args: Vec<_> = dependencies
            .iter()
            .map(|dependency| &self.values[dependency])
            .collect();
        if let Some(scoped) = self.scoped {
            (scoped.started)(id);
        }
        let instant = Instant::now();
        let result = match graph.compiled(id).operation.as_ref().unwrap() {
            Computation::Apply(operation) => operation(&args),
            Computation::Conditional { .. } => Ok(ComputedValue {
                value: args[1].clone(),
                diagnostics: Vec::new(),
            }),
        };
        let duration = instant.elapsed();
        Ok(match result {
            Ok(ComputedValue { value, diagnostics }) => {
                let estimated_bytes = graph.estimated_value_bytes(&value);
                self.request.record(&value, estimated_bytes);
                let provenance = self.provenance(occurrence(), key.dependencies.clone());
                self.values.insert(id.clone(), value.clone());
                let cached = Cached {
                    value,
                    estimated_bytes,
                    provenance: provenance.clone(),
                    diagnostics: diagnostics.clone(),
                };
                if let Some(evidence) = &mut self.reuse_evidence {
                    evidence.insert(key.clone(), cached.clone());
                }
                if let Some(claim) = claim {
                    claim.publish(Ok(cached));
                } else {
                    self.computed.insert(key, cached);
                }
                NodeRecord {
                    duration,
                    provenance: Some(provenance),
                    actual_dependencies: dependencies.to_vec(),
                    selected_branch,
                    diagnostics,
                    ..record(Outcome::Evaluated)
                }
            }
            Err(error) => {
                if let Some(claim) = claim {
                    claim.publish(Err(error.clone()));
                }
                self.failed(id, error, dependencies, selected_branch, duration)
            }
        })
    }

    fn reused(
        &mut self,
        id: &NodeId,
        key: CacheKey,
        cached: &Cached,
        dependencies: &[NodeId],
        selected_branch: Option<usize>,
    ) -> NodeRecord {
        if let Some(evidence) = &mut self.reuse_evidence {
            evidence.insert(key, cached.clone());
        }
        self.values.insert(id.clone(), cached.value.clone());
        NodeRecord {
            provenance: Some(cached.provenance.clone()),
            actual_dependencies: dependencies.to_vec(),
            selected_branch,
            diagnostics: cached.diagnostics.clone(),
            ..record(Outcome::Reused)
        }
    }

    fn failed(
        &mut self,
        id: &NodeId,
        error: OperationFailure,
        dependencies: &[NodeId],
        selected_branch: Option<usize>,
        duration: Duration,
    ) -> NodeRecord {
        if let Some(diagnostic) = error.diagnostic {
            self.request.record(
                &diagnostic,
                self.request.graph.estimated_value_bytes(&diagnostic),
            );
            self.errors.insert(id.clone(), diagnostic);
        }
        NodeRecord {
            duration,
            error: Some(error.message),
            error_type: error.rust_type.map(str::to_owned),
            error_sources: error.sources,
            actual_dependencies: dependencies.to_vec(),
            selected_branch,
            ..record(Outcome::Failed)
        }
    }
}

fn record(outcome: Outcome) -> NodeRecord {
    NodeRecord {
        outcome,
        invalidation_generation: None,
        provenance: None,
        duration: Duration::ZERO,
        error: None,
        error_type: None,
        error_sources: Vec::new(),
        error_details: None,
        error_encoding_error: None,
        source_history: Arc::default(),
        blocked_by: Vec::new(),
        actual_dependencies: Vec::new(),
        observations: Vec::new(),
        selected_branch: None,
        diagnostics: Vec::new(),
        value: None,
        value_fingerprint: None,
        encoding_error: None,
    }
}
