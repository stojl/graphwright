//! Coherent model views, optimistic commands, and demand-driven evaluation.

mod command;
mod demand;
mod worker;

pub use command::{CommandOutcome, Commands};
pub use demand::{Activity, Demand, Outdated, ResultDiagnostic, ResultView, Status};
pub use graphwright as core;
pub use worker::SchedulerStats;

use demand::{Entry, Phase};
use graphwright::{
    Engine, Error, GraphRevisionId, ModelDefinition, Result, Scenario, ScenarioId, Transaction,
    Value,
    engine::{EvaluationPool, EvaluationScope, RetainedCache, ReuseVerifier},
    persistence::{ScenarioArtifact, read_json, write_json_atomic},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, VecDeque},
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard},
};
use uuid::Uuid;
use worker::Job;

/// Identifies one active model lifetime, including successive edits to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Generation(Uuid);

/// Identifies the committed view against which a command or demand was formed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ViewToken {
    pub generation: Generation,
    pub scenario: ScenarioId,
    pub graph: GraphRevisionId,
}

impl ViewToken {
    fn new<M: ModelDefinition>(scenario: &Scenario<M>, generation: Generation) -> Self {
        Self {
            generation,
            scenario: scenario.id(),
            graph: scenario.graph().revision_id(),
        }
    }
}

/// A captured scenario and the result states published for it.
pub struct View<M: ModelDefinition> {
    token: ViewToken,
    scenario: Scenario<M>,
    results: BTreeMap<graphwright::NodeId, Entry>,
}

impl<M: ModelDefinition> Clone for View<M> {
    fn clone(&self) -> Self {
        Self {
            token: self.token,
            scenario: self.scenario.clone(),
            results: self.results.clone(),
        }
    }
}

impl<M: ModelDefinition> View<M> {
    pub fn token(&self) -> ViewToken {
        self.token
    }

    pub fn scenario(&self) -> &Scenario<M> {
        &self.scenario
    }

    pub fn model(&self) -> &M {
        self.scenario.model()
    }

    pub fn get<T: Value>(&self, param: graphwright::Param<T>) -> Result<&T> {
        self.scenario.get(param)
    }

    pub fn demand(&self) -> Demand {
        Demand::new(self.token, self.scenario.graph().clone())
    }

    pub fn commands(&self) -> Commands<M> {
        Commands::new(self)
    }
}

/// One active scenario and a bounded pool evaluating demanded targets.
/// Changing the committed view drops queued work. Already executing
/// operations may finish, but only the active view and attempt can publish.
pub struct Session<M: ModelDefinition> {
    shared: Arc<Shared<M>>,
}

struct Shared<M: ModelDefinition> {
    engine: Engine,
    state: Mutex<State<M>>,
    wake: Condvar,
    notify: Box<dyn Fn() + Send + Sync>,
    workers: usize,
    capacity: usize,
}

struct State<M: ModelDefinition> {
    view: Arc<View<M>>,
    scope: EvaluationScope,
    pending: VecDeque<Job>,
    sequence: u64,
    active: usize,
    active_current: usize,
    peak_active: usize,
    peak_queued: usize,
    closed: bool,
}

impl<M: ModelDefinition> Shared<M> {
    fn state(&self) -> MutexGuard<'_, State<M>> {
        self.state
            .lock()
            .expect("interactive session lock poisoned")
    }
}

impl<M: ModelDefinition> Session<M> {
    pub fn view(&self) -> Arc<View<M>> {
        self.shared.state().view.clone()
    }

    /// Edit committed parameters or explicitly invalidate a computation.
    pub fn edit(
        &self,
        expected: ViewToken,
        edit: impl FnOnce(&mut Transaction<M>) -> Result<()>,
    ) -> Result<()> {
        self.change(expected, false, |engine, base| engine.edit(base, edit))
            .map(drop)
    }

    /// Change the topology and stage new required values using candidate handles.
    pub fn reconfigure(
        &self,
        expected: ViewToken,
        configure: impl FnOnce(&mut M::Config) -> Result<()>,
        initialize: impl FnOnce(&mut Transaction<M>) -> Result<()>,
    ) -> Result<()>
    where
        M::Config: Clone + Send + Sync + 'static,
    {
        self.change(expected, false, |engine, base| {
            engine.reconfigure(base, configure, initialize)
        })
        .map(drop)
    }

