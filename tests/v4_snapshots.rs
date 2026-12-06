use graphwright::{
    Engine, Error, Graph, ModelDefinition, ModuleDefinition, Node, Param, Result, Targets,
    engine::{ExecutionSettings, Outcome, ResultState, Retention},
    graph::{Argument, NodeOptions, ParamOptions},
    module,
};
use std::sync::atomic::{AtomicUsize, Ordering};

fn subtract(left: &i64, right: &i64) -> i64 {
    left - right
}

fn interval_width(high: &i64, low: &i64) -> std::result::Result<i64, &'static str> {
    (low <= high).then(|| high - low).ok_or("low exceeds high")
}

fn present(value: &Option<i64>) -> bool {
    value.is_some()
}

module! {
    Interval() {
        pub param low: i64 = 2;
        pub param high: i64 = 9;
        pub param data: Option<i64>;
        pub try node width: i64 = interval_width(high, low);
        pub node present: bool = present(data);
    }
}

#[test]
fn independent_branches_are_atomic_and_retained_results_survive_eviction() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<Interval>(())?;
    let model = base.model();
    let before = engine.run_all(&base)?;
    assert_eq!(before.get(model.width)?, &7);
    assert_eq!(before.outcome(model.data)?, ResultState::MissingParam);
    assert_eq!(before.outcome(model.present)?, ResultState::Blocked);

    let left = engine.edit(&base, |tx| tx.set(model.low, 3))?;
    let right = engine.edit(&base, |tx| tx.set(model.low, 7))?;
    assert_eq!(base.lineage(), right.lineage());
    assert_ne!(left.id(), right.id());
    assert_ne!(
        left.param_version(model.low)?,
        right.param_version(model.low)?
    );
    assert_eq!(
        left.param_version(model.high)?,
        base.param_version(model.high)?
    );

    let left_result = engine.evaluate(&left, model.width)?;
    assert_eq!(left_result.get(model.width)?, &6);
    let right_result = engine.evaluate(&right, model.width)?;
    assert_eq!(right_result.get(model.width)?, &2);
    assert_eq!(
        engine
            .evaluate(&left, model.width)?
            .record(model.width)?
            .outcome,
        Outcome::Reused
    );
    assert_eq!(right_result.outcome(model.high)?, ResultState::Unavailable);
    assert_eq!(
        right_result.outcome(model.present)?,
        ResultState::NotRequested
    );

    let invalid = engine.edit(&left, |tx| tx.set(model.high, 0))?;
    let failed = engine.evaluate(&invalid, model.width)?;
    assert_eq!(failed.outcome(model.width)?, ResultState::Failed);
    assert_eq!(
        failed.record(model.width)?.error.as_deref(),
        Some("low exceeds high")
    );
    assert_eq!(left.get(model.high)?, &9);
    let repaired = engine.edit(&left, |tx| {
        tx.set(model.high, 0)?;
        tx.set(model.low, -1)?;
        tx.set(model.data, None)
    })?;
    assert!(repaired.param_version(model.data)?.is_some());
    assert_eq!(
        engine
            .evaluate(&repaired, model.present)?
            .get(model.present)?,
        &false
    );
    let cleared = engine.edit(&repaired, |tx| tx.clear(model.low))?;
    let low = cleared.graph().node_id(model.low)?;
    assert_eq!(
        cleared.readiness(Targets::new().with(model.width))?.missing,
        [low.clone()].into()
    );
    assert_eq!(
        engine
            .evaluate(&cleared, model.width)?
            .outcome(model.width)?,
        ResultState::Blocked
    );
    assert!(engine.edit(&base, |tx| tx.reset(model.data)).is_err());
    assert_eq!(
        engine
            .edit(&cleared, |tx| {
                tx.reset(model.high)?;
                tx.reset(model.low)
            })?
            .get(model.low)?,
        &2
    );

    let foreign = engine.create::<Interval>(())?;
    assert_eq!(foreign.graph().revision(), base.graph().revision());
    assert_ne!(foreign.graph().revision_id(), base.graph().revision_id());
    assert_ne!(foreign.lineage(), base.lineage());
    assert!(engine.evaluate(&foreign, model.width).is_err());
    assert!(engine.edit(&foreign, |tx| tx.set(model.low, 5)).is_err());
    engine.clear_cache()?;
    let evidence = engine.evaluate_with(
        &right,
        Targets::new().with(model.width),
        ExecutionSettings::default(),
        Retention::Evidence,
    )?;
    assert_eq!(evidence.outcome(model.width)?, ResultState::Unavailable);
    assert!(evidence.record(model.width)?.provenance.is_some());
    assert_eq!(before.get(model.width)?, &7);
    assert_eq!(left_result.get(model.width)?, &6);
    assert!(left_result.is_for(&left));
    assert!(!left_result.is_for(&right));
    assert_eq!(
        base.readiness(Targets::new().with(model.present))?
            .missing
            .len(),
        1
    );
    assert_eq!(base.compare(&left)?.params.len(), 1);
    Ok(())
}

