//! One evaluation of a scenario: which nodes to visit, what to reuse and what
//! to compute.

mod parallel;

use super::{
    DependencyRevision, InvalidationGeneration, Outcome, Provenance, SourceOrigin,
    cache::{CacheKey, Cached, LastUsed, Origin, Partition, tick},
    reuse::Pinned,
    scenario::ParamState,
    scope::{Claim, Interrupted, ScopedRun, WorkClaim},
};
use crate::{
    Graph,
    graph::{Computation, ComputedValue, OperationFailure},
    identity::occurrence,
    value::Erased,
};
use std::{
    num::NonZeroUsize,
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The outcome of one demanded node, from which its public record is derived.
pub(super) struct Visit {
    pub(super) index: u32,
    pub(super) outcome: Outcome,
    /// The selected arm of a conditional. Absent when selection failed.
    pub(super) branch: Option<u32>,
    pub(super) generation: Option<InvalidationGeneration>,
    pub(super) duration: Duration,
    /// Version of the value, present exactly when there is one.
    pub(super) version: Option<Uuid>,
    pub(super) detail: Detail,
}

pub(super) enum Detail {
    None,
    Param(Arc<[SourceOrigin]>),
    Computed(Arc<Origin>),
    Failed(Box<OperationFailure>),
    /// The original failures and missing params.
    Blocked(Box<[u32]>),
}

impl Visit {
    fn new(index: u32, outcome: Outcome) -> Self {
        Self {
            index,
            outcome,
            branch: None,
            generation: None,
            duration: Duration::ZERO,
            version: None,
            detail: Detail::None,
        }
    }

    /// The execution that produced the value, given the one that visited it.
    pub(super) fn producer(&self, execution: Uuid) -> Uuid {
        match &self.detail {
            Detail::Computed(origin) => origin.provenance.execution,
            _ => execution,
        }
    }
}

/// A computed result with the key that makes it reusable.
pub(super) type Keyed = (Arc<CacheKey>, Cached);
type Step = (Visit, Option<Erased>);

pub(super) struct Run<'a> {
    pub(super) id: Uuid,
    /// When this evaluation started, on the clock of [LastUsed].
    pub(super) now: u64,
    pub(super) graph: &'a Graph,
    pub(super) params: &'a ParamState,
    pub(super) context: &'a Arc<str>,
    pub(super) cache: Option<&'a Partition>,
    pub(super) retained: Option<&'a Pinned>,
    pub(super) scoped: Option<&'a ScopedRun<'a>>,
    /// Where each node's visit is stored, or [UNVISITED].
    positions: Vec<u32>,
    pub(super) visits: Vec<Visit>,
    /// Values by visit position.
    pub(super) values: Vec<Option<Erased>>,
    pub(super) computed: Vec<Keyed>,
    /// The realizations behind every visit, if the caller verifies reuse later.
    pub(super) evidence: Option<Vec<(u32, Keyed)>>,
}

const UNVISITED: u32 = u32::MAX;

enum Work {
    Demand(u32),
    Select(u32),
    Apply(u32, Option<u32>),
}

enum Resolution {
    Done(Step),
    Compute(Arc<CacheKey>),
}

type Computed = std::result::Result<ComputedValue, OperationFailure>;

impl<'a> Run<'a> {
    pub(super) fn new(
        graph: &'a Graph,
        params: &'a ParamState,
        context: &'a Arc<str>,
        cache: Option<&'a Partition>,
    ) -> Self {
        Self {
            id: occurrence(),
            now: tick(),
            graph,
            params,
            context,
            cache,
            retained: None,
            scoped: None,
            positions: vec![UNVISITED; graph.order().len()],
            visits: Vec::new(),
            values: Vec::new(),
            computed: Vec::new(),
            evidence: None,
        }
    }

    /// Visit the targets and whatever they need. Scoped runs share work with
    /// other requests instead of using `workers`.
    pub(super) fn demand(
        &mut self,
        targets: &[u32],
        workers: NonZeroUsize,
    ) -> std::result::Result<(), Interrupted> {
        if workers.get() > 1 && self.scoped.is_none() {
            self.demand_parallel(targets, workers);
            return Ok(());
        }
        let graph = self.graph;
        let mut stack: Vec<_> = targets.iter().rev().copied().map(Work::Demand).collect();
        while let Some(work) = stack.pop() {
            if self.scoped.is_some_and(|run| run.scope.is_superseded()) {
                return Err(Interrupted::Superseded);
            }
            let step = match work {
                Work::Demand(index) => {
                    if self.visit(index).is_some() {
                        continue;
                    }
                    if let Some(source) = self.source(index) {
                        source
                    } else {
                        let node = graph.node_at(index);
                        if node.is_conditional() {
                            stack.push(Work::Select(index));
                            stack.push(Work::Demand(node.arguments[0]));
                        } else {
                            stack.push(Work::Apply(index, None));
                            stack.extend(node.arguments.iter().rev().copied().map(Work::Demand));
                        }
                        continue;
                    }
                }
                Work::Select(index) => match self.select(index) {
                    Ok(arm) => {
                        stack.push(Work::Apply(index, Some(arm)));
                        let arguments = &graph.node_at(index).arguments;
                        stack.push(Work::Demand(arguments[arm as usize + 1]));
                        continue;
                    }
                    Err(visit) => (visit, None),
                },
                Work::Apply(index, branch) => self.apply(index, branch)?,
            };
            self.finish(step);
        }
        Ok(())
    }

