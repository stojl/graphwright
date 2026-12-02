use super::{Scenario, scenario::InputValue};
use crate::{
    Graph, ModuleId, Node, NodeId, Result, Value,
    audit::{self, Report},
    graph::{Description, GraphRevision},
    query, state,
    value::{Erased, downcast},
};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub enum RunRequest {
    All,
    /// Run nodes marked as outputs and their ancestors.
    Outputs,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Input,
    Evaluated,
    Reused,
    Failed,
    Blocked,
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyRevision {
    pub node: NodeId,
    pub value_revision: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub execution: Uuid,
    pub graph: GraphRevision,
    pub structure: Option<Uuid>,
    pub scenario: Uuid,
    pub value_revision: Uuid,
    pub dependencies: Vec<DependencyRevision>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeRecord {
    pub outcome: Outcome,
    pub provenance: Option<Provenance>,
    pub duration: Duration,
    pub error: Option<String>,
    pub error_type: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::persistence::optional_json"
    )]
    pub error_details: Option<Json>,
    pub blocked_by: Vec<NodeId>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::persistence::optional_json"
    )]
    pub value: Option<Json>,
    pub encoding_error: Option<String>,
}

/// A serializable record of a run, including skipped and private nodes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: Uuid,
    pub graph: Arc<Description>,
    pub structure: Option<Uuid>,
    pub scenario: Uuid,
    pub started_at: SystemTime,
    pub duration: Duration,
    pub engine_version: String,
    /// Whether a live run published when it completed. Standalone runs have no publication.
    pub published: Option<bool>,
    pub settings: ExecutionSettings,
    pub records: BTreeMap<NodeId, NodeRecord>,
}

impl Snapshot {
    pub fn has_failures(&self) -> bool {
        self.records
            .values()
            .any(|record| matches!(record.outcome, Outcome::Failed | Outcome::Blocked))
    }

    pub fn count(&self, outcome: Outcome) -> usize {
        self.records
            .values()
            .filter(|record| record.outcome == outcome)
            .count()
    }

    pub fn compare(&self, candidate: &Self) -> Result<Report> {
        audit::compare(self, candidate, None, |_, _, _| None)
    }

    pub fn compare_module(&self, candidate: &Self, module: &ModuleId) -> Result<Report> {
        audit::compare(self, candidate, Some(module), |_, _, _| None)
    }

    /// Compare saved results using codecs and comparators from a compatible graph.
    pub fn compare_using(
        &self,
        candidate: &Self,
        graph: &Graph,
        module: Option<&ModuleId>,
    ) -> Result<Report> {
        audit::compare(self, candidate, module, |id, policy, opaque| {
            if opaque
                || graph.description().nodes.get(id)?.schema
                    != candidate.graph.nodes.get(id)?.schema
            {
                return None;
            }
            let codec = graph.compiled(id).codec.as_ref()?;
            let a = self.records.get(id)?.value.as_ref()?;
            let b = candidate.records.get(id)?.value.as_ref()?;
            Some((|| {
                (codec.compare)(&codec.decode(a)?, &codec.decode(b)?, policy)
            })())
        })
    }
}

#[derive(Clone)]
pub(crate) struct Cached {
    pub value: Erased,
    provenance: Provenance,
    context: blake3::Hash,
}

pub(crate) type Cache = BTreeMap<NodeId, Cached>;

/// Values and audit records from one immutable graph/scenario pair.
#[derive(Clone)]
pub struct Execution {
    graph: Graph,
    snapshot: Arc<Snapshot>,
    values: Arc<BTreeMap<NodeId, Erased>>,
    errors: Arc<BTreeMap<NodeId, Erased>>,
}