#[test]
fn session_publication_checks_the_expected_scenario_and_lineage() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<Interval>(())?;
    let session = graphwright::Session::new(base.clone());
    let earlier = engine.evaluate(&base, base.model().width)?;
    let left = engine.edit(&base, |tx| tx.set(tx.model().low, 3))?;
    let right = engine.edit(&base, |tx| tx.set(tx.model().low, 5))?;
    std::thread::scope(|scope| {
        let session = &session;
        let expected = base.id();
        let a = scope.spawn(move || session.commit(expected, left));
        let b = scope.spawn(move || session.commit(expected, right));
        let results = [a.join().unwrap(), b.join().unwrap()];
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert!(
            results
                .iter()
                .any(|result| matches!(result, Err(Error::Conflict(_))))
        );
    });
    let current = session.snapshot()?;
    let unrelated = engine.create::<Interval>(())?;
    assert!(session.commit(current.id(), unrelated).is_err());
    assert_eq!(session.snapshot()?.id(), current.id());
    assert_eq!(earlier.get(base.model().width)?, &7);
    Ok(())
}

#[test]
fn sweep_keeps_case_order_and_agrees_with_independent_evaluation() -> Result<()> {
    let engine = Engine::with_cache_capacity(3);
    let base = engine.create::<Interval>(())?;
    let cases = engine.sweep(
        &base,
        vec![("base", 2), ("invalid", 100), ("narrow", 8), ("wide", -2)],
        2.try_into().unwrap(),
        |tx, lower| tx.set(tx.model().low, lower),
        |model| Targets::new().with(model.width),
    )?;
    assert_eq!(
        cases.iter().map(|case| case.key).collect::<Vec<_>>(),
        ["base", "invalid", "narrow", "wide"]
    );
    for (case, expected) in cases.into_iter().zip([Some(7), None, Some(1), Some(11)]) {
        match (case.evaluation, expected) {
            (Ok(evaluation), Some(expected)) => {
                let output = evaluation.scenario.model().width;
                assert_eq!(evaluation.execution.get(output)?, &expected);
                assert_eq!(
                    Engine::new()
                        .evaluate(&evaluation.scenario, output)?
                        .get(output)?,
                    &expected
                );
            }
            (Ok(evaluation), None) => {
                let output = evaluation.scenario.model().width;
                assert_eq!(evaluation.execution.outcome(output)?, ResultState::Failed);
                assert_eq!(
                    evaluation.execution.record(output)?.error.as_deref(),
                    Some("low exceeds high")
                );
            }
            _ => panic!("unexpected sweep case {}", case.key),
        }
    }
    assert!(engine.cached_entry_count()? <= 3);
    assert_eq!(base.get(base.model().low)?, &2);
    Ok(())
}

