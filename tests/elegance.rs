use graphwright::{
    Engine, Error, ExecutionContext, Graph, Result,
    audit::{FloatTolerance, RunComparison, Status},
    engine::{Outcome, RerunOptions, Retention, RunMode, Snapshot},
    module,
    persistence::{MigrationRegistry, ScenarioArtifact, read_json, write_json_new},
    value::ValueComparison,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicI64, AtomicUsize, Ordering},
};

struct Repository {
    reading: AtomicI64,
    calls: AtomicUsize,
}

impl Repository {
    fn read(&self, size: &usize) -> std::result::Result<Vec<i64>, &'static str> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let value = self.reading.load(Ordering::SeqCst);
        if value < 0 {
            Err("unavailable")
        } else {
            Ok(vec![value; *size])
        }
    }
}

#[allow(
    clippy::ptr_arg,
    reason = "graph dependencies use the exact declared type"
)]
fn first(values: &Vec<i64>) -> i64 {
    values[0]
}

#[allow(
    clippy::ptr_arg,
    reason = "graph dependencies use the exact declared type"
)]
fn total(values: &Vec<i64>) -> i64 {
    values.iter().sum()
}

fn copy(value: &i64) -> i64 {
    *value
}

module! {
    Diamond() {
        param size: usize = 1024;
        pub param unrelated: i64 = 10;
        #[graph(resource = Repository)]
        pub try node shared: Vec<i64> = Repository::read(size);
        pub node first: i64 = first(shared);
        pub node total: i64 = total(shared);
        pub node independent: i64 = copy(unrelated);
    }
}

#[test]
fn tuple_demand_shares_observations_and_pins_results_through_refresh_and_eviction() -> Result<()> {
    let context = ExecutionContext::new().with_resource(
        Repository {
            reading: AtomicI64::new(4),
            calls: AtomicUsize::new(0),
        },
        "tenant-a",
    )?;
    let repository = context.resource::<Repository>()?;
    let engine = Engine::with_context(context);
    let scenario = engine.create::<Diamond>(())?;
    let model = scenario.model();
    let before = engine.evaluate(&scenario, (model.first, model.total))?;
    assert_eq!(
        (*before.get(model.first)?, *before.get(model.total)?),
        (4, 4096)
    );
    assert_eq!(repository.calls.load(Ordering::SeqCst), 1);
    assert_eq!(before.record(model.independent)?.outcome, Outcome::Skipped);
    assert_eq!(
        before.record(model.first)?.observations,
        before.record(model.total)?.observations
    );
    assert_eq!(scenario.graph().consumers(model.shared)?.count(), 2);
    let edited = engine.edit(&scenario, |tx| tx.set(model.unrelated, 12))?;
    let expanded = engine.evaluate(&edited, (model.shared, model.independent))?;
    assert_eq!(expanded.record(model.shared)?.outcome, Outcome::Reused);
    let pinned = expanded.shared(model.shared)?;
    assert!(std::ptr::eq(pinned.as_ref(), expanded.get(model.shared)?));
    assert_eq!(repository.calls.load(Ordering::SeqCst), 1);
    let (saved, baseline) =
        engine.record_run(&edited, (model.first, model.total), Retention::Targets)?;

    repository.reading.store(5, Ordering::SeqCst);
    let refreshed = engine.edit(&edited, |tx| tx.invalidate(model.shared))?;
    let fresh = engine.evaluate(&refreshed, (model.first, model.total))?;
    assert_eq!(fresh.record(model.total)?.outcome, Outcome::Evaluated);
    assert_eq!(*fresh.get(model.total)?, 5120);
    assert_eq!(repository.calls.load(Ordering::SeqCst), 2);
    let (refreshed_model, current) =
        engine.record_run(&refreshed, (model.first, model.total), Retention::Targets)?;
    assert_eq!(saved.revision()?, refreshed_model.revision()?);
    let report = baseline
        .archive()
        .compare_run(current.archive(), RunComparison::default())?;
    assert_eq!(
        report.targets[scenario.graph().node_id(model.total)?],
        Status::Changed
    );
    assert!(report.nodes[scenario.graph().node_id(model.shared)?].invalidation_changed);
    assert_eq!(repository.calls.load(Ordering::SeqCst), 2);

    engine.clear_cache()?;
    repository.reading.store(-1, Ordering::SeqCst);
    let failed = engine.evaluate(&refreshed, (model.first, model.total, model.independent))?;
    assert_eq!(failed.record(model.shared)?.outcome, Outcome::Failed);
    assert_eq!(failed.record(model.total)?.outcome, Outcome::Blocked);
    assert_eq!(*failed.get(model.independent)?, 12);
    assert_eq!(repository.calls.load(Ordering::SeqCst), 3);
    repository.reading.store(7, Ordering::SeqCst);
    assert_eq!(
        *engine.evaluate(&refreshed, model.first)?.get(model.first)?,
        7
    );
    assert_eq!(repository.calls.load(Ordering::SeqCst), 4);
    assert_eq!(pinned[0], 4);
    assert_eq!(*before.get(model.total)?, 4096);

    let second = Engine::with_context(ExecutionContext::new().with_resource(
        Repository {
            reading: AtomicI64::new(100),
            calls: AtomicUsize::new(0),
        },
        "tenant-b",
    )?);
    let restored = second.restore::<Diamond>(&engine.save(&refreshed)?)?;
    let first = restored.model().first;
    assert_eq!(*second.evaluate(&restored, first)?.get(first)?, 100);
    Ok(())
}

