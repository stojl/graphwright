use super::{
    Execution, ExecutionId, ExecutionSettings, ModelDefinition, ModelLineageId, Provenance,
    ResultState, Scenario, ScenarioId,
    cache::{Cache, CacheKey},
    scenario::ParamState,
};
use crate::{Graph, GraphRevisionId, Node, NodeId, Result, Targets, Value, query};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

#[derive(Clone, Default)]
pub(super) struct Pinned {
    pub(super) cache: Cache,
    pub(super) branches: BTreeMap<NodeId, u32>,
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
    checked: HashMap<(ExecutionId, u32), bool>,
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
        let index = execution.graph().node_index(node)?;
        let Ok(value) = execution.get(node) else {
            return Ok(None);
        };
        let header = execution.header();
        if header.lineage != Some(self.retained.lineage)
            || !header.settings.context.is_empty()
            || !self.check(execution, index)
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

    /// Node indices refer to the execution's graph unless named otherwise.
    fn check(&mut self, execution: &Execution, target: u32) -> bool {
        let run = execution.id();
        let mut pending = vec![(target, false)];
        while let Some((index, expanded)) = pending.pop() {
            if self.checked.contains_key(&(run, index)) {
                continue;
            }
            let visit = execution.visit(index);
            let Some((visit, candidate)) = visit
                .filter(|visit| visit.version.is_some())
                .zip(self.candidate(execution, index))
            else {
                self.checked.insert((run, index), false);
                continue;
            };
            let node = execution.graph().node_at(index);
            let mut dependencies = node.operands(visit.branch);
            if expanded || dependencies.clone().next().is_none() {
                let ready = dependencies.all(|index| self.checked[&(run, index)])
                    && self.check_occurrence(execution, index, candidate);
                self.checked.insert((run, index), ready);
            } else {
                pending.push((index, true));
                pending.extend(dependencies.map(|index| (index, false)));
            }
        }
        self.checked[&(run, target)]
    }

    /// The same node in the candidate's graph.
    fn candidate(&self, execution: &Execution, index: u32) -> Option<u32> {
        let previous = execution.graph();
        if self.graph.revision_id() == previous.revision_id() {
            return Some(index);
        }
        let id = previous.id_at(index);
        self.graph
            .index(id)
            .filter(|_| self.graph.compatible_node(previous, id))
    }

    fn check_occurrence(&mut self, execution: &Execution, index: u32, candidate: u32) -> bool {
        let visit = execution.visit(index).expect("checked above");
        let (graph, previous) = (self.graph, execution.graph());
        let id = graph.id_at(candidate);
        if let Some(param) = self.params.values().get(id) {
            return Some(param.revision) == visit.version;
        }
        let node = graph.node_at(candidate);
        if let Some((_, version)) = &node.constant {
            return Some(*version) == visit.version;
        }
        let branch = visit.branch;
        if node.operation.is_none()
            || node.is_conditional() != branch.is_some()
            || branch.is_some_and(|arm| arm as usize + 1 >= node.arguments.len())
        {
            return false;
        }
        let dependencies = previous.node_at(index).operands(branch);
        if !node
            .operands(branch)
            .map(|index| graph.id_at(index))
            .eq(dependencies.clone().map(|index| previous.id_at(index)))
        {
            return false;
        }
        let versions = dependencies
            .map(|index| {
                execution
                    .visit(index)
                    .and_then(|visit| visit.version)
                    .expect("verified dependency")
            })
            .collect();
        let key = CacheKey::new(
            graph,
            candidate,
            &self.context,
            self.params.generation(id),
            branch,
            versions,
        );
        let Some((key, cached)) = execution
            .realization(index)
            .filter(|(known, _)| **known == key)
        else {
            return false;
        };
        let pinned = &mut self.retained.pinned;
        if let Some(old) = pinned.cache.get(key) {
            return old.origin.provenance == cached.origin.provenance;
        }
        if let Some(branch) = branch
            && pinned.branches.get(id).is_some_and(|&old| old != branch)
        {
            return false;
        }
        let pinned = Arc::make_mut(pinned);
        pinned.cache.insert(key.clone(), cached.clone());
        if let Some(branch) = branch {
            pinned.branches.insert(id.clone(), branch);
        }
        true
    }
}

/// Type-checked operations shared by typed and dynamically discovered requests.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct ResultBinding {
    pub bind: fn(&Graph, &NodeId) -> Result<Targets>,
    pub outcome: fn(&Execution, &NodeId) -> Result<ResultState>,
    pub compatible: fn(&Graph, &Graph, &NodeId) -> bool,
    pub verify: fn(&mut ReuseVerifier<'_>, &Execution, &NodeId) -> bool,
}

impl ResultBinding {
    pub fn typed<T: Value>() -> Self {
        Self {
            bind: |graph, id| Ok(Targets::new().with(graph.rebind::<T>(id)?)),
            outcome: |execution, id| execution.outcome(execution.graph().rebind::<T>(id)?),
            compatible: |current, previous, id| {
                previous
                    .rebind::<T>(id)
                    .and_then(|node| current.refresh(previous, node))
                    .is_ok()
            },
            verify: |verifier, execution, id| {
                execution.graph().rebind::<T>(id).is_ok_and(|node| {
                    verifier
                        .verify(execution, node)
                        .is_ok_and(|proof| proof.is_some())
                })
            },
        }
    }
}