#[test]
fn bounded_cache_and_opaque_typed_diagnostics_match_clean_evaluation() -> Result<()> {
    use graphwright::{
        Computed, Diagnostic, Value,
        audit::{Alignment, Status},
        value::ValueComparison,
    };
    struct Opaque(i64);
    impl Value for Opaque {}

    struct Reporting {
        amount: Param<i64>,
        value: Node<Opaque>,
    }
    impl ModelDefinition for Reporting {
        type Config = ();
        fn build(builder: &mut graphwright::GraphBuilder, (): ()) -> Result<Self> {
            let root = builder.root("report", "Report", "report")?;
            builder.register_comparator::<Opaque>(|a, b| {
                if a.0 == b.0 {
                    ValueComparison::Equal
                } else {
                    ValueComparison::Different(serde_json::json!([a.0, b.0]))
                }
            });
            let amount = builder.param(
                &root,
                "amount",
                "amount",
                Some(7_i64),
                ParamOptions::default(),
            )?;
            let value = builder.reserve(&root, "value", "value", NodeOptions::new("report@1"))?;
            builder.define_report(value, (amount,), |value: &i64| Computed {
                value: Opaque(*value),
                diagnostics: vec![Diagnostic {
                    code: "estimation".into(),
                    message: format!("estimate {value}"),
                    details: None,
                }],
            })?;
            Ok(Self { amount, value })
        }
    }

    let engine = Engine::with_cache_capacity(1);
    let base = engine.create::<Reporting>(())?;
    let node = base.model().value;
    let original = engine.evaluate(&base, node)?;
    let repeated = engine.evaluate(&base, node)?;
    assert_eq!(repeated.record(node)?.outcome, Outcome::Reused);
    assert_eq!(
        repeated.record(node)?.diagnostics,
        original.record(node)?.diagnostics
    );
    assert_eq!(
        repeated
            .record(node)?
            .provenance
            .as_ref()
            .unwrap()
            .execution,
        original.snapshot().id
    );
    let changed = engine.edit(&base, |tx| tx.set(tx.model().amount, 10))?;
    let next = engine.evaluate(&changed, node)?;
    let clean = Engine::with_cache_capacity(0).evaluate(&changed, node)?;
    assert_eq!(
        next.record(node)?.diagnostics,
        clean.record(node)?.diagnostics
    );
    let id = base.graph().node_id(node)?;
    assert_eq!(next.compare(&clean)?.nodes[id].status, Status::Equal);
    let differences = original.compare(&next)?;
    assert_eq!(differences.nodes[id].status, Status::Changed);
    assert!(differences.nodes[id].diagnostics_changed);
    assert_eq!(engine.cached_entry_count()?, 1);
    assert_eq!(
        engine.evaluate(&base, node)?.record(node)?.outcome,
        Outcome::Evaluated
    );
    assert_eq!(original.get(node)?.0, 7);
    let other = engine.create::<Reporting>(())?;
    let other_run = engine.evaluate(&other, other.model().value)?;
    assert!(original.compare(&other_run).is_err());
    assert_eq!(
        original
            .compare_with(&other_run, None, Alignment::StableKeys)?
            .nodes[id]
            .status,
        Status::Equal
    );
    Ok(())
}

fn fail() -> std::result::Result<i64, &'static str> {
    Err("alternative failed")
}

module! {
    Alternatives() {
        pub param alternate: bool = false;
        pub const fallback @ "plain": i64 = 42;
        pub alias result_alias: i64 = result;
        pub try node bad: i64 = fail();
        pub node result: i64 = match alternate {
            false => fallback,
            true => bad,
        };
        pub node difference: i64 = subtract(result_alias, fallback);
    }
}

module! {
    CyclicConditional() {
        param choice: bool = false;
        const good: i64 = 1;
        node selected: i64 = match choice {
            false => good,
            true => selected,
        };
    }
}

