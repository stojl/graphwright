#[path = "../examples/portfolio/model.rs"]
mod model;

use graphwright::{Engine, engine::Outcome};
use model::{AnnualPayment, Basis, GroupSpec, Portfolio, ProjectionYears, Rate, groups};
use std::{hint::black_box, time::Instant};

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
        "{} nodes, {} reused after addition\ncompile {compile:?}, cold {cold:?}, warm {warm:?}, stress {stress_time:?}, recompile and reconcile {reconcile:?}, incremental {incremental:?}",
        expanded.graph().order().len(),
        run.snapshot().count(Outcome::Reused),
    );
    Ok(())
}
