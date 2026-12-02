//! Scenarios, demand-driven execution, and transactional live models.

mod execution;
mod reconcile;
mod scenario;

pub use execution::{
    DependencyRevision, Execution, ExecutionSettings, NodeRecord, Outcome, Provenance, RunRequest,
    Snapshot,
};
pub use reconcile::{Migration, StructureChange};
pub use scenario::Scenario;

use crate::{
    Error, Graph, GraphBuilder, Input, NodeId, Result, Value,
    graph::GraphRevision,
    persistence::{CHECKPOINT_FORMAT, Checkpoint, Revision},
};
use execution::{Cache, Prepared};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, Receiver, Sender},
    },
    time::SystemTime,
};
use uuid::Uuid;

type Compiler<C, M> = dyn Fn(&mut GraphBuilder, &C) -> Result<M> + Send + Sync;

/// Attribute an input or structural transaction to a caller and command.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditContext {
    pub actor: String,
    pub command: String,
}

impl EditContext {
    pub fn new(actor: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            actor: actor.into(),
            command: command.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputChange {
    pub id: NodeId,
    pub previous: Option<Uuid>,
    pub current: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    Inputs(Vec<InputChange>),
    Structure(Box<StructureChange>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub id: Uuid,
    pub at: SystemTime,
    pub context: EditContext,
    pub previous_graph: GraphRevision,
    pub graph: GraphRevision,
    pub previous_structure: Uuid,
    pub structure: Uuid,
    pub previous_scenario: Uuid,
    pub scenario: Uuid,
    pub change: Change,
    pub invalidated: Arc<BTreeSet<NodeId>>,
}

#[derive(Clone, Debug)]
pub enum EventKind {
    Edited(Arc<Commit>),
    RunPublished(Arc<Snapshot>),
}

#[derive(Clone, Debug)]
pub struct Event {
    pub structure: Uuid,
    pub graph: GraphRevision,
    pub scenario: Uuid,
    pub invalidated: Arc<BTreeSet<NodeId>>,
    pub kind: EventKind,
}

/// An atomically observed model, its typed interface, and input state.
pub struct View<C, M> {
    pub configuration: Arc<C>,
    pub model: Arc<M>,
    pub graph: Graph,
    pub structure: Uuid,
    pub scenario: Scenario,
    pub latest: Option<Arc<Snapshot>>,
    pub execution: Option<Arc<Execution>>,
}

impl<C, M> Clone for View<C, M> {
    fn clone(&self) -> Self {
        Self {
            configuration: self.configuration.clone(),
            model: self.model.clone(),
            graph: self.graph.clone(),
            structure: self.structure,
            scenario: self.scenario.clone(),
            latest: self.latest.clone(),
            execution: self.execution.clone(),
        }
    }
}

struct Live<C, M> {
    view: View<C, M>,
    cache: Arc<Cache>,
    subscribers: Vec<Sender<Event>>,
    commits: Vec<Arc<Commit>>,
    revisions: Vec<Revision<C>>,
    snapshots: Vec<Arc<Snapshot>>,
    retired: reconcile::Retired,
    next_run: u64,
    published_run: u64,
}

/// A shared live engine. Cloned handles refer to the same current revision.
pub struct Engine<C = (), M = ()> {
    live: Arc<Mutex<Live<C, M>>>,
    compiler: Option<Arc<Compiler<C, M>>>,
}

impl<C, M> Clone for Engine<C, M> {
    fn clone(&self) -> Self {
        Self {
            live: self.live.clone(),
            compiler: self.compiler.clone(),
        }
    }
}

impl Engine {
    pub fn new(graph: Graph) -> Result<Self> {
        Self::with_scenario(graph.clone(), graph.scenario())
    }

    pub fn with_scenario(graph: Graph, scenario: Scenario) -> Result<Self> {
        let scenario = graph.restore_scenario(scenario)?;
        Ok(Self::from_parts(graph, (), (), scenario, None))
    }

    /// Publish a graph already compiled by a lower-level client.
    pub fn reconcile(&self, graph: Graph) -> Result<Arc<Commit>> {
        self.reconcile_with(graph, EditContext::new("", "reconcile graph"), |_| Ok(()))
    }

    pub fn reconcile_with(
        &self,
        graph: Graph,
        context: EditContext,
        migrate: impl FnOnce(&mut Migration<'_>) -> Result<()>,
    ) -> Result<Arc<Commit>> {
        let previous = self.view();
        self.publish_candidate(previous.structure, graph, (), (), context, migrate)
    }
}

impl<C, M> Engine<C, M> {
    /// Build a live model with one authoritative structural configuration.
    /// The compiler is used for the initial build and every structural edit.
    pub fn configured(
        config: C,
        compile: impl Fn(&mut GraphBuilder, &C) -> Result<M> + Send + Sync + 'static,
    ) -> Result<Self> {
        let (graph, model) = Graph::build(|builder| compile(builder, &config))?;
        let scenario = graph.scenario();
        Ok(Self::from_parts(
            graph,
            config,
            model,
            scenario,
            Some(Arc::new(compile)),
        ))
    }

    pub(crate) fn from_parts(
        graph: Graph,
        config: C,
        model: M,
        scenario: Scenario,
        compiler: Option<Arc<Compiler<C, M>>>,
    ) -> Self {
        Self::from_view(
            View {
                configuration: Arc::new(config),
                model: Arc::new(model),
                graph,
                structure: Uuid::new_v4(),
                scenario,
                latest: None,
                execution: None,
            },
            compiler,
        )
    }

    fn from_view(view: View<C, M>, compiler: Option<Arc<Compiler<C, M>>>) -> Self {
        let initial = view.retained_revision();
        Self {
            live: Arc::new(Mutex::new(Live {
                view,
                cache: Arc::new(Cache::new()),
                subscribers: Vec::new(),
                commits: Vec::new(),
                snapshots: Vec::new(),
                revisions: vec![initial],
                retired: reconcile::Retired::default(),
                next_run: 0,
                published_run: 0,
            })),
            compiler,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Live<C, M>> {
        self.live.lock().expect("engine lock poisoned")
    }

    pub fn view(&self) -> View<C, M> {
        self.lock().view.clone()
    }

    /// Observe the current model and subscribe without missing a publication in between.
    pub fn subscribe(&self) -> (View<C, M>, Receiver<Event>) {
        let (sender, receiver) = mpsc::channel();
        let mut live = self.lock();
        live.subscribers.push(sender);
        (live.view.clone(), receiver)
    }

    pub fn history(&self) -> Vec<Arc<Commit>> {
        self.lock().commits.clone()
    }

    pub fn executions(&self) -> Vec<Arc<Snapshot>> {
        self.lock().snapshots.clone()
    }

    pub fn revision_history(&self) -> Vec<Revision<C>> {
        self.lock().revisions.iter().map(Revision::clone).collect()
    }

    /// Capture the current state and history together. Serialization requires
    /// registered codecs for all stored input types and a serializable configuration.
    pub fn checkpoint(&self) -> Checkpoint<C> {
        let live = self.lock();
        Checkpoint {
            format: CHECKPOINT_FORMAT,
            revisions: live.revisions.iter().map(Revision::clone).collect(),
            commits: live.commits.clone(),
            executions: live.snapshots.clone(),
        }
    }

    /// Restore the latest state of a checkpoint with a compatible compiler.
    pub fn reopen(
        checkpoint: Checkpoint<C>,
        compile: impl Fn(&mut GraphBuilder, &C) -> Result<M> + Send + Sync + 'static,
    ) -> Result<Self> {
        validate_checkpoint(&checkpoint)?;
        let revision = checkpoint.current().unwrap();
        let config = revision.configuration.clone();
        let (graph, model) = Graph::build(|builder| compile(builder, &config))?;
        if graph.description() != revision.topology.as_ref() {
            return Err(crate::state(
                "compiled topology differs from the saved checkpoint",
            ));
        }
        let scenario = revision.scenario.clone().migrate_saved(&graph)?;
        let latest = checkpoint.current_snapshot().cloned();
        let view = View {
            configuration: config,
            model: Arc::new(model),
            graph,
            structure: revision.structure,
            scenario,
            latest,
            execution: None,
        };
        let engine = Self::from_view(view, Some(Arc::new(compile)));
        {
            let mut live = engine.lock();
            live.retired = reconcile::Retired::from_history(&checkpoint.commits);
            live.revisions = checkpoint.revisions;
            live.commits = checkpoint.commits;
            live.snapshots = checkpoint.executions;
        }
        Ok(engine)
    }

    pub fn transaction(&self, edit: impl FnOnce(&mut Transaction) -> Result<()>) -> Result<()> {
        self.transaction_as(EditContext::new("", "edit inputs"), edit)
    }

    pub fn transaction_as(
        &self,
        context: EditContext,
        edit: impl FnOnce(&mut Transaction) -> Result<()>,
    ) -> Result<()> {
        let initial = self.view();
        let mut tx = Transaction {
            scenario: initial.scenario.clone(),
            revision: Uuid::new_v4(),
            changed: BTreeSet::new(),
        };
        edit(&mut tx)?;
        if tx.changed.is_empty() {
            return Ok(());
        }

        let mut live = self.lock();
        check_view(&live.view, &initial)?;
        let changes = input_changes(&initial.scenario, &tx.scenario, tx.changed.iter());
        let invalidated = Arc::new(initial.graph.affected(tx.changed));
        Arc::make_mut(&mut live.cache).retain(|id, _| !invalidated.contains(id));
        let commit = Arc::new(Commit {
            id: Uuid::new_v4(),
            at: SystemTime::now(),
            context,
            previous_graph: initial.graph.revision().clone(),
            graph: initial.graph.revision().clone(),
            previous_structure: initial.structure,
            structure: initial.structure,
            previous_scenario: initial.scenario.revision(),
            scenario: tx.scenario.revision(),
            change: Change::Inputs(changes),
            invalidated,
        });
        live.view.scenario = tx.scenario;
        live.view.latest = None;
        live.view.execution = None;
        live.publish_commit(commit);
        Ok(())
    }

    /// Atomically replace current input values with a saved scenario for this graph.
    pub fn restore(&self, scenario: Scenario, context: EditContext) -> Result<Arc<Commit>> {
        let initial = self.view();
        let scenario = initial.graph.restore_scenario(scenario)?;
        // A restoration is a new revision even when it restores historical value revisions.
        let scenario = Scenario::attached(
            initial.graph.clone(),
            scenario.values().clone(),
            Uuid::new_v4(),
        );
        let touched: BTreeSet<_> = initial
            .scenario
            .values()
            .keys()
            .chain(scenario.values().keys())
            .cloned()
            .collect();
        let changes = input_changes(&initial.scenario, &scenario, touched.iter());
        let invalidated = Arc::new(initial.graph.affected(touched));
        let commit = Arc::new(Commit {
            id: Uuid::new_v4(),
            at: SystemTime::now(),
            context,
            previous_graph: initial.graph.revision().clone(),
            graph: initial.graph.revision().clone(),
            previous_structure: initial.structure,
            structure: initial.structure,
            previous_scenario: initial.scenario.revision(),
            scenario: scenario.revision(),
            change: Change::Inputs(changes),
            invalidated,
        });
        let mut live = self.lock();
        check_view(&live.view, &initial)?;
        live.view.scenario = scenario;
        live.view.latest = None;
        live.view.execution = None;
        live.cache = Arc::new(Cache::new());
        live.publish_commit(commit.clone());
        Ok(commit)
    }

    /// Open an immutable execution against the current graph and input state.
    /// Once opened, the run can be executed later or on a separate thread.
    pub fn begin_run(
        &self,
        request: RunRequest,
        settings: ExecutionSettings,
        force_full: bool,
    ) -> Result<PendingRun<C, M>> {
        let (structure, graph, scenario, cache, serial) = {
            let mut live = self.lock();
            live.next_run = live.next_run.checked_add(1).expect("run counter exhausted");
            let cache = (!force_full).then(|| live.cache.clone());
            (
                live.view.structure,
                live.view.graph.clone(),
                live.view.scenario.clone(),
                cache,
                live.next_run,
            )
        };
        let scenario_revision = scenario.revision();
        let mut prepared = Prepared::new(graph, scenario, request, settings, cache)?;
        prepared.structure = Some(structure);
        Ok(PendingRun {
            engine: self.clone(),
            structure,
            scenario: scenario_revision,
            serial,
            prepared,
        })
    }

    pub fn run(
        &self,
        request: RunRequest,
        settings: ExecutionSettings,
        force_full: bool,
    ) -> Result<CompletedRun> {
        self.begin_run(request, settings, force_full)
            .map(PendingRun::execute)
    }

    fn publish_candidate(
        &self,
        expected: Uuid,
        graph: Graph,
        config: C,
        model: M,
        context: EditContext,
        migrate: impl FnOnce(&mut Migration<'_>) -> Result<()>,
    ) -> Result<Arc<Commit>> {
        let (initial, retired) = {
            let live = self.lock();
            if live.view.structure != expected {
                return Err(conflict());
            }
            (live.view.clone(), live.retired.clone())
        };
        let plan = reconcile::prepare(&initial.graph, &initial.scenario, &graph, retired, migrate)?;
        let structure = Uuid::new_v4();
        let invalidated = Arc::new(plan.invalidated);
        let commit = Arc::new(Commit {
            id: Uuid::new_v4(),
            at: SystemTime::now(),
            context,
            previous_graph: initial.graph.revision().clone(),
            graph: graph.revision().clone(),
            previous_structure: initial.structure,
            structure,
            previous_scenario: initial.scenario.revision(),
            scenario: plan.scenario.revision(),
            change: Change::Structure(Box::new(plan.change)),
            invalidated: invalidated.clone(),
        });
        let mut live = self.lock();
        check_view(&live.view, &initial)?;
        Arc::make_mut(&mut live.cache).retain(|id, _| {
            graph.description().nodes.contains_key(id) && !invalidated.contains(id)
        });
        live.view = View {
            configuration: Arc::new(config),
            model: Arc::new(model),
            graph,
            structure,
            scenario: plan.scenario,
            latest: None,
            execution: None,
        };
        live.retired = plan.retired;
        live.publish_commit(commit.clone());
        Ok(commit)
    }
}

impl<C: Clone, M> Engine<C, M> {
    /// Edit a candidate configuration and publish it if compilation and migration succeed.
    pub fn edit(&self, edit: impl FnOnce(&mut C) -> Result<()>) -> Result<Arc<Commit>> {
        self.edit_with(EditContext::new("", "edit structure"), edit, |_| Ok(()))
    }

    /// Supply explicit migrations, for example to convert an input's schema or
    /// initialize a new required input in the same transaction.
    pub fn edit_with(
        &self,
        context: EditContext,
        edit: impl FnOnce(&mut C) -> Result<()>,
        migrate: impl FnOnce(&mut Migration<'_>) -> Result<()>,
    ) -> Result<Arc<Commit>> {
        let compile = self
            .compiler
            .as_ref()
            .ok_or_else(|| crate::state("engine has no configuration compiler"))?;
        let previous = self.view();
        let mut config = (*previous.configuration).clone();
        edit(&mut config)?;
        let (graph, model) = Graph::build(|builder| compile(builder, &config))?;
        self.publish_candidate(previous.structure, graph, config, model, context, migrate)
    }
}

/// A staged input-value edit.
pub struct Transaction {
    scenario: Scenario,
    revision: Uuid,
    changed: BTreeSet<NodeId>,
}

impl Transaction {
    pub fn get<T: Value>(&self, input: Input<T>) -> Result<&T> {
        self.scenario.get(input)
    }

    pub fn set<T: Value>(&mut self, input: Input<T>, value: T) -> Result<()> {
        let id = self
            .scenario
            .apply(input, Some(Arc::new(value)), self.revision)?;
        self.changed.insert(id);
        Ok(())
    }

    pub fn reset<T: Value>(&mut self, input: Input<T>) -> Result<()> {
        let id = self.scenario.apply(input, None, self.revision)?;
        self.changed.insert(id);
        Ok(())
    }
}

pub struct PendingRun<C = (), M = ()> {
    engine: Engine<C, M>,
    structure: Uuid,
    scenario: Uuid,
    serial: u64,
    prepared: Prepared,
}

#[derive(Clone)]
pub struct CompletedRun {
    pub execution: Execution,
    pub snapshot: Arc<Snapshot>,
    /// Whether this run became the engine's current result when it finished.
    pub published: bool,
}

impl<C, M> PendingRun<C, M> {
    pub fn execute(self) -> CompletedRun {
        let (mut execution, computed) = self.prepared.execute();
        let mut live = self.engine.lock();
        let current =
            live.view.structure == self.structure && live.view.scenario.revision() == self.scenario;
        let published = current && self.serial > live.published_run;
        execution.set_publication(published);
        let snapshot = execution.snapshot_arc();
        live.snapshots.push(snapshot.clone());
        if published {
            live.published_run = self.serial;
            let failures = snapshot
                .records
                .iter()
                .filter(|(_, record)| matches!(record.outcome, Outcome::Failed | Outcome::Blocked))
                .map(|(id, _)| id.clone());
            let invalid = live.view.graph.affected(failures);
            let cache = Arc::make_mut(&mut live.cache);
            cache.retain(|id, _| !invalid.contains(id));
            cache.extend(computed);
            live.view.latest = Some(snapshot.clone());
            live.view.execution = Some(Arc::new(execution.clone()));
            live.notify(Event {
                structure: self.structure,
                graph: snapshot.graph.revision.clone(),
                scenario: self.scenario,
                invalidated: Arc::new(BTreeSet::new()),
                kind: EventKind::RunPublished(snapshot.clone()),
            });
        }
        CompletedRun {
            execution,
            snapshot,
            published,
        }
    }
}

impl<C, M> Live<C, M> {
    fn notify(&mut self, event: Event) {
        self.subscribers
            .retain(|subscriber| subscriber.send(event.clone()).is_ok());
    }

    fn publish_commit(&mut self, commit: Arc<Commit>) {
        self.commits.push(commit.clone());
        self.revisions.push(self.view.retained_revision());
        self.notify(Event {
            structure: commit.structure,
            graph: commit.graph.clone(),
            scenario: commit.scenario,
            invalidated: commit.invalidated.clone(),
            kind: EventKind::Edited(commit),
        });
    }
}

fn conflict() -> Error {
    Error::Conflict(
        "model revision changed during transaction; retry against the current view".into(),
    )
}

fn check_view<C, M>(actual: &View<C, M>, expected: &View<C, M>) -> Result<()> {
    if actual.structure != expected.structure
        || actual.scenario.revision() != expected.scenario.revision()
    {
        return Err(conflict());
    }
    Ok(())
}

pub(super) fn input_changes<'a>(
    previous: &Scenario,
    current: &Scenario,
    ids: impl Iterator<Item = &'a NodeId>,
) -> Vec<InputChange> {
    ids.map(|id| InputChange {
        id: id.clone(),
        previous: previous.values().get(id).map(|value| value.revision),
        current: current.values().get(id).map(|value| value.revision),
    })
    .collect()
}

impl<C, M> View<C, M> {
    fn retained_revision(&self) -> Revision<C> {
        Revision {
            structure: self.structure,
            topology: self.graph.description_arc(),
            configuration: self.configuration.clone(),
            scenario: self.scenario.clone(),
        }
    }
}

fn validate_checkpoint<C>(checkpoint: &Checkpoint<C>) -> Result<()> {
    if checkpoint.format != CHECKPOINT_FORMAT {
        return Err(crate::state(format!(
            "unsupported checkpoint format {}",
            checkpoint.format
        )));
    }
    if checkpoint.revisions.len().checked_sub(1) != Some(checkpoint.commits.len()) {
        return Err(crate::state("invalid checkpoint revision history"));
    }
    for revision in &checkpoint.revisions {
        if revision.scenario.graph_revision() != &revision.topology.revision {
            return Err(crate::state(
                "checkpoint scenario and topology revisions disagree",
            ));
        }
    }
    for (pair, commit) in checkpoint.revisions.windows(2).zip(&checkpoint.commits) {
        let [a, b] = pair else { unreachable!() };
        if commit.previous_structure != a.structure
            || commit.structure != b.structure
            || commit.previous_scenario != a.scenario.revision()
            || commit.scenario != b.scenario.revision()
            || commit.previous_graph != a.topology.revision
            || commit.graph != b.topology.revision
        {
            return Err(crate::state(
                "checkpoint commit does not match its revisions",
            ));
        }
    }
    Ok(())
}
