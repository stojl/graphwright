use graphwright_session::core::{
    Engine, Error, ExecutionContext, GraphBuilder, Node, Param, Result,
    engine::{ModelDefinition, ResultState},
    graph::NodeOptions,
    persistence::{SavedResultState, ScenarioArtifact, read_json},
};
use graphwright_session::{Demand, Session, Status, View};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(5);

struct Read {
    input: u32,
    reply: Sender<std::result::Result<u32, &'static str>>,
}

struct Reader {
    reads: Sender<Read>,
    local_calls: Arc<AtomicUsize>,
}

impl Reader {
    fn read(&self, input: u32) -> std::result::Result<u32, &'static str> {
        let (reply, result) = mpsc::channel();
        self.reads
            .send(Read { input, reply })
            .map_err(|_| "reader disconnected")?;
        result
            .recv_timeout(TIMEOUT)
            .map_err(|_| "reader timed out")?
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Config {
    add_group: bool,
}

struct Model {
    input: Param<u32>,
    budget: Param<u32>,
    remote: Node<u32>,
    local: Node<u32>,
    double: Node<u32>,
    increment: Node<u32>,
    group_size: Option<Param<u32>>,
}

impl ModelDefinition for Model {
    type Config = Config;

    fn build(builder: &mut GraphBuilder, config: Config) -> Result<Self> {
        let root = builder.root("test", "test", "test-model@1")?;
        let input = builder.param(&root, "input", "input", Some(1), Default::default())?;
        let budget = builder.param(&root, "budget", "budget", Some(100), Default::default())?;
        let remote = builder.reserve(&root, "remote", "remote", NodeOptions::new("remote@1"))?;
        let local = builder.reserve(&root, "local", "local", NodeOptions::new("local@1"))?;
        let reader = builder.context().resource::<Reader>()?;
        let calls = reader.local_calls.clone();
        builder.operation_binding(remote, "Reader::read")?;
        builder.try_define(remote, (input,), move |input: &u32| reader.read(*input))?;
        builder.define(local, (input,), move |input: &u32| {
            calls.fetch_add(1, Ordering::SeqCst);
            input + 10
        })?;
        builder.publish(&root, local)?;
        let double = builder.compute(
            &root,
            "double",
            NodeOptions::new("double@1"),
            (remote,),
            |value: &u32| value * 2,
        )?;
        let increment = builder.compute(
            &root,
            "increment",
            NodeOptions::new("increment@1"),
            (remote,),
            |value: &u32| value + 1,
        )?;
        builder.publish(&root, increment)?;
        let group_size = if config.add_group {
            let group = builder.module(&root, "group", "group", "test-group@1")?;
            Some(builder.param(&group, "size", "size", None, Default::default())?)
        } else {
            None
        };
        Ok(Self {
            input,
            budget,
            remote,
            local,
            double,
            increment,
            group_size,
        })
    }
}

struct Harness {
    session: Session<Model>,
    engine: Engine,
    reads: Receiver<Read>,
    updates: Receiver<()>,
    local_calls: Arc<AtomicUsize>,
}

impl Harness {
    fn new() -> Result<Self> {
        Self::with_limits(4, 128)
    }

    fn with_limits(workers: usize, capacity: usize) -> Result<Self> {
        let local_calls = Arc::new(AtomicUsize::new(0));
        let (reads_tx, reads) = mpsc::channel();
        let ctx = ExecutionContext::new().with_resource(
            Reader {
                reads: reads_tx,
                local_calls: local_calls.clone(),
            },
            "test-reader@1",
        )?;
        let engine = Engine::with_context(ctx);
        let scenario = engine.create::<Model>(Config::default())?;
        let (updates_tx, updates) = mpsc::channel();
        let session =
            Session::with_limits(engine.clone(), scenario, workers, capacity, move || {
                let _ = updates_tx.send(());
            })?;
        Ok(Self {
            session,
            engine,
            reads,
            updates,
            local_calls,
        })
    }