    fn visit(&self, index: u32) -> Option<&Visit> {
        self.visits.get(self.positions[index as usize] as usize)
    }

    fn visited(&self, index: u32) -> &Visit {
        self.visit(index).expect("dependencies are visited first")
    }

    fn value(&self, index: u32) -> &Erased {
        self.values[self.positions[index as usize] as usize]
            .as_ref()
            .expect("ready dependency has a value")
    }

    fn finish(&mut self, (visit, value): Step) {
        self.positions[visit.index as usize] = self.visits.len() as u32;
        self.visits.push(visit);
        self.values.push(value);
    }

    fn generation(&self, index: u32) -> InvalidationGeneration {
        self.params.generation(self.graph.id_at(index))
    }

    fn computation(&self, index: u32, outcome: Outcome, branch: Option<u32>) -> Visit {
        Visit {
            branch,
            generation: Some(self.generation(index)),
            ..Visit::new(index, outcome)
        }
    }

    /// The committed value or constant of a node without an operation.
    fn source(&self, index: u32) -> Option<Step> {
        let node = self.graph.node_at(index);
        if node.operation.is_some() {
            return None;
        }
        Some(if let Some((value, version)) = &node.constant {
            let visit = Visit {
                version: Some(*version),
                ..Visit::new(index, Outcome::Constant)
            };
            (visit, Some(value.clone()))
        } else if let Some(param) = self.params.values().get(self.graph.id_at(index)) {
            let visit = Visit {
                version: Some(param.revision),
                detail: Detail::Param(param.history.clone()),
                ..Visit::new(index, Outcome::Param)
            };
            (visit, Some(param.value.clone()))
        } else {
            (Visit::new(index, Outcome::MissingParam), None)
        })
    }

    /// Choose the arm of a conditional whose selector has been visited.
    fn select(&self, index: u32) -> std::result::Result<u32, Visit> {
        if let Some(blocked) = self.blocked(index, None) {
            return Err(blocked);
        }
        let id = self.graph.id_at(index);
        if let Some(&arm) = self.retained.and_then(|pins| pins.branches.get(id)) {
            return Ok(arm);
        }
        let node = self.graph.node_at(index);
        let Some(Computation::Conditional(select)) = &node.operation else {
            unreachable!("only conditionals select branches");
        };
        if let Some(scoped) = self.scoped {
            (scoped.started)(id);
        }
        select(self.value(node.arguments[0]))
            .map(|arm| arm as u32)
            .map_err(|error| Visit {
                detail: Detail::Failed(Box::new(error.to_string().into())),
                ..self.computation(index, Outcome::Failed, None)
            })
    }

    fn blocked(&self, index: u32, branch: Option<u32>) -> Option<Visit> {
        let mut causes = Vec::new();
        for dependency in self.graph.node_at(index).operands(branch) {
            let visit = self.visited(dependency);
            match (&visit.outcome, &visit.detail) {
                (Outcome::Failed | Outcome::MissingParam, _) => causes.push(dependency),
                (_, Detail::Blocked(roots)) => causes.extend_from_slice(roots),
                _ => {}
            }
        }
        if causes.is_empty() {
            return None;
        }
        causes.sort_unstable();
        causes.dedup();
        Some(Visit {
            detail: Detail::Blocked(causes.into()),
            ..self.computation(index, Outcome::Blocked, branch)
        })
    }

    /// Finish a node without running it if it is blocked or can be reused.
    fn resolve(&mut self, index: u32, branch: Option<u32>) -> Resolution {
        if let Some(blocked) = self.blocked(index, branch) {
            return Resolution::Done((blocked, None));
        }
        let versions = self
            .graph
            .node_at(index)
            .operands(branch)
            .map(|dependency| self.visited(dependency).version.expect("ready dependency"))
            .collect();
        let generation = self.generation(index);
        let key = CacheKey::new(
            self.graph,
            index,
            self.context,
            generation,
            branch,
            versions,
        );
        let hit = self
            .retained
            .and_then(|retained| retained.cache.get_key_value(&key))
            .or_else(|| self.cache.and_then(|cache| cache.get(&key)));
        match hit {
            Some((key, cached)) => Resolution::Done(self.reused(index, branch, key, cached)),
            None => Resolution::Compute(Arc::new(key)),
        }
    }

