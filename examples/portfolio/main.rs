mod model;

use graphwright::{Engine, Scenario, Targets, engine::Retention, persistence::write_json};
use model::{AnnualPayment, Basis, GroupSpec, Portfolio, ProjectionYears, Rate, groups};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let engine = Engine::new();
    let initial = engine.create::<Portfolio>(groups(2, 3))?;
    let liability = initial.model().liability;
    let baseline = engine.evaluate(&initial, liability)?;

    let rate_shock = Rate::from_fraction(0.015)?;
    let apply_stress = |scenario: &Scenario<Portfolio>| {
        engine.edit(scenario, |tx| {
            let basis = tx.model().market.basis;
            let shock = tx.model().market.shock;
            tx.set(basis, Basis::Stress)?;
            tx.set(shock, rate_shock)
        })
    };
    let stress = apply_stress(&initial)?;
    let stress_result = engine.evaluate(&stress, liability)?;
    let stress_diff = baseline.compare(&stress_result)?;
    assert!(stress_result.get(liability)? > baseline.get(liability)?);
    let sensitivity = engine.sweep(
        &initial,
        vec![
            ("low discount", Rate::from_fraction(0.04)?),
            ("high discount", Rate::from_fraction(0.06)?),
        ],
        2.try_into().unwrap(),
        |tx, rate| tx.set(tx.model().market.discount, rate),
        |model| Targets::new().with(model.liability),
    )?;
    for case in sensitivity {
        let result = case.evaluation?;
        println!("{} {:.2}", case.key, result.execution.get(liability)?);
    }

    let payment = AnnualPayment::from_usd(120_000.0)?;
    let active = engine.edit(&initial, |tx| {
        let group = tx
            .model()
            .companies
            .get("company_0")?
            .groups
            .get("group_0")?;
        tx.set(group.payment, payment)
    })?;
    let new_group = GroupSpec {
        id: "new_beneficiaries".into(),
        annual_payment: AnnualPayment::from_usd(55_000.0)?,
        years: ProjectionYears::try_from(25)?,
    };
    let expanded = engine.reconfigure(
        &active,
        |config| {
            config[0].groups.push(new_group);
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
    assert_eq!(expanded.get(active_group.payment)?, &payment);
    let expanded_total = expanded.model().liability;
    let expanded_result = engine.evaluate(&expanded, expanded_total)?;
    let clean = Engine::new().evaluate(&expanded, expanded_total)?;
    assert_eq!(
        expanded_result.get(expanded_total)?,
        clean.get(expanded_total)?
    );

    let saved = engine.save(&expanded)?;
    let restored = engine.restore::<Portfolio>(&saved)?;
    let restored_result = engine.evaluate(&restored, restored.model().liability)?;
    assert_eq!(
        expanded_result.get(expanded_total)?,
        restored_result.get(restored.model().liability)?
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

    // Pass a directory to save two runs, with every value, for Graphwright Studio.
    // Its companies differ, which makes them worth comparing side by side.
    if let Some(directory) = std::env::args_os().nth(1) {
        let directory = std::path::PathBuf::from(directory);
        std::fs::create_dir_all(&directory)?;
        let stressed = apply_stress(&expanded)?;
        let recorder = Engine::new();
        for (name, scenario) in [("baseline.json", &expanded), ("stress.json", &stressed)] {
            // The model's own list leaves out what only its companies and groups publish.
            let graph = scenario.graph();
            let modules = graph.description().modules.keys();
            let published = modules
                .map(|module| graph.published_targets(module))
                .collect::<Result<Targets, _>>()?;
            let run =
                recorder.evaluate_with(scenario, published, Default::default(), Retention::All)?;
            write_json(run.archive(), std::fs::File::create(directory.join(name))?)?;
        }
    }
    Ok(())
}
