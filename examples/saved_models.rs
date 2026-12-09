//! Generate a saved-model corpus and compare it with the current model.

use graphwright::{
    Engine, Error, ExecutionContext, Result,
    audit::{FloatTolerance, RunComparison, Status},
    engine::{RerunOptions, Retention, Snapshot},
    module,
    persistence::{MigrationRegistry, ScenarioArtifact, read_json, write_json_new},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::BufReader,
    path::{Path, PathBuf},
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
        pub node total: f64 = identity(adjusted);
        pub node units: f64 = identity(subtotal);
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
        pub node total: f64 = identity(adjusted);
        pub node units: f64 = identity(subtotal);
    }
}

struct Rates {
    historical: bool,
}

impl Rates {
    fn read(&self, feed: &str) -> std::result::Result<f64, String> {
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
                (model.total, model.units),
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

fn read<T: serde::de::DeserializeOwned>(path: PathBuf) -> Result<T> {
    read_json(BufReader::new(File::open(path)?))
}

fn check_model(
    directory: &Path,
    engine: &Engine,
    migrations: &MigrationRegistry,
    target_paths: &[String],
    tolerance: Option<FloatTolerance>,
) -> (&'static str, Json) {
    let mut report =
        json!({ "model": directory.file_name().unwrap_or_default().to_string_lossy() });
    let evaluated =
        (|| -> Result<&'static str> {
            let saved: ScenarioArtifact = read(directory.join("model.json"))?;
            report["revision"] = json!(saved.revision()?);
            let baseline = match read::<Snapshot>(directory.join("baseline.json")) {
                Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                    report["error"] = json!("missing baseline");
                    return Ok("incomparable");
                }
                other => other?,
            };
            report["baseline"] = json!(baseline.id);
            let targets = target_paths
                .iter()
                .map(|path| {
                    baseline
                        .graph
                        .find(path)
                        .cloned()
                        .ok_or_else(|| Error::Query(format!("unknown target {path}")))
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
            let run = rerun.execution;
            let candidate = run.archive();
            let difference = baseline.compare_run(
                candidate,
                RunComparison {
                    graph: Some(run.graph()),
                    float_tolerance: tolerance,
                },
            )?;
            let revision = rerun.model.revision()?;
            let revision_path = directory.join(format!("model-{revision}.json"));
            match write_json_new(&rerun.model, &revision_path) {
                Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let existing: ScenarioArtifact = read(revision_path)?;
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
            report["targets"] =
                json!(difference.targets.iter().map(|(id, status)| {
            let row = &difference.nodes[id];
            (id, json!({
                "status": status, "path": row.baseline_path, "detail": row.detail,
                "baseline": row.baseline_value, "candidate": row.candidate_value,
            }))
        }).collect::<BTreeMap<_, _>>());
            let statuses = difference.targets.values();
            Ok(
                if statuses.clone().any(|status| *status == Status::Failed) {
                    "failed"
                } else if statuses.clone().any(|status| {
                    matches!(
                        status,
                        Status::Added
                            | Status::Removed
                            | Status::Incompatible
                            | Status::NotRecorded
                            | Status::Unavailable
                    )
                }) {
                    "incomparable"
                } else if difference.matches() {
                    "unchanged"
                } else {
                    "changed"
                },
            )
        })();
    match evaluated {
        Ok(status) => (status, report),
        Err(error) => {
            report["error"] = json!(error.to_string());
            ("failed", report)
        }
    }
}

fn check(
    root: &Path,
    workers: usize,
    targets: &[String],
    tolerance: Option<FloatTolerance>,
) -> Result<()> {
    let engine = engine(false)?;
    let migrations = migrations()?;
    let mut models = fs::read_dir(root)?
        .map(|entry| {
            let entry = entry?;
            Ok(entry.file_type()?.is_dir().then(|| entry.path()))
        })
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    models.sort_unstable();
    let start = Instant::now();
    let mut counts = BTreeMap::from([
        ("unchanged", 0),
        ("changed", 0),
        ("incomparable", 0),
        ("failed", 0),
    ]);
    for chunk in models.chunks(workers) {
        thread::scope(|scope| {
            let jobs: Vec<_> = chunk
                .iter()
                .map(|path| {
                    let engine = &engine;
                    let migrations = &migrations;
                    scope.spawn(move || check_model(path, engine, migrations, targets, tolerance))
                })
                .collect();
            for (path, job) in chunk.iter().zip(jobs) {
                let (status, mut row) = job.join().unwrap_or_else(|_| {
                    (
                        "failed",
                        json!({
                            "model": path.file_name().unwrap_or_default().to_string_lossy(),
                            "error": "comparison worker panicked",
                        }),
                    )
                });
                *counts.get_mut(status).expect("known model status") += 1;
                row["status"] = json!(status);
                println!("{row}");
            }
        });
    }
    println!("{}", json!({ "counts": counts }));
    let seconds = start.elapsed().as_secs_f64();
    let peak = fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find(|line| line.starts_with("VmHWM:"))
                .map(str::to_owned)
        });
    eprintln!(
        "{} models in {seconds:.3}s, {:.1} models/s, peak RSS {}",
        models.len(),
        models.len() as f64 / seconds,
        peak.as_deref()
            .unwrap_or("unavailable")
            .trim_start_matches("VmHWM:")
            .trim()
    );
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
