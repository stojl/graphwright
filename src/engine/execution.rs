use super::{
    ExecutionId, IdentityMigration, InvalidationGeneration, ModelLineageId, ModuleUpgrade,
    ScenarioId, SourceKind, SourceOrigin,
    cache::Partition,
    reuse::Pinned,
    run::{Detail, Keyed, Run, Visit},
    scenario::{ParamMigrationHistory, ParamState},
    scope::{Interrupted, ScopedRun},
};
use crate::{
    Graph, Node, NodeId, PublishedValue, Result, Value,
    audit::{self, Comparators, Comparison, Report, RunComparison, ValueComparison},
    graph::{Description, Diagnostic, GraphRevision, GraphRevisionId},
    query,
    value::{Erased, downcast},
};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    num::NonZeroUsize,
    sync::{Arc, OnceLock},
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(crate) enum RunRequest {
    All,
    Nodes(Vec<NodeId>),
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
    /// Set when a cutoff kept the version of an earlier, equal value. Names the
    /// execution that first produced that version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unchanged_from: Option<Uuid>,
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
    /// Portable presentation for a retained, explicitly published result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<Arc<PublishedValue>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication_error: Option<String>,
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
    pub scenario: Uuid,
    pub started_at: SystemTime,
    pub duration: Duration,
    pub engine_version: String,
    /// Present on runs tied to a specific saved model revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_model: Option<super::SavedRun>,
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
                    .chain(record.unchanged_from)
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
            record.published = None;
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

    /// Compare saved results exactly. Domain types are equal when their
    /// encodings are.
    pub fn compare(&self, candidate: &Self) -> Result<Report> {
        self.compare_with(candidate, Comparison::default())
    }

    pub fn compare_with(&self, candidate: &Self, options: Comparison<'_>) -> Result<Report> {
        let policy = RunComparison {
            comparators: options.comparators,
            float_tolerance: None,
        };
        audit::compare(self, candidate, options, |old, new| {
            self.compare_value(candidate, old, new, policy)
        })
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
            |old, new| self.compare_value(candidate, old, new, policy),
        )
    }

    fn compare_value(
        &self,
        candidate: &Self,
        old: &NodeId,
        new: &NodeId,
        policy: RunComparison<'_>,
    ) -> Result<Option<ValueComparison>> {
        let Some((before, after)) = self
            .verified_value(old)?
            .zip(candidate.verified_value(new)?)
        else {
            return Ok(None);
        };
        let schema = candidate.graph.nodes[new].schema.as_deref();
        policy.compare(schema, before, after).map(Some)
    }
}

impl RunComparison<'_> {
    /// Compare two saved values of one schema.
    pub(super) fn compare(
        self,
        schema: Option<&str>,
        before: &Json,
        after: &Json,
    ) -> Result<ValueComparison> {
        let comparison =
            schema.and_then(|schema| Comparators::for_schema(self.comparators, schema));
        let raw = || serde_json::json!({ "baseline": before, "candidate": after });
        let Some((codec, compare)) = comparison else {
            return Ok(ValueComparison::of_encoded(before, after));
        };
        let before = codec.decode(before)?;
        let after = codec.decode(after)?;
        let result = compare(&before, &after)?;
        if let Some(tolerance) = self.float_tolerance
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
                return Ok(ValueComparison::WithinTolerance(raw()));
            }
        }
        Ok(result)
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

/// Values and audit records from one immutable graph/scenario pair.
#[derive(Clone)]
pub struct Execution(Arc<Completed>);

type ProjectionCache = BTreeMap<u32, OnceLock<Result<Arc<PublishedValue>, String>>>;

struct Completed {
    published: OnceLock<ProjectionCache>,
    graph: Graph,
    /// The run's own fields. Node records are derived on first inspection.
    header: Snapshot,
    /// Outcomes of the demanded nodes, sorted by node index.
    visits: Vec<Visit>,
    values: BTreeMap<u32, Erased>,
    migrations: Arc<ParamMigrationHistory>,
    /// Sorted by node index.
    reuse_evidence: Vec<(u32, Keyed)>,
    /// Records of the demanded nodes only.
    demanded: OnceLock<Snapshot>,
    evidence: OnceLock<Snapshot>,
    archive: OnceLock<Snapshot>,
}

impl Execution {
    pub fn id(&self) -> ExecutionId {
        ExecutionId(self.0.header.id)
    }

