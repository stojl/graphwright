use graphwright::{
    Engine, GraphBuilder, ModelDefinition, Result,
    audit::{Comparison, Status},
    engine::{ExecutionSettings, Outcome, Retention, Snapshot},
    module,
    persistence::write_json,
    value::ValueComparison,
};
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, graphwright::Value)]
#[graph(schema = "solver-error@1")]
struct SolverError {
    iterations: u32,
}

impl std::fmt::Display for SolverError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "no convergence after {} iterations", self.iterations)
    }
}

fn solve(attempts: &u32) -> std::result::Result<u32, SolverError> {
    if *attempts < 10 {
        Err(SolverError {
            iterations: *attempts,
        })
    } else {
        Ok(*attempts)
    }
}

fn identity(value: &u32) -> u32 {
    *value
}

module! {
    Solver() {
        pub param iterations: u32 = 12;
        pub try node solution: u32 = solve(iterations);
        pub node total: u32 = identity(solution);
        pub node independent: u32 = identity(iterations);
    }
}

#[test]
fn fallible_nodes_preserve_diagnostics_and_block_only_their_consumers() -> Result<()> {
    assert_eq!(solve(&5), Err(SolverError { iterations: 5 }));
    assert_eq!(solve(&10), Ok(10));

    let engine = Engine::new();
    let base = engine.create::<Solver>(())?;
    let (graph, model) = (base.graph(), base.model());
    let baseline = engine.run_all(&base)?;
    assert_eq!(*baseline.get(model.total)?, 12);

    let edited = engine.edit(&base, |tx| tx.set(model.iterations, 5))?;
    let failed = engine.run_all(&edited)?;
    let id = graph.node_id(model.solution)?;
    let record = &failed.archive().records[id];
    assert_eq!(record.outcome, Outcome::Failed);
    assert_eq!(
        record.error.as_deref(),
        Some("no convergence after 5 iterations")
    );
    assert_eq!(
        record.error_details,
        Some(serde_json::json!({ "iterations": 5 }))
    );
    assert_eq!(
        failed.error::<SolverError, _>(model.solution)?,
        &SolverError { iterations: 5 }
    );
    assert!(failed.evidence().has_failures());
    assert_eq!(
        failed.evidence().records[graph.node_id(model.total)?].blocked_by,
        std::slice::from_ref(id)
    );
    let total = graph.node_id(model.total)?;
    assert_eq!(
        failed.evidence().blocked_paths(total)?[id],
        [total.clone(), id.clone()]
    );
    assert!(failed.get(model.total).is_err());
    assert_eq!(*failed.get(model.independent)?, 5);
    assert_eq!(baseline.compare(&failed)?.nodes[id].status, Status::Failed);

    let edited = engine.edit(&edited, |tx| tx.set(model.iterations, 20))?;
    let recovered = engine.run_all(&edited)?;
    assert_eq!(*recovered.get(model.total)?, 20);
    assert!(!recovered.evidence().has_failures());
    Ok(())
}

#[derive(Clone, Deserialize, Serialize)]
struct Measurement {
    id: u32,
    amount: f64,
}

impl graphwright::Value for Measurement {}

fn value(amount: &f64) -> Measurement {
    Measurement {
        id: 1,
        amount: *amount,
    }
}

module! {
    Reading() {
        pub param amount: f64 = 10.0;

        pub node measurement: Measurement = value(amount);

        pub node null: () = unit();
        pub node nan: f64 = not_a_number();
    }
}

fn unit() {}
fn not_a_number() -> f64 {
    f64::NAN
}

/// Reading with an application comparator for measurements.
struct ComparedReading(Reading);

impl ModelDefinition for ComparedReading {
    type Config = ();

    fn build(g: &mut GraphBuilder, (): ()) -> Result<Self> {
        g.register_codec::<Measurement>(
            "measurement@1",
            |measurement| Ok(serde_json::to_value(measurement)?),
            |json| Ok(serde_json::from_value(json.clone())?),
        )?;
        g.register_comparator::<Measurement>(|a, b| {
            let delta = (a.amount - b.amount).abs();
            let detail = serde_json::json!({ "ids": [a.id, b.id], "absolute_delta": delta });
            if a.id != b.id || delta > 0.1 {
                ValueComparison::Different(detail)
            } else if delta == 0.0 {
                ValueComparison::Equal
            } else {
                ValueComparison::WithinTolerance(detail)
            }
        });
        Ok(Self(Reading::build(g)?))
    }
}

struct SerdeReading(Reading);

