use graphwright::{
    Engine, Execution, GraphBuilder, ModelDefinition, Node, Param, Result, Scenario,
    engine::{EvaluationPool, Outcome, RetainedCache, ScopedEvaluation},
    graph::{NodeOptions, ParamOptions},
    module,
};

fn clamp(value: &i64) -> i64 {
    (*value).min(100)
}
fn double(value: &i64) -> i64 {
    value * 2
}
fn add(a: &i64, b: &i64) -> i64 {
    a + b
}
fn ratio(value: &i64) -> f64 {
    if *value < 0 { f64::NAN } else { 1.0 }
}
fn is_nan(value: &f64) -> bool {
    value.is_nan()
}
fn half(value: &i64) -> std::result::Result<i64, String> {
    if *value % 2 == 0 {
        Ok(value / 2)
    } else {
        Err("odd".into())
    }
}

module! {
    Limits() {
        pub param demand: i64 = 150;
        pub param offset: i64 = 1;
        #[graph(cutoff = true)]
        pub node served: i64 = clamp(demand);
        pub node cost: i64 = double(served);
        pub node total: i64 = add(cost, offset);
        pub node plain: i64 = clamp(demand);
        pub node plain_cost: i64 = double(plain);
        #[graph(cutoff = true)]
        pub node ratio: f64 = ratio(demand);
        pub node undefined: bool = is_nan(ratio);
        #[graph(cutoff = true)]
        pub try node half: i64 = half(demand);
        pub node restored: i64 = double(half);
    }
}

fn demand(engine: &Engine, base: &Scenario<Limits>, value: i64) -> Result<Scenario<Limits>> {
    engine.edit(base, |tx| tx.set(tx.model().demand, value))
}

fn version(run: &Execution, node: Node<i64>) -> Result<uuid::Uuid> {
    Ok(run
        .record(node)?
        .provenance
        .as_ref()
        .unwrap()
        .value_revision)
}

#[test]
fn an_equal_result_keeps_its_version_and_its_consumers() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<Limits>(())?;
    let model = base.model();
    let first = engine.evaluate(&base, (model.total, model.plain_cost))?;
    assert_eq!(first.record(model.served)?.unchanged_from, None);

    let raised = demand(&engine, &base, 200)?;
    let second = engine.evaluate(&raised, (model.total, model.plain_cost))?;
    assert_eq!(*second.get(model.total)?, 201);
    let served = second.record(model.served)?;
    assert_eq!(served.outcome, Outcome::Evaluated);
    assert_eq!(served.unchanged_from, Some(first.evidence().id));
    // The record names the run that recomputed it and the inputs it observed.
    let origin = served.provenance.as_ref().unwrap();
    assert_eq!(origin.execution, second.evidence().id);
    let input = second.record(model.demand)?.provenance.as_ref().unwrap();
    assert_eq!(origin.dependencies[0].value_revision, input.value_revision);
    assert_eq!(
        version(&second, model.served)?,
        version(&first, model.served)?
    );
    assert_eq!(second.record(model.cost)?.outcome, Outcome::Reused);
    assert_eq!(second.record(model.total)?.outcome, Outcome::Reused);
    // Without a cutoff the change propagates.
    assert_eq!(second.record(model.plain_cost)?.outcome, Outcome::Evaluated);

    // A chain of cutoffs still names the first producer of the version.
    let third = engine.evaluate(&demand(&engine, &raised, 300)?, model.total)?;
    assert_eq!(
        third.record(model.served)?.unchanged_from,
        Some(first.evidence().id)
    );
    // A real change goes through, and an older version is found again.
    let lowered = demand(&engine, &raised, 40)?;
    let fourth = engine.evaluate(&lowered, model.total)?;
    assert_eq!(*fourth.get(model.total)?, 81);
    assert_eq!(fourth.record(model.served)?.unchanged_from, None);
    let fifth = engine.evaluate(&demand(&engine, &lowered, 500)?, model.total)?;
    assert_eq!(fifth.record(model.total)?.outcome, Outcome::Reused);

    // Archives keep the relationship and list the producer they refer to.
    let archived: graphwright::engine::Snapshot =
        serde_json::from_str(&serde_json::to_string(second.archive())?)?;
    assert_eq!(&archived, second.archive());
    assert!(
        archived
            .external_producer_ids()
            .contains(&first.evidence().id)
    );
    Ok(())
}

