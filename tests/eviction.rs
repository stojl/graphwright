//! Which results a bounded cache keeps.

use graphwright::{Engine, Execution, ExecutionContext, Result, Scenario, engine::Outcome, module};
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Default)]
struct Reader(AtomicU32);

/// Returns a different observation every time it runs.
fn read(reader: &Reader, _: &i64) -> u32 {
    reader.0.fetch_add(1, Ordering::Relaxed)
}
fn double(value: &i64) -> i64 {
    value * 2
}
fn join(reading: &u32, value: &i64) -> (u32, i64) {
    (*reading, *value)
}
fn sum(values: &[&i64]) -> i64 {
    values.iter().copied().sum()
}

module! {
    Report() {
        pub param source: i64 = 1;
        pub param unrelated: i64 = 0;
        #[graph(resource = Reader)]
        pub node reading: u32 = read(source);
        pub node doubled: i64 = double(unrelated);
        pub node output: (u32, i64) = join(reading, doubled);
    }
}

module! {
    Item(config initial: i64) {
        pub param input: i64 = initial;
        pub node doubled: i64 = double(input);
    }
}

module! {
    Items(config keys: Vec<String>) {
        pub module items = for key in keys { key => Item(1) };
        pub node total: i64 = sum(items[*].doubled);
    }
}

fn set(engine: &Engine, base: &Scenario<Item>, value: i64) -> Result<Scenario<Item>> {
    engine.edit(base, |tx| tx.set(tx.model().input, value))
}

fn item(engine: &Engine) -> Result<Scenario<Item>> {
    engine.create::<Item>(1)
}

fn outcome(engine: &Engine, scenario: &Scenario<Item>) -> Result<Outcome> {
    let node = scenario.model().doubled;
    Ok(engine.evaluate(scenario, node)?.record(node)?.outcome)
}

#[test]
fn unrelated_edits_never_repeat_an_observation_in_use() -> Result<()> {
    let context = ExecutionContext::new().with_resource(Reader::default(), "reader@1")?;
    let engine = Engine::with_context_and_cache_capacity(context, 8);
    let mut scenario = engine.create::<Report>(())?;
    for value in 0..100 {
        scenario = engine.edit(&scenario, |tx| tx.set(tx.model().unrelated, value))?;
        let output = scenario.model().output;
        let run = engine.evaluate(&scenario, output)?;
        assert_eq!(run.get(output)?, &(0, 2 * value));
        assert!(engine.cached_entry_count()? <= 8);
    }
    Ok(())
}

#[test]
fn an_evaluation_larger_than_the_cache_is_reused_whole() -> Result<()> {
    let engine = Engine::with_cache_capacity(10);
    let keys = (0..50).map(|index| format!("item-{index}")).collect();
    let base = engine.create::<Items>(keys)?;
    let total = base.model().total;
    let computed = |run: &Execution| run.evidence().count(Outcome::Evaluated);
    assert_eq!(computed(&engine.evaluate(&base, total)?), 51);
    assert_eq!(engine.cached_entry_count()?, 51);
    for _ in 0..3 {
        assert_eq!(computed(&engine.evaluate(&base, total)?), 0);
    }

    let first = base.model().items.get("item-0")?.input;
    let edited = engine.edit(&base, |tx| tx.set(first, 2))?;
    let run = engine.evaluate(&edited, total)?;
    assert_eq!((computed(&run), *run.get(total)?), (2, 102));
    assert_eq!(engine.cached_entry_count()?, 51);

    // A smaller evaluation that stores a result brings the cache back to size.
    let smaller = engine.edit(&edited, |tx| tx.set(first, 3))?;
    engine.evaluate(&smaller, smaller.model().items.get("item-0")?.doubled)?;
    assert_eq!(engine.cached_entry_count()?, 10);
    Ok(())
}

#[test]
fn the_least_recently_used_result_is_evicted_first() -> Result<()> {
    let engine = Engine::with_cache_capacity(3);
    let one = item(&engine)?;
    let [two, three, four] = [2, 3, 4].map(|value| set(&engine, &one, value));
    let (two, three, four) = (two?, three?, four?);
    for scenario in [&one, &two, &three] {
        assert_eq!(outcome(&engine, scenario)?, Outcome::Evaluated);
    }
    // Used in another order than they were stored: two is now the oldest.
    for scenario in [&two, &three, &one] {
        assert_eq!(outcome(&engine, scenario)?, Outcome::Reused);
    }
    assert_eq!(outcome(&engine, &four)?, Outcome::Evaluated);
    for scenario in [&three, &one, &four] {
        assert_eq!(outcome(&engine, scenario)?, Outcome::Reused);
    }
    assert_eq!(outcome(&engine, &two)?, Outcome::Evaluated);
    assert_eq!(engine.cached_entry_count()?, 3);
    Ok(())
}
