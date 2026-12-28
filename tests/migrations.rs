//! A saved model with separate rates, opened by models which changed them.

use graphwright::{
    Engine, Result, Value,
    engine::{ParamMigrationKind, SourceKind},
    module,
    persistence::{MigrationRegistry, ScenarioArtifact, UpgradePolicy},
};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Bounds {
    low: f64,
    high: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Value)]
#[serde(try_from = "Bounds")]
#[graph(schema = "rates@1")]
struct Rates {
    low: f64,
    high: f64,
}

impl Rates {
    fn new(low: f64, high: f64) -> std::result::Result<Self, String> {
        if low > high {
            return Err(format!("low {low} is above high {high}"));
        }
        Ok(Self { low, high })
    }
}

impl TryFrom<Bounds> for Rates {
    type Error = String;

    fn try_from(Bounds { low, high }: Bounds) -> std::result::Result<Self, String> {
        Self::new(low, high)
    }
}

fn average(low: &f64, high: &f64) -> f64 {
    (low + high) / 2.0
}

fn average_of(rates: &Rates) -> f64 {
    average(&rates.low, &rates.high)
}

fn capped(rate: &f64, cap: &Option<f64>) -> f64 {
    cap.map_or(*rate, |cap| rate.min(cap))
}

mod separate {
    graphwright::module! {
        #[graph(definition = "pricing", model_schema_version = 1)]
        pub Pricing @ "pricing"() {
            pub param low: f64 = 0.04;
            pub param high: f64;
            pub node rate: f64 = super::average(low, high);
        }
    }
}

mod renamed {
    graphwright::module! {
        #[graph(definition = "pricing", model_schema_version = 1)]
        pub Pricing @ "pricing"() {
            pub param floor @ "low": f64 = 0.04;
            pub param high: f64;
            pub node rate: f64 = super::average(floor, high);
        }
    }
}

mod bundled {
    use super::Rates;
    graphwright::module! {
        #[graph(definition = "pricing", model_schema_version = 2)]
        pub Pricing @ "pricing"() {
            pub param rates: Rates;
            pub node rate: f64 = super::average_of(rates);
        }
    }
}

module! {
    #[graph(definition = "pricing", model_schema_version = 3)]
    Pricing @ "pricing"() {
        pub param limits: Rates;
        pub param cap: Option<f64> = None;
        pub param region: String;
        node average: f64 = average_of(limits);
        pub node rate: f64 = capped(average, cap);
    }
}

fn saved(engine: &Engine, low: f64, high: Option<f64>) -> Result<ScenarioArtifact> {
    let model = engine.create::<separate::Pricing>(())?;
    let model = engine.edit(&model, |tx| {
        tx.set(tx.model().low, low)?;
        high.map_or(Ok(()), |high| tx.set(tx.model().high, high))
    })?;
    engine.save(&model)
}

fn migrations() -> Result<MigrationRegistry> {
    let mut registry = MigrationRegistry::default();
    registry.register("pricing", 1, 2, |draft| {
        draft.try_convert(["low", "high"], "rates", Rates::new)
    })?;
    registry.register("pricing", 2, 3, |draft| {
        draft.rename("rates", "limits")?;
        draft.accept_default("cap")?;
        draft.leave_missing::<String>("region")
    })?;
    Ok(registry)
}

/// The error of a migration from version 1 to 2.
fn refused(
    low: f64,
    migrate: impl Fn(&mut graphwright::persistence::MigrationDraft) -> Result<()>
    + Send
    + Sync
    + 'static,
) -> Result<String> {
    let engine = Engine::new();
    let mut registry = MigrationRegistry::default();
    registry.register("pricing", 1, 2, migrate)?;
    let saved = saved(&engine, low, Some(0.06))?;
    let upgrade = engine.upgrade::<bundled::Pricing>(&saved, &registry);
    Ok(upgrade.err().expect("refused").to_string())
}