#[test]
fn conditional_records_actual_demand_and_isolates_inactive_failure() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<Alternatives>(())?;
    let model = base.model();
    let graph = base.graph();
    let result = graph.node_id(model.result)?;
    let bad = graph.node_id(model.bad)?;
    assert_eq!(graph.node_id(model.result_alias)?, result);
    assert_eq!(graph.order().len(), 5);
    assert!(graph.dependencies(model.result)?.contains(bad));
    let execution = engine.evaluate(&base, model.difference)?;
    assert_eq!(execution.get(model.difference)?, &0);
    assert_eq!(execution.outcome(model.bad)?, ResultState::NotRequested);
    assert_eq!(execution.record(model.result)?.selected_branch, Some(0));
    assert!(
        !execution
            .record(model.result)?
            .actual_dependencies
            .contains(bad)
    );
    assert_eq!(execution.record(model.result)?.actual_dependencies.len(), 2);

    let all = engine.run_all(&base)?;
    assert_eq!(all.outcome(model.bad)?, ResultState::Failed);
    assert_eq!(all.get(model.result_alias)?, &42);
    assert_eq!(all.record(model.result)?.outcome, Outcome::Reused);
    let alternate = engine.edit(&base, |tx| tx.set(model.alternate, true))?;
    let failed = engine.evaluate(&alternate, model.difference)?;
    assert_eq!(failed.record(model.result)?.selected_branch, Some(1));
    assert_eq!(
        failed.record(model.difference)?.blocked_by,
        std::slice::from_ref(bad)
    );
    assert_eq!(
        failed.record(model.bad)?.error.as_deref(),
        Some("alternative failed")
    );
    let clean = Engine::new().evaluate(&alternate, model.difference)?;
    assert_eq!(
        clean.record(model.difference)?.blocked_by,
        failed.record(model.difference)?.blocked_by
    );
    assert!(
        engine
            .create::<CyclicConditional>(())
            .err()
            .unwrap()
            .to_string()
            .contains("selected -> selected")
    );
    Ok(())
}

struct ArgumentsModel {
    a: Param<i64>,
    output: Node<i64>,
}

impl ModelDefinition for ArgumentsModel {
    type Config = u8;

    fn build(builder: &mut graphwright::GraphBuilder, mode: u8) -> Result<Self> {
        let root = builder.root("arguments", "arguments", "arguments")?;
        let a = builder.param(&root, "a", "a", Some(7_i64), ParamOptions::default())?;
        let b = builder.param(&root, "b", "b", Some(2_i64), ParamOptions::default())?;
        let output = builder.reserve(&root, "delta", "delta", NodeOptions::new("subtract@1"))?;
        let args = match mode {
            0 => (a, b),
            1 => (b, a),
            _ => (a, a),
        };
        builder.define(output, args, subtract)?;
        Ok(Self { a, output })
    }
}

#[test]
fn repeated_and_swapped_arguments_survive_compilation_and_rewiring() -> Result<()> {
    let engine = Engine::new();
    let mut scenario = engine.create::<ArgumentsModel>(0)?;
    let id = scenario.graph().node_id(scenario.model().output)?.clone();
    let mut seed = 99_u64;
    for step in 0..96 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let changed = (seed >> 32) as i64 % 800;
        let branch = engine.edit(&scenario, |tx| tx.set(tx.model().a, changed))?;
        if step % 9 == 0 {
            engine.clear_cache()?;
        }
        let mode = (seed % 3) as u8;
        let next = engine.reconfigure(
            &branch,
            |config| {
                *config = mode;
                Ok(())
            },
            |_| Ok(()),
        )?;
        let target = next.model().output;
        let graph = next.graph();
        assert_eq!(graph.node_id(target)?, &id);
        assert_eq!(
            graph.dependencies(target)?.len(),
            if mode == 2 { 1 } else { 2 }
        );
        assert_eq!(graph.description().nodes[&id].arguments.len(), 2);
        let fast = engine.evaluate(&next, target)?;
        let clean = Engine::new().evaluate(&next, target)?;
        assert_eq!(fast.get(target)?, clean.get(target)?);
        assert_eq!(
            *fast.get(target)?,
            match mode {
                0 => changed - 2,
                1 => 2 - changed,
                _ => 0,
            }
        );
        assert!(fast.get(scenario.model().output).is_err());
        scenario = next;
    }
    Ok(())
}

static KEY_EVALUATIONS: AtomicUsize = AtomicUsize::new(0);

struct NonClone(Box<i64>);

#[derive(Clone)]
struct GroupSpec {
    id: String,
    peer: String,
    risk: i64,
}

fn counted_key(spec: &GroupSpec) -> &str {
    KEY_EVALUATIONS.fetch_add(1, Ordering::Relaxed);
    &spec.peer
}

fn sum(values: &[&i64]) -> i64 {
    values.iter().map(|value| **value).sum()
}

module! {
    LinkedGroup(peer: i64, config initial: NonClone) {
        pub param risk @ "exposure": i64 = *initial.0;
        pub param adjustment: i64;
        pub node difference: i64 = subtract(peer, adjustment);
    }
}

