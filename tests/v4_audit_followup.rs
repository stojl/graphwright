use graphwright::{
    Engine, Error, ExecutionContext, GraphBuilder, ModelDefinition, Node, Param, Result, Targets,
    Value,
    engine::{
        MigrationRegistry, Outcome, ParamMigrationKind, ParamRecord, ParamRecordState, Retention,
        SourceKind,
    },
    graph::{NodeOptions, ParamOptions},
    persistence::{ScenarioArtifact, read_json, write_json},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

fn param(
    builder: &mut GraphBuilder,
    root: &graphwright::graph::Module,
    key: &str,
    default: Option<i64>,
) -> Result<Param<i64>> {
    builder.param(root, key, key, default, ParamOptions::default())
}

struct MigrationModel<const VERSION: u32> {
    retained: Param<i64>,
    converted: Param<i64>,
    moved: Param<i64>,
    defaulted: Option<Param<i64>>,
    missing: Option<Param<i64>>,
}

impl<const VERSION: u32> ModelDefinition for MigrationModel<VERSION> {
    type Config = ();
    const SCHEMA_VERSION: u32 = VERSION;

    fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
        let root = builder.root("audit", "Audit", "audit-migration")?;
        let retained = param(builder, &root, "retained", Some(10))?;
        let converted = param(builder, &root, "converted", Some(2))?;
        let moved = param(
            builder,
            &root,
            if VERSION == 1 { "old" } else { "moved" },
            Some(30),
        )?;
        let defaulted = (VERSION == 2)
            .then(|| param(builder, &root, "defaulted", Some(40)))
            .transpose()?;
        let missing = (VERSION == 2)
            .then(|| param(builder, &root, "missing", Some(50)))
            .transpose()?;
        Ok(Self {
            retained,
            converted,
            moved,
            defaulted,
            missing,
        })
    }
}

#[test]
fn offline_migration_origins_round_trip_with_values_and_missing_state() -> Result<()> {
    let engine = Engine::new();
    let old = engine.create::<MigrationModel<1>>(())?;
    let candidate = engine.create::<MigrationModel<2>>(())?;
    let old_moved = old.graph().node_id(old.model().moved)?.clone();
    let new_moved = candidate.graph().node_id(candidate.model().moved)?.clone();
    let converted = old.graph().node_id(old.model().converted)?.clone();
    let defaulted = candidate
        .graph()
        .node_id(candidate.model().defaulted.unwrap())?
        .clone();
    let missing = candidate
        .graph()
        .node_id(candidate.model().missing.unwrap())?
        .clone();
    let mut registry = MigrationRegistry::default();
    registry.register("audit-migration", 1, 2, {
        let old_moved = old_moved.clone();
        move |draft| {
            let mut record = draft.param(&converted).unwrap().clone();
            if let ParamRecordState::Present(value) = &mut record.state {
                *value = (value.as_i64().unwrap() * 100).into();
            }
            draft.replace(record)?;
            draft.move_param(&old_moved, new_moved.clone())?;
            draft.initialize_default(defaulted.clone())?;
            draft.add(ParamRecord {
                id: missing.clone(),
                schema: "i64@1".into(),
                state: ParamRecordState::Missing,
            })
        }
    })?;
    let upgrade = engine.upgrade::<MigrationModel<2>>(&engine.save(&old)?, &registry)?;
    let wire = serde_json::to_value(&upgrade.scenario)?;
    let history = wire["param_migration_history"].to_string();
    assert!(!history.contains("value_revision"));
    assert!(!history.contains("outcome"));
    let restored = engine.restore::<MigrationModel<2>>(&serde_json::from_value(wire.clone())?)?;
    let resaved = engine.save(&restored)?;
    let resaved: ScenarioArtifact = read_json(serde_json::to_vec(&resaved)?.as_slice())?;
    let restored = engine.restore::<MigrationModel<2>>(&resaved)?;
    let model = restored.model();
    assert_ne!(
        restored.param_version(model.retained)?,
        old.param_version(old.model().retained)?
    );
    let run = engine.run_all(&restored)?;
    let archive: graphwright::engine::Snapshot =
        read_json(serde_json::to_vec(run.archive())?.as_slice())?;
    for (param, kind, expected) in [
        (model.retained, ParamMigrationKind::Retained, 10),
        (model.converted, ParamMigrationKind::Transformed, 200),
        (model.defaulted.unwrap(), ParamMigrationKind::Defaulted, 40),
        (model.moved, ParamMigrationKind::Moved, 30),
    ] {
        let id = restored.graph().node_id(param)?;
        let history = &archive.records[id].source_history;
        assert_eq!(history[0].kind, SourceKind::OfflineMigration(kind));
        assert_eq!(
            &history[0].node,
            if kind == ParamMigrationKind::Moved {
                &old_moved
            } else {
                id
            }
        );
        assert_eq!(history[0].value_revision, None);
        assert_eq!(history[1].kind, SourceKind::Restore);
        assert_eq!(archive.archived_value(id, "i64@1")?, Some(&expected.into()));
    }
    let missing_record = run.record(model.missing.unwrap())?;
    assert_eq!(missing_record.outcome, Outcome::MissingParam);
    assert_eq!(
        missing_record.source_history[0].kind,
        SourceKind::OfflineMigration(ParamMigrationKind::Added)
    );

    let mut legacy = wire;
    legacy
        .as_object_mut()
        .unwrap()
        .remove("param_migration_history");
    let restored = engine.restore::<MigrationModel<2>>(&serde_json::from_value(legacy)?)?;
    let run = engine.run_all(&restored)?;
    assert_eq!(
        run.record(restored.model().retained)?.source_history[0].kind,
        SourceKind::OfflineMigration(ParamMigrationKind::Unavailable)
    );
    let mut legacy_without_steps = serde_json::to_value(engine.save(&old)?)?;
    legacy_without_steps
        .as_object_mut()
        .unwrap()
        .remove("param_migration_history");
    let old =
        engine.restore::<MigrationModel<1>>(&serde_json::from_value(legacy_without_steps)?)?;
    assert_eq!(
        engine
            .run_all(&old)?
            .record(old.model().retained)?
            .source_history[0]
            .kind,
        SourceKind::OfflineMigration(ParamMigrationKind::Unavailable)
    );
    Ok(())
}