impl ModelDefinition for SerdeReading {
    type Config = ();

    fn build(g: &mut GraphBuilder, (): ()) -> Result<Self> {
        g.register::<Measurement>("measurement@1")?;
        Ok(Self(Reading::build(g)?))
    }
}

#[test]
fn domain_comparison_is_independent_of_value_encoding() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<ComparedReading>(())?;
    let (graph, model) = (base.graph(), &base.model().0);
    let baseline = engine.run_all(&base)?;
    let edited = engine.edit(&base, |tx| tx.set(model.amount, 10.05))?;
    let candidate = engine.run_all(&edited)?;
    let id = graph.node_id(model.measurement)?;
    let report = baseline.compare(&candidate)?;
    assert_eq!(report.nodes[id].status, Status::WithinTolerance);
    assert_eq!(
        report.first_divergences(),
        &[graph.node_id(model.amount)?.clone()].into()
    );
    let saved: Snapshot = serde_json::from_slice(&serde_json::to_vec(baseline.archive())?)?;
    assert_eq!(saved, *baseline.archive());
    assert_eq!(
        saved.records[graph.node_id(model.null)?].value,
        Some(serde_json::Value::Null)
    );
    assert_eq!(
        saved
            .compare_using(candidate.archive(), graph, Comparison::default())?
            .nodes[id]
            .status,
        Status::WithinTolerance
    );
    assert_eq!(
        saved.compare(candidate.archive())?.nodes[id].status,
        Status::Changed
    );
    let mut historical = saved.clone();
    historical.format_version = 1;
    historical.check_format()?;
    assert!(historical.compare(candidate.archive()).is_err());

    // Without a comparator, equal encodings are equal values.
    let serde_only = engine.create::<SerdeReading>(())?;
    let run = engine.run_all(&serde_only)?;
    assert_eq!(run.get(serde_only.model().0.measurement)?.amount, 10.0);
    assert_eq!(run.compare(&run)?.nodes[id].status, Status::Equal);
    assert_eq!(
        saved
            .compare_using(
                candidate.archive(),
                serde_only.graph(),
                Comparison::default()
            )?
            .nodes[id]
            .status,
        Status::Changed
    );

    assert_eq!(
        saved.compare(candidate.archive())?.nodes[graph.node_id(model.nan)?].status,
        Status::Equal
    );

    let engine = Engine::new();
    let run = |settings: &ExecutionSettings| {
        engine.evaluate_with(
            &edited,
            model.measurement,
            settings.clone(),
            Retention::Targets,
        )
    };
    let context = ExecutionSettings {
        context: [("seed".into(), serde_json::json!(42))].into(),
    };
    let first = run(&ExecutionSettings::default())?;
    let second = run(&context)?;
    assert_eq!(first.record(model.measurement)?.outcome, Outcome::Evaluated);
    assert_eq!(
        second.record(model.measurement)?.outcome,
        Outcome::Evaluated
    );
    let third = run(&context)?;
    assert_eq!(third.record(model.measurement)?.outcome, Outcome::Reused);
    assert_eq!(
        third.record(model.measurement)?.provenance,
        second.record(model.measurement)?.provenance
    );
    assert_eq!(third.record(model.null)?.outcome, Outcome::Skipped);
    Ok(())
}

module! {
    NestedGroup(config number: u32) {
        pub param param: u32 = number;
        pub node result: u32 = identity(param);
    }
}

fn sum(values: &[&u32]) -> u32 {
    values.iter().map(|value| **value).sum()
}

module! {
    Company(config groups: Vec<(String, u32)>) {
        pub module groups = for (key, people) in groups {
            key => NestedGroup(people)
        };
        pub node result: u32 = sum(groups[*].result);
    }
}

type Companies = Vec<(String, Vec<(String, u32)>)>;

module! {
    Pension(config companies: Companies) {
        pub module companies = for (key, groups) in companies {
            key => Company(groups)
        };
        pub module output {
            pub node total: u32 = sum(companies[*].result);
        }
    }
}

