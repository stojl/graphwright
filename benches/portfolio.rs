#[path = "../examples/portfolio/model.rs"]
mod model;

use graphwright::{
    Engine, GraphBuilder, ModelDefinition, Node, Result as GraphResult, Targets,
    engine::{ExecutionSettings, Outcome, Retention},
    graph::{NodeOptions, ParamOptions},
};
use model::{AnnualPayment, Basis, GroupSpec, Portfolio, ProjectionYears, Rate, groups};
use std::{
    hint::black_box,
    sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let engine = Engine::new();
    let started = Instant::now();
    let baseline = engine.create::<Portfolio>(groups(30, 40))?;
    let compile = started.elapsed();
    let target = baseline.model().liability;

    let started = Instant::now();
    let base_value = *engine.evaluate(&baseline, target)?.get(target)?;
    let cold = started.elapsed();
    let started = Instant::now();
    for _ in 0..10 {
        let run = engine.evaluate(&baseline, target)?;
        assert_eq!(*run.get(target)?, base_value);
        black_box(run);
    }
    let warm = started.elapsed() / 10;

    let rate_shock = Rate::from_fraction(0.01)?;
    let stress = engine.edit(&baseline, |tx| {
        tx.set(tx.model().market.basis, Basis::Stress)?;
        tx.set(tx.model().market.shock, rate_shock)
    })?;
    let started = Instant::now();
    let stress_run = engine.evaluate(&stress, target)?;
    let stress_time = started.elapsed();
    assert!(stress_run.get(target)? > &base_value);

    let new_group = GroupSpec {
        id: "new".into(),
        annual_payment: AnnualPayment::from_usd(1_000.0)?,
        years: ProjectionYears::try_from(10)?,
    };
    let started = Instant::now();
    let expanded = engine.reconfigure(
        &baseline,
        |companies| {
            companies[0].groups.push(new_group);
            Ok(())
        },
        |_| Ok(()),
    )?;
    let reconcile = started.elapsed();
    let target = expanded.model().liability;
    let started = Instant::now();
    let run = engine.evaluate(&expanded, target)?;
    let incremental = started.elapsed();
    let clean = Engine::new().evaluate(&expanded, target)?;
    assert_eq!(run.get(target)?, clean.get(target)?);
    println!(
        "{} nodes, {} potential edges, {} reused after addition\ncompile {compile:?}, cold {cold:?}, warm {warm:?}, stress {stress_time:?}, recompile and reconcile {reconcile:?}, incremental {incremental:?}",
        expanded.graph().order().len(),
        expanded
            .graph()
            .description()
            .nodes
            .values()
            .map(|node| node.dependencies.len())
            .sum::<usize>(),
        run.evidence().count(Outcome::Reused),
    );
    overlapping_large_values()?;
    Ok(())
}

const SERIES_LEN: usize = 262_144;
const SERIES_COUNT: usize = 24;
static INVOCATIONS: AtomicUsize = AtomicUsize::new(0);

fn series(offset: &u64) -> Arc<[f64]> {
    INVOCATIONS.fetch_add(1, Ordering::Relaxed);
    (0..SERIES_LEN)
        .map(|index| (index as u64 + offset) as f64)
        .collect()
}

struct LargeValues(Vec<Node<Arc<[f64]>>>);

impl ModelDefinition for LargeValues {
    type Config = ();

    fn build(builder: &mut GraphBuilder, (): ()) -> GraphResult<Self> {
        builder
            .register_size_estimator::<Arc<[f64]>>(|series| std::mem::size_of_val(series.as_ref()));
        let root = builder.root("series", "Series", "series")?;
        let mut nodes = Vec::new();
        for offset in 0..SERIES_COUNT {
            let key = format!("offset_{offset}");
            let param = builder.param(
                &root,
                &key,
                &key,
                Some(offset as u64),
                ParamOptions::default(),
            )?;
            nodes.push(builder.compute(
                &root,
                &format!("series_{offset}"),
                NodeOptions::new("series@1"),
                (param,),
                series,
            )?);
        }
        Ok(Self(nodes))
    }
}

fn peak_rss() -> Option<String> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .map(|value| value.trim().to_owned())
}

fn overlapping_large_values() -> GraphResult<()> {
    let engine = Engine::with_cache_capacity(SERIES_COUNT);
    let scenario = engine.create::<LargeValues>(())?;
    let targets = scenario
        .model()
        .0
        .iter()
        .fold(Targets::new(), |targets, node| targets.with(*node));
    let peak_before = peak_rss();
    let ready = Barrier::new(3);
    let compute = || {
        ready.wait();
        engine.evaluate_with(
            &scenario,
            targets.clone(),
            ExecutionSettings::default(),
            Retention::Targets,
        )
    };
    let started = Instant::now();
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(compute);
        let b = scope.spawn(compute);
        ready.wait();
        (a.join().unwrap(), b.join().unwrap())
    });
    let overlap = started.elapsed();
    let cold_invocations = INVOCATIONS.load(Ordering::Relaxed);
    let (a, b) = (a?, b?);
    for (offset, node) in scenario.model().0.iter().enumerate() {
        let value = a.get(*node)?;
        assert_eq!(value.len(), SERIES_LEN);
        assert_eq!(value[0], offset as f64);
        assert_eq!(value, b.get(*node)?);
    }
    let warm = engine.evaluate_targets(&scenario, targets)?;
    assert_eq!(warm.evidence().count(Outcome::Reused), SERIES_COUNT);
    assert_eq!(INVOCATIONS.load(Ordering::Relaxed), cold_invocations);
    assert_eq!(engine.cached_entry_count()?, SERIES_COUNT);
    println!(
        "{} nodes and {SERIES_COUNT} series of {} MiB each, overlapping cold runs {overlap:?}, {cold_invocations} calls, {} warm hits, process peak RSS {:?} before and {:?} after",
        scenario.graph().order().len(),
        SERIES_LEN * std::mem::size_of::<f64>() / (1024 * 1024),
        warm.evidence().count(Outcome::Reused),
        peak_before,
        peak_rss(),
    );
    println!(
        "Estimated payload bytes: cache {}, first retained execution {}, second retained execution {}",
        engine.memory_usage()?.cache.estimated_payload_bytes,
        a.memory_usage().estimated_payload_bytes,
        b.memory_usage().estimated_payload_bytes,
    );
    Ok(())
}
