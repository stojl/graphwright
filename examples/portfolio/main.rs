mod model;

use graphwright::{Engine, Result, Targets};
use model::{Basis, GroupSpec, Portfolio, groups};

fn main() -> Result<()> {
    let engine = Engine::new();
    let initial = engine.create::<Portfolio>(groups(2, 3))?;
    let liability = initial.model().liability;
    let baseline = engine.evaluate(&initial, liability)?;

    let stress = engine.edit(&initial, |tx| {
        let basis = tx.model().market.basis;
        let shock = tx.model().market.shock;
        tx.set(basis, Basis::Stress)?;
        tx.set(shock, 0.015)
    })?;
    let stress_result = engine.evaluate(&stress, liability)?;
    let stress_diff = baseline.compare(&stress_result)?;
    assert!(stress_result.get(liability)? > baseline.get(liability)?);
    let sensitivity = engine.sweep(
        &initial,
        vec![("low discount", 0.04), ("high discount", 0.06)],
        2.try_into().unwrap(),
        |tx, rate| tx.set(tx.model().market.discount, rate),
        |model| Targets::new().with(model.liability),
    )?;
    for case in sensitivity {
        let result = case.evaluation?;
        println!("{} {:.2}", case.key, result.execution.get(liability)?);
    }

    let active = engine.edit(&initial, |tx| {
        let group = tx
            .model()
            .companies
            .get("company_0")?
            .groups
            .get("group_0")?;
        tx.set(group.payment, 120_000.0)
    })?;
    let expanded = engine.reconfigure(
        &active,
        |config| {
            config[0].groups.push(GroupSpec {
                id: "new_beneficiaries".into(),
                annual_payment: 55_000.0,
                years: 25,
            });
            Ok(())
        },
        |_| Ok(()),
    )?;
    let active_group = expanded
        .model()
        .companies
        .get("company_0")?
        .groups
        .get("group_0")?;
    assert_eq!(expanded.get(active_group.payment)?, &120_000.0);
    let expanded_total = expanded.model().liability;
    let expanded_result = engine.evaluate(&expanded, expanded_total)?;
    let clean = Engine::new().evaluate(&expanded, expanded_total)?;
    assert_eq!(
        expanded_result.get(expanded_total)?,
        clean.get(expanded_total)?
    );

    println!("Base liability {:.2}", baseline.get(liability)?);
    println!("Stress liability {:.2}", stress_result.get(liability)?);
    println!(
        "Expanded liability {:.2}",
        expanded_result.get(expanded_total)?
    );
    println!(
        "Observed divergence frontier {:?}",
        stress_diff.first_divergences()
    );
    Ok(())
}
