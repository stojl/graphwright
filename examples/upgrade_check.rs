//! See what a migration does to saved models before relying on it.
//!
//! ```console
//! cargo run --example upgrade_check
//! ```
use graphwright::{
    Engine, Result, Value,
    audit::RunComparison,
    engine::{Retention, UpgradeChecks},
    persistence::MigrationRegistry,
};
use serde::{Deserialize, Serialize};

/// The model people have saved. Its upper rate is fixed.
mod old {
    graphwright::module! {
        #[graph(definition = "pricing", model_schema_version = 1)]
        pub Pricing @ "pricing"() {
            pub param low: f64 = 0.04;
            pub node price: f64 = price(low);
            publish { price }
        }
    }

    fn price(low: &f64) -> f64 {
        1000.0 * (low + 0.06) / 2.0
    }
}

/// The model from now on. The upper rate is chosen together with the lower.
mod new {
    graphwright::module! {
        #[graph(definition = "pricing", model_schema_version = 2)]
        pub Pricing @ "pricing"() {
            pub param rates: super::Rates;
            pub node price: f64 = price(rates);
            publish { price }
        }
    }

    fn price(rates: &super::Rates) -> f64 {
        1000.0 * (rates.low + rates.high) / 2.0
    }
}

#[derive(Clone, Serialize, Deserialize, Value)]
#[graph(schema = "rates@1")]
struct Rates {
    low: f64,
    high: f64,
}

/// Older models meant 0.06, unless that is below their lower rate.
fn from_low(low: f64) -> Result<Rates, String> {
    if low < 0.0 {
        return Err(format!("the lower rate {low} is negative"));
    }
    let high = low.max(0.06);
    Ok(Rates { low, high })
}

fn main() -> Result<()> {
    let engine = Engine::new();
    // Load these from where you keep them. Record runs with the old version.
    let mut models = Vec::new();
    for (name, low) in [
        ("anna", 0.04),
        ("bo", 0.05),
        ("carl", 0.07),
        ("dora", -0.01),
    ] {
        let model = engine.create::<old::Pricing>(())?;
        let model = engine.edit(&model, |tx| tx.set(tx.model().low, low))?;
        let (saved, run) = engine.record_run(&model, model.published(), Retention::Targets)?;
        models.push((name, saved, Some(run.archive().clone())));
    }
    let model = engine.create::<old::Pricing>(())?;
    models.push(("erik", engine.save(&model)?, None));

    let mut migrations = MigrationRegistry::default();
    migrations.register("pricing", 1, 2, |draft| {
        draft.try_convert("low", "rates", from_low)
    })?;

    let exact = RunComparison::default();
    let checks: UpgradeChecks = models
        .iter()
        .map(|(name, saved, run)| {
            let check =
                engine.check_upgrade::<new::Pricing>(saved, run.as_ref(), &migrations, exact);
            (*name, check)
        })
        .collect();
    println!("{checks}");
    Ok(())
}
