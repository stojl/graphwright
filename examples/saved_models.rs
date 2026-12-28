//! Generate a saved-model corpus and compare it with the current model.

use graphwright::{
    Engine, Error, ExecutionContext, Result,
    audit::{FloatTolerance, RunComparison, Verdict},
    engine::{RerunOptions, Retention, Snapshot},
    module,
    persistence::{MigrationRegistry, ScenarioArtifact, read_json, write_json_new},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::Path,
    thread,
    time::Instant,
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    feed: String,
    amounts: Vec<f64>,
    adjustment: f64,
}

module! {
    Line(config amount: f64) {
        pub param amount: f64 = amount;
    }
}

module! {
    #[graph(definition = "saved-ledger", model_schema_version = 1)]
    LedgerV1 @ "ledger"(config config: Config) {
        pub module lines = for (index, amount) in config.amounts.into_iter().enumerate() {
            index.to_string() => Line(amount)
        };
        param feed: String = config.feed;
        param adjustment: f64 = config.adjustment;
        node subtotal: f64 = sum(lines[*].amount);
        #[graph(resource = Rates)]
        try node rate: f64 = Rates::read(feed);
        node adjusted: f64 = adjusted_v1(subtotal, rate, adjustment);
        node total: f64 = identity(adjusted);
        node units: f64 = identity(subtotal);
        publish { total, units }
    }
}

module! {
    #[graph(definition = "saved-ledger", model_schema_version = 2)]
    Ledger @ "ledger"(config config: Config) {
        pub module lines = for (index, amount) in config.amounts.into_iter().enumerate() {
            index.to_string() => Line(amount)
        };
        param feed: String = config.feed;
        param adjustment: f64 = config.adjustment;
        node subtotal: f64 = sum(lines[*].amount);
        #[graph(resource = Rates)]
        try node rate: f64 = Rates::read(feed);
        node adjusted: f64 = adjusted_current(subtotal, rate, adjustment);
        node total: f64 = identity(adjusted);
        node units: f64 = identity(subtotal);
        publish { total, units }
    }
}

struct Rates {
    historical: bool,
}

impl Rates {
    fn read(&self, feed: &str) -> Result<f64, String> {
        if feed == "offline" && !self.historical {
            Err("rate feed unavailable".into())
        } else {
            Ok(1.25)
        }
    }
}

fn sum(amounts: &[&f64]) -> f64 {
    amounts.iter().map(|value| **value).sum()
}
fn identity(value: &f64) -> f64 {
    *value
}
fn adjusted_v1(subtotal: &f64, rate: &f64, adjustment: &f64) -> f64 {
    subtotal * rate + adjustment
}
fn adjusted_current(subtotal: &f64, rate: &f64, adjustment: &f64) -> f64 {
    subtotal * rate + adjustment * 2.0
}

fn engine(historical: bool) -> Result<Engine> {
    let context = ExecutionContext::new().with_resource(Rates { historical }, "example-rates")?;
    Ok(Engine::with_context_and_cache_capacity(context, 0))
}

fn seed(root: &Path, copies: usize) -> Result<()> {
    fs::create_dir(root)?;
    let engine = engine(true)?;
    for index in 0..copies {
        for case in [
            "unchanged",
            "changed",
            "missing-baseline",
            "bad-migration",
            "offline",
        ] {
            let directory = root.join(format!("{index:05}-{case}"));
            fs::create_dir(&directory)?;
            let scenario = engine.create::<LedgerV1>(Config {
                feed: case.into(),
                amounts: (1..=128)
                    .map(|amount| f64::from(amount) + index as f64)
                    .collect(),
                adjustment: if case == "changed" { 0.125 } else { 0.0 },
            })?;
            let model = scenario.model();
            let adjusted = scenario
                .graph()
                .description()
                .find("adjusted")
                .expect("adjusted node");
            let (saved, run) = engine.record_run(
                &scenario,
                model.published(),
                Retention::Selected(BTreeSet::from([adjusted.clone()])),
            )?;
            write_json_new(&saved, directory.join("model.json"))?;
            if case != "missing-baseline" {
                write_json_new(run.archive(), directory.join("baseline.json"))?;
            }
        }
    }
    Ok(())
}

fn migrations() -> Result<MigrationRegistry> {
    let mut registry = MigrationRegistry::default();
    registry.register("saved-ledger", 1, 2, |draft| {
        if draft.configuration["feed"] == "bad-migration" {
            return Err(Error::State(
                "unrecognized historical feed configuration".into(),
            ));
        }
        Ok(())
    })?;
    Ok(registry)
}

fn check_model(
    directory: &Path,
    engine: &Engine,
    migrations: &MigrationRegistry,
    target_paths: &[String],
    tolerance: Option<FloatTolerance>,
) -> (Verdict, Json) {
    let mut report = json!({});
    let verdict = compare(
        directory,
        engine,
        migrations,
        target_paths,
        tolerance,
        &mut report,
    )
    .unwrap_or_else(|error| {
        report["error"] = json!(error.to_string());
        Verdict::Failed
    });
    (verdict, report)
}