struct BranchModel(BTreeMap<String, Param<i64>>);

impl ModelDefinition for BranchModel {
    type Config = Vec<String>;

    fn build(builder: &mut GraphBuilder, keys: Self::Config) -> Result<Self> {
        let root = builder.root("branches", "Branches", "branches")?;
        let groups = builder.collection(&root, "groups", "groups")?;
        let mut params = BTreeMap::new();
        for key in keys {
            let group = builder.module(&groups, &key, &key, "group")?;
            params.insert(key, param(builder, &group, "amount", Some(0))?);
        }
        Ok(Self(params))
    }
}

#[test]
fn structural_branches_share_deliberate_keys_and_track_retirement_locally() -> Result<()> {
    let engine = Engine::new();
    // Independent writers allocate from disjoint namespaces in the application.
    let first = "writer-a/1";
    let second = "writer-b/1";
    let base = engine.create::<BranchModel>(vec![])?;
    let insert = |key: &'static str| {
        move |keys: &mut Vec<String>| {
            keys.push(key.into());
            Ok(())
        }
    };
    let left = engine.reconfigure(&base, insert(first), |tx| tx.set(tx.model().0[first], 10))?;
    let same = engine.reconfigure(&base, insert(first), |tx| tx.set(tx.model().0[first], 15))?;
    let other = engine.reconfigure(&base, insert(second), |tx| tx.set(tx.model().0[second], 10))?;
    let id = left.graph().node_id(left.model().0[first])?;
    assert_eq!(id, same.graph().node_id(same.model().0[first])?);
    assert_ne!(id, other.graph().node_id(other.model().0[second])?);
    assert!(matches!(
        left.compare(&same)?.params[id],
        graphwright::engine::ParamDifference::Changed { .. }
    ));
    assert!(matches!(
        left.compare(&other)?.params[id],
        graphwright::engine::ParamDifference::Removed(_)
    ));

    let module = &left.graph().description().nodes[id].module;
    let removed = engine.reconfigure(
        &left,
        |keys| {
            keys.clear();
            Ok(())
        },
        |_| Ok(()),
    )?;
    assert!(
        matches!(engine.reconfigure(&removed, insert(first), |_| Ok(())), Err(Error::State(message)) if message.contains("retired module identity"))
    );
    // A sibling that never removed the entity may continue editing it.
    let sibling = engine.edit(&same, |tx| tx.set(tx.model().0[first], 22))?;
    assert_eq!(*sibling.get(sibling.model().0[first])?, 22);
    let restored = engine.reconfigure_with(
        &removed,
        insert(first),
        |migration| migration.restore_module(module),
        |tx| tx.set(tx.model().0[first], 10),
    )?;
    assert_eq!(restored.graph().node_id(restored.model().0[first])?, id);
    assert!(
        restored
            .structure_change()
            .unwrap()
            .restored_modules
            .contains(module)
    );
    Ok(())
}