impl Execution {
    pub fn graph(&self) -> &Graph {
        &self.graph
    }
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }
    pub(crate) fn snapshot_arc(&self) -> Arc<Snapshot> {
        self.snapshot.clone()
    }
    pub(super) fn set_publication(&mut self, published: bool) {
        Arc::make_mut(&mut self.snapshot).published = Some(published);
    }

    pub fn get<T: Value>(&self, node: impl Into<Node<T>>) -> Result<&T> {
        let id = self.graph.node_id(node)?;
        let value = self.values.get(id).ok_or_else(|| {
            let path = &self.graph.description().nodes[id].path;
            let record = &self.snapshot.records[id];
            match &record.error {
                Some(error) => query(format!("{path}: {error}")),
                None => query(format!("{path} has no result ({:?})", record.outcome)),
            }
        })?;
        downcast(value)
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
        self.compare_inner(candidate, None)
    }

    pub fn compare_module(&self, candidate: &Self, module: &ModuleId) -> Result<Report> {
        self.compare_inner(candidate, Some(module))
    }

    fn compare_inner(&self, candidate: &Self, module: Option<&ModuleId>) -> Result<Report> {
        audit::compare(
            &self.snapshot,
            &candidate.snapshot,
            module,
            |id, policy, opaque| {
                let (a, b) = (self.values.get(id)?, candidate.values.get(id)?);
                if opaque {
                    return Arc::ptr_eq(a, b).then_some(Ok(crate::value::ValueComparison::Equal));
                }
                if self.graph.compiled(id).type_id == candidate.graph.compiled(id).type_id {
                    let codec = candidate.graph.compiled(id).codec.as_ref()?;
                    Some((codec.compare)(a, b, policy))
                } else {
                    None
                }
            },
        )
    }
}

pub(crate) struct Prepared {
    graph: Graph,
    scenario: Scenario,
    required: BTreeSet<NodeId>,
    settings: ExecutionSettings,
    context: blake3::Hash,
    pub(super) structure: Option<Uuid>,
    cache: Option<Arc<Cache>>,
}

impl Prepared {
    pub fn new(
        graph: Graph,
        scenario: Scenario,
        request: RunRequest,
        settings: ExecutionSettings,
        cache: Option<Arc<Cache>>,
    ) -> Result<Self> {
        let desc = graph.description();
        let required = match request {
            RunRequest::All => desc.nodes.keys().cloned().collect(),
            RunRequest::Outputs => graph.required(
                desc.nodes
                    .iter()
                    .filter(|(_, node)| node.output)
                    .map(|(id, _)| id.clone()),
            )?,
            RunRequest::Nodes(nodes) => graph.required(nodes)?,
        };
        let missing: Vec<_> = required
            .iter()
            .filter(|id| desc.nodes[*id].input.is_some() && !scenario.values().contains_key(*id))
            .map(|id| desc.nodes[id].path.as_str())
            .collect();
        if !missing.is_empty() {
            return Err(state(format!(
                "missing required input {}",
                missing.join(", ")
            )));
        }
        let context = blake3::hash(&serde_json::to_vec(&settings)?);
        Ok(Self {
            graph,
            scenario,
            required,
            settings,
            context,
            structure: None,
            cache,
        })
    }

    pub fn execute(self) -> (Execution, Cache) {
        let instant = Instant::now();
        let mut run = Run {
            snapshot: Snapshot {
                id: Uuid::new_v4(),
                graph: self.graph.description_arc(),
                structure: self.structure,
                scenario: self.scenario.revision(),
                started_at: SystemTime::now(),
                duration: Duration::ZERO,
                engine_version: env!("CARGO_PKG_VERSION").into(),
                published: None,
                settings: self.settings,
                records: BTreeMap::new(),
            },
            values: BTreeMap::new(),
            errors: BTreeMap::new(),
            computed: BTreeMap::new(),
            context: self.context,
        };

        for id in self.graph.order() {
            let record = if !self.required.contains(id) {
                record(Outcome::Skipped)
            } else if let Some(input) = self.scenario.values().get(id) {
                run.input(id, input)
            } else {
                let dependencies = &self.graph.description().nodes[id].dependencies;
                run.compute(id, dependencies, &self.graph, self.cache.as_deref())
            };
            let mut record = record;
            if let Some(value) = run.values.get(id)
                && let Some(codec) = &self.graph.compiled(id).codec
            {
                match codec.encode(value) {
                    Ok(value) => record.value = Some(value),
                    Err(error) => record.encoding_error = Some(error.to_string()),
                }
            }
            run.snapshot.records.insert(id.clone(), record);
        }
        run.snapshot.duration = instant.elapsed();
        let execution = Execution {
            graph: self.graph,
            snapshot: Arc::new(run.snapshot),
            values: Arc::new(run.values),
            errors: Arc::new(run.errors),
        };
        (execution, run.computed)
    }
}

struct Run {
    snapshot: Snapshot,
    values: BTreeMap<NodeId, Erased>,
    errors: BTreeMap<NodeId, Erased>,
    computed: Cache,
    context: blake3::Hash,
}

