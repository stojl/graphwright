use graphwright::{
    Engine, Error, Graph, GraphBuilder, LiveHistory, ModelDefinition, Node, Param, Result, Targets,
    Value,
    audit::{Alignment, Status},
    engine::{ExecutionSettings, LiveRetention, Outcome, RestorePolicy, RunRequest, SourceKind},
    graph::{BuildCompatibility, BuildLimits, NodeOptions, ParamOptions, ValidationKind},
    module,
};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

fn identity(value: &i64) -> i64 {
    *value
}

fn positive(value: &i64) -> bool {
    *value > 0
}

module! {
    ReadinessModel() {
        pub param selected: bool = true;
        pub param basis: i64 = 1;
        pub param active: i64 = 11;
        pub param inactive: i64;
        pub node calculated: bool = positive(basis);
        pub node direct: i64 = match selected { true => active, false => inactive };
        pub node indirect: i64 = match calculated { true => active, false => inactive };
    }
}

#[test]
fn readiness_distinguishes_selected_and_potential_missing_sources() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<ReadinessModel>(())?;
    let m = scenario.model();
    let missing = scenario.graph().node_id(m.inactive)?.clone();
    let direct = scenario.readiness(Targets::new().with(m.direct))?;
    assert!(direct.conditional);
    assert!(direct.missing.is_empty() && direct.potential_missing.is_empty());
    assert!(direct.unresolved_conditionals.is_empty());
    let indirect = scenario.readiness(Targets::new().with(m.indirect))?;
    assert!(indirect.missing.is_empty());
    assert_eq!(
        indirect.potential_missing,
        BTreeSet::from([missing.clone()])
    );
    assert_eq!(
        indirect.unresolved_conditionals,
        BTreeSet::from([scenario.graph().node_id(m.indirect)?.clone()])
    );
    let inactive = engine.edit(&scenario, |tx| tx.set(m.selected, false))?;
    assert_eq!(
        inactive.readiness(Targets::new().with(m.direct))?.missing,
        BTreeSet::from([missing])
    );
    Ok(())
}

#[test]
fn nested_configuration_round_trips_or_rejects_lossy_encodings() -> Result<()> {
    module! {
        Nested(config values: Vec<Option<f64>>) {
            pub const count: usize = values.into_iter().flatten().count();
        }
    }
    let engine = Engine::new();
    let state = engine.create::<Nested>(vec![Some(-0.0), None, Some(3.5)])?;
    let saved = engine.save(&state)?;
    let restored = engine.restore::<Nested>(&saved)?;
    assert_eq!(
        restored.config()[0].unwrap().to_bits(),
        (-0.0_f64).to_bits()
    );
    assert_eq!(restored.config()[1], None);
    assert_eq!(restored.config()[2], Some(3.5));
    assert_eq!(
        *engine
            .evaluate(&restored, restored.model().count)?
            .get(restored.model().count)?,
        2
    );
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let invalid = engine.create::<Nested>(vec![None, Some(value)])?;
        assert!(
            matches!(engine.save(&invalid), Err(Error::Serialization(error)) if error.to_string().contains("non-finite"))
        );
    }
    Ok(())
}

struct Rules {
    low: Param<i64>,
    upper: Param<i64>,
}

impl ModelDefinition for Rules {
    type Config = bool;

    fn build(builder: &mut GraphBuilder, changed: bool) -> Result<Self> {
        let root = builder.root("rules", "Rules", "rules")?;
        let low = builder.param(&root, "low", "low", Some(0), ParamOptions::default())?;
        let upper = builder.param::<i64>(&root, "upper", "upper", None, ParamOptions::default())?;
        let version = if changed { "bounds@2" } else { "bounds@1" };
        builder.validate_candidate_versioned(
            &root,
            "bounds",
            version,
            (low, upper),
            |low: &i64, upper: &i64| (low <= upper).then_some(()).ok_or("reversed"),
        )?;
        builder.validate_absence(
            &root,
            "missing_upper",
            "missing-upper@1",
            Targets::new().with(low).with(upper),
            move |sources| {
                if sources.get(upper)?.is_none()
                    && sources.get(low)?.is_some_and(|value| *value > 10)
                {
                    return Err(Error::State("upper required above 10".into()));
                }
                Ok(())
            },
        )?;
        builder.validate_structure(&root, "nonempty", "nonempty@1", 2_u32, |count| {
            (*count > 0)
                .then_some(())
                .ok_or_else(|| Error::State("empty".into()))
        })?;
        Ok(Self { low, upper })
    }
}