const BUFFER_BYTES: usize = 256 * 1024;

struct Payload {
    bytes: Vec<u8>,
    lifetime: Arc<()>,
}
impl Value for Payload {}

struct Gate {
    started: mpsc::Sender<Weak<()>>,
    release: (Mutex<bool>, Condvar),
}

struct MemoryModel {
    buffer: Node<Payload>,
    gate: Node<()>,
}

impl ModelDefinition for MemoryModel {
    type Config = ();

    fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
        builder.register_size_estimator::<Payload>(|payload| payload.bytes.capacity());
        let gate = builder.context().resource::<Arc<Gate>>()?;
        let root = builder.root("memory", "Memory", "memory-model")?;
        let buffer = builder.compute(&root, "buffer", NodeOptions::new("buffer@1"), (), || {
            Payload {
                bytes: vec![0; BUFFER_BYTES],
                lifetime: Arc::new(()),
            }
        })?;
        let gate = builder.compute(
            &root,
            "gate",
            NodeOptions::new("gate@1"),
            (buffer,),
            move |payload: &Payload| {
                gate.started
                    .send(Arc::downgrade(&payload.lifetime))
                    .unwrap();
                let (released, timeout) = gate
                    .release
                    .1
                    .wait_timeout_while(
                        gate.release.0.lock().unwrap(),
                        Duration::from_secs(15),
                        |released| !*released,
                    )
                    .unwrap();
                assert!(*released && !timeout.timed_out());
            },
        )?;
        Ok(Self { buffer, gate })
    }
}

#[test]
fn memory_reports_distinguish_evicted_active_and_retained_values() -> Result<()> {
    let (started, waiting) = mpsc::channel();
    let gate = Arc::new(Gate {
        started,
        release: (Mutex::new(false), Condvar::new()),
    });
    let engine = Engine::with_context_and_cache_capacity(
        ExecutionContext::new().with_resource(gate.clone(), "gate@1")?,
        1,
    );
    let base = engine.create::<MemoryModel>(())?;
    let buffer = base.model().buffer;
    let target = base.model().gate;
    let warm = engine.evaluate(&base, buffer)?;
    let warm_lifetime = Arc::downgrade(&warm.get(buffer)?.lifetime);
    drop(warm);
    let payload_bytes = BUFFER_BYTES + std::mem::size_of::<Payload>();
    assert_eq!(
        engine.memory_usage()?.cache.estimated_payload_bytes,
        payload_bytes
    );
    let branch = engine.edit(&base, |tx| tx.invalidate(buffer))?;
    let unrelated = engine.create::<MemoryModel>(())?;

    let (held, evidence, first, second) = std::thread::scope(|scope| -> Result<_> {
        let run = |retention| {
            engine.evaluate_with(
                &branch,
                Targets::new().with(target),
                Default::default(),
                retention,
            )
        };
        let keep = scope.spawn(move || run(Retention::All));
        let discard = scope.spawn(move || run(Retention::Evidence));
        let first = waiting.recv_timeout(Duration::from_secs(10)).unwrap();
        let second = waiting.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!Weak::ptr_eq(&first, &second));
        let overlap = engine.memory_usage()?;
        assert_eq!(overlap.active_requests, 2);
        assert_eq!(overlap.active.unique_payloads, 3);
        assert_eq!(overlap.active.payload_references, 4);
        assert_eq!(overlap.active.estimated_payload_bytes, 3 * payload_bytes);
        assert_eq!(overlap.cache_entries, 1);

        drop(engine.evaluate(&unrelated, unrelated.model().buffer)?);
        assert_eq!(
            engine.memory_usage()?.cache.estimated_payload_bytes,
            payload_bytes
        );
        assert!(warm_lifetime.upgrade().is_some());
        assert_eq!(
            engine.memory_usage()?.active.estimated_payload_bytes,
            3 * payload_bytes
        );
        *gate.release.0.lock().unwrap() = true;
        gate.release.1.notify_all();
        Ok((
            keep.join().unwrap()?,
            discard.join().unwrap()?,
            first,
            second,
        ))
    })?;

    assert_eq!(engine.memory_usage()?.active_requests, 0);
    assert!(warm_lifetime.upgrade().is_none());
    assert_eq!(held.memory_usage().estimated_payload_bytes, payload_bytes);
    assert_eq!(evidence.memory_usage().estimated_payload_bytes, 0);
    assert_eq!(evidence.memory_usage().unique_payloads, 0);
    engine.clear_cache()?;
    assert_eq!(engine.memory_usage()?.cache.unique_payloads, 0);
    assert_eq!(
        [&first, &second]
            .into_iter()
            .filter(|value| value.upgrade().is_some())
            .count(),
        1
    );
    assert_eq!(held.get(buffer)?.bytes.len(), BUFFER_BYTES);
    drop(held);
    assert!(first.upgrade().is_none() && second.upgrade().is_none());
    Ok(())
}