fn identity(value: &f64) -> f64 {
    *value
}
fn price_v2(value: &f64) -> f64 {
    value + 0.125
}
fn count(value: &f64) -> u64 {
    *value as u64
}
fn count_label(value: &f64) -> String {
    value.to_string()
}
fn fail(_: &f64) -> std::result::Result<f64, &'static str> {
    Err("no rate")
}

module! {
    #[graph(definition = "history-test", model_schema_version = 1, config_schema = "count@1")]
    Original @ "model"(config initial: u32) {
        param price: f64 = f64::from(initial);
        node subtotal: f64 = identity(price);
        pub node total: f64 = identity(subtotal);
        pub node unchanged: f64 = identity(price);
        pub node removed: f64 = identity(price);
        pub node typed: u64 = count(price);
        pub node offline: f64 = identity(price);
        pub node unrecorded: f64 = identity(price);
    }
}

module! {
    #[graph(definition = "history-test", model_schema_version = 2, config_schema = "model@2")]
    Current @ "model"(config initial: (u32,)) {
        param price: f64 = f64::from(initial.0);
        node renamed: f64 = price_v2(price);
        pub node total: f64 = identity(renamed);
        pub node unchanged: f64 = identity(price);
        pub node typed: String = count_label(price);
        pub try node offline: f64 = fail(price);
        pub node unrecorded: f64 = identity(price);
        pub node added: f64 = identity(price);
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn create() -> Result<Self> {
        let path =
            std::env::temp_dir().join(format!("graphwright-elegance-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn recorded_runs_survive_migration_and_compare_in_a_separate_process() -> Result<()> {
    let path = Scratch::create()?;
    let model_path = path.0.join("model.json");
    let baseline_path = path.0.join("baseline.json");
    let candidate_path = path.0.join("candidate.json");
    {
        let engine = Engine::new();
        let scenario = engine.create::<Original>(16)?;
        let model = scenario.model();
        let subtotal = scenario
            .graph()
            .description()
            .find("subtotal")
            .unwrap()
            .clone();
        let (saved, run) = engine.record_run(
            &scenario,
            (
                model.total,
                model.unchanged,
                model.removed,
                model.typed,
                model.offline,
            ),
            Retention::Selected(BTreeSet::from([subtotal])),
        )?;
        write_json_new(&saved, &model_path)?;
        write_json_new(run.archive(), &baseline_path)?;
        assert!(
            matches!(write_json_new(&saved, &baseline_path), Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists)
        );
        engine.clear_cache()?;
    }
    let baseline_bytes = fs::read(&baseline_path)?;
    let saved: ScenarioArtifact = read_json(File::open(&model_path)?)?;
    let baseline: Snapshot = read_json(baseline_bytes.as_slice())?;
    let mut migrations = MigrationRegistry::default();
    migrations.register("history-test", 1, 2, |draft| {
        draft.configuration = serde_json::json!([draft.configuration]);
        Ok(())
    })?;
    let engine = Engine::new();
    let preview = engine.create::<Current>((0,))?;
    let new_id = |path| preview.graph().description().find(path).unwrap().clone();
    let old_id = |path| baseline.graph.find(path).unwrap().clone();
    let mut targets: BTreeSet<_> = baseline.requested.iter().cloned().collect();
    targets.extend([new_id("added"), old_id("unrecorded")]);
    let rerun = engine.rerun::<Current>(
        &saved,
        &baseline,
        RerunOptions {
            migrations: Some(&migrations),
            targets: Some(&targets),
            node_mappings: BTreeMap::from([(old_id("subtotal"), new_id("renamed"))]),
            ..RerunOptions::default()
        },
    )?;
    let current = rerun.execution.archive();
    assert_eq!(rerun.migration.as_ref().unwrap().steps, [(1, 2)]);
    let metadata = current.saved_model.as_ref().unwrap();
    assert_eq!(metadata.source_revision, saved.revision()?);
    assert_eq!(metadata.evaluated_revision, rerun.model.revision()?);
    assert_eq!(metadata.baseline, Some(baseline.id));
    assert_eq!(metadata.mode, RunMode::Live);
    assert!(metadata.configuration_changed);
    let report = baseline.compare_run(current, RunComparison::default())?;
    for (id, status) in [
        (old_id("total"), Status::Changed),
        (old_id("unchanged"), Status::Equal),
        (old_id("removed"), Status::Removed),
        (old_id("typed"), Status::Incompatible),
        (old_id("offline"), Status::Failed),
        (old_id("unrecorded"), Status::NotRecorded),
        (new_id("added"), Status::Added),
    ] {
        assert_eq!(report.targets[&id], status, "{id}");
    }
    assert_eq!(
        report.first_divergences(),
        &BTreeSet::from([old_id("subtotal")])
    );
    assert!(report.candidate_evidence_gaps.contains(&old_id("price")));
    assert_eq!(
        report.nodes[&old_id("total")].baseline_value,
        Some(serde_json::json!(16.0))
    );
    assert_eq!(
        report.nodes[&old_id("total")].candidate_value,
        Some(serde_json::json!(16.125))
    );

    for (absolute, relative, status) in [
        (0.124, 0.0, Status::Changed),
        (0.125, 0.0, Status::WithinTolerance),
        (0.0, 0.125 / 16.125, Status::WithinTolerance),
    ] {
        let report = baseline.compare_run(
            current,
            RunComparison {
                float_tolerance: Some(FloatTolerance::new(absolute, relative)?),
                ..RunComparison::default()
            },
        )?;
        assert_eq!(report.targets[&old_id("total")], status);
        assert_eq!(
            report.nodes[&old_id("total")].candidate_value,
            Some(serde_json::json!(16.125))
        );
    }
    let (graph, _) = Graph::build(|builder| {
        builder.register_comparator::<f64>(|before, after| {
            let detail = serde_json::json!({ "ledger_difference": after - before });
            if before == after {
                ValueComparison::Equal
            } else {
                ValueComparison::WithinTolerance(detail)
            }
        });
        Current::build(builder, (16,))
    })?;
    let structured = baseline.compare_run(
        current,
        RunComparison {
            graph: Some(&graph),
            ..RunComparison::default()
        },
    )?;
    assert_eq!(
        structured.targets[&old_id("total")],
        Status::WithinTolerance
    );
    assert_eq!(
        structured.nodes[&old_id("total")].detail,
        Some(serde_json::json!({ "ledger_difference": 0.125 }))
    );
    assert_eq!(
        structured.nodes[&old_id("total")].baseline_value,
        Some(serde_json::json!(16.0))
    );
    let missing = baseline
        .evidence_only()
        .compare_run(current, RunComparison::default())?;
    assert_eq!(missing.targets[&old_id("total")], Status::Unavailable);
    let mut different_saved = saved.clone();
    different_saved.configuration = serde_json::json!(12);
    assert!(
        engine
            .rerun::<Current>(&different_saved, &baseline, RerunOptions::default())
            .is_err()
    );

    write_json_new(current, &candidate_path)?;
    engine.clear_cache()?;
    let output = Command::new(env!("CARGO_BIN_EXE_graphwright"))
        .arg("diff")
        .arg(&baseline_path)
        .arg(&candidate_path)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let restarted: graphwright::audit::Report = read_json(output.stdout.as_slice())?;
    assert_eq!(restarted, report);
    let output = Command::new(env!("CARGO_BIN_EXE_graphwright"))
        .arg("inspect")
        .arg(&candidate_path)
        .args(["--limit", "2"])
        .output()?;
    assert!(output.status.success());
    let summary: serde_json::Value = read_json(output.stdout.as_slice())?;
    assert_eq!(summary["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(summary["node_count"], current.graph.nodes.len());
    assert_eq!(fs::read(baseline_path)?, baseline_bytes);
    Ok(())
}