    pub fn scenario_id(&self) -> ScenarioId {
        ScenarioId(self.0.header.scenario)
    }

    pub fn graph(&self) -> &Graph {
        &self.0.graph
    }

    /// The run's identity and settings, without node records.
    pub(super) fn header(&self) -> &Snapshot {
        &self.0.header
    }

    pub(super) fn visit(&self, index: u32) -> Option<&Visit> {
        let visits = &self.0.visits;
        let position = visits.binary_search_by_key(&index, |visit| visit.index);
        position.ok().map(|position| &visits[position])
    }

    pub(super) fn realization(&self, index: u32) -> Option<&Keyed> {
        let evidence = &self.0.reuse_evidence;
        let position = evidence.binary_search_by_key(&index, |(index, _)| *index);
        position.ok().map(|position| &evidence[position].1)
    }

    /// Recorded outcomes and provenance, without encoding retained contents.
    pub fn evidence(&self) -> &Snapshot {
        if self.0.visits.len() == self.graph().order().len() {
            return self.demanded();
        }
        // Runs of single targets keep only the nodes they visited until an
        // inspection needs the full graph, including skipped nodes.
        self.0.evidence.get_or_init(|| self.full_snapshot())
    }

    fn demanded(&self) -> &Snapshot {
        self.0.demanded.get_or_init(|| self.demanded_snapshot())
    }

    fn demanded_snapshot(&self) -> Snapshot {
        let mut snapshot = self.0.header.clone();
        snapshot.records = self
            .0
            .visits
            .iter()
            .map(|visit| {
                let id = self.graph().id_at(visit.index);
                (id.clone(), self.describe(visit))
            })
            .collect();
        snapshot.unavailable_producers = snapshot.external_producer_ids();
        snapshot
    }

    fn full_snapshot(&self) -> Snapshot {
        let mut snapshot = match self.0.demanded.get() {
            Some(demanded) => demanded.clone(),
            None => self.demanded_snapshot(),
        };
        if snapshot.records.len() < self.graph().order().len() {
            for id in self.graph().order() {
                snapshot
                    .records
                    .entry(id.clone())
                    .or_insert_with(|| record(Outcome::Skipped));
            }
        }
        snapshot
    }

