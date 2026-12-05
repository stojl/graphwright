use crate::{View, ViewToken};
use graphwright::{
    Error, Execution, Graph, ModelDefinition, Node, NodeId, Result, Scenario, ScenarioId, Targets,
    Value,
    engine::{Provenance, ResultState, ReuseVerifier},
};
use std::{collections::BTreeMap, sync::Arc};

/// Typed targets requested by one captured view. Repeated targets are coalesced.
pub struct Demand {
    pub(crate) token: ViewToken,
    graph: Graph,
    pub(crate) targets: BTreeMap<NodeId, Target>,
}

impl Demand {
    pub(crate) fn new(token: ViewToken, graph: Graph) -> Self {
        Self {
            token,
            graph,
            targets: BTreeMap::new(),
        }
    }

    pub fn request<T: Value>(&mut self, node: Node<T>) -> Result<()> {
        let id = self.graph.node_id(node)?;
        self.targets
            .entry(id.clone())
            .or_insert_with(|| Target::typed::<T>());
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Target {
    pub(crate) bind: fn(&Graph, &NodeId) -> Result<Targets>,
    pub(crate) outcome: fn(&Execution, &NodeId) -> Result<ResultState>,
    compatible: fn(&Graph, &Graph, &NodeId) -> bool,
    verify: fn(&mut ReuseVerifier<'_>, &Execution, &NodeId) -> bool,
}

impl Target {
    fn typed<T: Value>() -> Self {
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

/// A target's current status, with an optional explicitly historical value.
#[derive(Debug)]
pub struct ResultView<'a, T> {
    pub status: Status<'a, T>,
    /// Original provenance of a ready value in this captured view.
    pub provenance: Option<&'a Provenance>,
    pub outdated: Option<Outdated<'a, T>>,
    pub attempt: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    NotRequested,
    Waiting,
    Executing,
    Settled,
}

#[derive(Clone, Copy, Debug)]
pub struct ResultDiagnostic<'a> {
    pub outcome: Option<ResultState>,
    pub message: Option<&'a str>,
}

impl<'a, T> ResultView<'a, T> {
    pub fn activity(&self) -> Activity {
        match self.status {
            Status::Missing => Activity::NotRequested,
            Status::Waiting => Activity::Waiting,
            Status::Running => Activity::Executing,
            Status::Ready(_) | Status::Failed { .. } => Activity::Settled,
        }
    }

    pub fn current(&self) -> Option<&'a T> {
        match self.status {
            Status::Ready(value) => Some(value),
            _ => None,
        }
    }

    pub fn diagnostic(&self) -> Option<ResultDiagnostic<'a>> {
        match self.status {
            Status::Failed { outcome, message } => Some(ResultDiagnostic { outcome, message }),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum Status<'a, T> {
    Missing,
    Waiting,
    Running,
    Ready(&'a T),
    Failed {
        outcome: Option<ResultState>,
        message: Option<&'a str>,
    },
}

#[derive(Debug)]
pub struct Outdated<'a, T> {
    pub scenario: ScenarioId,
    pub value: &'a T,
    pub provenance: &'a Provenance,
}

#[derive(Clone)]
pub(crate) struct Entry {
    target: Target,
    pub(crate) phase: Phase,
    pub(crate) outdated: Option<Arc<Execution>>,
    pub(crate) attempt: Option<u64>,
}

impl Entry {
    pub(crate) fn waiting(target: Target, attempt: u64) -> Self {
        Self {
            target,
            phase: Phase::Waiting,
            outdated: None,
            attempt: Some(attempt),
        }
    }

    fn last_ready(&self) -> Option<&Arc<Execution>> {
        match &self.phase {
            Phase::Finished(ResultState::Ready, execution) => Some(execution),
            _ => self.outdated.as_ref(),
        }
    }
}

#[derive(Clone)]
pub(crate) enum Phase {
    Missing,
    Waiting,
    Running,
    Finished(ResultState, Arc<Execution>),
    Error(Arc<str>),
}

impl Phase {
    pub(crate) fn ready(&self) -> bool {
        matches!(self, Self::Finished(ResultState::Ready, _))
    }

    pub(crate) fn failed(&self) -> bool {
        matches!(self, Self::Finished(..) | Self::Error(_)) && !self.ready()
    }
}

impl<M: ModelDefinition> View<M> {
    /// Resolve a current typed handle against the results in this captured view.
    pub fn result<T: Value>(&self, node: Node<T>) -> Result<ResultView<'_, T>> {
        let id = self.scenario.graph().node_id(node)?;
        let Some(entry) = self.results.get(id) else {
            return Ok(ResultView {
                status: Status::Missing,
                provenance: None,
                outdated: None,
                attempt: None,
            });
        };
        let mut provenance = None;
        let status = match &entry.phase {
            Phase::Missing => Status::Missing,
            Phase::Waiting => Status::Waiting,
            Phase::Running => Status::Running,
            Phase::Finished(ResultState::Ready, execution) => {
                let origin = execution.graph().rebind::<T>(id)?;
                provenance = execution.record(origin)?.provenance.as_ref();
                Status::Ready(execution.get(origin)?)
            }
            Phase::Finished(state, execution) => Status::Failed {
                outcome: Some(*state),
                message: execution.record(node)?.error.as_deref(),
            },
            Phase::Error(message) => Status::Failed {
                outcome: None,
                message: Some(message),
            },
        };
        let outdated = entry
            .outdated
            .as_ref()
            .map(|execution| {
                let old = execution.graph().rebind::<T>(id)?;
                Ok::<_, Error>(Outdated {
                    scenario: execution.scenario_id(),
                    value: execution.get(old)?,
                    provenance: execution
                        .record(old)?
                        .provenance
                        .as_ref()
                        .expect("ready value"),
                })
            })
            .transpose()?;
        Ok(ResultView {
            status,
            provenance,
            outdated,
            attempt: entry.attempt,
        })
    }

    pub(crate) fn history(
        &self,
        scenario: &Scenario<M>,
        verifier: &mut ReuseVerifier<'_>,
    ) -> BTreeMap<NodeId, Entry> {
        let graph = scenario.graph();
        self.results
            .iter()
            .filter_map(|(id, entry)| {
                let execution = entry.last_ready()?;
                (graph.revision_id() == execution.graph().revision_id()
                    || (entry.target.compatible)(graph, execution.graph(), id))
                .then(|| {
                    let (phase, outdated) = if (entry.target.verify)(verifier, execution, id) {
                        (Phase::Finished(ResultState::Ready, execution.clone()), None)
                    } else {
                        (Phase::Missing, Some(execution.clone()))
                    };
                    (
                        id.clone(),
                        Entry {
                            target: entry.target,
                            phase,
                            outdated,
                            attempt: None,
                        },
                    )
                })
            })
            .collect()
    }
}