#[test]
fn validation_modes_and_implementation_versions_appear_in_manifests() -> Result<()> {
    let engine = Engine::new();
    let baseline = engine.create::<Rules>(false)?;
    assert_eq!(baseline.pending_validations(), ["bounds"]);
    assert!(matches!(
        baseline.check_complete(),
        Err(Error::Incomplete { .. })
    ));
    assert!(matches!(
        engine.edit(&baseline, |tx| tx.set(tx.model().low, 11)),
        Err(Error::Validation(rules)) if rules[0].path == "missing_upper" && rules[0].affected.len() == 2
    ));
    let next = engine.reconfigure(
        &baseline,
        |changed| {
            *changed = true;
            Ok(())
        },
        |tx| tx.set(tx.model().upper, 20),
    )?;
    next.check_complete()?;
    let old = baseline.manifest();
    let new = next.manifest();
    assert_eq!(old.topology.validations, new.topology.validations);
    assert_eq!(
        old.topology.validation_rules["bounds"].id,
        new.topology.validation_rules["bounds"].id
    );
    assert_ne!(
        old.topology.validation_rules["bounds"].implementation,
        new.topology.validation_rules["bounds"].implementation
    );
    assert_eq!(
        new.topology.validation_rules["missing_upper"].kind,
        ValidationKind::AbsenceAware
    );
    assert_eq!(
        new.topology.validation_rules["nonempty"].structural_facts,
        Some(2.into())
    );
    assert!(new.topology.inspect("bounds").is_some());
    assert!(matches!(
        Graph::build(|builder| {
            let root = builder.root("empty", "Empty", "empty")?;
            builder.validate_structure(&root, "nonempty", "nonempty@1", 0_usize, |_| {
                Err(Error::State("empty collection".into()))
            })
        }),
        Err(Error::Build(message)) if message.contains("structural validator nonempty")
    ));
    Ok(())
}

