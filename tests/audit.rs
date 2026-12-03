use graphwright::{
    Engine, Graph, InputState, LiveHistory, Result,
    audit::Status,
    engine::{ExecutionSettings, Outcome, RunRequest, Snapshot},
    graph::InputOptions,
    module,
    persistence::{read_json, write_json},
    value::ValueComparison,
};
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct SolverError {
    iterations: u32,
}

impl graphwright::Value for SolverError {}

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
        pub input iterations: u32 = 12;
        pub try node solution: u32 = solve(iterations);
        pub node total: u32 = identity(solution);
        pub node independent: u32 = identity(iterations);
    }
}

#[test]
fn fallible_nodes_preserve_diagnostics_and_block_only_their_consumers() -> Result<()> {
    assert_eq!(solve(&5), Err(SolverError { iterations: 5 }));
    assert_eq!(solve(&10), Ok(10));

    let (graph, model) = Graph::build(|g| {
        g.register::<SolverError>("solver-error@1")?;
        Solver::build(g)
    })?;
    let engine = LiveHistory::new(graph.clone())?;
    let baseline = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    assert_eq!(*baseline.execution.get(model.total)?, 12);

    engine.transaction(|tx| tx.set(model.iterations, 5))?;
    let failed = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    let id = graph.node_id(model.solution)?;
    let record = &failed.snapshot.records[id];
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
        failed.execution.error::<SolverError, _>(model.solution)?,
        &SolverError { iterations: 5 }
    );
    assert!(failed.snapshot.has_failures());
    assert_eq!(
        failed.snapshot.records[graph.node_id(model.total)?].blocked_by,
        std::slice::from_ref(id)
    );
    let total = graph.node_id(model.total)?;
    assert_eq!(
        failed.snapshot.blocked_paths(total)?[id],
        [total.clone(), id.clone()]
    );
    assert!(failed.execution.get(model.total).is_err());
    assert_eq!(*failed.execution.get(model.independent)?, 5);
    assert_eq!(
        baseline.execution.compare(&failed.execution)?.nodes[id].status,
        Status::Failed
    );

    engine.transaction(|tx| tx.set(model.iterations, 20))?;
    let recovered = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    assert_eq!(*recovered.execution.get(model.total)?, 20);
    assert!(!recovered.snapshot.has_failures());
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
        pub input amount: f64 = 10.0;

        pub node measurement: Measurement = value(amount);

        pub node null: () = unit();
        pub node nan: f64 = not_a_number();
    }
}

fn unit() {}
fn not_a_number() -> f64 {
    f64::NAN
}

#[test]
fn domain_comparison_is_independent_of_value_encoding() -> Result<()> {
    let (graph, model) = Graph::build(|g| {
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
        Reading::build(g)
    })?;
    let mut scenario = InputState::with_defaults(&graph)?;
    let baseline = run_all(&graph, &scenario)?;
    scenario.set(model.amount, 10.05)?;
    let candidate = run_all(&graph, &scenario)?;
    let id = graph.node_id(model.measurement)?;
    let report = baseline.compare(&candidate)?;
    assert_eq!(report.nodes[id].status, Status::WithinTolerance);
    assert_eq!(
        report.first_divergences(),
        &[graph.node_id(model.amount)?.clone()].into()
    );
    let saved: Snapshot = serde_json::from_slice(&serde_json::to_vec(baseline.snapshot())?)?;
    assert_eq!(saved, *baseline.snapshot());
    assert_eq!(
        saved.records[graph.node_id(model.null)?].value,
        Some(serde_json::Value::Null)
    );
    assert_eq!(
        saved
            .compare_using(candidate.snapshot(), &graph, None)?
            .nodes[id]
            .status,
        Status::WithinTolerance
    );
    assert_eq!(
        saved.compare(candidate.snapshot())?.nodes[id].status,
        Status::Unavailable
    );
    let mut historical = saved.clone();
    historical.format_version = 1;
    historical.check_format()?;
    assert!(historical.compare(candidate.snapshot()).is_err());

    let (serde_only, serde_only_model) = Graph::build(|g| {
        g.register::<Measurement>("measurement@1")?;
        Reading::build(g)
    })?;
    let run = run_all(&serde_only, &InputState::with_defaults(&serde_only)?)?;
    assert_eq!(run.get(serde_only_model.measurement)?.amount, 10.0);
    assert_eq!(run.compare(&run)?.nodes[id].status, Status::Unavailable);
    assert_eq!(
        saved
            .compare_using(candidate.snapshot(), &serde_only, None)?
            .nodes[id]
            .status,
        Status::Unavailable
    );

    assert_eq!(
        saved.compare(candidate.snapshot())?.nodes[graph.node_id(model.nan)?].status,
        Status::Equal
    );

    let engine = LiveHistory::with_scenario(graph.clone(), scenario)?;
    let request = RunRequest::node(&graph, model.measurement)?;
    let first = engine.run(request.clone(), ExecutionSettings::default(), false)?;
    let context = ExecutionSettings {
        context: [("seed".into(), serde_json::json!(42))].into(),
    };
    let second = engine.run(request.clone(), context.clone(), false)?;
    assert_eq!(first.snapshot.records[id].outcome, Outcome::Evaluated);
    assert_eq!(second.snapshot.records[id].outcome, Outcome::Evaluated);
    let third = engine.run(request, context, false)?;
    assert_eq!(third.snapshot.records[id].outcome, Outcome::Reused);
    assert_eq!(
        third.snapshot.records[id].provenance,
        second.snapshot.records[id].provenance
    );
    assert_eq!(
        third.snapshot.records[graph.node_id(model.null)?].outcome,
        Outcome::Skipped
    );
    Ok(())
}