    fn describe(&self, visit: &Visit) -> NodeRecord {
        let graph = self.graph();
        let id = graph.id_at(visit.index);
        let own = |version| Provenance {
            execution: self.0.header.id,
            graph: self.0.header.graph.revision.clone(),
            graph_revision_id: self.0.header.graph_revision_id,
            scenario: self.0.header.scenario,
            value_revision: version,
            dependencies: Vec::new(),
            dependency_producers: Vec::new(),
        };
        let mut record = NodeRecord {
            duration: visit.duration,
            invalidation_generation: visit.generation,
            selected_branch: visit.branch.map(|arm| arm as usize),
            ..record(visit.outcome)
        };
        if graph.node_at(visit.index).operation.is_some() {
            record.actual_dependencies = graph
                .node_at(visit.index)
                .operands(visit.branch)
                .map(|index| graph.id_at(index).clone())
                .collect();
        }
        match &visit.detail {
            Detail::Computed(origin) => {
                record.provenance = Some(origin.provenance.clone());
                record.unchanged_from = origin.unchanged_from;
                record.diagnostics = origin.diagnostics.clone();
            }
            Detail::Param(history) => {
                record.provenance = visit.version.map(own);
                record.source_history = history.clone();
            }
            Detail::None => {
                record.provenance = visit.version.map(own);
                if visit.outcome == Outcome::Constant {
                    record.source_history = Arc::from([SourceOrigin {
                        node: id.clone(),
                        scenario: None,
                        value_revision: visit.version,
                        kind: SourceKind::Constant(graph.revision_id()),
                    }]);
                }
            }
            Detail::Failed(error) => {
                record.error = Some(error.message.clone());
                record.error_type = error.rust_type.map(str::to_owned);
                record.error_sources = error.sources.clone();
            }
            Detail::Blocked(causes) => {
                record.blocked_by = causes
                    .iter()
                    .map(|&index| graph.id_at(index).clone())
                    .collect();
                record.blocked_by.sort_unstable();
            }
        }
        if record.provenance.is_none() && graph.node_at(visit.index).operation.is_some() {
            record.observations = graph
                .node_at(visit.index)
                .operands(visit.branch)
                .filter_map(|index| {
                    let visit = self.visit(index)?;
                    Some(Observation {
                        node: graph.id_at(index).clone(),
                        value_revision: visit.version?,
                        producer: visit.producer(self.0.header.id),
                    })
                })
                .collect();
        }
        if let Some(history) = self.0.migrations.get(id) {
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
        record
    }

    /// Read a retained published value without running the graph or encoding
    /// the domain value. Repeated reads and archive export share the projection.
    pub fn published_value(&self, id: &NodeId) -> Result<&PublishedValue> {
        self.publication(id).map(AsRef::as_ref)
    }

    fn publication(&self, id: &NodeId) -> Result<&Arc<PublishedValue>> {
        let publisher = self.graph().publisher(id)?;
        let index = self.graph().index(id).expect("published node");
        let value = self
            .0
            .values
            .get(&index)
            .ok_or_else(|| crate::Error::ResultUnavailable {
                path: self.path(index).into(),
                state: self.result_state(index),
            })?;
        let cache = self.0.published.get_or_init(|| {
            self.0
                .values
                .keys()
                .filter(|&&i| {
                    self.graph().description().nodes[self.graph().id_at(i)]
                        .published_shape
                        .is_some()
                })
                .map(|&i| (i, OnceLock::new()))
                .collect()
        });
        cache[&index]
            .get_or_init(|| {
                (publisher.read)(value)
                    .map(Arc::new)
                    .map_err(|e| e.to_string())
            })
            .as_ref()
            .map_err(|message| query(message.clone()))
    }

    /// Materialize a portable snapshot from pinned values and errors. The result
    /// is shared by clones of this execution. Export never demands a node.
    pub fn archive(&self) -> &Snapshot {
        self.0.archive.get_or_init(|| {
            let mut snapshot = match self.0.evidence.get() {
                Some(evidence) => evidence.clone(),
                None => self.full_snapshot(),
            };
            for (&index, value) in &self.0.values {
                let id = self.graph().id_at(index);
                let record = snapshot
                    .records
                    .get_mut(id)
                    .expect("retained value has record");
                if snapshot.graph.nodes[id].published_shape.is_some() {
                    match self.publication(id) {
                        Ok(value) => record.published = Some(value.clone()),
                        Err(error) => record.publication_error = Some(error.to_string()),
                    }
                }
                let Some(codec) = &self.graph().node_at(index).codec else {
                    continue;
                };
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
            snapshot
        })
    }

    /// The typed errors of failed operations.
    fn errors(&self) -> impl Iterator<Item = (&NodeId, &Erased)> {
        self.0.visits.iter().filter_map(|visit| {
            let Detail::Failed(error) = &visit.detail else {
                return None;
            };
            Some((self.graph().id_at(visit.index), error.diagnostic.as_ref()?))
        })
    }

    fn encode_errors(&self, snapshot: &mut Snapshot) {
        for (id, error) in self.errors() {
            let record = snapshot
                .records
                .get_mut(id)
                .expect("retained error has record");
            if let Some(codec) = self.graph().codec(error.as_ref().type_id()) {
                match codec.encode(error) {
                    Ok(details) => record.error_details = Some(details),
                    Err(error) => record.error_encoding_error = Some(error.to_string()),
                }
            } else {
                record.error_encoding_error = Some("the error's type has no schema".into());
            }
        }
    }

    pub fn record<T: Value>(&self, node: impl Into<Node<T>>) -> Result<&NodeRecord> {
        Ok(self.record_by_id(self.graph().node_id(node)?))
    }

    /// The original outcome and provenance of a dynamically selected result.
    pub fn published_record(&self, id: &NodeId) -> Result<&NodeRecord> {
        self.graph().publisher(id)?;
        Ok(self.record_by_id(id))
    }

    fn record_by_id(&self, id: &NodeId) -> &NodeRecord {
        let snapshot = self.0.evidence.get().unwrap_or_else(|| self.demanded());
        static SKIPPED: OnceLock<NodeRecord> = OnceLock::new();
        snapshot
            .records
            .get(id)
            .unwrap_or_else(|| SKIPPED.get_or_init(|| record(Outcome::Skipped)))
    }

    pub fn outcome<T: Value>(&self, node: impl Into<Node<T>>) -> Result<ResultState> {
        Ok(self.result_state(self.index(node)?))
    }

    fn index<T: Value>(&self, node: impl Into<Node<T>>) -> Result<u32> {
        self.graph().node_index(node)
    }

    fn result_state(&self, index: u32) -> ResultState {
        match self.visit(index).map(|visit| visit.outcome) {
            None | Some(Outcome::Skipped) => ResultState::NotRequested,
            Some(Outcome::MissingParam) => ResultState::MissingParam,
            Some(Outcome::Failed) => ResultState::Failed,
            Some(Outcome::Blocked) => ResultState::Blocked,
            _ if self.0.values.contains_key(&index) => ResultState::Ready,
            _ => ResultState::Unavailable,
        }
    }

    pub fn is_for<M: super::ModelDefinition>(&self, scenario: &super::Scenario<M>) -> bool {
        self.scenario_id() == scenario.id()
            && self.0.header.graph_revision_id == scenario.graph().revision_id()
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

    fn path(&self, index: u32) -> &str {
        &self.graph().description().nodes[self.graph().id_at(index)].path
    }

    fn retained_value<T: Value>(&self, node: impl Into<Node<T>>) -> Result<&Erased> {
        let index = self.index(node)?;
        self.0
            .values
            .get(&index)
            .ok_or_else(|| crate::Error::ResultUnavailable {
                path: self.path(index).into(),
                state: self.result_state(index),
            })
    }

    pub(super) fn set_saved_model(&mut self, model: super::SavedRun) {
        Arc::get_mut(&mut self.0)
            .filter(|run| run.demanded.get().is_none() && run.evidence.get().is_none())
            .expect("record the saved model before sharing the execution")
            .header
            .saved_model = Some(model);
    }

    /// Return the original domain error for a failed fallible node.
    pub fn error<E: Value, T: Value>(&self, node: impl Into<Node<T>>) -> Result<&E> {
        let index = self.index(node)?;
        let error = match self.visit(index).map(|visit| &visit.detail) {
            Some(Detail::Failed(error)) => error.diagnostic.as_ref(),
            _ => None,
        };
        downcast(
            error.ok_or_else(|| {
                query(format!("{} has no typed execution error", self.path(index)))
            })?,
        )
    }

    pub fn compare(&self, candidate: &Self) -> Result<Report> {
        self.compare_with(candidate, Comparison::default())
    }

    pub fn compare_with(&self, candidate: &Self, options: Comparison<'_>) -> Result<Report> {
        let baseline = self.comparison_evidence();
        let next = candidate.comparison_evidence();
        audit::compare(&baseline, &next, options, |id, _| {
            let nodes = [self, candidate].map(|run| run.graph().compiled(id));
            let values = self.value_of(id).zip(candidate.value_of(id));
            let compare = Comparators::for_type(options.comparators, nodes[1].type_id);
            if nodes[0].type_id == nodes[1].type_id
                && let Some(compare) = compare
                && let Some((a, b)) = values
            {
                return compare(a, b).map(Some);
            }
            let [Some(before_codec), Some(codec)] = nodes.map(|node| node.codec.as_ref()) else {
                return Ok(None);
            };
            let Some((before, after)) = values else {
                return Ok(None);
            };
            if before_codec.schema != codec.schema {
                return Ok(None);
            }
            let (Ok(before), Ok(after)) = (before_codec.encode(before), codec.encode(after)) else {
                return Ok(None);
            };
            match compare {
                Some(compare) => compare(&codec.decode(&before)?, &codec.decode(&after)?),
                None => Ok(ValueComparison::of_encoded(&before, &after)),
            }
            .map(Some)
        })
    }

    fn value_of(&self, id: &NodeId) -> Option<&Erased> {
        self.0.values.get(&self.graph().index(id)?)
    }

    fn comparison_evidence(&self) -> Cow<'_, Snapshot> {
        if let Some(archive) = self.0.archive.get() {
            return Cow::Borrowed(archive);
        }
        let mut snapshot = Cow::Borrowed(self.evidence());
        if self.errors().next().is_some() {
            self.encode_errors(snapshot.to_mut());
        }
        snapshot
    }
}

pub(crate) struct Prepared {
    graph: Graph,
    params: ParamState,
    cache: Option<Arc<Partition>>,
    targets: Vec<NodeId>,
    settings: ExecutionSettings,
    context: Arc<str>,
    pub(super) workers: NonZeroUsize,
    pub(super) retention: Retention,
    pub(super) migrations: Arc<[(u32, u32)]>,
    pub(super) module_migrations: Arc<[ModuleUpgrade]>,
    pub(super) identity_migrations: Arc<[IdentityMigration]>,
    pub(super) param_migration_history: Arc<ParamMigrationHistory>,
    pub(super) retained: Option<Arc<Pinned>>,
}

/// New results of an evaluation and when it started, for the cache.
pub(super) struct Computed {
    pub(super) results: Vec<Keyed>,
    pub(super) now: u64,
}

impl Prepared {
    pub fn new(
        graph: Graph,
        params: ParamState,
        request: RunRequest,
        settings: ExecutionSettings,
        cache: Option<Arc<Partition>>,
    ) -> Result<Self> {
        let targets = match request {
            RunRequest::All => graph.order().to_vec(),
            RunRequest::Nodes(nodes) => {
                if let Some(id) = nodes.iter().find(|id| graph.index(id).is_none()) {
                    return Err(query(format!("unknown node {id}")));
                }
                nodes
            }
        };
        let context = settings.cache_context()?;
        Ok(Self {
            graph,
            params,
            cache,
            targets,
            settings,
            context,
            workers: NonZeroUsize::MIN,
            retention: Retention::All,
            migrations: Arc::default(),
            module_migrations: Arc::default(),
            identity_migrations: Arc::default(),
            param_migration_history: Arc::default(),
            retained: None,
        })
    }

    pub fn execute(self) -> (Execution, Computed) {
        match self.run(None) {
            Ok(completed) => completed,
            Err(_) => unreachable!("an unscoped request has no shared work to wait for"),
        }
    }

    pub(super) fn run(
        self,
        scoped: Option<&ScopedRun<'_>>,
    ) -> std::result::Result<(Execution, Computed), Interrupted> {
        let started_at = SystemTime::now();
        let instant = Instant::now();
        let index = |id| self.graph.index(id).expect("checked node");
        let targets: Vec<_> = self.targets.iter().map(index).collect();
        let mut run = Run::new(
            &self.graph,
            &self.params,
            &self.context,
            self.cache.as_deref(),
        );
        run.retained = self.retained.as_deref();
        run.evidence = self.retained.as_ref().map(|_| Vec::new());
        run.scoped = scoped;
        run.demand(&targets, self.workers)?;
        let Run {
            id,
            now,
            mut visits,
            values,
            computed,
            evidence,
            ..
        } = run;

        let kept: Option<BTreeSet<u32>> = match &self.retention {
            Retention::All => None,
            Retention::Targets => Some(targets.into_iter().collect()),
            Retention::Selected(ids) => {
                Some(targets.into_iter().chain(ids.iter().map(index)).collect())
            }
            Retention::Evidence => Some(BTreeSet::new()),
        };
        let values = visits
            .iter()
            .map(|visit| visit.index)
            .zip(values)
            .filter(|(index, _)| kept.as_ref().is_none_or(|kept| kept.contains(index)))
            .filter_map(|(index, value)| Some((index, value?)))
            .collect();
        visits.sort_unstable_by_key(|visit| visit.index);
        let mut reuse_evidence = evidence.unwrap_or_default();
        reuse_evidence.sort_unstable_by_key(|(index, _)| *index);
        let header = Snapshot {
            format_version: SNAPSHOT_FORMAT,
            id,
            graph: self.graph.description_arc(),
            graph_revision_id: self.graph.revision_id(),
            lineage: Some(self.params.lineage()),
            scenario: self.params.revision(),
            started_at,
            duration: instant.elapsed(),
            engine_version: env!("CARGO_PKG_VERSION").into(),
            saved_model: None,
            settings: self.settings,
            requested: self.targets,
            unavailable_producers: BTreeSet::new(),
            migrations: self.migrations.to_vec(),
            module_migrations: self.module_migrations.to_vec(),
            identity_migrations: self.identity_migrations.to_vec(),
            records: BTreeMap::new(),
        };
        let execution = Execution(Arc::new(Completed {
            published: OnceLock::new(),
            graph: self.graph,
            header,
            visits,
            values,
            migrations: self.param_migration_history,
            reuse_evidence,
            demanded: OnceLock::new(),
            evidence: OnceLock::new(),
            archive: OnceLock::new(),
        }));
        Ok((
            execution,
            Computed {
                results: computed,
                now,
            },
        ))
    }
}

fn record(outcome: Outcome) -> NodeRecord {
    NodeRecord {
        outcome,
        invalidation_generation: None,
        provenance: None,
        unchanged_from: None,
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
        published: None,
        publication_error: None,
    }
}