    fn until(&self, mut condition: impl FnMut(&View<Model>) -> bool) -> Arc<View<Model>> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let view = self.session.view();
            if condition(&view) {
                return view;
            }
            self.updates
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("expected view was not published");
        }
    }

    fn read(&self, input: u32) -> Read {
        let read = self
            .reads
            .recv_timeout(TIMEOUT)
            .expect("reader was not called");
        assert_eq!(read.input, input);
        read
    }
}

fn demand(view: &View<Model>, node: Node<u32>) -> Demand {
    let mut demand = view.demand();
    demand.request(node).unwrap();
    demand
}

#[test]
fn independent_target_publishes_before_the_gate_in_same_and_later_demand() -> Result<()> {
    for together in [true, false] {
        let fixture = Harness::with_limits(2, 4)?;
        let session = &fixture.session;
        let view = session.view();
        let Model { local, remote, .. } = *view.model();
        let mut requested = demand(&view, remote);
        if together {
            requested.request(local)?;
        }
        session.submit(requested)?;
        let read = fixture.read(1);
        if !together {
            assert!(matches!(
                session.view().result(local)?.status,
                Status::Missing
            ));
            session.submit(demand(&view, local))?;
        }
        let partial = fixture.until(|view| view.result(local).unwrap().current() == Some(&11));
        assert!(matches!(partial.result(remote)?.status, Status::Running));
        assert!(matches!(view.result(local)?.status, Status::Missing));
        read.reply.send(Err("offline")).unwrap();
        let settled = fixture
            .until(|view| matches!(view.result(remote).unwrap().status, Status::Failed { .. }));
        assert_eq!(settled.result(local)?.current(), Some(&11));
        assert_eq!(fixture.local_calls.load(Ordering::SeqCst), 1);
    }
    Ok(())
}