module! {
    LinkedModel(config specs: Vec<GroupSpec>) {
        pub module groups = for spec in specs {
            spec.id => LinkedGroup(groups[counted_key(&spec)].risk, NonClone(Box::new(spec.risk)))
        };
        pub node total: i64 = sum(groups[*].difference);
    }
}

fn spec(id: &str, peer: &str, risk: i64) -> GroupSpec {
    GroupSpec {
        id: id.into(),
        peer: peer.into(),
        risk,
    }
}

#[test]
fn keyed_structural_edits_reconcile_params_and_reuse_unchanged_computations() -> Result<()> {
    let engine = Engine::new();
    let initial = engine.create::<LinkedModel>(vec![spec("A", "B", 8), spec("B", "A", 12)])?;
    assert_eq!(KEY_EVALUATIONS.load(Ordering::Relaxed), 2);
    let base = engine.edit(&initial, |tx| {
        let a = tx.model().groups.get("A")?;
        let (risk, a_adjustment) = (a.risk, a.adjustment);
        let b_adjustment = tx.model().groups.get("B")?.adjustment;
        tx.set(risk, 15)?;
        tx.set(a_adjustment, 2)?;
        tx.set(b_adjustment, 3)
    })?;
    assert_eq!(
        engine
            .evaluate(&base, base.model().total)?
            .get(base.model().total)?,
        &22
    );

    let invalid = engine.reconfigure(
        &base,
        |specs| {
            specs.push(spec("C", "absent", 1));
            Ok(())
        },
        |_| Ok(()),
    );
    assert!(invalid.err().unwrap().to_string().contains("absent"));
    let after = engine.reconfigure(
        &base,
        |specs| {
            specs[0].risk = 500;
            specs.push(spec("C", "A", 1));
            specs.reverse();
            Ok(())
        },
        |tx| tx.set(tx.model().groups.get("C")?.adjustment, 6),
    )?;
    assert_eq!(KEY_EVALUATIONS.load(Ordering::Relaxed), 8);
    let a = after.model().groups.get("A")?;
    assert_eq!(after.get(a.risk)?, &15);
    assert_eq!(
        after.param_version(a.risk)?,
        base.param_version(base.model().groups.get("A")?.risk)?
    );
    let total = after.model().total;
    let run = engine.evaluate(&after, total)?;
    assert_eq!(run.get(total)?, &31);
    assert_eq!(run.record(a.difference)?.outcome, Outcome::Reused);
    assert_eq!(run.record(total)?.outcome, Outcome::Evaluated);
    let arguments = &after.graph().description().nodes[after.graph().node_id(total)?].arguments;
    let [Argument::Ordered(members)] = arguments.as_slice() else {
        panic!("one ordered projection expected");
    };
    assert_eq!(
        members
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>(),
        ["C", "B", "A"]
    );
    assert_eq!(
        Engine::new().evaluate(&after, total)?.get(total)?,
        run.get(total)?
    );
    assert_eq!(base.config().len(), 2);
    Ok(())
}

module! {
    BuilderEquivalent() {
        pub param a: i64 = 7;
        pub param b: i64 = 2;
        pub node delta: i64 = subtract(a, b);
    }
}

#[test]
fn macro_and_builder_generate_the_same_graph() -> Result<()> {
    let (built, _) = Graph::build(|builder| {
        builder.build_version(concat!(
            env!("CARGO_PKG_NAME"),
            "@",
            env!("CARGO_PKG_VERSION")
        ));
        let root = builder.root(
            "BuilderEquivalent",
            "BuilderEquivalent",
            BuilderEquivalent::DEFINITION,
        )?;
        let output = builder.reserve(
            &root,
            "delta",
            "delta",
            NodeOptions {
                output: true,
                ..NodeOptions::new(concat!(
                    module_path!(),
                    "::subtract@",
                    env!("CARGO_PKG_VERSION")
                ))
            },
        )?;
        let a = builder.param(&root, "a", "a", Some(7_i64), ParamOptions::default())?;
        let b = builder.param(&root, "b", "b", Some(2_i64), ParamOptions::default())?;
        builder.define(output, (a, b), subtract)
    })?;
    let engine = Engine::new();
    let scenario = engine.create::<BuilderEquivalent>(())?;
    assert_eq!(built.description(), scenario.graph().description());
    assert_eq!(
        engine
            .evaluate(&scenario, scenario.model().delta)?
            .get(scenario.model().delta)?,
        &5
    );
    Ok(())
}

