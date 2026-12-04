use super::{
    Engine, Execution, ExecutionSettings, Migration, ParamState, RunRequest, Snapshot,
    StructureChange, execution::Prepared, reconcile, scenario::ParamEdit,
};
use crate::identity::occurrence;

use crate::{
    Error, Graph, GraphBuilder, NodeId, Param, Result, Value,
    graph::GraphRevision,
    persistence::{CHECKPOINT_FORMAT, Checkpoint, Revision},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, Receiver, SyncSender},
    },
    time::SystemTime,
};
use uuid::Uuid;

type Compiler<C, M> = dyn Fn(&mut GraphBuilder, &C) -> Result<M> + Send + Sync;

/// Attribute an param or structural transaction to a caller and command.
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
pub struct ParamChange {
    pub id: NodeId,
    pub previous: Option<Uuid>,
    pub current: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    Params(Vec<ParamChange>),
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

/// An atomically observed model, its typed interface, and param state.
pub struct View<C, M> {
    pub configuration: Arc<C>,
    pub model: Arc<M>,
    pub graph: Graph,
    pub structure: Uuid,
    pub scenario: ParamState,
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
    retention: LiveRetention,
    subscribers: Vec<SyncSender<Event>>,
    commits: VecDeque<Arc<Commit>>,
    revisions: VecDeque<Revision<C>>,
    snapshots: VecDeque<Arc<Snapshot>>,
    retired: reconcile::Retired,
    next_run: u64,
    published_run: u64,
}

/// Entry limits for the optional live history client. The current view is
/// always available. Callers retaining views or executions own those references.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveRetention {
    pub cache_entries: usize,
    pub commits: usize,
    pub executions: usize,
    pub subscriber_backlog: usize,
}

impl Default for LiveRetention {
    fn default() -> Self {
        Self {
            cache_entries: 16_384,
            commits: 256,
            executions: 256,
            subscriber_backlog: 64,
        }
    }
}

/// Optional live publication and history for applications with an active model.
pub struct LiveHistory<C = (), M = ()> {
    live: Arc<Mutex<Live<C, M>>>,
    compiler: Option<Arc<Compiler<C, M>>>,
    engine: Engine,
}

impl<C, M> Clone for LiveHistory<C, M> {
    fn clone(&self) -> Self {
        Self {
            live: self.live.clone(),
            compiler: self.compiler.clone(),
            engine: self.engine.clone(),
        }
    }
}

impl LiveHistory {
    pub fn new(graph: Graph) -> Result<Self> {
        Self::new_with_retention(graph, LiveRetention::default())
    }

    pub fn new_with_retention(graph: Graph, retention: LiveRetention) -> Result<Self> {
        let scenario = ParamState::with_defaults(&graph)?;
        Ok(Self::from_parts(graph, (), (), scenario, None, retention))
    }

