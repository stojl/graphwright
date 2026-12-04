//! Coherent model views, optimistic commands, and demand-driven evaluation.

mod demand;

pub use demand::{Demand, Outdated, ResultView, Status};
pub use graphwright as core;

use demand::{Entry, Phase, Target};
use graphwright::{
    Engine, Error, GraphRevisionId, ModelDefinition, Result, Scenario, ScenarioId, Transaction,
    Value,
    persistence::{ScenarioArtifact, read_json, write_json_atomic},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs::File,
    io::BufReader,
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread,
};
use uuid::Uuid;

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
}

/// One active scenario and one background evaluator. The queue holds at most
/// one pending batch, with one entry per target in the active graph. Changing
/// the committed view discards queued work. An operation already running can
/// finish, and its result is published only if its token is still active.
pub struct Session<M: ModelDefinition> {
    shared: Arc<Shared<M>>,
}

struct Shared<M: ModelDefinition> {
    engine: Engine,
    state: Mutex<State<M>>,
    wake: Condvar,
    notify: Box<dyn Fn() + Send + Sync>,
}

struct State<M: ModelDefinition> {
    view: Arc<View<M>>,
    pending: BTreeMap<graphwright::NodeId, Target>,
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
        self.replace(expected, |engine| {
            let artifact: ScenarioArtifact = read_json(BufReader::new(File::open(path)?))?;
            engine.restore(&artifact)
        })
    }

    /// Prepare a replacement using this session's engine. Replacement always
    /// starts a new lifetime, even when the candidate reuses the same scenario.
    pub fn replace(
        &self,
        expected: ViewToken,
        prepare: impl FnOnce(&Engine) -> Result<Scenario<M>>,
    ) -> Result<()> {
        self.change(expected, true, |engine, _| prepare(engine))
    }

    /// Save the captured scenario, even if a newer view has since been published.
    pub fn save(&self, view: &View<M>, path: impl AsRef<Path>) -> Result<()>
    where
        M::Config: Serialize,
    {
        write_json_atomic(&self.shared.engine.save(view.scenario())?, path)
    }

    fn change(
        &self,
        expected: ViewToken,
        replace: bool,
        prepare: impl FnOnce(&Engine, &Scenario<M>) -> Result<Scenario<M>>,
    ) -> Result<()> {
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
        let mut state = self.shared.state();
        check_token(state.view.token, expected)?;
        // Use the latest result publication for this token. Work may have
        // completed while the candidate compiled.
        let results = if replace {
            BTreeMap::new()
        } else {
            state.view.history(scenario.graph())
        };
        let previous = std::mem::replace(
            &mut state.view,
            Arc::new(View {
                token,
                scenario,
                results,
            }),
        );
        state.pending.clear();
        drop(state);
        drop(previous);
        (self.shared.notify)();
        Ok(())
    }

    /// Schedule missing targets from one render. Repeated demand for targets
    /// already queued, running, or completed leaves their state intact.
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
        let mut changed = false;
        for (id, target) in demand.targets {
            let needs_work = match state.view.results.get(&id).map(|entry| &entry.phase) {
                None | Some(Phase::Missing) => !retry,
                Some(phase) => retry && phase.failed(),
            };
            if needs_work {
                let view = Arc::make_mut(&mut state.view);
                view.results
                    .entry(id.clone())
                    .and_modify(|entry| entry.phase = Phase::Waiting)
                    .or_insert_with(|| Entry::waiting(target));
                state.pending.insert(id, target);
                changed = true;
            }
        }
        drop(state);
        if changed {
            self.shared.wake.notify_one();
            (self.shared.notify)();
        }
        Ok(())
    }
}

impl<M: ModelDefinition + Send + Sync + 'static> Session<M>
where
    M::Config: Send + Sync + 'static,
{
    /// Start a session from a complete scenario. The supplied engine compiles
    /// candidates with the application's resources. The worker evaluates those
    /// compiled scenarios with a fresh engine cache for each generation.
    /// The callback may run on either thread and should return promptly.
    pub fn new(
        engine: Engine,
        scenario: Scenario<M>,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        scenario.check_complete()?;
        let token = ViewToken::new(&scenario, Generation(Uuid::new_v4()));
        let shared = Arc::new(Shared {
            engine,
            state: Mutex::new(State {
                view: Arc::new(View {
                    token,
                    scenario,
                    results: BTreeMap::new(),
                }),
                pending: BTreeMap::new(),
                closed: false,
            }),
            wake: Condvar::new(),
            notify: Box::new(notify),
        });
        let worker = Arc::clone(&shared);
        thread::Builder::new()
            .name("graphwright-evaluation".into())
            .spawn(move || worker.run())?;
        Ok(Self { shared })
    }
}

impl<M: ModelDefinition> Drop for Session<M> {
    fn drop(&mut self) {
        let mut state = self.shared.state();
        state.closed = true;
        state.pending.clear();
        drop(state);
        self.shared.wake.notify_one();
    }
}

impl<M: ModelDefinition> Shared<M> {
    fn run(&self) {
        let mut generation = self.state().view.token.generation;
        let mut evaluator = Engine::new();
        loop {
            let mut state = self
                .wake
                .wait_while(self.state(), |state| {
                    !state.closed && state.pending.is_empty()
                })
                .expect("interactive session lock poisoned");
            if state.closed {
                return;
            }
            let pending = std::mem::take(&mut state.pending);
            let view = Arc::make_mut(&mut state.view);
            for id in pending.keys() {
                view.results.get_mut(id).expect("queued target").phase = Phase::Running;
            }
            let token = view.token;
            let scenario = view.scenario.clone();
            drop(state);
            (self.notify)();

            if generation != token.generation {
                // In-flight work may still populate the old cache. A new
                // lifetime must be isolated even if it reuses a scenario.
                evaluator = Engine::new();
                generation = token.generation;
            }
            let completed = demand::evaluate(&evaluator, &scenario, pending);

            let mut state = self.state();
            if state.closed {
                return;
            }
            if state.view.token != token {
                let next_generation = state.view.token.generation;
                drop(state);
                // The core may have cached this batch before it lost
                // publication. Keep the next request clear of its results.
                evaluator = Engine::new();
                generation = next_generation;
                continue;
            }
            let view = Arc::make_mut(&mut state.view);
            for (id, phase) in completed {
                let entry = view.results.get_mut(&id).expect("running target");
                if phase.ready() {
                    entry.outdated = None;
                }
                entry.phase = phase;
            }
            drop(state);
            (self.notify)();
        }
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
