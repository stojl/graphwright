#[path = "../examples/portfolio/model.rs"]
mod portfolio;

use graphwright::{Engine, Result, Targets, module};
use portfolio::{AnnualPayment, Basis, GroupSpec, Portfolio, ProjectionYears, Rate, groups};
use std::collections::BTreeMap;

#[test]
fn portfolio_agrees_with_independent_r_annuity_reference()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let reference: BTreeMap<_, _> = include_str!("fixtures/portfolio-reference.tsv")
        .lines()
        .map(|line| {
            let (case, expected) = line.split_once('\t').unwrap();
            (case, expected.parse::<f64>().unwrap())
        })
        .collect();
    let engine = Engine::new();
    let baseline = engine.create::<Portfolio>(groups(2, 3))?;
    let target = baseline.model().liability;
    let check = |case, observed: &portfolio::UsdLiability| {
        let expected = reference[case];
        assert!(
            (observed.as_usd() - expected).abs() <= 1e-6,
            "{case}: {observed} vs {expected}"
        );
    };
    check("base", engine.evaluate(&baseline, target)?.get(target)?);
    let stressed = engine.edit(&baseline, |tx| {
        tx.set(tx.model().market.basis, Basis::Stress)?;
        tx.set(tx.model().market.shock, Rate::from_fraction(0.015).unwrap())
    })?;
    check("stress", engine.evaluate(&stressed, target)?.get(target)?);
    for (case, rate) in [
        ("low_discount", 0.04),
        ("high_discount", 0.06),
        ("equal_rates", 0.02),
    ] {
        let branch = engine.edit(&baseline, |tx| {
            tx.set(
                tx.model().market.discount,
                Rate::from_fraction(rate).unwrap(),
            )
        })?;
        check(case, engine.evaluate(&branch, target)?.get(target)?);
    }
    let edited = engine.edit(&baseline, |tx| {
        let group = tx
            .model()
            .companies
            .get("company_0")?
            .groups
            .get("group_0")?;
        tx.set(group.payment, AnnualPayment::from_usd(120_000.0).unwrap())
    })?;
    let new_group = GroupSpec {
        id: "new_beneficiaries".into(),
        annual_payment: AnnualPayment::from_usd(55_000.0)?,
        years: ProjectionYears::try_from(25)?,
    };
    let expanded = engine.reconfigure(
        &edited,
        |config| {
            config[0].groups.push(new_group);
            Ok(())
        },
        |_| Ok(()),
    )?;
    let target = expanded.model().liability;
    check("expanded", engine.evaluate(&expanded, target)?.get(target)?);
    let empty = engine.create::<Portfolio>(Vec::new())?;
    let target = empty.model().liability;
    check("empty", engine.evaluate(&empty, target)?.get(target)?);
    Ok(())
}

struct StreamIdentity(String);
impl graphwright::Value for StreamIdentity {}

fn stream(seed: &u64, instance: &StreamIdentity) -> Vec<u64> {
    (0_u64..32)
        .map(|draw| {
            let mut input =
                blake3::Hasher::new_derive_key("graphwright stochastic example/sample@1");
            input.update(&seed.to_le_bytes());
            input.update(&(instance.0.len() as u64).to_le_bytes());
            input.update(instance.0.as_bytes());
            input.update(&draw.to_le_bytes());
            let hash = input.finalize();
            u64::from_le_bytes(hash.as_bytes()[..8].try_into().unwrap())
        })
        .collect()
}

module! {
    Sampler(seed: u64, config id: String) {
        constant identity: StreamIdentity = StreamIdentity(id);
        #[graph(implementation = "blake3-le-index@1")]
        pub node draws: Vec<u64> = stream(seed, identity);
    }
}

module! {
    Simulation(config ids: Vec<String>) {
        pub input seed: u64 = 1729;
        pub module streams = for id in ids {
            id.clone() => Sampler(seed, id)
        };
    }
}

#[test]
fn seeded_streams_are_stable_across_order_insertion_and_demand() -> Result<()> {
    let engine = Engine::new();
    let baseline = engine.create::<Simulation>(vec!["A".into(), "B".into()])?;
    let a = baseline.model().streams.get("A")?.draws;
    let b = baseline.model().streams.get("B")?.draws;
    let a_first = engine.evaluate(&baseline, a)?;
    let b_second = engine.evaluate(&baseline, b)?;
    assert_ne!(a_first.get(a)?, b_second.get(b)?);
    let reordered = engine.reconfigure(
        &baseline,
        |ids| {
            ids.reverse();
            ids.insert(1, "C".into());
            Ok(())
        },
        |_| Ok(()),
    )?;
    let a_again = reordered.model().streams.get("A")?.draws;
    let b_again = reordered.model().streams.get("B")?.draws;
    let new = Engine::with_cache_capacity(0);
    let reverse = new.evaluate_targets(&reordered, Targets::new().with(b_again).with(a_again))?;
    assert_eq!(reverse.get(a_again)?, a_first.get(a)?);
    assert_eq!(reverse.get(b_again)?, b_second.get(b)?);
    let changed = engine.edit(&reordered, |tx| tx.set(tx.model().seed, 1730))?;
    assert_ne!(
        engine.evaluate(&changed, a_again)?.get(a_again)?,
        a_first.get(a)?
    );
    Ok(())
}