fn nonnegative(risk: &i64) -> std::result::Result<i64, &'static str> {
    (*risk >= 0).then_some(*risk).ok_or("negative exposure")
}

module! {
    Exposure(config initial: i64) {
        pub param risk: i64 = initial;
        pub try node exposure: i64 = nonnegative(risk);
    }
}

module! {
    StressedPortfolio(config specs: Vec<(String, i64)>) {
        pub module groups = for (id, value) in specs {
            id => Exposure(value)
        };
        pub param use_exposures: bool = true;
        const fallback: i64 = 10;
        node total: i64 = sum(groups[*].exposure);
        pub node selected: i64 = match use_exposures {
            true => total,
            false => fallback,
        };
    }
}

#[test]
fn structural_branches_and_conditionals_match_clean_execution_over_a_seeded_sequence() -> Result<()>
{
    let engine = Engine::with_cache_capacity(80);
    let mut cases = vec![engine.create::<StressedPortfolio>(vec![("initial".into(), 5)])?];
    let mut random = 411_259_u64;
    for step in 0..192 {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        let bits = random >> 32;
        let base = if step % 5 == 0 {
            &cases[bits as usize % cases.len()]
        } else {
            cases.last().unwrap()
        };
        let key = base
            .model()
            .groups
            .iter()
            .next()
            .map(|(key, group)| (key.to_owned(), group.risk));
        let next = match (bits % 8, key) {
            (0, _) => engine.reconfigure(
                base,
                |specs| {
                    specs.push((format!("group_{step}"), 3 + step));
                    Ok(())
                },
                |_| Ok(()),
            )?,
            (1, Some((key, _))) => engine.reconfigure(
                base,
                |specs| {
                    specs.retain(|(id, _)| id != &key);
                    Ok(())
                },
                |_| Ok(()),
            )?,
            (2, _) => engine.reconfigure(
                base,
                |specs| {
                    specs.reverse();
                    Ok(())
                },
                |_| Ok(()),
            )?,
            (3, Some((_, risk))) => engine.edit(base, |tx| tx.set(risk, (bits % 11) as i64 - 5))?,
            (4, Some((_, risk))) => engine.edit(base, |tx| tx.clear(risk))?,
            (5, Some((_, risk))) => engine.edit(base, |tx| tx.reset(risk))?,
            (6, _) => engine.edit(base, |tx| {
                let selector = tx.model().use_exposures;
                tx.set(selector, !*tx.get(selector)?)
            })?,
            _ => {
                engine.clear_cache()?;
                base.clone()
            }
        };
        let target = next.model().selected;
        let evaluate = |engine: &Engine| {
            engine.evaluate_with(
                &next,
                Targets::new().with(target),
                ExecutionSettings::default(),
                Retention::All,
            )
        };
        let incremental = evaluate(&engine)?;
        let clean = evaluate(&Engine::with_cache_capacity(0))?;
        for (id, actual) in &incremental.snapshot().records {
            let expected = &clean.snapshot().records[id];
            let outcome = if actual.outcome == Outcome::Reused {
                Outcome::Evaluated
            } else {
                actual.outcome
            };
            assert_eq!(outcome, expected.outcome, "{step}: {id}");
            assert_eq!(actual.value, expected.value, "{step}: {id}");
            assert_eq!(actual.diagnostics, expected.diagnostics, "{step}: {id}");
            assert_eq!(actual.error, expected.error, "{step}: {id}");
            assert_eq!(actual.blocked_by, expected.blocked_by, "{step}: {id}");
            assert_eq!(
                actual.actual_dependencies, expected.actual_dependencies,
                "{step}: {id}"
            );
        }
        cases.push(next);
    }
    Ok(())
}