    fn apply(&mut self, index: u32, branch: Option<u32>) -> std::result::Result<Step, Interrupted> {
        let key = match self.resolve(index, branch) {
            Resolution::Done(step) => return Ok(step),
            Resolution::Compute(key) => key,
        };
        let claim = match self.scoped {
            Some(scoped) => match scoped.claim(self.params.lineage(), &key) {
                WorkClaim::Reuse(cached) => return Ok(self.reused(index, branch, &key, &cached)),
                WorkClaim::Failed(error) => {
                    return Ok(self.failed(index, branch, error, Duration::ZERO));
                }
                WorkClaim::Pending(pending) => return Err(Interrupted::Pending(pending)),
                WorkClaim::Execute(claim) => {
                    (scoped.started)(self.graph.id_at(index));
                    Some(claim)
                }
            },
            None => None,
        };
        let node = self.graph.node_at(index);
        let arguments: Vec<_> = node
            .operands(branch)
            .map(|index| self.value(index))
            .collect();
        let started = Instant::now();
        let result = compute(node.operation.as_ref().expect("computed node"), &arguments);
        let duration = started.elapsed();
        Ok(self.computed(index, branch, key, result, duration, claim))
    }

    fn computed(
        &mut self,
        index: u32,
        branch: Option<u32>,
        key: Arc<CacheKey>,
        result: Computed,
        duration: Duration,
        claim: Option<Claim<'_>>,
    ) -> Step {
        let ComputedValue { value, diagnostics } = match result {
            Ok(computed) => computed,
            Err(error) => {
                if let Some(claim) = claim {
                    claim.publish(Err(error.clone()));
                }
                return self.failed(index, branch, error, duration);
            }
        };
        let node = self.graph.node_at(index);
        let earlier = node.cutoff.and_then(|equal| {
            let candidates = match self.scoped {
                Some(scoped) => scoped.earlier(self.params.lineage(), &key),
                None => self
                    .cache
                    .map(|cache| cache.earlier(&key))
                    .unwrap_or_default(),
            };
            candidates.into_iter().find(|old| equal(&old.value, &value))
        });
        let (value, version, unchanged_from) = match earlier {
            Some(old) => {
                let origin = &old.origin;
                let first = origin.unchanged_from.unwrap_or(origin.provenance.execution);
                (old.value, origin.provenance.value_revision, Some(first))
            }
            None => (value, occurrence(), None),
        };
        let origin = Arc::new(Origin {
            provenance: self.provenance(index, branch, version),
            unchanged_from,
            diagnostics,
            last_used: LastUsed::at(self.now),
        });
        let cached = Cached {
            value: value.clone(),
            origin: origin.clone(),
            cutoff: node.cutoff.is_some(),
        };
        if let Some(evidence) = &mut self.evidence {
            evidence.push((index, (key.clone(), cached.clone())));
        }
        if let Some(claim) = claim {
            claim.publish(Ok(cached));
        } else {
            self.computed.push((key, cached));
        }
        let visit = Visit {
            duration,
            version: Some(version),
            detail: Detail::Computed(origin),
            ..self.computation(index, Outcome::Evaluated, branch)
        };
        (visit, Some(value))
    }

    fn provenance(&self, index: u32, branch: Option<u32>, version: Uuid) -> Provenance {
        let operands = self.graph.node_at(index).operands(branch);
        let visits = operands.map(|dependency| self.visited(dependency));
        Provenance {
            execution: self.id,
            graph: self.graph.revision().clone(),
            graph_revision_id: self.graph.revision_id(),
            scenario: self.params.revision(),
            value_revision: version,
            dependencies: visits
                .clone()
                .map(|visit| DependencyRevision {
                    node: self.graph.id_at(visit.index).clone(),
                    value_revision: visit.version.expect("ready dependency"),
                })
                .collect(),
            dependency_producers: visits.map(|visit| visit.producer(self.id)).collect(),
        }
    }

    fn reused(
        &mut self,
        index: u32,
        branch: Option<u32>,
        key: &Arc<CacheKey>,
        cached: &Cached,
    ) -> Step {
        cached.origin.last_used.touch(self.now);
        if let Some(evidence) = &mut self.evidence {
            evidence.push((index, (key.clone(), cached.clone())));
        }
        let visit = Visit {
            version: Some(cached.origin.provenance.value_revision),
            detail: Detail::Computed(cached.origin.clone()),
            ..self.computation(index, Outcome::Reused, branch)
        };
        (visit, Some(cached.value.clone()))
    }

    fn failed(
        &self,
        index: u32,
        branch: Option<u32>,
        error: OperationFailure,
        duration: Duration,
    ) -> Step {
        let visit = Visit {
            duration,
            detail: Detail::Failed(Box::new(error)),
            ..self.computation(index, Outcome::Failed, branch)
        };
        (visit, None)
    }
}

fn compute(operation: &Computation, arguments: &[&Erased]) -> Computed {
    match operation {
        Computation::Apply(operation) => operation(arguments),
        Computation::Conditional(_) => Ok(ComputedValue {
            value: arguments[1].clone(),
            diagnostics: Vec::new(),
        }),
    }
}