#[test]
fn port_and_validation_collisions_report_both_declarations() {
    for port_first in [true, false] {
        let graph = Graph::build(|builder| {
            let root = builder.root("root", "Root", "root")?;
            if port_first {
                builder.incoming::<i64>(&root, "bounds")?;
            }
            builder.validate_candidate(&root, "bounds", (), || Ok::<_, &'static str>(()))?;
            if !port_first {
                builder.incoming::<i64>(&root, "bounds")?;
            }
            Ok(())
        });
        assert!(
            matches!(graph, Err(Error::Build(message)) if message.contains("bounds") && message.contains("validation rule") && message.contains("incoming port"))
        );
    }
}

struct Reentrant {
    callback: Arc<dyn Fn() + Send + Sync>,
    bytes: Arc<[u8]>,
}

impl Value for Reentrant {}

impl Drop for Reentrant {
    fn drop(&mut self) {
        (self.callback)();
    }
}

type Callback = Arc<dyn Fn() + Send + Sync>;

#[test]
fn bounded_live_eviction_releases_large_values_outside_the_live_lock() -> Result<()> {
    let callback: Arc<Mutex<Option<Callback>>> = Arc::default();
    let (graph, (source, output)) = Graph::build(|builder| {
        let root = builder.root("churn", "Churn", "churn")?;
        let param = builder.param(&root, "param", "param", Some(1_u8), ParamOptions::default())?;
        let callback = callback.clone();
        let output = builder.compute(
            &root,
            "output",
            NodeOptions::new("bytes@1"),
            (param,),
            move |value: &u8| Reentrant {
                callback: callback.lock().unwrap().as_ref().unwrap().clone(),
                bytes: vec![*value; 2 * 1024 * 1024].into(),
            },
        )?;
        Ok((param, output))
    })?;
    let live = Arc::new(LiveHistory::new_with_retention(
        graph,
        LiveRetention {
            cache_entries: 1,
            commits: 1,
            executions: 1,
            subscriber_backlog: 1,
        },
    )?);
    let (_, observer) = live.subscribe();
    let (released, dropped) = mpsc::channel();
    let reenter = Arc::downgrade(&live);
    *callback.lock().unwrap() = Some(Arc::new(move || {
        if let Some(live) = reenter.upgrade() {
            let _ = released.send(live.view().scenario.revision());
        }
    }));
    let first = live.run(RunRequest::All, ExecutionSettings::default(), false)?;
    let bytes = Arc::downgrade(&first.execution.get(output)?.bytes);
    drop(first);
    let cloned = live.clone();
    let (finished, result) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let operation = (|| {
            cloned.transaction(|tx| tx.set(source, 2))?;
            cloned.transaction(|tx| tx.set(source, 3))?;
            cloned.run(RunRequest::All, ExecutionSettings::default(), false)?;
            Ok::<_, Error>(())
        })();
        finished.send(operation).unwrap();
    });
    result
        .recv_timeout(Duration::from_secs(5))
        .expect("publication and eviction must make progress")?;
    worker.join().unwrap();
    dropped
        .recv_timeout(Duration::from_secs(1))
        .expect("evicted value called back into the live view");
    assert!(bytes.upgrade().is_none());
    assert_eq!(live.history().len(), 1);
    assert_eq!(live.revision_history().len(), 2);
    assert_eq!(live.executions().len(), 1);
    assert!(observer.recv().is_ok());
    assert!(matches!(
        observer.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    Ok(())
}

#[test]
fn live_checkpoint_preserves_current_evidence_and_checks_configuration_encoding() -> Result<()> {
    let compiler = |builder: &mut GraphBuilder, value: &Option<f64>| {
        let root = builder.root("checkpoint", "Checkpoint", "checkpoint")?;
        builder.constant(
            &root,
            "present",
            "present",
            value.is_some(),
            NodeOptions::new("presence@1"),
        )
    };
    let retention = LiveRetention {
        executions: 0,
        ..LiveRetention::default()
    };
    let live = LiveHistory::configured_with_retention(Some(1.0), compiler, retention)?;
    let run = live.run(RunRequest::All, ExecutionSettings::default(), false)?;
    let encoded = serde_json::to_vec(&live.checkpoint())?;
    let restored =
        LiveHistory::reopen_with_retention(serde_json::from_slice(&encoded)?, compiler, retention)?;
    assert!(restored.executions().is_empty());
    assert_eq!(restored.view().latest.unwrap().id, run.snapshot.id);
    let invalid = LiveHistory::configured(Some(f64::INFINITY), compiler)?;
    assert!(serde_json::to_vec(&invalid.checkpoint()).is_err());
    Ok(())
}

struct Rewire {
    left: Node<i64>,
    right: Node<i64>,
}

impl ModelDefinition for Rewire {
    type Config = bool;

    fn build(builder: &mut GraphBuilder, reversed: bool) -> Result<Self> {
        let root = builder.root("rewire", "Rewire", "rewire")?;
        let source = builder.param(
            &root,
            "source",
            "source",
            Some(2_i64),
            ParamOptions::default(),
        )?;
        let left = builder.reserve(&root, "left", "left", NodeOptions::new("left@1"))?;
        let right = builder.reserve(&root, "right", "right", NodeOptions::new("right@1"))?;
        if reversed {
            builder.define(right, (source,), |n: &i64| 2 * n)?;
            builder.define(left, (right,), identity)?;
        } else {
            builder.define(left, (source,), identity)?;
            builder.define(right, (left,), identity)?;
        }
        Ok(Self { left, right })
    }
}

#[test]
fn frontiers_follow_each_dag_even_when_their_union_is_cyclic() -> Result<()> {
    let engine = Engine::new();
    let old = engine.create::<Rewire>(false)?;
    let new = engine.reconfigure(
        &old,
        |reversed| {
            *reversed = true;
            Ok(())
        },
        |_| Ok(()),
    )?;
    let old_run = engine.run_all(&old)?;
    let new_run = engine.run_all(&new)?;
    let report = old_run.compare(&new_run)?;
    let left = old.graph().node_id(old.model().left)?;
    let right = old.graph().node_id(old.model().right)?;
    assert_eq!(
        report.baseline_computed_frontier,
        BTreeSet::from([left.clone()])
    );
    assert_eq!(
        report.candidate_computed_frontier,
        BTreeSet::from([right.clone()])
    );
    assert!(report.source_changes.is_empty());
    assert!(report.nodes[right].structure_changed && report.nodes[right].implementation_changed);
    assert!(!report.nodes[right].metadata_changed);
    let target_only = engine
        .evaluate(&old, old.model().left)?
        .compare(&engine.evaluate(&new, new.model().left)?)?;
    assert!(target_only.candidate_evidence_gaps.contains(right));
    let mut legacy = old_run.snapshot().clone();
    legacy.lineage = None;
    assert!(legacy.compare(&legacy).is_err());
    legacy.compare_with(&legacy, None, Alignment::StableKeys)?;
    let unrelated = engine.create::<ReadinessModel>(())?;
    let mut unrelated = engine.run_all(&unrelated)?.snapshot().clone();
    unrelated.lineage = None;
    assert!(
        legacy
            .compare_with(&unrelated, None, Alignment::StableKeys)
            .is_err()
    );
    Ok(())
}

#[derive(Debug)]
struct Unencodable;

impl Value for Unencodable {}

impl std::fmt::Display for Unencodable {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("domain detail")
    }
}

