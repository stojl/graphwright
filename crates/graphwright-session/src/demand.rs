use crate::{View, ViewToken};
use graphwright::{
    Error, Execution, Graph, ModelDefinition, Node, NodeId, PublishedValue, Result, Scenario,
    ScenarioId, Value,
    engine::{Provenance, ResultState, ReuseVerifier},
    persistence::{SavedResult, SavedResults},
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

    /// Request a result selected from this graph's publication catalogue.
    pub fn request_published(&mut self, id: &NodeId) -> Result<()> {
        let target = self.graph.published_binding(id)?;
        self.targets.entry(id.clone()).or_insert(target);
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }
}

pub(crate) use graphwright::engine::ResultBinding as Target;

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
        self.result_with(
            id,
            |run| run.record(run.graph().rebind::<T>(id)?),
            |run| run.get(run.graph().rebind::<T>(id)?),
        )
    }

    /// Read a published result with the same status, provenance and history
    /// as a typed request. This does not schedule work.
    pub fn published_result(&self, id: &NodeId) -> Result<ResultView<'_, PublishedValue>> {
        self.scenario.graph().published_binding(id)?;
        self.result_with(
            id,
            |run| run.published_record(id),
            |run| run.published_value(id),
        )
    }

    fn result_with<'a, T: 'a>(
        &'a self,
        id: &NodeId,
        record: impl Fn(&'a Execution) -> Result<&'a graphwright::engine::NodeRecord>,
        read: impl Fn(&'a Execution) -> Result<&'a T>,
    ) -> Result<ResultView<'a, T>> {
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
                provenance = record(execution)?.provenance.as_ref();
                Status::Ready(read(execution)?)
            }
            Phase::Finished(state, execution) => Status::Failed {
                outcome: Some(*state),
                message: record(execution)?.error.as_deref(),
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
                Ok::<_, Error>(Outdated {
                    scenario: execution.scenario_id(),
                    value: read(execution)?,
                    provenance: record(execution)?.provenance.as_ref().expect("ready value"),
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

    /// The published results which this view has for its scenario.
    pub fn saved_results(&self) -> SavedResults {
        let nodes = &self.scenario.graph().description().nodes;
        let results = self.results.iter().filter_map(|(id, entry)| {
            let Phase::Finished(_, execution) = &entry.phase else {
                return None;
            };
            nodes.get(id)?.published_shape.as_ref()?;
            Some((id.clone(), SavedResult::of(execution.archive(), id)?))
        });
        SavedResults(results.collect())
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
                    || ((entry.target.compatible)(graph, execution.graph(), id)
                        && graph.description().nodes[id].published_shape
                            == execution.graph().description().nodes[id].published_shape))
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