#[test]
fn a_cutoff_needs_an_equal_successful_and_cached_result() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<Limits>(())?;
    let model = base.model();
    let run = |value, node: Node<bool>| {
        let scenario = demand(&engine, &base, value)?;
        engine.evaluate(&scenario, node)?.record(node).cloned()
    };
    // NaN differs from itself, so its consumer runs again.
    assert_eq!(run(-1, model.undefined)?.outcome, Outcome::Evaluated);
    assert_eq!(run(-2, model.undefined)?.outcome, Outcome::Evaluated);

    // Failures between equal results do not get in the way.
    let half = |value| engine.evaluate(&demand(&engine, &base, value)?, model.restored);
    half(8)?;
    assert_eq!(half(7)?.record(model.restored)?.outcome, Outcome::Blocked);
    let invalidated = engine.edit(&demand(&engine, &base, 8)?, |tx| {
        tx.invalidate(tx.model().half)
    })?;
    let refreshed = engine.evaluate(&invalidated, model.restored)?;
    assert_eq!(refreshed.record(model.half)?.outcome, Outcome::Evaluated);
    assert_eq!(refreshed.record(model.restored)?.outcome, Outcome::Reused);

    for engine in [
        Engine::with_cache_capacity(0),
        Engine::with_cache_capacity(1),
    ] {
        let base = engine.create::<Limits>(())?;
        let model = base.model();
        engine.evaluate(&base, model.total)?;
        // Storing an unrelated result evicts the value to compare with.
        engine.evaluate(&base, model.half)?;
        let next = engine.evaluate(&demand(&engine, &base, 200)?, model.total)?;
        assert_eq!(*next.get(model.total)?, 201);
        assert_eq!(next.record(model.served)?.unchanged_from, None);
    }
    Ok(())
}

/// Whatever is evicted, reuse through a cutoff must match a clean evaluation.
#[test]
fn cutoffs_match_clean_evaluation_under_eviction() -> Result<()> {
    for capacity in 1..12 {
        let engine = Engine::with_cache_capacity(capacity);
        let base = engine.create::<Limits>(())?;
        let model = base.model();
        let mut scenario = base.clone();
        let targets = (
            model.total,
            model.plain_cost,
            model.undefined,
            model.restored,
        );
        for step in 0..60_i64 {
            scenario = demand(&engine, &scenario, (step * 37) % 230 - 20)?;
            let run = engine.evaluate(&scenario, targets)?;
            let clean = Engine::with_cache_capacity(0).evaluate(&scenario, targets)?;
            assert_eq!(run.get(model.total)?, clean.get(model.total)?);
            assert_eq!(run.get(model.undefined)?, clean.get(model.undefined)?);
            assert_eq!(run.outcome(model.restored)?, clean.outcome(model.restored)?);
            let evidence = run.evidence();
            let used = evidence.count(Outcome::Evaluated) + evidence.count(Outcome::Reused);
            assert!(engine.cached_entry_count()? <= capacity.max(used));
        }
    }
    Ok(())
}

#[test]
fn interactive_scopes_apply_cutoffs() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<Limits>(())?;
    let pool = EvaluationPool::new(64);
    let evaluate = |scenario: &Scenario<Limits>| -> Result<Execution> {
        let scope = pool.scope(scenario, RetainedCache::new(scenario))?;
        let target = scenario.model().total.into();
        match engine.evaluate_in_scope(scenario, target, &scope, None, |_| {}, || {})? {
            ScopedEvaluation::Complete(run) => Ok(run),
            _ => panic!("nothing else runs in this scope"),
        }
    };
    let first = evaluate(&base)?;
    let second = evaluate(&demand(&engine, &base, 200)?)?;
    let model = base.model();
    assert_eq!(
        second.record(model.served)?.unchanged_from,
        Some(first.evidence().id)
    );
    assert_eq!(second.record(model.total)?.outcome, Outcome::Reused);
    Ok(())
}

struct Source {
    value: Param<i64>,
}

impl ModelDefinition for Source {
    type Config = ();
    fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
        let root = builder.root("source", "Source", "source")?;
        let value = builder.param(
            &root,
            "value",
            "value",
            Some(1_i64),
            ParamOptions::default(),
        )?;
        assert!(builder.cutoff(value.node()).is_err());
        let node = builder.compute(&root, "node", NodeOptions::new("node@1"), (value,), clamp)?;
        builder.cutoff(node)?;
        Ok(Self { value })
    }
}

#[test]
fn only_computed_nodes_have_cutoffs() -> Result<()> {
    let scenario = Engine::new().create::<Source>(())?;
    assert_eq!(scenario.get(scenario.model().value)?, &1);
    Ok(())
}