#[test]
fn failed_error_and_source_codecs_remain_explicit_evidence() -> Result<()> {
    struct Faults(Node<i64>);
    impl ModelDefinition for Faults {
        type Config = ();
        fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
            builder.register_codec::<Unencodable>(
                "unencodable@1",
                |_| Err(Error::Query("codec refused".into())),
                |_| Err(Error::Query("codec refused".into())),
            )?;
            let root = builder.root("fault", "Fault", "fault")?;
            let source = builder.constant(
                &root,
                "source",
                "source",
                Unencodable,
                NodeOptions::new("source@1"),
            )?;
            let failure =
                builder.reserve(&root, "failure", "failure", NodeOptions::new("failure@1"))?;
            builder.try_define(failure, (source,), |_: &Unencodable| {
                Err::<i64, _>(Unencodable)
            })?;
            Ok(Self(failure))
        }
    }
    let engine = Engine::new();
    let state = engine.create::<Faults>(())?;
    let run = engine.run_all(&state)?;
    let target = state.model().0;
    assert_eq!(
        run.archive().records[run.graph().node_id(target)?]
            .error_encoding_error
            .as_deref(),
        Some("codec refused")
    );
    let _ = run.error::<Unencodable, _>(target)?;
    let source = state.graph().description().find("source").unwrap();
    assert_eq!(
        state.manifest().topology.nodes[source]
            .source_encoding_error
            .as_deref(),
        Some("codec refused")
    );
    assert!(matches!(
        run.snapshot().records[source].source_history[0].kind,
        SourceKind::Constant(_)
    ));
    Ok(())
}

