use super::{
    DependencyRevision, Execution, ExecutionId, ExecutionSettings, ModelDefinition, ModelLineageId,
    Provenance, Scenario, ScenarioId,
    execution::{Cache, CacheKey},
    scenario::ParamState,
};
use crate::{Graph, GraphRevisionId, Node, NodeId, Result, Value, graph::Computation, query};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

#[derive(Clone, Default)]
pub(super) struct Pinned {
    pub(super) cache: Cache,
    pub(super) branches: BTreeMap<NodeId, usize>,
}

/// Realizations pinned for one interactive scenario. Later demand uses these
/// occurrences even if the engine's ordinary cache has evicted them.
#[derive(Clone)]
pub struct RetainedCache {
    scenario: ScenarioId,
    graph: GraphRevisionId,
    lineage: ModelLineageId,
    pinned: Arc<Pinned>,
}

impl RetainedCache {
    pub fn new<M: ModelDefinition>(scenario: &Scenario<M>) -> Self {
        Self {
            scenario: scenario.id(),
            graph: scenario.graph().revision_id(),
            lineage: scenario.lineage(),
            pinned: Arc::default(),
        }
    }

    pub(super) fn for_scenario<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
    ) -> Result<Arc<Pinned>> {
        if self.scenario != scenario.id()
            || self.graph != scenario.graph().revision_id()
            || self.lineage != scenario.lineage()
        {
            return Err(query("retained cache belongs to another scenario"));
        }
        Ok(self.pinned.clone())
    }
}

/// Evidence that an existing value is current for a candidate. Its provenance
/// and payload remain those of the original execution.
#[derive(Debug)]
pub struct VerifiedResult<'execution, T> {
    pub scenario: ScenarioId,
    pub graph: GraphRevisionId,
    pub provenance: &'execution Provenance,
    pub value: &'execution T,
}

/// Validates only the actual dependency closures of observed results. It
/// invokes no operations, branch selectors, value comparisons or codecs.
pub struct ReuseVerifier<'scenario> {
    graph: &'scenario Graph,
    params: &'scenario ParamState,
    retained: RetainedCache,
    checked: HashMap<(ExecutionId, NodeId), bool>,
    context: Arc<str>,
}

impl<'scenario> ReuseVerifier<'scenario> {
    pub fn new<M: ModelDefinition>(candidate: &'scenario Scenario<M>) -> Self {
        Self::extend(candidate, &RetainedCache::new(candidate))
            .expect("an empty cache belongs to its candidate")
    }

    pub fn extend<M: ModelDefinition>(
        candidate: &'scenario Scenario<M>,
        retained: &RetainedCache,
    ) -> Result<Self> {
        retained.for_scenario(candidate)?;
        Ok(Self {
            graph: candidate.graph(),
            params: &candidate.params,
            retained: retained.clone(),
            checked: HashMap::new(),
            context: ExecutionSettings::default().cache_context()?,
        })
    }

    /// Validate a typed handle from the execution's original graph. A missing
    /// intermediate realization or conflicting pin leaves the result unresolved.
    pub fn verify<'execution, T: Value>(
        &mut self,
        execution: &'execution Execution,
        node: Node<T>,
    ) -> Result<Option<VerifiedResult<'execution, T>>> {
        let id = execution.graph().node_id(node)?;
        let Ok(value) = execution.get(node) else {
            return Ok(None);
        };
        if execution.observed.lineage != Some(self.retained.lineage)
            || !execution.observed.settings.context.is_empty()
            || !self.check(execution, id)
        {
            return Ok(None);
        }
        Ok(Some(VerifiedResult {
            scenario: self.retained.scenario,
            graph: self.retained.graph,
            provenance: execution
                .record(node)?
                .provenance
                .as_ref()
                .expect("verified origin"),
            value,
        }))
    }

    pub fn finish(self) -> RetainedCache {
        self.retained
    }

    fn check(&mut self, execution: &Execution, target: &NodeId) -> bool {
        let records = &execution.observed.records;
        let run = execution.id();
        let same_graph = self.graph.revision_id() == execution.graph().revision_id();
        let mut pending = vec![(target, false)];
        while let Some((id, expanded)) = pending.pop() {
            let key = (run, id.clone());
            if self.checked.contains_key(&key) {
                continue;
            }
            if (!same_graph && !self.graph.compatible_node(execution.graph(), id))
                || records
                    .get(id)
                    .is_none_or(|record| record.provenance.is_none())
            {
                self.checked.insert(key, false);
                continue;
            }
            let dependencies = &records[id].actual_dependencies;
            if expanded || dependencies.is_empty() {
                let ready = dependencies
                    .iter()
                    .all(|id| self.checked[&(run, id.clone())])
                    && self.check_occurrence(execution, id);
                self.checked.insert(key, ready);
            } else {
                pending.push((id, true));
                pending.extend(dependencies.iter().rev().map(|id| (id, false)));
            }
        }
        self.checked[&(run, target.clone())]
    }

    fn check_occurrence(&mut self, execution: &Execution, id: &NodeId) -> bool {
        let record = &execution.observed.records[id];
        let origin = record.provenance.as_ref().expect("checked above");
        let graph = self.graph;
        let compiled = graph.compiled(id);
        if let Some(param) = self.params.values().get(id) {
            return param.revision == origin.value_revision;
        }
        if let Some((_, revision)) = &compiled.constant {
            return *revision == origin.value_revision;
        }
        let arguments = &compiled.argument_nodes;
        let dependencies = &record.actual_dependencies;
        let branch = record.selected_branch;
        match (&compiled.operation, branch) {
            (Some(Computation::Apply(_)), None) if arguments == dependencies => {}
            (Some(Computation::Conditional(_)), Some(arm))
                if arguments.get(arm + 1).is_some_and(|argument| {
                    dependencies == &[arguments[0].clone(), argument.clone()]
                }) => {}
            _ => return false,
        }
        let dependencies = dependencies
            .iter()
            .map(|dependency| DependencyRevision {
                node: dependency.clone(),
                value_revision: execution.observed.records[dependency]
                    .provenance
                    .as_ref()
                    .expect("verified dependency")
                    .value_revision,
            })
            .collect();
        let key = CacheKey::new(
            graph,
            id,
            &self.context,
            self.params.generation(id),
            branch,
            dependencies,
        );
        let Some(cached) = execution
            .reuse_evidence
            .as_ref()
            .and_then(|cache| cache.get(&key))
        else {
            return false;
        };
        if &cached.provenance != origin {
            return false;
        }
        let pinned = &mut self.retained.pinned;
        if let Some(old) = pinned.cache.get(&key) {
            return &old.provenance == origin;
        }
        if let Some(branch) = branch
            && pinned.branches.get(id).is_some_and(|&old| old != branch)
        {
            return false;
        }
        let pinned = Arc::make_mut(pinned);
        pinned.cache.insert(key, cached.clone());
        if let Some(branch) = branch {
            pinned.branches.insert(id.clone(), branch);
        }
        true
    }
}
