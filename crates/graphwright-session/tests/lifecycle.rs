use graphwright_session::core::{
    Engine, Error, ExecutionContext, GraphBuilder, Node, Param, Result,
    engine::{ModelDefinition, ResultState},
    graph::NodeOptions,
    persistence::{ScenarioArtifact, read_json},
};
use graphwright_session::{Demand, Session, Status, View};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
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
    remote: Node<u32>,
    local: Node<u32>,
    group_size: Option<Param<u32>>,
}

impl ModelDefinition for Model {
    type Config = Config;

    fn build(builder: &mut GraphBuilder, config: Config) -> Result<Self> {
        let root = builder.root("test", "test", "test-model@1")?;
        let input = builder.param(&root, "input", "input", Some(1), Default::default())?;
        builder.validate_candidate(&root, "nonzero", (input,), |input: &u32| {
            (*input != 0).then_some(()).ok_or("Input must be nonzero.")
        })?;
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
        let group_size = if config.add_group {
            let group = builder.module(&root, "group", "group", "test-group@1")?;
            Some(builder.param(&group, "size", "size", None, Default::default())?)
        } else {
            None
        };
        Ok(Self {
            input,
            remote,
            local,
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
        let session = Session::new(engine.clone(), scenario, move || {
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
    assert!(matches!(
        session.view().result(local)?.status,
        Status::Waiting
    ));
    read.reply.send(Err("offline")).unwrap();

    let failed =
        fixture.until(|view| matches!(view.result(local).unwrap().status, Status::Ready(&11)));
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
        Status::Running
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
        let obsolete = fixture.read(1);
        session.submit(demand(&viewed, viewed.model().local))?;
        assert!(matches!(
            session.view().result(viewed.model().local)?.status,
            Status::Waiting
        ));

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
        assert!(matches!(
            session.view().result(remote)?.status,
            Status::Waiting
        ));
        obsolete.reply.send(Ok(99)).unwrap();
        let current = fixture.read(expected_input);
        let running = session.view();
        assert!(matches!(running.result(remote)?.status, Status::Running));
        assert!(running.result(remote)?.outdated.is_none());
        assert_eq!(running.get(running.model().input)?, &expected_input);
        current.reply.send(Ok(42)).unwrap();
        fixture.until(|view| matches!(view.result(remote).unwrap().status, Status::Ready(&42)));
        assert_eq!(
            fixture.local_calls.load(Ordering::SeqCst),
            0,
            "queued obsolete target ran"
        );
    }
    Ok(())
}

#[test]
fn commands_recheck_at_publication_and_restore_atomically() -> Result<()> {
    let fixture = Harness::new()?;
    let session = &fixture.session;
    let initial = session.view();
    assert!(matches!(
        session.edit(initial.token(), |tx| tx.set(initial.model().input, 0)),
        Err(Error::Validation(_))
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
    let artifact: ScenarioArtifact = read_json(File::open(&file.0)?)?;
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