#[test]
fn source_origins_and_external_producer_placeholders_survive_serialization() -> Result<()> {
    module! {
        Chain() {
            pub param source: i64 = 1;
            pub param unused: i64 = 0;
            node intermediate: i64 = identity(source);
            pub node output: i64 = identity(intermediate);
        }
    }
    let engine = Engine::new();
    let base = engine.create::<Chain>(())?;
    let committed = engine.edit(&base, |tx| tx.set(tx.model().source, 14))?;
    let first = engine.run_all(&committed)?;
    let branch = engine.edit(&committed, |tx| tx.set(tx.model().unused, 9))?;
    let inherited = engine.run_all(&branch)?;
    let after = engine.edit(&branch, |tx| tx.set(tx.model().unused, 8))?;
    let warm = engine.run_all(&after)?;
    let output = after.model().output;
    assert_eq!(inherited.record(output)?.outcome, Outcome::Reused);
    assert_eq!(warm.record(output)?.outcome, Outcome::Reused);
    let evidence: graphwright::engine::Snapshot =
        serde_json::from_slice(&serde_json::to_vec(&warm.snapshot().evidence_only())?)?;
    assert_eq!(
        evidence.unavailable_producers,
        BTreeSet::from([first.snapshot().id])
    );
    let source = committed.graph().node_id(committed.model().source)?;
    assert_eq!(
        evidence.records[source].source_history[0].scenario,
        Some(first.snapshot().scenario)
    );
    assert_eq!(
        evidence.records[source].source_history[0].kind,
        SourceKind::Set
    );
    let restored = engine.restore::<Chain>(&engine.save(&after)?)?;
    let restored_run = engine.run_all(&restored)?;
    let history = &restored_run.record(restored.model().source)?.source_history;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].scenario, Some(restored_run.snapshot().scenario));
    assert_eq!(history[0].kind, SourceKind::Restore);
    assert_ne!(
        history[0].value_revision,
        evidence.records[source].source_history[0].value_revision
    );
    Ok(())
}

#[test]
fn macro_hygiene_and_limits_leave_actionable_paths() -> Result<()> {
    #[allow(dead_code)]
    struct Some;
    #[allow(dead_code)]
    struct None;
    #[allow(dead_code)]
    struct Ok;
    module! {
        Hygienic() {
            pub param __gw_id: i64 = 7;
            pub param __gw_incoming: i64;
            pub node result: i64 = identity(__gw_id);
        }
    }
    let engine = Engine::new();
    let state = engine.create::<Hygienic>(())?;
    assert_eq!(*state.get(state.model().__gw_id)?, 7);
    assert!(state.get(state.model().__gw_incoming).is_err());
    assert_eq!(
        *engine
            .evaluate(&state, state.model().result)?
            .get(state.model().result)?,
        7
    );
    module! {
        SpanCycle() {
            pub node a: i64 = identity(b);
            pub node b: i64 = identity(a);
        }
    }
    assert!(matches!(
        engine.create::<SpanCycle>(()),
        Err(Error::Build(message)) if message.contains("a -> b -> a") && message.contains("declared at tests/v4_conformance_evidence.rs:")
    ));
    for limits in [
        BuildLimits {
            entries: 2,
            depth: 2,
        },
        BuildLimits {
            entries: 10,
            depth: 1,
        },
    ] {
        let error = Graph::build(|builder| {
            builder.set_limits(limits)?;
            let root = builder.root("root", "Root", "root")?;
            let collection = builder.collection(&root, "members", "members")?;
            builder.module(&collection, "a", "a", "member")
        });
        assert!(
            matches!(error, Err(Error::Build(message)) if message.contains("limit") && message.contains("members"))
        );
    }
    let recursive = Graph::build(|builder| {
        let root = builder.root("root", "Root", "template")?;
        let child = builder.module(&root, "child", "child", "other")?;
        let repeat = builder.module(&child, "again", "again", "template")?;
        builder.__check_template(&repeat)
    });
    assert!(
        matches!(recursive, Err(Error::Build(message)) if message.contains("recursive module") && message.contains("child.again"))
    );
    std::result::Result::Ok(())
}

#[test]
fn state_restore_carries_unverified_build_status_without_an_identity() -> Result<()> {
    let engine = Engine::new();
    let old = engine.create::<Rewire>(false)?;
    let artifact = engine.save(&old)?;
    let restored = engine.restore::<Rewire>(&artifact)?;
    assert_eq!(
        restored.restored_implementation(),
        Some(BuildCompatibility::Unverified)
    );
    assert!(
        engine
            .restore_with_policy::<Rewire>(&artifact, RestorePolicy::HistoricalImplementation)
            .is_err()
    );
    let report = engine.run_all(&old)?.compare(&engine.run_all(&restored)?)?;
    let id = restored.graph().node_id(restored.model().left)?;
    assert_eq!(report.nodes[id].status, Status::Equal);
    assert!(report.nodes[id].implementation_unverified);
    Ok(())
}