    /// Compile a new model and start a fresh model lifetime if it is valid.
    pub fn create(&self, expected: ViewToken, config: M::Config) -> Result<()>
    where
        M::Config: Clone + Send + Sync + 'static,
    {
        self.replace(expected, |engine| engine.create(config))
    }

    /// Strictly restore a core artifact before replacing the active model.
    pub fn open(&self, expected: ViewToken, path: impl AsRef<Path>) -> Result<()>
    where
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        self.replace(expected, |engine| restore(engine, path.as_ref()))
    }

    /// Prepare a replacement using this session's engine. Replacement always
    /// starts a new lifetime, even when the candidate reuses the same scenario.
    pub fn replace(
        &self,
        expected: ViewToken,
        prepare: impl FnOnce(&Engine) -> Result<Scenario<M>>,
    ) -> Result<()> {
        self.change(expected, true, |engine, _| prepare(engine))
            .map(drop)
    }

    /// Save the captured scenario, even if a newer view has since been published.
    pub fn save(&self, view: &View<M>, path: impl AsRef<Path>) -> Result<()>
    where
        M::Config: Serialize,
    {
        write_json_atomic(&self.shared.engine.save(view.scenario())?, path)
    }

    /// Save the captured scenario with the published results which this view
    /// has, and return how many. This calculates nothing, so results which
    /// were never requested or are still outdated are left out.
    pub fn save_with_results(&self, view: &View<M>, path: impl AsRef<Path>) -> Result<usize>
    where
        M::Config: Serialize,
    {
        let results = view.saved_results();
        let count = results.0.len();
        let mut artifact = self.shared.engine.save(view.scenario())?;
        artifact.results = Some(results);
        write_json_atomic(&artifact, path)?;
        Ok(count)
    }

    fn change(
        &self,
        expected: ViewToken,
        replace: bool,
        prepare: impl FnOnce(&Engine, &Scenario<M>) -> Result<Scenario<M>>,
    ) -> Result<Arc<View<M>>> {
        let base = self.view();
        check_token(base.token, expected)?;
        let scenario = prepare(&self.shared.engine, base.scenario())?;
        scenario.check_complete()?;
        let generation = if replace {
            Generation(Uuid::new_v4())
        } else {
            expected.generation
        };
        let token = ViewToken::new(&scenario, generation);
        let (previous, previous_scope, accepted) = loop {
            let latest = self.view();
            check_token(latest.token, expected)?;
            let mut verifier = ReuseVerifier::new(&scenario);
            let results = if replace {
                BTreeMap::new()
            } else {
                latest.history(&scenario, &mut verifier)
            };
            let retained = verifier.finish();
            let mut state = self.shared.state();
            check_token(state.view.token, expected)?;
            if !replace && !Arc::ptr_eq(&latest, &state.view) {
                // A completion or demand changed the results during the proof.
                continue;
            }
            let pool = if replace {
                EvaluationPool::new(16_384)
            } else {
                state.scope.pool().clone()
            };
            let scope = pool.scope(&scenario, retained)?;
            state.scope.supersede();
            let previous_scope = std::mem::replace(&mut state.scope, scope);
            state.pending.clear();
            state.active_current = 0;
            let previous = std::mem::replace(
                &mut state.view,
                Arc::new(View {
                    token,
                    scenario,
                    results,
                }),
            );
            break (previous, previous_scope, state.view.clone());
        };
        drop(previous);
        drop(previous_scope);
        (self.shared.notify)();
        Ok(accepted)
    }

    /// Schedule missing targets from one render. Repeated demand for targets
    /// already queued, running, or completed leaves their state intact.
    /// Above capacity, remaining targets stay missing and can be requested
    /// again after the next completion notification.
    pub fn submit(&self, demand: Demand) -> Result<()> {
        self.enqueue(demand, false)
    }

    /// Explicitly retry failed targets in the same committed view.
    pub fn retry(&self, demand: Demand) -> Result<()> {
        self.enqueue(demand, true)
    }

    fn enqueue(&self, demand: Demand, retry: bool) -> Result<()> {
        let mut state = self.shared.state();
        check_token(state.view.token, demand.token)?;
        let retry_after = retry.then(|| state.scope.retry_after());
        if retry
            && demand
                .targets
                .keys()
                .filter(|id| {
                    state
                        .view
                        .results
                        .get(*id)
                        .is_some_and(|entry| entry.phase.failed())
                })
                .count()
                > self.shared.capacity - state.pending.len() - state.active_current
        {
            return Err(Error::Conflict(
                "Evaluation queue is full. Retry after pending work settles.".into(),
            ));
        }
        let mut changed = false;
        for (id, target) in demand.targets {
            let needs_work = match state.view.results.get(&id).map(|entry| &entry.phase) {
                None | Some(Phase::Missing) => !retry,
                Some(phase) => retry && phase.failed(),
            };
            if needs_work {
                if state.pending.len() + state.active_current >= self.shared.capacity {
                    break;
                }
                state.sequence += 1;
                let attempt = state.sequence;
                let view = Arc::make_mut(&mut state.view);
                view.results
                    .entry(id.clone())
                    .and_modify(|entry| {
                        entry.phase = Phase::Waiting;
                        entry.attempt = Some(attempt);
                    })
                    .or_insert_with(|| Entry::waiting(target, attempt));
                state.pending.push_back(Job {
                    id,
                    target,
                    attempt,
                    retry_after,
                    waiting: None,
                });
                state.peak_queued = state.peak_queued.max(state.pending.len());
                changed = true;
            }
        }
        drop(state);
        if changed {
            self.shared.wake.notify_all();
            (self.shared.notify)();
        }
        Ok(())
    }
}