#[test]
fn shared_dependencies_park_and_keep_the_same_occurrence_for_all_consumers() -> Result<()> {
    let fixture = Harness::with_limits(2, 8)?;
    let session = &fixture.session;
    let view = session.view();
    let Model {
        local,
        remote,
        double,
        increment,
        ..
    } = *view.model();
    session.submit(demand(&view, remote))?;
    let read = fixture.read(1);
    let mut shared = demand(&view, double);
    shared.request(increment)?;
    session.submit(shared)?;
    session.submit(demand(&view, local))?;
    let partial = fixture.until(|view| view.result(local).unwrap().current() == Some(&11));
    for node in [double, increment] {
        assert!(matches!(partial.result(node)?.status, Status::Waiting));
    }
    let stats = session.scheduler_stats();
    println!("overlapping gate: {stats:?}");
    assert!(stats.peak_active <= stats.workers);
    assert!(stats.peak_queued <= stats.capacity);
    read.reply.send(Ok(15)).unwrap();
    let settled = fixture.until(|view| {
        [remote, double, increment]
            .into_iter()
            .all(|node| view.result(node).unwrap().current().is_some())
    });
    let lookup = settled.result(remote)?.provenance.unwrap();
    for (node, expected) in [(double, 30), (increment, 16)] {
        let result = settled.result(node)?;
        let origin = result.provenance.unwrap();
        assert_eq!(result.current(), Some(&expected));
        assert_eq!(origin.dependencies[0].value_revision, lookup.value_revision);
        assert_eq!(origin.dependency_producers[0], lookup.execution);
    }
    assert!(matches!(
        fixture.reads.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    Ok(())
}

#[test]
fn superseded_acquisition_is_reused_but_refresh_takes_a_new_generation() -> Result<()> {
    let fixture = Harness::with_limits(2, 8)?;
    let session = &fixture.session;
    let initial = session.view();
    session.submit(demand(&initial, initial.model().remote))?;
    let old = fixture.read(1);
    for budget in [200, 300] {
        let view = session.view();
        session.edit(view.token(), |tx| tx.set(view.model().budget, budget))?;
    }
    let active = session.view();
    let mut requested = demand(&active, active.model().remote);
    requested.request(active.model().local)?;
    session.submit(requested)?;
    fixture.until(|view| view.result(view.model().local).unwrap().current() == Some(&11));
    assert!(matches!(
        fixture.reads.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    old.reply.send(Ok(18)).unwrap();
    let ready =
        fixture.until(|view| view.result(view.model().remote).unwrap().current() == Some(&18));
    assert_eq!(ready.token(), active.token());
    assert!(matches!(
        fixture.reads.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    let remote = ready.model().remote;
    session.edit(ready.token(), |tx| tx.invalidate(remote))?;
    let refreshed = session.view();
    assert_eq!(refreshed.result(remote)?.outdated.unwrap().value, &18);
    session.submit(demand(&refreshed, remote))?;
    fixture.read(1).reply.send(Ok(21)).unwrap();
    fixture.until(|view| view.result(remote).unwrap().current() == Some(&21));
    Ok(())
}

#[test]
fn independent_request_snapshots_duplicate_the_held_acquisition() -> Result<()> {
    let fixture = Harness::new()?;
    let view = fixture.session.view();
    let evaluate = |node| {
        let scenario = view.scenario().clone();
        let engine = fixture.engine.clone();
        std::thread::spawn(move || {
            let execution = engine.evaluate(&scenario, node)?;
            Ok::<_, Error>(*execution.get(node)?)
        })
    };
    let first = evaluate(view.model().double);
    let first_read = fixture.read(1);
    let second = evaluate(view.model().increment);
    let second_read = fixture.read(1);
    first_read.reply.send(Ok(7)).unwrap();
    second_read.reply.send(Ok(8)).unwrap();
    assert_eq!(first.join().unwrap()?, 14);
    assert_eq!(second.join().unwrap()?, 9);
    Ok(())
}

#[test]
fn obsolete_queued_requests_are_dropped_at_the_capacity_limit() -> Result<()> {
    let fixture = Harness::with_limits(1, 2)?;
    let session = &fixture.session;
    let initial = session.view();
    session.submit(demand(&initial, initial.model().remote))?;
    let obsolete = fixture.read(1);
    session.submit(demand(&initial, initial.model().local))?;
    session.submit(demand(&initial, initial.model().double))?;
    assert_eq!(session.scheduler_stats().queued, 1);
    assert!(matches!(
        session.view().result(initial.model().double)?.status,
        Status::Missing
    ));
    session.edit(initial.token(), |tx| tx.set(initial.model().input, 2))?;
    let current = session.view();
    session.submit(demand(&current, current.model().remote))?;
    obsolete.reply.send(Err("obsolete")).unwrap();
    fixture.read(2).reply.send(Ok(20)).unwrap();
    fixture.until(|view| view.result(view.model().remote).unwrap().current() == Some(&20));
    let stats = session.scheduler_stats();
    assert_eq!(stats.peak_active, 1);
    assert_eq!(stats.peak_queued, 1);
    assert_eq!(fixture.local_calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[test]
fn completions_during_candidate_preparation_keep_their_origin() -> Result<()> {
    let fixture = Harness::new()?;
    let session = &fixture.session;
    let before = session.view();
    let remote = before.model().remote;
    session.submit(demand(&before, remote))?;
    let read = fixture.read(1);
    let mut origin = None;
    session.edit(before.token(), |tx| {
        tx.set(before.model().budget, 300)?;
        read.reply.send(Ok(22)).unwrap();
        let during = fixture.until(|view| view.result(remote).unwrap().current() == Some(&22));
        origin = during.result(remote)?.provenance.cloned();
        assert_eq!(during.token(), before.token());
        Ok(())
    })?;
    let accepted = session.view();
    let result = accepted.result(remote)?;
    assert_eq!(result.current(), Some(&22));
    assert_eq!(result.provenance, origin.as_ref());
    assert_ne!(before.token().scenario, accepted.token().scenario);
    Ok(())
}

#[test]
fn shutdown_lets_a_running_operation_exit_without_delivering_a_diagnostic() -> Result<()> {
    let Harness {
        session,
        reads,
        updates,
        ..
    } = Harness::new()?;
    let view = session.view();
    session.submit(demand(&view, view.model().remote))?;
    let read = reads.recv_timeout(TIMEOUT).unwrap();
    while updates.try_recv().is_ok() {}
    drop(session);
    read.reply.send(Err("late offline")).unwrap();
    assert_eq!(
        updates.recv_timeout(TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    assert!(matches!(
        view.result(view.model().remote)?.status,
        Status::Missing
    ));
    Ok(())
}

#[test]
fn views_keep_queued_running_failed_and_ready_work_coherent() -> Result<()> {
    let fixture = Harness::new()?;
    let session = &fixture.session;
    let viewed = session.view();
    let Model { remote, local, .. } = *viewed.model();
    assert!(matches!(viewed.result(remote)?.status, Status::Missing));

    session.submit(demand(&viewed, remote))?;
    let read = fixture.read(1);
    let running = session.view();
    assert!(matches!(running.result(remote)?.status, Status::Running));
    assert!(matches!(viewed.result(remote)?.status, Status::Missing));
    assert_eq!(viewed.token(), running.token());
    for _ in 0..10 {
        let mut requested = demand(&viewed, remote);
        requested.request(local)?;
        requested.request(local)?;
        session.submit(requested)?;
    }
    let independent =
        fixture.until(|view| matches!(view.result(local).unwrap().status, Status::Ready(&11)));
    assert!(matches!(
        independent.result(remote)?.status,
        Status::Running
    ));
    read.reply.send(Err("offline")).unwrap();

    let failed =
        fixture.until(|view| matches!(view.result(remote).unwrap().status, Status::Failed { .. }));
    assert!(matches!(
        failed.result(remote)?.status,
        Status::Failed {
            outcome: Some(ResultState::Failed),
            message: Some("offline")
        }
    ));
    for _ in 0..10 {
        session.submit(demand(&failed, remote))?;
        assert!(matches!(
            session.view().result(remote)?.status,
            Status::Failed { .. }
        ));
    }

    session.retry(demand(&failed, remote))?;
    let retry = fixture.read(1);
    session.retry(demand(&failed, remote))?;
    retry.reply.send(Ok(14)).unwrap();
    let ready =
        fixture.until(|view| matches!(view.result(remote).unwrap().status, Status::Ready(&14)));
    assert!(matches!(ready.result(local)?.status, Status::Ready(&11)));
    assert!(matches!(
        failed.result(remote)?.status,
        Status::Failed { .. }
    ));
    assert_eq!(fixture.local_calls.load(Ordering::SeqCst), 1);

    session.edit(ready.token(), |tx| tx.invalidate(remote))?;
    let refreshed = session.view();
    assert!(matches!(refreshed.result(remote)?.status, Status::Missing));
    let old = refreshed.result(remote)?.outdated.unwrap();
    assert_eq!((*old.value, old.scenario), (14, ready.token().scenario));

    // A render can demand several heterogeneous or independent targets at once.
    let mut requested = demand(&refreshed, local);
    requested.request(remote)?;
    session.submit(requested)?;
    let refresh = fixture.read(1);
    assert!(matches!(
        session.view().result(local)?.status,
        Status::Ready(&11)
    ));
    refresh.reply.send(Ok(18)).unwrap();
    let current =
        fixture.until(|view| matches!(view.result(remote).unwrap().status, Status::Ready(&18)));
    assert!(current.result(remote)?.outdated.is_none());
    assert!(matches!(current.result(local)?.status, Status::Ready(&11)));
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Param,
    Structure,
    SameFile,
    SameScenario,
}

#[test]
fn late_work_is_discarded_after_edits_structure_and_replacement() -> Result<()> {
    for change in [
        Change::Param,
        Change::Structure,
        Change::SameFile,
        Change::SameScenario,
    ] {
        let fixture = Harness::new()?;
        let session = &fixture.session;
        let file = ArtifactFile::new();
        if matches!(change, Change::SameFile) {
            session.save(&session.view(), &file.0)?;
            session.open(session.view().token(), &file.0)?;
        }
        let viewed = session.view();
        session.submit(demand(&viewed, viewed.model().remote))?;
        let mut obsolete = Some(fixture.read(1));

        let expected_input = match change {
            Change::Param => {
                session.edit(viewed.token(), |tx| tx.set(viewed.model().input, 2))?;
                2
            }
            Change::Structure => {
                session.reconfigure(
                    viewed.token(),
                    |config| {
                        config.add_group = true;
                        Ok(())
                    },
                    |tx| tx.set(tx.model().group_size.unwrap(), 7),
                )?;
                1
            }
            Change::SameFile => {
                session.open(viewed.token(), &file.0)?;
                1
            }
            Change::SameScenario => {
                session.replace(viewed.token(), |_| Ok(viewed.scenario().clone()))?;
                1
            }
        };
        let next = session.view();
        assert_ne!(viewed.token(), next.token(), "{change:?}");
        if matches!(change, Change::SameFile | Change::SameScenario) {
            assert_ne!(viewed.token().generation, next.token().generation);
            assert_eq!(viewed.scenario().lineage(), next.scenario().lineage());
        } else {
            assert_eq!(viewed.token().generation, next.token().generation);
        }
        if matches!(change, Change::Structure) {
            assert_eq!(next.get(next.model().group_size.unwrap())?, &7);
            assert_ne!(next.token().graph, viewed.token().graph);
        }
        if matches!(change, Change::SameScenario) {
            assert_eq!(viewed.token().scenario, next.token().scenario);
            assert_eq!(viewed.token().graph, next.token().graph);
        }
        assert!(matches!(
            session.edit(viewed.token(), |_| panic!("stale command prepared")),
            Err(Error::Conflict(_))
        ));
        assert!(matches!(
            session.submit(demand(&viewed, viewed.model().remote)),
            Err(Error::Conflict(_))
        ));
        if viewed.token().graph != next.token().graph {
            assert!(next.demand().request(viewed.model().remote).is_err());
        }

        let remote = next.model().remote;
        session.submit(demand(&next, remote))?;
        if matches!(change, Change::Structure) {
            // Same complete key. A failed operation is not inherited across
            // scenarios, even when the new request joined the old flight.
            obsolete
                .take()
                .unwrap()
                .reply
                .send(Err("obsolete"))
                .unwrap();
        }
        let current = fixture.read(expected_input);
        let running = session.view();
        assert!(matches!(running.result(remote)?.status, Status::Running));
        assert!(running.result(remote)?.outdated.is_none());
        assert_eq!(running.get(running.model().input)?, &expected_input);
        current.reply.send(Ok(42)).unwrap();
        fixture.until(|view| matches!(view.result(remote).unwrap().status, Status::Ready(&42)));
        if let Some(obsolete) = obsolete {
            let result = if matches!(change, Change::Param) {
                Err("obsolete")
            } else {
                Ok(99)
            };
            obsolete.reply.send(result).unwrap();
        }
        let deadline = Instant::now() + TIMEOUT;
        while session.scheduler_stats().active > 0 {
            assert!(Instant::now() < deadline, "late work did not finish");
            std::thread::yield_now();
        }
        let active = session.view();
        assert_eq!(active.result(remote)?.current(), Some(&42));
        assert!(active.result(remote)?.diagnostic().is_none());
    }
    Ok(())
}

#[test]
fn commands_recheck_at_publication_and_restore_atomically() -> Result<()> {
    let fixture = Harness::new()?;
    let session = &fixture.session;
    let initial = session.view();
    assert!(matches!(
        session.edit(initial.token(), |tx| tx.clear(initial.model().input)),
        Err(Error::Incomplete { .. })
    ));
    assert!(matches!(
        session.reconfigure(
            initial.token(),
            |config| {
                config.add_group = true;
                Ok(())
            },
            |_| Ok(()),
        ),
        Err(Error::Incomplete { .. })
    ));
    assert_eq!(session.view().token(), initial.token());

    let result = session.replace(initial.token(), |engine| {
        let candidate = engine.create::<Model>(Config::default())?;
        session.edit(initial.token(), |tx| tx.set(initial.model().input, 22))?;
        Ok(candidate)
    });
    assert!(matches!(result, Err(Error::Conflict(_))));
    let committed = session.view();
    assert_eq!(committed.get(committed.model().input)?, &22);
    assert_eq!(initial.token().generation, committed.token().generation);

    let file = ArtifactFile::new();
    session.save(&committed, &file.0)?;
    let artifact: ScenarioArtifact = read_json(&file.0)?;
    let headless = fixture.engine.restore::<Model>(&artifact)?;
    assert_eq!(headless.get(headless.model().input)?, &22);

    session.submit(demand(&committed, committed.model().remote))?;
    fixture.read(22).reply.send(Ok(45)).unwrap();
    fixture.until(|view| {
        matches!(
            view.result(committed.model().remote).unwrap().status,
            Status::Ready(&45)
        )
    });
    session.open(committed.token(), &file.0)?;
    let restored = session.view();
    assert_eq!(restored.get(restored.model().input)?, &22);
    assert_ne!(restored.token().generation, committed.token().generation);
    let result = restored.result(restored.model().remote)?;
    assert!(matches!(result.status, Status::Missing));
    assert!(result.outdated.is_none());

    fs::write(&file.0, "invalid JSON")?;
    assert!(session.open(restored.token(), &file.0).is_err());
    assert_eq!(session.view().token(), restored.token());
    assert_eq!(session.view().get(restored.model().input)?, &22);
    // Saving a captured view serializes its scenario rather than the active one.
    session.save(&initial, &file.0)?;
    session.open(restored.token(), &file.0)?;
    let reopened = session.view();
    assert_eq!(reopened.get(reopened.model().input)?, &1);
    session.create(reopened.token(), Config::default())?;
    assert_ne!(
        session.view().token().generation,
        reopened.token().generation
    );
    Ok(())
}

#[test]
fn frame_commands_save_one_validated_candidate_and_publish_errors_independently() -> Result<()> {
    let fixture = Harness::new()?;
    let session = &fixture.session;
    let base = session.view();
    let Model {
        input,
        budget,
        remote,
        ..
    } = *base.model();
    session.submit(demand(&base, remote))?;
    fixture.read(1).reply.send(Ok(14)).unwrap();
    let ready = fixture.until(|view| view.result(remote).unwrap().current() == Some(&14));
    let file = ArtifactFile::new();
    let budget_version = base.scenario().param_version(budget)?;
    let mut commands = ready.commands();
    commands.set(budget, budget_version, 225);
    commands.configure(
        |config| {
            config.add_group = true;
            Ok(())
        },
        |tx| tx.set(tx.model().group_size.unwrap(), 7),
    );
    commands.invalidate(remote);
    commands.save(&file.0);
    let accepted = session.commit(commands)?;
    assert!(accepted.file.unwrap().is_ok());
    let view = accepted.view;
    assert_eq!(view.get(view.model().budget)?, &225);
    assert_eq!(view.get(view.model().group_size.unwrap())?, &7);
    assert_eq!(
        view.result(view.model().remote)?.outdated.unwrap().value,
        &14
    );
    let record: ScenarioArtifact = read_json(&file.0)?;
    let restored = fixture.engine.restore::<Model>(&record)?;
    assert_eq!(restored.get(restored.model().budget)?, &225);
    assert_eq!(restored.get(restored.model().group_size.unwrap())?, &7);
    session.submit(demand(&view, view.model().remote))?;
    fixture.read(1).reply.send(Ok(18)).unwrap();
    fixture.until(|state| state.result(view.model().remote).unwrap().current() == Some(&18));

    let committed = session.view();
    let budget = committed.model().budget;
    let new_version = committed.scenario().param_version(budget)?;
    let mut stale_draft = committed.commands();
    stale_draft.set(budget, budget_version, 240);
    assert!(matches!(
        session.commit(stale_draft),
        Err(Error::Conflict(_))
    ));
    let mut duplicate = committed.commands();
    duplicate.set(budget, new_version, 240);
    duplicate.set(budget, new_version, 247);
    duplicate.save(&file.0);
    assert!(matches!(session.commit(duplicate), Err(Error::Conflict(_))));
    let group = committed.model().group_size.unwrap();
    let mut removed = committed.commands();
    removed.set(group, committed.scenario().param_version(group)?, 11);
    removed.configure(
        |config| {
            config.add_group = false;
            Ok(())
        },
        |_| Ok(()),
    );
    assert!(matches!(session.commit(removed), Err(Error::Conflict(_))));
    let mut invalid = committed.commands();
    assert!(committed.get(input).is_err(), "old graph handle");
    invalid.configure(|_| Ok(()), |tx| tx.clear(tx.model().input));
    invalid.set(budget, new_version, 252);
    assert!(matches!(
        session.commit(invalid),
        Err(Error::Incomplete { .. })
    ));
    let mut open_and_edit = committed.commands();
    open_and_edit.set(budget, new_version, 250);
    open_and_edit.open(&file.0);
    assert!(matches!(
        session.commit(open_and_edit),
        Err(Error::Conflict(_))
    ));
    let mut bad_open = committed.commands();
    bad_open.open(file.0.join("missing.json"));
    assert!(session.commit(bad_open).is_err());
    assert_eq!(session.view().token(), committed.token());

    let saved_contents = fs::read(&file.0)?;
    let mut save_fails = committed.commands();
    save_fails.set(budget, new_version, 260);
    save_fails.save(file.0.join("missing.json"));
    assert!(session.commit(save_fails)?.file.unwrap().is_err());
    assert_eq!(session.view().get(budget)?, &260);
    assert_eq!(fs::read(&file.0)?, saved_contents);
    Ok(())
}

struct ArtifactFile(PathBuf);

impl ArtifactFile {
    fn new() -> Self {
        Self(
            std::env::temp_dir().join(format!("graphwright-session-{}.json", uuid::Uuid::new_v4())),
        )
    }
}

impl Drop for ArtifactFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The next finished save.
fn saved(fixture: &Harness) -> Result<String> {
    loop {
        if let Some(outcome) = fixture.session.take_finished_save() {
            return outcome;
        }
        let update = fixture.updates.recv_timeout(TIMEOUT);
        update.expect("the save did not finish");
    }
}

#[test]
fn saving_with_results_calculates_what_nobody_has_looked_at() -> Result<()> {
    let fixture = Harness::new()?;
    let session = &fixture.session;
    let first = session.view();
    let id = |node| first.scenario().graph().node_id(node).cloned();
    let (local, increment) = (id(first.model().local)?, id(first.model().increment)?);
    let file = ArtifactFile::new();
    let read = || read_json::<ScenarioArtifact>(&file.0);

    // An ordinary save calculates and adds nothing.
    session.save(&first, &file.0)?;
    let plain = read()?;
    assert_eq!(plain.results, None);
    assert_eq!(fixture.local_calls.load(Ordering::SeqCst), 0);

    // The model is safe before its results are, and an edit does not disturb it.
    fs::remove_file(&file.0)?;
    let mut commands = first.commands();
    commands.save_with_results(&file.0);
    session.commit(commands)?.file.unwrap()?;
    let request = fixture.read(1);
    assert_eq!(read()?.revision()?, plain.revision()?);
    assert_eq!(read()?.results, None);
    session.edit(first.token(), |tx| tx.set(first.model().input, 2))?;
    request.reply.send(Ok(14)).unwrap();
    let message = saved(&fixture)?;
    assert!(message.ends_with("with 2 results"), "{message}");
    let results = read()?.results.unwrap().0;
    let value = |id| results[id].state.clone();
    assert_eq!(results.len(), 2);
    assert_eq!(value(&local), SavedResultState::Present(11.into()));
    assert_eq!(value(&increment), SavedResultState::Present(15.into()));
    assert_eq!(read()?.revision()?, plain.revision()?);

    // What is already calculated is not calculated again.
    let calls = fixture.local_calls.load(Ordering::SeqCst);
    let second = session.view();
    session.submit(demand(&second, second.model().local))?;
    let second = fixture.until(|view| {
        let result = view.result(view.model().local).unwrap();
        result.current().is_some()
    });
    session.save_with_results(&second, &file.0)?;
    // A result which fails is saved as its reason.
    fixture.read(2).reply.send(Err("offline")).unwrap();
    let message = saved(&fixture)?;
    assert!(message.ends_with("with 2 results, 1 of them without a value"));
    assert_eq!(fixture.local_calls.load(Ordering::SeqCst), calls + 1);
    let results = read()?.results.unwrap().0;
    assert_eq!(
        results[&increment].state,
        SavedResultState::Unavailable("remote failed: offline".into())
    );
    Ok(())
}

#[test]
fn late_results_do_not_replace_a_newer_save() -> Result<()> {
    let fixture = Harness::new()?;
    let session = &fixture.session;
    let first = session.view();
    let file = ArtifactFile::new();
    session.save_with_results(&first, &file.0)?;
    let request = fixture.read(1);
    session.edit(first.token(), |tx| tx.set(first.model().input, 2))?;
    session.save(&session.view(), &file.0)?;
    let newer = fs::read(&file.0)?;
    request.reply.send(Ok(14)).unwrap();
    let error = saved(&fixture).unwrap_err().to_string();
    assert!(error.contains("the file has changed since"), "{error}");
    assert_eq!(fs::read(&file.0)?, newer);
    Ok(())
}

#[test]
fn dynamic_published_demand_shares_the_typed_result_and_history() -> Result<()> {
    use graphwright_session::core::PublishedValue;
    let fixture = Harness::new()?;
    let session = &fixture.session;
    let view = session.view();
    let graph = view.scenario().graph();
    let id = graph.node_id(view.model().local)?;
    let mut demand = view.demand();
    assert!(
        demand
            .request_published(graph.node_id(view.model().remote)?)
            .is_err()
    );
    assert!(demand.is_empty());
    assert!(matches!(view.published_result(id)?.status, Status::Missing));
    demand.request_published(id)?;
    demand.request(view.model().local)?;
    session.submit(demand)?;
    let ready = fixture.until(|v| v.published_result(id).unwrap().current().is_some());
    let dynamic = ready.published_result(id)?;
    assert_eq!(dynamic.current(), Some(&PublishedValue::Unsigned(11)));
    assert_eq!(
        dynamic.provenance,
        ready.result(ready.model().local)?.provenance
    );
    assert_eq!(fixture.local_calls.load(Ordering::SeqCst), 1);
    session.edit(ready.token(), |tx| tx.set(ready.model().input, 2))?;
    let next = session.view();
    let pending = next.published_result(id)?;
    assert!(pending.current().is_none());
    assert_eq!(
        pending.outdated.unwrap().value,
        &PublishedValue::Unsigned(11)
    );
    assert!(fixture.reads.try_recv().is_err());
    Ok(())
}