impl Run {
    fn provenance(
        &self,
        value_revision: Uuid,
        dependencies: Vec<DependencyRevision>,
    ) -> Provenance {
        Provenance {
            execution: self.snapshot.id,
            graph: self.snapshot.graph.revision.clone(),
            structure: self.snapshot.structure,
            scenario: self.snapshot.scenario,
            value_revision,
            dependencies,
        }
    }

    fn input(&mut self, id: &NodeId, input: &InputValue) -> NodeRecord {
        self.values.insert(id.clone(), input.value.clone());
        NodeRecord {
            provenance: Some(self.provenance(input.revision, Vec::new())),
            ..record(Outcome::Input)
        }
    }

    fn compute(
        &mut self,
        id: &NodeId,
        dependencies: &[NodeId],
        graph: &Graph,
        cache: Option<&Cache>,
    ) -> NodeRecord {
        let blocked_by: BTreeSet<_> = dependencies
            .iter()
            .filter(|id| !self.values.contains_key(*id))
            .cloned()
            .collect();
        if !blocked_by.is_empty() {
            return NodeRecord {
                blocked_by: blocked_by.into_iter().collect(),
                ..record(Outcome::Blocked)
            };
        }

        let dependencies_at = dependencies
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

        if let Some(cached) = cache.and_then(|cache| cache.get(id))
            && cached.context == self.context
            && cached.provenance.dependencies == dependencies_at
        {
            self.values.insert(id.clone(), cached.value.clone());
            return NodeRecord {
                provenance: Some(cached.provenance.clone()),
                ..record(Outcome::Reused)
            };
        }

        let args: Vec<_> = dependencies
            .iter()
            .map(|dependency| &self.values[dependency])
            .collect();
        let operation = graph.compiled(id).operation.as_ref().unwrap();
        let instant = Instant::now();
        let result = operation(&args);
        let duration = instant.elapsed();
        match result {
            Ok(value) => {
                let provenance = self.provenance(Uuid::new_v4(), dependencies_at);
                self.values.insert(id.clone(), value.clone());
                self.computed.insert(
                    id.clone(),
                    Cached {
                        value,
                        provenance: provenance.clone(),
                        context: self.context,
                    },
                );
                NodeRecord {
                    duration,
                    provenance: Some(provenance),
                    ..record(Outcome::Evaluated)
                }
            }
            Err(error) => {
                let mut details = None;
                if let Some(diagnostic) = error.diagnostic {
                    if let Some(codec) = graph.codec(diagnostic.as_ref().type_id()) {
                        details = codec.encode(&diagnostic).ok();
                    }
                    self.errors.insert(id.clone(), diagnostic);
                }
                NodeRecord {
                    duration,
                    error: Some(error.message),
                    error_type: error.rust_type.map(str::to_owned),
                    error_details: details,
                    provenance: Some(self.provenance(Uuid::new_v4(), dependencies_at)),
                    ..record(Outcome::Failed)
                }
            }
        }
    }
}

fn record(outcome: Outcome) -> NodeRecord {
    NodeRecord {
        outcome,
        provenance: None,
        duration: Duration::ZERO,
        error: None,
        error_type: None,
        error_details: None,
        blocked_by: Vec::new(),
        value: None,
        encoding_error: None,
    }
}

impl Graph {
    pub fn scenario(&self) -> Scenario {
        Scenario::new(self.clone())
    }

    pub fn restore_scenario(&self, scenario: Scenario) -> Result<Scenario> {
        scenario.attach(self)
    }

    pub fn run<T: Value>(
        &self,
        scenario: &Scenario,
        target: impl Into<Node<T>>,
    ) -> Result<Execution> {
        self.execute(
            scenario,
            RunRequest::node(self, target)?,
            ExecutionSettings::default(),
        )
    }

    pub fn run_all(&self, scenario: &Scenario) -> Result<Execution> {
        self.execute(scenario, RunRequest::All, ExecutionSettings::default())
    }

    pub fn execute(
        &self,
        scenario: &Scenario,
        request: RunRequest,
        settings: ExecutionSettings,
    ) -> Result<Execution> {
        let scenario = scenario.clone().attach(self)?;
        Ok(
            Prepared::new(self.clone(), scenario, request, settings, None)?
                .execute()
                .0,
        )
    }
}