fn keys_and_values(left: &[(&str, &i64)], right: &[(&str, &i64)], again: &[&i64]) -> String {
    let render = |entries: &[(&str, &i64)]| {
        entries
            .iter()
            .map(|(key, val)| format!("{key}={val}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    format!("{} / {} / {}", render(left), render(right), sum(again))
}

module! {
    DistinctCollections() {
        module left = for (id, value) in [("b", 7), ("a", 9)] {
            id => Exposure(value)
        };
        module right = for (id, value) in [("a", 2), ("c", 1), ("b", 8)] {
            id => Exposure(value)
        };
        pub node result: String = keys_and_values(keyed(left[*].risk), keyed(right[*].risk), left[*].risk);
    }
}

#[test]
fn projections_keep_their_own_keys_order_and_argument_boundaries() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<DistinctCollections>(())?;
    let target = scenario.model().result;
    let id = scenario.graph().node_id(target)?;
    let desc = &scenario.graph().description().nodes[id];
    assert_eq!(desc.dependencies.len(), 5);
    assert!(
        matches!(desc.arguments.as_slice(), [Argument::Keyed(left), Argument::Keyed(right), Argument::Ordered(again)]
        if left == again && left.len() == 2 && right.len() == 3)
    );
    assert_eq!(
        engine.evaluate(&scenario, target)?.get(target)?,
        "b=7,a=9 / a=2,c=1,b=8 / 16"
    );
    Ok(())
}

module! {
    PeerCycle(peer: i64) {
        pub alias result: i64 = peer;
    }
}

module! {
    CyclicCollection() {
        module peers = for (id, other) in [("a", "b"), ("b", "a")] {
            id => PeerCycle(peers[other].result)
        };
    }
}

module! {
    PeerComputation(peer: i64) {
        const zero: i64 = 0;
        pub node result: i64 = subtract(peer, zero);
    }
}

module! {
    CyclicComputationCollection() {
        module peers = for (id, other) in [("a", "b"), ("b", "a")] {
            id => PeerComputation(peers[other].result)
        };
    }
}

#[test]
fn cross_member_cycles_and_alias_cycles_are_rejected_with_paths() {
    let error = Engine::new()
        .create::<CyclicCollection>(())
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("alias cycle"), "{error}");
    assert!(
        error.contains("peers.a") && error.contains("peers.b"),
        "{error}"
    );
    let error = Engine::new()
        .create::<CyclicComputationCollection>(())
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("computational cycle"), "{error}");
    assert!(
        error.contains("peers.a.result -> peers.b.result -> peers.a.result"),
        "{error}"
    );
}

fn project_amount(amount: &f64) -> f64 {
    amount * 12.0
}

fn risk(projected: &f64) -> f64 {
    projected * 0.1
}

fn value(projected: &f64, rate: &f64, spread: &f64) -> f64 {
    projected / (1.0 + rate + spread)
}

module! {
    MeasuredAsset(rate: f64, config initial: f64) {
        pub param amount: f64 = initial;
        pub param spread: f64 = 0.01;
        pub node projection: f64 = project_amount(amount);
        pub node risk: f64 = risk(projection);
        pub node value: f64 = value(projection, rate, spread);
    }
}

module! {
    MeasuredPortfolio() {
        pub param basis: f64 = 0.04;
        pub module assets = for (id, payment) in [("north", 15.0), ("south", 30.0)] {
            id => MeasuredAsset(basis, payment)
        };
    }
}

#[test]
fn spread_edits_reuse_independent_risk_and_projection() -> Result<()> {
    let engine = Engine::new();
    let baseline = engine.create::<MeasuredPortfolio>(())?;
    let before = engine.run_all(&baseline)?;
    let north = baseline.model().assets.get("north")?;
    let south = baseline.model().assets.get("south")?;
    let branch = engine.edit(&baseline, |tx| tx.set(north.spread, 0.03))?;
    let after = engine.run_all(&branch)?;
    for node in [
        north.projection,
        north.risk,
        south.projection,
        south.risk,
        south.value,
    ] {
        assert_eq!(after.record(node)?.outcome, Outcome::Reused);
    }
    assert_eq!(after.record(north.value)?.outcome, Outcome::Evaluated);
    assert!(before.get(north.value)? > after.get(north.value)?);
    assert!(after.compare(&Engine::new().run_all(&branch)?)?.matches());
    Ok(())
}