#[test]
fn nested_hierarchy_is_used_for_inspection_impact_and_cli() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<Pension>(vec![
        (
            "north".into(),
            vec![("active".into(), 5), ("retired".into(), 8)],
        ),
        ("south".into(), vec![("active".into(), 10)]),
    ])?;
    let (graph, model) = (scenario.graph(), scenario.model());
    let run = engine.run_all(&scenario)?;
    let north = model.companies.get("north")?;
    assert_eq!(
        north.groups.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        ["active", "retired"]
    );
    let param = graph.node_id(north.groups.get("active")?.param)?;
    assert_eq!(*run.get(model.output.total)?, 23);
    let impact = graph.description().impact(param)?;
    assert_eq!(impact.len(), 3);
    assert!(impact.contains(graph.node_id(model.output.total)?));

    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let directory =
        Temp(std::env::temp_dir().join(format!("graphwright-test-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir(&directory.0)?;
    let saved = directory.0.join("baseline.json");
    write_json(run.archive(), std::fs::File::create(&saved)?)?;
    let active = north.groups.get("active")?.param;
    let edited = engine.edit(&scenario, |tx| tx.set(active, 30))?;
    let candidate = directory.0.join("candidate.json");
    write_json(
        engine.run_all(&edited)?.archive(),
        std::fs::File::create(&candidate)?,
    )?;
    let saved = saved.to_str().unwrap();
    let candidate = candidate.to_str().unwrap();

    let cli = |args: &[&str]| -> Result<Vec<u8>> {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_graphwright"))
            .args(args)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    };
    let stdout = cli(&["inspect", saved, "output.total"])?;
    let inspected: serde_json::Value = serde_json::from_slice(&stdout)?;
    assert_eq!(inspected["execution"]["value"], 23);
    let stdout = cli(&["impact", saved, "companies.north.groups.active.param"])?;
    let impacted: Vec<String> = serde_json::from_slice(&stdout)?;
    assert!(impacted.contains(&"output.total".into()));
    let stdout = cli(&["diff", saved, candidate, "--module", "companies.north"])?;
    let report: graphwright::audit::Report = serde_json::from_slice(&stdout)?;
    assert_eq!(report.first_divergences(), &[param.clone()].into());
    let stdout = cli(&[
        "graph",
        saved,
        "--format",
        "dot",
        "--collapse",
        "companies.north",
    ])?;
    let dot = String::from_utf8(stdout).map_err(io::Error::other)?;
    assert!(dot.contains("shape=box"));
    assert!(dot.contains(" -> "));
    Ok(())
}

module! {
    WideInteger() {
        pub param amount: u128 = 0;
    }
}

#[test]
fn wide_integer_params_round_trip_without_float_rounding() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<WideInteger>(())?;
    let edited = engine.edit(&scenario, |tx| {
        tx.set(tx.model().amount, 9_007_199_254_740_993)
    })?;
    let saved = serde_json::from_slice(&serde_json::to_vec(&engine.save(&edited)?)?)?;
    let restored = engine.restore::<WideInteger>(&saved)?;
    assert_eq!(
        *restored.get(restored.model().amount)?,
        9_007_199_254_740_993
    );
    Ok(())
}

fn twice(amount: &u32) -> u32 {
    amount * 2
}

fn thrice(amount: &u32) -> u32 {
    amount * 3
}

module! {
    OldProjection @ "projection"() {
        pub param amount: u32 = 2;
        node intermediate: u32 = twice(amount);
        pub node total: u32 = identity(intermediate);
    }
}

module! {
    NewProjection @ "projection"() {
        pub param amount: u32 = 200;
        node adjusted @ "intermediate": u32 = thrice(amount);
        pub node total: u32 = identity(adjusted);
    }
}

#[test]
fn saved_scenarios_and_private_intermediates_align_across_model_releases() -> Result<()> {
    let engine = Engine::new();
    let old = engine.create::<OldProjection>(())?;
    let old = engine.edit(&old, |tx| tx.set(tx.model().amount, 10))?;
    let saved = serde_json::from_slice(&serde_json::to_vec(&engine.save(&old)?)?)?;
    let new = engine.restore::<NewProjection>(&saved)?;
    let (original, updated) = (old.model(), new.model());
    assert_ne!(
        new.param_version(updated.amount)?,
        old.param_version(original.amount)?
    );
    let baseline = engine.run_all(&old)?;
    let candidate = engine.run_all(&new)?;
    assert_eq!(*baseline.get(original.total)?, 20);
    assert_eq!(*candidate.get(updated.total)?, 30);
    let saved: Snapshot = serde_json::from_slice(&serde_json::to_vec(baseline.archive())?)?;
    let differences = saved.compare(candidate.archive())?;
    let intermediate = new.graph().description().find("adjusted").unwrap();
    assert_eq!(
        differences.first_divergences(),
        &[intermediate.clone()].into()
    );
    assert_eq!(differences.nodes[intermediate].status, Status::Changed);
    assert!(differences.nodes[intermediate].metadata_changed);
    assert!(!new.graph().description().nodes[intermediate].public);
    Ok(())
}