#[derive(Debug, PartialEq)]
struct ArchiveValue(u64);
impl Value for ArchiveValue {}

#[derive(Default)]
struct ArchiveCounts {
    computed: AtomicUsize,
    encoded: AtomicUsize,
}

struct ArchiveModel(Node<ArchiveValue>);

impl ModelDefinition for ArchiveModel {
    type Config = ();

    fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
        let counts = builder.context().resource::<Arc<ArchiveCounts>>()?;
        let encoder = counts.clone();
        builder.register_codec::<ArchiveValue>(
            "archive-value@1",
            move |value| {
                encoder.encoded.fetch_add(1, Ordering::SeqCst);
                Ok(value.0.into())
            },
            |json| Ok(ArchiveValue(json.as_u64().unwrap())),
        )?;
        let root = builder.root("archive", "Archive", "archive-model")?;
        Ok(Self(builder.compute(
            &root,
            "value",
            NodeOptions::new("get@1"),
            (),
            move || ArchiveValue(counts.computed.fetch_add(1, Ordering::SeqCst) as u64 + 1),
        )?))
    }
}

#[test]
fn archive_encodes_recorded_values_on_demand_without_evaluation() -> Result<()> {
    let counts = Arc::new(ArchiveCounts::default());
    let engine =
        Engine::with_context(ExecutionContext::new().with_resource(counts.clone(), "counting@1")?);
    let model = engine.create::<ArchiveModel>(())?;
    let target = model.model().0;
    let id = model.graph().node_id(target)?;
    let first = engine.evaluate(&model, target)?;
    let warm = engine.evaluate(&model, target)?;
    assert_eq!(warm.record(target)?.outcome, Outcome::Reused);
    assert_eq!(warm.get(target)?, &ArchiveValue(1));
    assert!(warm.evidence().records[id].value.is_none());
    assert_eq!(warm.memory_usage().encoded_payload_bytes, 0);
    assert_eq!(counts.encoded.load(Ordering::SeqCst), 0);
    assert_eq!(counts.computed.load(Ordering::SeqCst), 1);
    let cold = engine.edit(&model, |tx| tx.invalidate(target))?;
    assert_eq!(
        engine.evaluate(&cold, target)?.get(target)?,
        &ArchiveValue(2)
    );
    let mut bytes = Vec::new();
    write_json(warm.archive(), &mut bytes)?;
    let saved: graphwright::engine::Snapshot = read_json(bytes.as_slice())?;
    assert_eq!(
        saved.archived_value(id, "archive-value@1")?,
        Some(&1.into())
    );
    assert_eq!(
        saved.records[id].provenance,
        first.record(target)?.provenance
    );
    assert_eq!(saved.memory_usage().encoded_payload_bytes, 1);
    assert_eq!(warm.memory_usage().encoded_payload_bytes, 1);
    assert_eq!(warm.clone().archive(), warm.archive());
    assert_eq!(counts.encoded.load(Ordering::SeqCst), 1);
    assert_eq!(counts.computed.load(Ordering::SeqCst), 2);

    let live = graphwright::LiveHistory::new(model.graph().clone())?;
    let run = live
        .begin_run(
            graphwright::engine::RunRequest::node(model.graph(), target)?,
            Default::default(),
            false,
        )?
        .retain_archive(false)
        .execute();
    assert_eq!(run.execution.get(target)?, &ArchiveValue(3));
    assert!(run.snapshot.records[id].value.is_none());
    assert_eq!(counts.encoded.load(Ordering::SeqCst), 1);
    let archived = run.execution.archive();
    assert_eq!(archived.published, Some(true));
    assert_eq!(
        archived.archived_value(id, "archive-value@1")?,
        Some(&3.into())
    );
    assert_eq!(counts.encoded.load(Ordering::SeqCst), 2);
    assert_eq!(counts.computed.load(Ordering::SeqCst), 3);
    Ok(())
}