struct Parameterized(Node<i64>);

impl ModelDefinition for Parameterized {
    type Config = (i64, bool, u32);

    fn build(builder: &mut GraphBuilder, (factor, alternate, build): Self::Config) -> Result<Self> {
        builder.build_identity(format!("build-{build}"))?;
        let root = builder.root("parameterized", "Parameterized", "parameterized")?;
        let source = builder.param(
            &root,
            "source",
            "source",
            Some(7_i64),
            ParamOptions::default(),
        )?;
        let output = builder.reserve(&root, "output", "output", NodeOptions::new("combine@1"))?;
        let operation: fn(i64, i64) -> i64 = if alternate {
            i64::saturating_add
        } else {
            i64::saturating_mul
        };
        builder.operation_binding(output, if alternate { "add" } else { "multiply" })?;
        builder.operation_configuration(output, factor)?;
        builder.define(output, (source,), move |n: &i64| operation(*n, factor))?;
        Ok(Self(output))
    }
}

#[test]
fn declared_bindings_selectively_reuse_and_invalidate_cache() -> Result<()> {
    let engine = Engine::new();
    let mut state = engine.create::<Parameterized>((2, false, 1))?;
    assert_eq!(*engine.run_all(&state)?.get(state.model().0)?, 14);
    for (config, value, outcome) in [
        ((2, false, 1), 14, Outcome::Reused),
        ((3, false, 1), 21, Outcome::Evaluated),
        ((3, true, 1), 10, Outcome::Evaluated),
        ((3, true, 2), 10, Outcome::Evaluated),
    ] {
        state = engine.reconfigure(
            &state,
            |candidate| {
                *candidate = config;
                Ok(())
            },
            |_| Ok(()),
        )?;
        let target = state.model().0;
        let incremental = engine.evaluate(&state, target)?;
        assert_eq!(incremental.record(target)?.outcome, outcome);
        assert_eq!(*incremental.get(target)?, value);
        assert_eq!(
            *Engine::with_cache_capacity(0)
                .evaluate(&state, target)?
                .get(target)?,
            value
        );
    }
    Ok(())
}

#[test]
fn computed_and_module_annotations_are_visible_without_invalidating_results() -> Result<()> {
    module! {
        Annotated(config caption: String) {
            param source: i64 = 3;
            #[graph(label = &caption, description = "Module for reporting")]
            pub module reports {
                #[graph(label = &caption, description = "Canonical result")]
                pub node amount: i64 = identity(source);
            }
        }
    }
    let engine = Engine::new();
    let before = engine.create::<Annotated>("Before".into())?;
    let old_target = before.model().reports.amount;
    let older_run = engine.run_all(&before)?;
    let after = engine.reconfigure(
        &before,
        |caption| {
            *caption = "After".into();
            Ok(())
        },
        |_| Ok(()),
    )?;
    let target = after.model().reports.amount;
    assert_eq!(before.graph().revision(), after.graph().revision());
    let refreshed = after.refresh(&before, old_target)?;
    assert_eq!(
        after.graph().node_id(refreshed)?,
        after.graph().node_id(target)?
    );
    let id = after.graph().node_id(target)?;
    let module = after
        .graph()
        .inspect_module(after.model().reports.module_id())?;
    assert_eq!(module.label, "After");
    assert_eq!(module.description, "Module for reporting");
    assert_eq!(
        after.graph().description().nodes[id].description,
        "Canonical result"
    );
    assert_eq!(after.graph().description().nodes[id].label, "After");
    let run = engine.run_all(&after)?;
    assert_eq!(run.record(target)?.outcome, Outcome::Reused);
    assert!(older_run.compare(&run)?.nodes[id].metadata_changed);
    assert!(after.structure_change().unwrap().metadata_only.contains(id));
    Ok(())
}
