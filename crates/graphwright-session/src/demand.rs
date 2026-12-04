use crate::{View, ViewToken};
use graphwright::{
    Engine, Error, Execution, Graph, ModelDefinition, Node, NodeId, Result, Scenario, ScenarioId,
    Targets, Value, engine::ResultState,
};
use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
};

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
}

#[derive(Clone, Copy)]
pub(crate) struct Target {
    append: fn(&Graph, &NodeId, Targets) -> Result<Targets>,
    outcome: fn(&Execution, &NodeId) -> Result<ResultState>,
    compatible: fn(&Graph, &Graph, &NodeId) -> bool,
}

impl Target {
    fn typed<T: Value>() -> Self {
        Self {
            append: |graph, id, targets| Ok(targets.with(graph.rebind::<T>(id)?)),
            outcome: |execution, id| execution.outcome(execution.graph().rebind::<T>(id)?),
            compatible: |current, previous, id| {
                previous
                    .rebind::<T>(id)
                    .and_then(|node| current.refresh(previous, node))
                    .is_ok()
            },
        }
    }
}

/// A target's current status, with an optional explicitly historical value.
#[derive(Debug)]
pub struct ResultView<'a, T> {
    pub status: Status<'a, T>,
    pub outdated: Option<Outdated<'a, T>>,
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
}

#[derive(Clone)]
pub(crate) struct Entry {
    target: Target,
    pub(crate) phase: Phase,
    pub(crate) outdated: Option<Arc<Execution>>,
}

impl Entry {
    pub(crate) fn waiting(target: Target) -> Self {
        Self {
            target,
            phase: Phase::Waiting,
            outdated: None,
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
                outdated: None,
            });
        };
        let status = match &entry.phase {
            Phase::Missing => Status::Missing,
            Phase::Waiting => Status::Waiting,
            Phase::Running => Status::Running,
            Phase::Finished(ResultState::Ready, execution) => Status::Ready(execution.get(node)?),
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
                })
            })
            .transpose()?;
        Ok(ResultView { status, outdated })
    }

    pub(crate) fn history(&self, graph: &Graph) -> BTreeMap<NodeId, Entry> {
        let previous = self.scenario.graph();
        self.results
            .iter()
            .filter_map(|(id, entry)| {
                let execution = entry.last_ready()?;
                (entry.target.compatible)(graph, previous, id).then(|| {
                    (
                        id.clone(),
                        Entry {
                            target: entry.target,
                            phase: Phase::Missing,
                            outdated: Some(execution.clone()),
                        },
                    )
                })
            })
            .collect()
    }
}

pub(crate) fn evaluate<M: ModelDefinition>(
    engine: &Engine,
    scenario: &Scenario<M>,
    pending: BTreeMap<NodeId, Target>,
) -> BTreeMap<NodeId, Phase> {
    let execution = catch_unwind(AssertUnwindSafe(|| {
        let targets = pending
            .iter()
            .try_fold(Targets::new(), |targets, (id, target)| {
                (target.append)(scenario.graph(), id, targets)
            })?;
        engine.evaluate_targets(scenario, targets).map(Arc::new)
    }));
    let execution = match execution {
        Ok(Ok(execution)) if execution.is_for(scenario) => Ok(execution),
        Ok(Ok(_)) => Err(Arc::from("Execution belongs to another scenario or graph.")),
        Ok(Err(error)) => Err(Arc::from(error.to_string())),
        Err(_) => Err(Arc::from("A computation panicked.")),
    };
    pending
        .into_iter()
        .map(|(id, target)| {
            let phase = match &execution {
                Ok(execution) => match (target.outcome)(execution, &id) {
                    Ok(outcome) => Phase::Finished(outcome, execution.clone()),
                    Err(error) => Phase::Error(Arc::from(error.to_string())),
                },
                Err(message) => Phase::Error(Arc::clone(message)),
            };
            (id, phase)
        })
        .collect()
}