#[test]
fn steps_carry_values_and_record_where_they_came_from() -> Result<()> {
    let engine = Engine::new();
    let saved = saved(&engine, 0.02, Some(0.06))?;
    let upgrade = engine.upgrade::<Pricing>(&saved, &migrations()?)?;
    let model = engine.restore::<Pricing>(&upgrade.scenario)?;
    let params = model.model();
    assert_eq!(model.get(params.limits)?, &Rates::new(0.02, 0.06).unwrap());
    let run = engine.evaluate(&model, params.rate)?;
    assert_eq!(run.get(params.rate)?, &0.04);

    let id = |name| model.graph().description().find(name).unwrap().clone();
    assert_eq!(upgrade.report.unresolved, [id("region")].into());
    assert_eq!(upgrade.report.defaulted, [id("cap")].into());
    let kinds = |name| {
        let record = &run.archive().records[&id(name)];
        let kinds = record.source_history.iter().map(|origin| origin.kind);
        kinds.collect::<Vec<_>>()
    };
    let offline = SourceKind::OfflineMigration;
    let transformed = offline(ParamMigrationKind::Transformed);
    let moved = offline(ParamMigrationKind::Moved);
    let limits = kinds("limits");
    assert_eq!(limits[..3], [transformed, transformed, moved]);
    assert_eq!(kinds("cap")[0], offline(ParamMigrationKind::Defaulted));

    let complete = UpgradePolicy::RequireComplete;
    let refused = engine.upgrade_with_policy::<Pricing>(&saved, &migrations()?, complete);
    let message = refused.err().unwrap().to_string();
    assert!(message.contains("region") && message.contains("leave it missing"));
    Ok(())
}

#[test]
fn a_conversion_of_a_missing_value_is_missing() -> Result<()> {
    let engine = Engine::new();
    let saved = saved(&engine, 0.02, None)?;
    let upgrade = engine.upgrade::<bundled::Pricing>(&saved, &migrations()?)?;
    let model = engine.restore::<bundled::Pricing>(&upgrade.scenario)?;
    assert_eq!(upgrade.report.unresolved.len(), 1);
    assert!(model.param_version(model.model().rates)?.is_none());
    Ok(())
}

#[test]
fn refused_conversions_say_which_parameter() -> Result<()> {
    // The function refuses the values.
    let error = refused(0.07, |draft| {
        draft.try_convert(["low", "high"], "rates", Rates::new)
    })?;
    assert_eq!(
        error,
        "cannot convert to rates: low 0.07 is above high 0.06"
    );
    // The function builds an invalid value, which could not be restored.
    let error = refused(0.07, |draft| {
        draft.convert(["low", "high"], "rates", |low: f64, high: f64| Rates {
            low,
            high,
        })
    })?;
    assert_eq!(
        error,
        "cannot convert to rates: low 0.07 is above high 0.06"
    );
    let error = refused(0.02, |draft| draft.convert("low", "rates", |low: u32| low))?;
    assert_eq!(
        error,
        "low is saved as f64@1, but the migration reads u32@1"
    );
    let error = refused(0.02, |draft| draft.convert("lwo", "rates", |low: f64| low))?;
    assert_eq!(
        error,
        r#"no saved param has the key "lwo" in /m7:pricing, only ["low", "high"]"#
    );

    let engine = Engine::new();
    let saved = saved(&engine, 0.02, None)?;
    let upgrade = engine.upgrade::<bundled::Pricing>(&saved, &MigrationRegistry::default());
    let error = upgrade.err().unwrap().to_string();
    assert!(
        error.ends_with("for pricing from version 1 to 2"),
        "{error}"
    );
    Ok(())
}

#[test]
fn a_param_which_keeps_its_key_can_be_renamed_without_a_migration() -> Result<()> {
    let engine = Engine::new();
    let model = engine.restore::<renamed::Pricing>(&saved(&engine, 0.02, None)?)?;
    assert_eq!(model.get(model.model().floor)?, &0.02);
    Ok(())
}