#[derive(Debug, thiserror::Error, Serialize, Deserialize, PartialEq, Eq)]
#[error("domain error {0}")]
struct DomainError(u32);
impl Value for DomainError {}

#[derive(Debug, thiserror::Error)]
#[error("reading the file failed")]
struct ReadError(#[source] std::io::Error);

struct FailureModel {
    io: Node<u32>,
    domain: Node<u32>,
    output: Node<u32>,
    independent: Node<u32>,
}

impl ModelDefinition for FailureModel {
    type Config = ();

    fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
        let root = builder.root("failure", "Failure", "failure-model")?;
        let io = builder.reserve(&root, "io", "io", NodeOptions::new("read@1"))?;
        let domain = builder.reserve(&root, "domain", "domain", NodeOptions::new("domain@1"))?;
        builder.register::<DomainError>("domain-error@1")?;
        let io_attempts = AtomicUsize::new(0);
        builder.try_define_error(io, (), move || {
            if io_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                let source = std::io::Error::from(std::io::ErrorKind::NotFound);
                return Err(std::io::Error::other(ReadError(source)));
            }
            Ok(12_u32)
        })?;
        let domain_attempts = AtomicUsize::new(0);
        builder.try_define_report(domain, (), move || {
            if domain_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(DomainError(7));
            }
            Ok(graphwright::Computed::new(20_u32))
        })?;
        let output = builder.compute(
            &root,
            "output",
            NodeOptions::new("sum@1"),
            (io, domain),
            |io: &u32, domain: &u32| io + domain,
        )?;
        let independent = builder.reserve(
            &root,
            "independent",
            "independent",
            NodeOptions::new("independent@1"),
        )?;
        builder.try_define_error_report(independent, (), || {
            Ok::<_, std::io::Error>(graphwright::Computed::new(10_u32))
        })?;
        Ok(Self {
            io,
            domain,
            output,
            independent,
        })
    }
}

#[test]
fn rust_and_typed_errors_share_blocking_retry_and_cache_semantics() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<FailureModel>(())?;
    let model = scenario.model();
    let graph = scenario.graph();
    let failed = engine.run_all(&scenario)?;
    let io_id = graph.node_id(model.io)?;
    let domain_id = graph.node_id(model.domain)?;
    let output_id = graph.node_id(model.output)?;
    let record = failed.record(model.io)?;
    assert_eq!(record.outcome, Outcome::Failed);
    assert_eq!(record.error.as_deref(), Some("reading the file failed"));
    assert_eq!(
        record.error_type.as_deref(),
        Some(std::any::type_name::<std::io::Error>())
    );
    assert_eq!(
        record.error_sources,
        [std::io::Error::from(std::io::ErrorKind::NotFound).to_string()]
    );
    assert!(failed.error::<DomainError, _>(model.io).is_err());
    assert_eq!(
        failed.error::<DomainError, _>(model.domain)?,
        &DomainError(7)
    );
    assert_eq!(
        failed.archive().records[domain_id].error_details,
        Some(7.into())
    );
    assert_eq!(
        failed.evidence().blocked_paths(output_id)?[io_id],
        [output_id.clone(), io_id.clone()]
    );
    assert_eq!(
        failed.evidence().blocked_paths(output_id)?[domain_id],
        [output_id.clone(), domain_id.clone()]
    );
    assert_eq!(*failed.get(model.independent)?, 10);

    let recovered = engine.run_all(&scenario)?;
    assert_eq!(*recovered.get(model.output)?, 32);
    assert_eq!(recovered.record(model.io)?.outcome, Outcome::Evaluated);
    assert_eq!(recovered.record(model.domain)?.outcome, Outcome::Evaluated);
    let warm = engine.run_all(&scenario)?;
    assert_eq!(warm.record(model.io)?.outcome, Outcome::Reused);
    assert_eq!(warm.record(model.domain)?.outcome, Outcome::Reused);
    assert_eq!(failed.record(model.output)?.outcome, Outcome::Blocked);
    Ok(())
}