struct ManualChild {
    incoming: Node<i64>,
    output: Node<i64>,
}

fn doubled(value: &i64) -> i64 {
    value * 2
}

impl ModuleDefinition for ManualChild {
    type Construction = ((),);
    type Bindings = (Node<i64>,);
    const DEFINITION: &'static str = "manual-child";

    fn declare(
        builder: &mut graphwright::GraphBuilder,
        scope: graphwright::graph::Module,
        ((),): ((),),
    ) -> Result<Self> {
        let incoming = builder.incoming(&scope, "incoming")?;
        let output = builder.compute(
            &scope,
            "output",
            NodeOptions::new("double@1"),
            (incoming,),
            doubled,
        )?;
        Ok(Self { incoming, output })
    }

    fn bind(
        builder: &mut graphwright::GraphBuilder,
        interface: &Self,
        (param,): Self::Bindings,
    ) -> Result<()> {
        builder.bind(interface.incoming, param)
    }
}

module! {
    HybridModel() {
        pub module child = ManualChild(amount);
        pub param amount: i64 = 10;
    }
}

#[test]
fn macro_instances_can_embed_builder_authored_templates_and_vice_versa() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<HybridModel>(())?;
    let target = scenario.model().child.output;
    assert_eq!(engine.evaluate(&scenario, target)?.get(target)?, &20);

    let (graph, output) = Graph::build(|builder| {
        let root = builder.root("hybrid", "Hybrid", "hybrid")?;
        let child = builder.module(&root, "child", "child", HybridModel::DEFINITION)?;
        let child = HybridModel::declare(builder, child, ())?;
        HybridModel::bind(builder, &child, ())?;
        Ok(child.child.output)
    })?;
    assert_eq!(
        engine
            .evaluate_params(
                &graph,
                &graphwright::ParamState::with_defaults(&graph)?,
                graphwright::engine::RunRequest::node(&graph, output)?,
                ExecutionSettings::default()
            )?
            .get(output)?,
        &20
    );
    Ok(())
}

fn multiply_i64(a: &i64, b: &i64) -> i64 {
    a * b
}

module! {
    ConfiguredSources(config rules: (i64, i64)) {
        pub param amount: i64 = rules.0;
        pub const factor: i64 = rules.1;
        pub node total: i64 = multiply_i64(amount, factor);
    }
}

#[test]
fn structural_edits_refresh_constants_and_preserve_missing_or_committed_slots() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<ConfiguredSources>((2, 3))?;
    let edited = engine.edit(&base, |tx| tx.set(tx.model().amount, 7))?;
    let historical = engine.run_all(&edited)?;
    let after = engine.reconfigure(
        &edited,
        |rules| {
            *rules = (99, 5);
            Ok(())
        },
        |_| Ok(()),
    )?;
    let total = after.model().total;
    let new = engine.run_all(&after)?;
    assert_eq!(historical.get(edited.model().total)?, &21);
    assert_eq!(new.get(total)?, &35);
    assert_eq!(new.record(total)?.outcome, Outcome::Evaluated);
    assert_eq!(
        edited.param_version(edited.model().amount)?,
        after.param_version(after.model().amount)?
    );
    assert_ne!(
        historical
            .record(edited.model().factor)?
            .provenance
            .as_ref()
            .unwrap()
            .value_revision,
        new.record(after.model().factor)?
            .provenance
            .as_ref()
            .unwrap()
            .value_revision,
    );
    assert_eq!(
        after.structure_change().unwrap().refreshed_constants.len(),
        1
    );
    assert_eq!(Engine::new().run_all(&after)?.get(total)?, new.get(total)?);
    let incomplete = engine.edit(&after, |tx| tx.clear(tx.model().amount))?;
    let still_missing = engine.reconfigure(
        &incomplete,
        |rules| {
            rules.0 = 11;
            Ok(())
        },
        |_| Ok(()),
    )?;
    assert_eq!(
        still_missing.param_version(still_missing.model().amount)?,
        None
    );
    let reset = engine.edit(&still_missing, |tx| tx.reset(tx.model().amount))?;
    assert_eq!(reset.get(reset.model().amount)?, &11);
    Ok(())
}