/// Fill in the report as evidence becomes available, so a later error keeps it.
fn compare(
    directory: &Path,
    engine: &Engine,
    migrations: &MigrationRegistry,
    target_paths: &[String],
    tolerance: Option<FloatTolerance>,
    report: &mut Json,
) -> Result<Verdict> {
    let saved: ScenarioArtifact = read_json(directory.join("model.json"))?;
    report["revision"] = json!(saved.revision()?);
    let baseline: Snapshot = match read_json(directory.join("baseline.json")) {
        Err(Error::Io(error)) if error.kind() == ErrorKind::NotFound => {
            report["error"] = json!("missing baseline");
            return Ok(Verdict::Incomparable);
        }
        other => other?,
    };
    report["baseline"] = json!(baseline.id);
    let targets = target_paths
        .iter()
        .map(|path| {
            let id = baseline.graph.find(path).cloned();
            id.ok_or_else(|| Error::Query(format!("unknown target {path}")))
        })
        .collect::<Result<BTreeSet<_>>>()?;
    let rerun = engine.rerun::<Ledger>(
        &saved,
        &baseline,
        RerunOptions {
            migrations: Some(migrations),
            targets: (!targets.is_empty()).then_some(&targets),
            ..RerunOptions::default()
        },
    )?;
    let candidate = rerun.execution.archive();
    let difference = baseline.compare_run(
        candidate,
        RunComparison {
            float_tolerance: tolerance,
            ..RunComparison::default()
        },
    )?;
    let revision = rerun.model.revision()?;
    let revision_path = directory.join(format!("model-{revision}.json"));
    match write_json_new(&rerun.model, &revision_path) {
        Err(Error::Io(error)) if error.kind() == ErrorKind::AlreadyExists => {
            let existing: ScenarioArtifact = read_json(revision_path)?;
            if existing.revision()? != revision {
                return Err(Error::State(
                    "saved revision file has different contents".into(),
                ));
            }
        }
        result => result?,
    }
    write_json_new(
        candidate,
        directory.join(format!("run-{}.json", candidate.id)),
    )?;
    report["migration"] = json!(rerun.migration);
    report["earliest_observed"] = json!(difference.first_divergences());
    report["evidence_gaps"] = json!(difference.candidate_evidence_gaps);
    report["targets"] = difference
        .targets
        .iter()
        .map(|(id, status)| {
            let row = &difference.nodes[id];
            let target = json!({
                "status": status, "path": row.baseline_path, "detail": row.detail,
                "baseline": row.baseline_value, "candidate": row.candidate_value,
            });
            (id.to_string(), target)
        })
        .collect();
    Ok(difference.verdict())
}

fn check(
    root: &Path,
    workers: usize,
    targets: &[String],
    tolerance: Option<FloatTolerance>,
) -> Result<()> {
    let engine = engine(false)?;
    let migrations = migrations()?;
    let mut models = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            models.push(entry.path());
        }
    }
    models.sort_unstable();
    let start = Instant::now();
    let mut counts = BTreeMap::from([
        (Verdict::Unchanged, 0),
        (Verdict::Changed, 0),
        (Verdict::Incomparable, 0),
        (Verdict::Failed, 0),
    ]);
    for chunk in models.chunks(workers) {
        thread::scope(|scope| {
            let jobs: Vec<_> = chunk
                .iter()
                .map(|path| {
                    let (engine, migrations) = (&engine, &migrations);
                    scope.spawn(move || check_model(path, engine, migrations, targets, tolerance))
                })
                .collect();
            for (path, job) in chunk.iter().zip(jobs) {
                let (verdict, mut row) = job.join().unwrap_or_else(|_| {
                    let report = json!({ "error": "comparison worker panicked" });
                    (Verdict::Failed, report)
                });
                *counts.entry(verdict).or_default() += 1;
                row["model"] = json!(path.file_name().unwrap_or_default().to_string_lossy());
                row["status"] = json!(verdict);
                println!("{row}");
            }
        });
    }
    println!("{}", json!({ "counts": counts }));
    let seconds = start.elapsed().as_secs_f64();
    eprintln!("{} models in {seconds:.3}s", models.len());
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let usage = || {
        Error::Query(
            "usage: saved_models seed DIR COPIES | check DIR WORKERS ABS REL [TARGET_PATH ...]"
                .into(),
        )
    };
    let count = |arg: &str| {
        arg.parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(usage)
    };
    match args.as_slice() {
        [verb, dir, copies] if verb == "seed" => seed(Path::new(dir), count(copies)?),
        [verb, dir, workers, abs, rel, targets @ ..] if verb == "check" => {
            let absolute = abs.parse().map_err(|_| usage())?;
            let relative = rel.parse().map_err(|_| usage())?;
            let tolerance = FloatTolerance::new(absolute, relative)?;
            check(Path::new(dir), count(workers)?, targets, Some(tolerance))
        }
        _ => Err(usage()),
    }
}