    pub fn with_scenario(graph: Graph, scenario: ParamState) -> Result<Self> {
        let scenario = scenario.restore(&graph)?;
        Ok(Self::from_parts(
            graph,
            (),
            (),
            scenario,
            None,
            LiveRetention::default(),
        ))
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

impl<C, M> LiveHistory<C, M> {
    /// Build a live model with one authoritative structural configuration.
    /// The compiler is used for the initial build and every structural edit.
    pub fn configured(
        config: C,
        compile: impl Fn(&mut GraphBuilder, &C) -> Result<M> + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::configured_with_retention(config, compile, LiveRetention::default())
    }

    pub fn configured_with_retention(
        config: C,
        compile: impl Fn(&mut GraphBuilder, &C) -> Result<M> + Send + Sync + 'static,
        retention: LiveRetention,
    ) -> Result<Self> {
        let (graph, model) = Graph::build(|builder| compile(builder, &config))?;
        let scenario = ParamState::with_defaults(&graph)?;
        Ok(Self::from_parts(
            graph,
            config,
            model,
            scenario,
            Some(Arc::new(compile)),
            retention,
        ))
    }

    fn from_parts(
        graph: Graph,
        config: C,
        model: M,
        scenario: ParamState,
        compiler: Option<Arc<Compiler<C, M>>>,
        retention: LiveRetention,
    ) -> Self {
        Self::from_view(
            View {
                configuration: Arc::new(config),
                model: Arc::new(model),
                graph,
                structure: occurrence(),
                scenario,
                latest: None,
                execution: None,
            },
            compiler,
            retention,
        )
    }

    fn from_view(
        view: View<C, M>,
        compiler: Option<Arc<Compiler<C, M>>>,
        retention: LiveRetention,
    ) -> Self {
        let initial = view.retained_revision();
        Self {
            live: Arc::new(Mutex::new(Live {
                view,
                retention,
                subscribers: Vec::new(),
                commits: VecDeque::new(),
                snapshots: VecDeque::new(),
                revisions: VecDeque::from([initial]),
                retired: reconcile::Retired::default(),
                next_run: 0,
                published_run: 0,
            })),
            compiler,
            engine: Engine::with_cache_capacity(retention.cache_entries),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Live<C, M>> {
        self.live.lock().expect("engine lock poisoned")
    }

    pub fn view(&self) -> View<C, M> {
        self.lock().view.clone()
    }

    /// Sample the cache and active requests for this live engine.
    pub fn memory_usage(&self) -> Result<super::EngineMemoryUsage> {
        self.engine.memory_usage()
    }

    /// Subscribe atomically with observing the current view. An observer that
    /// fills its backlog is disconnected and can subscribe again for a new view.
    pub fn subscribe(&self) -> (View<C, M>, Receiver<Event>) {
        let mut live = self.lock();
        let (sender, receiver) = mpsc::sync_channel(live.retention.subscriber_backlog);
        live.subscribers.push(sender);
        (live.view.clone(), receiver)
    }

    pub fn history(&self) -> Vec<Arc<Commit>> {
        self.lock().commits.iter().cloned().collect()
    }

    pub fn executions(&self) -> Vec<Arc<Snapshot>> {
        self.lock().snapshots.iter().cloned().collect()
    }

    pub fn revision_history(&self) -> Vec<Revision<C>> {
        self.lock().revisions.iter().map(Revision::clone).collect()
    }

    /// Capture the current state and history together. Serialization requires
    /// registered codecs for all stored param types and a serializable configuration.
    pub fn checkpoint(&self) -> Checkpoint<C> {
        let live = self.lock();
        Checkpoint {
            format: CHECKPOINT_FORMAT,
            revisions: live.revisions.iter().map(Revision::clone).collect(),
            commits: live.commits.iter().cloned().collect(),
            executions: live.snapshots.iter().cloned().collect(),
            latest: live
                .view
                .latest
                .as_ref()
                .filter(|latest| {
                    !live
                        .snapshots
                        .iter()
                        .any(|snapshot| snapshot.id == latest.id)
                })
                .cloned(),
            retired: Some(live.retired.clone()),
        }
    }

    /// Restore the latest state of a checkpoint with a compatible compiler.
    pub fn reopen(
        checkpoint: Checkpoint<C>,
        compile: impl Fn(&mut GraphBuilder, &C) -> Result<M> + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::reopen_with_retention(checkpoint, compile, LiveRetention::default())
    }

    pub fn reopen_with_retention(
        checkpoint: Checkpoint<C>,
        compile: impl Fn(&mut GraphBuilder, &C) -> Result<M> + Send + Sync + 'static,
        retention: LiveRetention,
    ) -> Result<Self> {
        validate_checkpoint(&checkpoint)?;
        let revision = checkpoint.current().unwrap();
        let config = revision.configuration.clone();
        let (graph, model) = Graph::build(|builder| compile(builder, &config))?;
        if graph.revision() != &revision.topology.revision
            || graph.revision() != &revision.topology.as_ref().clone().fingerprint()?
        {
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
        let retired = checkpoint
            .retired
            .unwrap_or_else(|| reconcile::Retired::from_history(&checkpoint.commits));
        retired.validate(&view.graph)?;
        let engine = Self::from_view(view, Some(Arc::new(compile)), retention);
        let prune_commits = checkpoint.commits.len().saturating_sub(retention.commits);
        let prune_executions = checkpoint
            .executions
            .len()
            .saturating_sub(retention.executions);
        let revisions = checkpoint
            .revisions
            .into_iter()
            .skip(prune_commits)
            .collect();
        let commits = checkpoint.commits.into_iter().skip(prune_commits).collect();
        let snapshots = checkpoint
            .executions
            .into_iter()
            .skip(prune_executions)
            .collect();
        {
            let mut live = engine.lock();
            live.retired = retired;
            live.revisions = revisions;
            live.commits = commits;
            live.snapshots = snapshots;
        }
        Ok(engine)
    }

    pub fn transaction(&self, edit: impl FnOnce(&mut LiveTransaction) -> Result<()>) -> Result<()> {
        self.transaction_as(EditContext::new("", "edit params"), edit)
    }

    pub fn transaction_as(
        &self,
        context: EditContext,
        edit: impl FnOnce(&mut LiveTransaction) -> Result<()>,
    ) -> Result<()> {
        let initial = self.view();
        let mut tx = LiveTransaction {
            scenario: initial.scenario.clone(),
            changed: BTreeSet::new(),
            invalidated: BTreeSet::new(),
        };
        tx.scenario.set_revision(occurrence());
        edit(&mut tx)?;
        if tx.changed.is_empty() && tx.invalidated.is_empty() {
            return Ok(());
        }
        tx.scenario.validate(&initial.graph)?;

        let changes = param_changes(&initial.scenario, &tx.scenario, tx.changed.iter());
        let invalidated = Arc::new(
            initial
                .graph
                .affected(tx.changed.into_iter().chain(tx.invalidated)),
        );
        let commit = Arc::new(Commit {
            id: occurrence(),
            at: SystemTime::now(),
            context,
            previous_graph: initial.graph.revision().clone(),
            graph: initial.graph.revision().clone(),
            previous_structure: initial.structure,
            structure: initial.structure,
            previous_scenario: initial.scenario.revision(),
            scenario: tx.scenario.revision(),
            change: Change::Params(changes),
            invalidated,
        });
        self.publish_params(&initial, tx.scenario, commit)?;
        Ok(())
    }

    /// Atomically replace current param values with a saved scenario for this graph.
    pub fn restore(&self, scenario: ParamState, context: EditContext) -> Result<Arc<Commit>> {
        let initial = self.view();
        let mut scenario = scenario.restore(&initial.graph)?;
        scenario.set_lineage(initial.scenario.lineage());
        // A restoration is a new revision even when it restores historical value revisions.
        scenario.set_revision(occurrence());
        let touched: BTreeSet<_> = initial
            .scenario
            .values()
            .keys()
            .chain(scenario.values().keys())
            .cloned()
            .collect();
        let changes = param_changes(&initial.scenario, &scenario, touched.iter());
        let invalidated = Arc::new(initial.graph.affected(touched));
        let commit = Arc::new(Commit {
            id: occurrence(),
            at: SystemTime::now(),
            context,
            previous_graph: initial.graph.revision().clone(),
            graph: initial.graph.revision().clone(),
            previous_structure: initial.structure,
            structure: initial.structure,
            previous_scenario: initial.scenario.revision(),
            scenario: scenario.revision(),
            change: Change::Params(changes),
            invalidated,
        });
        self.publish_params(&initial, scenario, commit.clone())?;
        Ok(commit)
    }

    fn publish_params(
        &self,
        initial: &View<C, M>,
        scenario: ParamState,
        commit: Arc<Commit>,
    ) -> Result<()> {
        let mut live = self.lock();
        check_view(&live.view, initial)?;
        let prior = std::mem::replace(&mut live.view.scenario, scenario);
        let latest = live.view.latest.take();
        let execution = live.view.execution.take();
        let pruned = live.publish_commit(commit);
        drop(live);
        drop((prior, latest, execution, pruned));
        Ok(())
    }

    /// Open an immutable execution against the current graph and param state.
    /// Once opened, the run can be executed later or on a separate thread.
    pub fn begin_run(
        &self,
        request: RunRequest,
        settings: ExecutionSettings,
        force_full: bool,
    ) -> Result<PendingRun<C, M>> {
        let (structure, graph, scenario, serial) = {
            let mut live = self.lock();
            live.next_run = live.next_run.checked_add(1).expect("run counter exhausted");
            (
                live.view.structure,
                live.view.graph.clone(),
                live.view.scenario.clone(),
                live.next_run,
            )
        };
        let cache = if force_full {
            None
        } else {
            self.engine.capture_cache(scenario.lineage())?
        };
        let scenario_revision = scenario.revision();
        let mut prepared = Prepared::new(graph, scenario, request, settings, cache)?;
        prepared.structure = Some(structure);
        self.engine.track_request(&prepared)?;
        Ok(PendingRun {
            engine: self.clone(),
            structure,
            scenario: scenario_revision,
            serial,
            prepared,
            archive: true,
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
        let plan = reconcile::prepare(
            &initial.graph,
            &initial.scenario,
            &graph,
            retired,
            migrate,
            |_| Ok(BTreeSet::new()),
        )?;
        let structure = occurrence();
        let invalidated = Arc::new(plan.invalidated);
        let commit = Arc::new(Commit {
            id: occurrence(),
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
        let previous = std::mem::replace(
            &mut live.view,
            View {
                configuration: Arc::new(config),
                model: Arc::new(model),
                graph,
                structure,
                scenario: plan.scenario,
                latest: None,
                execution: None,
            },
        );
        live.retired = plan.retired;
        let pruned = live.publish_commit(commit.clone());
        drop(live);
        drop((previous, pruned));
        Ok(commit)
    }
}

impl<C: Clone, M> LiveHistory<C, M> {
    /// Edit a candidate configuration and publish it if compilation and migration succeed.
    pub fn edit(&self, edit: impl FnOnce(&mut C) -> Result<()>) -> Result<Arc<Commit>> {
        self.edit_with(EditContext::new("", "edit structure"), edit, |_| Ok(()))
    }

    /// Supply explicit migrations, for example to convert an param's schema or
    /// initialize a new required param in the same transaction.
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

/// A staged param-value edit.
pub struct LiveTransaction {
    scenario: ParamState,
    changed: BTreeSet<NodeId>,
    invalidated: BTreeSet<NodeId>,
}

impl LiveTransaction {
    pub fn get<T: Value>(&self, param: Param<T>) -> Result<&T> {
        self.scenario.get(param)
    }

    pub fn set<T: Value>(&mut self, param: Param<T>, value: T) -> Result<()> {
        let id = self
            .scenario
            .stage(param, ParamEdit::Set(value), self.scenario.revision())?;
        self.changed.insert(id);
        Ok(())
    }

    pub fn reset<T: Value>(&mut self, param: Param<T>) -> Result<()> {
        let id = self
            .scenario
            .stage(param, ParamEdit::Reset, self.scenario.revision())?;
        self.changed.insert(id);
        Ok(())
    }

    pub fn clear<T: Value>(&mut self, param: Param<T>) -> Result<()> {
        let id = self
            .scenario
            .stage(param, ParamEdit::Clear, self.scenario.revision())?;
        self.changed.insert(id);
        Ok(())
    }

    /// Request a fresh result for this computed node when it is next demanded.
    pub fn invalidate<T: Value>(&mut self, node: impl Into<crate::Node<T>>) -> Result<()> {
        let id = self.scenario.graph()?.node_id(node)?.clone();
        self.invalidate_id(&id)
    }

    pub fn invalidate_id(&mut self, id: &NodeId) -> Result<()> {
        if !self.invalidated.contains(id) {
            self.scenario.invalidate(id)?;
            self.invalidated.insert(id.clone());
        }
        Ok(())
    }
}

pub struct PendingRun<C = (), M = ()> {
    engine: LiveHistory<C, M>,
    structure: Uuid,
    scenario: Uuid,
    serial: u64,
    prepared: Prepared,
    archive: bool,
}

#[derive(Clone)]
pub struct CompletedRun {
    pub execution: Execution,
    pub snapshot: Arc<Snapshot>,
    /// Whether this run became the engine's current result when it finished.
    pub published: bool,
}

impl<C, M> PendingRun<C, M> {
    /// Choose whether live history stores an encoded archive. The default live
    /// policy archives retained values. Evidence-only history can still return
    /// typed results through `CompletedRun::execution`.
    pub fn retain_archive(mut self, archive: bool) -> Self {
        self.archive = archive;
        self
    }

    pub fn execute(self) -> CompletedRun {
        let (mut execution, computed) = self.prepared.execute();
        self.engine
            .engine
            .store_cache(
                execution
                    .evidence()
                    .lineage
                    .expect("current executions carry a lineage"),
                computed,
            )
            .expect("engine cache lock poisoned");
        if self.archive {
            execution.archive();
        }
        let mut live = self.engine.lock();
        let current =
            live.view.structure == self.structure && live.view.scenario.revision() == self.scenario;
        let published = current && self.serial > live.published_run;
        execution.set_publication(published);
        let snapshot = execution.snapshot_arc(self.archive);
        live.snapshots.push_back(snapshot.clone());
        let pruned = if live.snapshots.len() > live.retention.executions {
            live.snapshots.pop_front()
        } else {
            None
        };
        let previous = if published {
            live.published_run = self.serial;
            let latest = live.view.latest.replace(snapshot.clone());
            let execution = live.view.execution.replace(Arc::new(execution.clone()));
            live.notify(Event {
                structure: self.structure,
                graph: snapshot.graph.revision.clone(),
                scenario: self.scenario,
                invalidated: Arc::new(BTreeSet::new()),
                kind: EventKind::RunPublished(snapshot.clone()),
            });
            Some((latest, execution))
        } else {
            None
        };
        drop(live);
        drop((previous, pruned));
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
            .retain(|subscriber| subscriber.try_send(event.clone()).is_ok());
    }

    fn publish_commit(&mut self, commit: Arc<Commit>) -> Option<Revision<C>> {
        self.commits.push_back(commit.clone());
        self.revisions.push_back(self.view.retained_revision());
        self.notify(Event {
            structure: commit.structure,
            graph: commit.graph.clone(),
            scenario: commit.scenario,
            invalidated: commit.invalidated.clone(),
            kind: EventKind::Edited(commit),
        });
        if self.commits.len() > self.retention.commits {
            self.commits.pop_front();
            return self.revisions.pop_front();
        }
        None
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

pub(in crate::engine) fn param_changes<'a>(
    previous: &ParamState,
    current: &ParamState,
    ids: impl Iterator<Item = &'a NodeId>,
) -> Vec<ParamChange> {
    ids.map(|id| ParamChange {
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