fn restore<M: ModelDefinition>(engine: &Engine, path: &Path) -> Result<Scenario<M>>
where
    M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
{
    let artifact: ScenarioArtifact = read_json(path)?;
    engine.restore(&artifact)
}

impl<M: ModelDefinition + Send + Sync + 'static> Session<M>
where
    M::Config: Send + Sync + 'static,
{
    /// Start a session from a complete scenario. The supplied engine compiles
    /// candidates with the application's resources. Four workers share one
    /// realization cache per model lifetime. The callback should return promptly.
    pub fn new(
        engine: Engine,
        scenario: Scenario<M>,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::with_limits(engine, scenario, 4, 128, notify)
    }

    /// Set concurrency and the maximum admitted targets for the active view.
    /// A single worker supplies sequential scheduling.
    pub fn with_limits(
        engine: Engine,
        scenario: Scenario<M>,
        workers: usize,
        capacity: usize,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        if workers == 0 || capacity == 0 {
            return Err(Error::Query(
                "Evaluation worker and request limits must be positive.".into(),
            ));
        }
        scenario.check_complete()?;
        let token = ViewToken::new(&scenario, Generation(Uuid::new_v4()));
        let scope = EvaluationPool::new(16_384).scope(&scenario, RetainedCache::new(&scenario))?;
        let shared = Arc::new(Shared {
            engine,
            state: Mutex::new(State {
                view: Arc::new(View {
                    token,
                    scenario,
                    results: BTreeMap::new(),
                }),
                scope,
                pending: VecDeque::new(),
                sequence: 0,
                active: 0,
                active_current: 0,
                peak_active: 0,
                peak_queued: 0,
                closed: false,
            }),
            wake: Condvar::new(),
            notify: Box::new(notify),
            workers,
            capacity,
        });
        let session = Self { shared };
        session.shared.spawn_workers()?;
        Ok(session)
    }
}

impl<M: ModelDefinition> Drop for Session<M> {
    fn drop(&mut self) {
        let mut state = self.shared.state();
        state.closed = true;
        state.scope.supersede();
        state.pending.clear();
        drop(state);
        self.shared.wake.notify_all();
    }
}

fn check_token(actual: ViewToken, expected: ViewToken) -> Result<()> {
    if actual == expected {
        Ok(())
    } else {
        Err(Error::Conflict(
            "The model changed after this view was captured.".into(),
        ))
    }
}