module! {
    NestedGroup(config number: u32) {
        pub input input: u32 = number;
        pub node result: u32 = identity(input);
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
    let (graph, model) = Graph::build(|g| {
        Pension::build(
            g,
            vec![
                (
                    "north".into(),
                    vec![("active".into(), 5), ("retired".into(), 8)],
                ),
                ("south".into(), vec![("active".into(), 10)]),
            ],
        )
    })?;
    let scenario = InputState::with_defaults(&graph)?;
    let run = run_all(&graph, &scenario)?;
    let north = model.companies.get("north")?;
    assert_eq!(
        north.groups.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        ["active", "retired"]
    );
    let input = graph.node_id(north.groups.get("active")?.input)?;
    assert_eq!(*run.get(model.output.total)?, 23);
    let impact = graph.description().impact(input)?;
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
    write_json(run.snapshot(), std::fs::File::create(&saved)?)?;
    let mut edited = scenario;
    edited.set(north.groups.get("active")?.input, 30)?;
    let candidate = directory.0.join("candidate.json");
    write_json(
        run_all(&graph, &edited)?.snapshot(),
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
    let inspected: serde_json::Value = read_json(stdout.as_slice())?;
    assert_eq!(inspected["execution"]["value"], 23);
    let stdout = cli(&["impact", saved, "companies.north.groups.active.input"])?;
    let impacted: Vec<String> = read_json(stdout.as_slice())?;
    assert!(impacted.contains(&"output.total".into()));
    let stdout = cli(&["diff", saved, candidate, "--module", "companies.north"])?;
    let report: graphwright::audit::Report = read_json(stdout.as_slice())?;
    assert_eq!(report.first_divergences(), &[input.clone()].into());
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

#[test]
fn wide_integer_inputs_round_trip_without_float_rounding() -> Result<()> {
    let (graph, input) = Graph::build(|g| {
        let root = g.root("check", "Check", "check@1")?;
        g.input(
            &root,
            "amount",
            "amount",
            Some(0_u128),
            InputOptions::default(),
        )
    })?;
    let mut scenario = InputState::with_defaults(&graph)?;
    scenario.set(input, 9_007_199_254_740_993)?;
    let saved: InputState = serde_json::from_slice(&serde_json::to_vec(&scenario)?)?;
    let restored = saved.restore(&graph)?;
    assert_eq!(*restored.get(input)?, 9_007_199_254_740_993);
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
        pub input amount: u32 = 2;
        node intermediate: u32 = twice(amount);
        pub node total: u32 = identity(intermediate);
    }
}

module! {
    NewProjection @ "projection"() {
        pub input amount: u32 = 200;
        node adjusted @ "intermediate": u32 = thrice(amount);
        pub node total: u32 = identity(adjusted);
    }
}

#[test]
fn saved_scenarios_and_private_intermediates_align_across_model_releases() -> Result<()> {
    let (old, original) = Graph::build(|builder| {
        builder.build_version("projection@1");
        OldProjection::build(builder)
    })?;
    let (new, updated) = Graph::build(|builder| {
        builder.build_version("projection@2");
        NewProjection::build(builder)
    })?;
    let mut baseline_scenario = InputState::with_defaults(&old)?;
    baseline_scenario.set(original.amount, 10)?;
    let saved: graphwright::InputState =
        serde_json::from_slice(&serde_json::to_vec(&baseline_scenario)?)?;
    let migrated = saved.migrate_saved(&new)?;

    assert_ne!(
        migrated.input_revision(updated.amount)?,
        baseline_scenario.input_revision(original.amount)?
    );
    let baseline = run_all(&old, &baseline_scenario)?;
    let candidate = run_all(&new, &migrated)?;
    assert_eq!(*baseline.get(original.total)?, 20);
    assert_eq!(*candidate.get(updated.total)?, 30);
    let saved: Snapshot = serde_json::from_slice(&serde_json::to_vec(baseline.snapshot())?)?;
    let differences = saved.compare(candidate.snapshot())?;
    let intermediate = new.description().find("adjusted").unwrap();
    assert_eq!(
        differences.first_divergences(),
        &[intermediate.clone()].into()
    );
    assert_eq!(differences.nodes[intermediate].status, Status::Changed);
    assert!(differences.nodes[intermediate].metadata_changed);
    assert!(!new.description().nodes[intermediate].public);
    Ok(())
}

fn run_all(graph: &Graph, inputs: &InputState) -> Result<graphwright::Execution> {
    Engine::new().evaluate_inputs(graph, inputs, RunRequest::All, ExecutionSettings::default())
}
