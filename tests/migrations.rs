//! A saved model with separate rates, opened by models which changed them.

use graphwright::{
    Engine, Result, Value,
    audit::{FloatTolerance, RunComparison, Verdict},
    engine::{ParamMigrationKind, Retention, SourceKind, UpgradeCheck, UpgradeChecks},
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

fn ratio(rate: &f64) -> std::result::Result<f64, String> {
    if *rate == 0.0 {
        return Err("division by zero".into());
    }
    Ok(1.0 / rate)
}

fn premium(rate: &f64, region: &str) -> f64 {
    rate * region.len() as f64
}

fn scaled(percent: &f64) -> f64 {
    percent / 100.0 * 3.0
}

fn tripled(rate: &f64) -> f64 {
    rate * 3.0
}

fn whole(rate: &f64) -> i64 {
    *rate as i64
}

mod earlier {
    use super::{ratio, scaled, tripled};
    graphwright::module! {
        #[graph(definition = "results", model_schema_version = 1)]
        pub Results @ "results"() {
            pub param percent: f64 = 7.0;
            pub param divisor: f64 = 2.0;
            pub node tripled: f64 = scaled(percent);
            pub try node ratio: f64 = ratio(divisor);
            pub node onward: f64 = tripled(ratio);
            pub node premium: f64 = tripled(percent);
            pub node retyped: f64 = tripled(percent);
            pub node dropped: f64 = tripled(percent);
            publish { tripled, onward, premium, retyped, dropped, divisor }
        }
    }
}

mod later {
    use super::{premium, ratio, tripled, whole};
    graphwright::module! {
        #[graph(definition = "results", model_schema_version = 2)]
        pub Results @ "results"() {
            pub param rate: f64;
            pub param denominator: f64;
            pub param region: String;
            pub node tripled: f64 = tripled(rate);
            pub try node ratio: f64 = ratio(denominator);
            pub node onward: f64 = tripled(ratio);
            pub node premium: f64 = premium(rate, region);
            pub node retyped: i64 = whole(rate);
            publish { tripled, onward, premium, retyped, denominator }
        }
    }
}

/// Upgrade a model with this divisor, reduced by a mistaken migration.
fn checked(divisor: f64, reduce: f64, policy: RunComparison<'_>) -> Result<UpgradeCheck> {
    let engine = Engine::new();
    let model = engine.create::<earlier::Results>(())?;
    let model = engine.edit(&model, |tx| tx.set(tx.model().divisor, divisor))?;
    let run = engine.evaluate(&model, model.published())?;
    let saved = engine.save_with_results(&model, &run)?;
    let mut registry = MigrationRegistry::default();
    registry.register("results", 1, 2, move |draft| {
        draft.convert("percent", "rate", |percent: f64| percent / 100.0)?;
        if reduce == 0.0 {
            draft.rename("divisor", "denominator")?;
        } else {
            draft.convert("divisor", "denominator", |old: f64| old - reduce)?;
        }
        draft.leave_missing::<String>("region")
    })?;
    Ok(engine.check_upgrade::<later::Results>(&saved, None, &registry, policy))
}

fn result(check: &UpgradeCheck, path: &str) -> (Verdict, String) {
    let result = check.results.iter().find(|result| result.path == path);
    let result = result.unwrap_or_else(|| panic!("no {path} in {check}"));
    (result.verdict, result.to_string())
}

#[test]
fn a_check_says_what_happened_to_each_earlier_result() -> Result<()> {
    let tolerance = FloatTolerance::new(1e-12, 1e-12)?;
    let policy = RunComparison {
        float_tolerance: Some(tolerance),
        ..RunComparison::default()
    };
    let check = checked(2.0, 0.0, policy)?;
    for (path, verdict, text) in [
        ("tripled", Verdict::Unchanged, "is unchanged"),
        ("onward", Verdict::Unchanged, "is unchanged"),
        // A renamed param is followed.
        ("divisor", Verdict::Unchanged, "is unchanged"),
        (
            "premium",
            Verdict::Incomparable,
            "has no result now, region has no value",
        ),
        ("retyped", Verdict::Incomparable, "has another type now"),
        (
            "dropped",
            Verdict::Incomparable,
            "is no longer in the model",
        ),
    ] {
        assert_eq!(result(&check, path), (verdict, format!("{path} {text}")));
    }
    assert_eq!(check.unanswered, ["region"]);
    assert_eq!(check.verdict, Verdict::Incomparable);
    Ok(())
}

#[test]
fn a_check_blames_an_upgrade_only_for_new_failures() -> Result<()> {
    let exact = RunComparison::default();
    let check = checked(2.0, 2.0, exact)?;
    let (verdict, text) = result(&check, "onward");
    assert_eq!(verdict, Verdict::Failed);
    assert_eq!(
        text,
        "onward has no result now, ratio failed: division by zero"
    );
    assert_eq!(check.verdict, Verdict::Failed);

    let check = checked(0.0, 0.0, exact)?;
    let (verdict, text) = result(&check, "onward");
    assert_eq!(verdict, Verdict::Incomparable);
    assert_eq!(
        text,
        "onward had no result before, ratio failed: division by zero"
    );
    Ok(())
}

#[test]
fn checks_of_many_models_list_what_needs_attention() -> Result<()> {
    let engine = Engine::new();
    let migrations = migrations()?;
    let mut checks = UpgradeChecks::default();
    for (name, low, record) in [
        ("same", 0.02, true),
        ("invalid", 0.07, true),
        ("unrecorded", 0.02, false),
    ] {
        let model = engine.restore::<separate::Pricing>(&saved(&engine, low, Some(0.06))?)?;
        let (saved, run) = engine.record_run(&model, model.model().rate, Retention::Targets)?;
        let run = record.then(|| run.archive());
        let exact = RunComparison::default();
        let check = engine.check_upgrade::<Pricing>(&saved, run, &migrations, exact);
        checks.0.insert(name.into(), check);
    }
    assert_eq!(
        checks.with(Verdict::Unchanged).collect::<Vec<_>>(),
        ["same"]
    );
    assert_eq!(
        checks.to_string(),
        "3 saved models\n\n\
         Failed: 1\n  \
         invalid: cannot convert to rates: low 0.07 is above high 0.06\n\n\
         Not compared: 1\n  \
         unrecorded: no earlier results; needs region\n\n\
         Unchanged: 1\n  \
         same: needs region"
    );
    Ok(())
}

#[test]
fn saved_results_are_optional_and_leave_the_model_as_it_is() -> Result<()> {
    let engine = Engine::new();
    let model = engine.create::<earlier::Results>(())?;
    let run = engine.evaluate(&model, model.published())?;
    let plain = engine.save(&model)?;
    let with_results = engine.save_with_results(&model, &run)?;
    let json = serde_json::to_string(&with_results)?;
    assert!(!serde_json::to_string(&plain)?.contains("results\":"));
    let reread: ScenarioArtifact = serde_json::from_str(&json)?;
    assert_eq!(reread.results, with_results.results);
    assert_eq!(reread.results.as_ref().unwrap().0.len(), 6);
    assert_eq!(reread.revision()?, plain.revision()?);
    engine.restore::<earlier::Results>(&reread)?;

    // They are the older version's, so an upgraded model does not have them.
    let migrations = migrations()?;
    let old = engine.restore::<separate::Pricing>(&saved(&engine, 0.02, Some(0.06))?)?;
    let run = engine.evaluate(&old, old.model().rate)?;
    let saved = engine.save_with_results(&old, &run)?;
    let upgrade = engine.upgrade::<Pricing>(&saved, &migrations)?;
    assert_eq!(upgrade.scenario.results, None);

    // Results of another scenario or model are refused.
    let edited = engine.edit(&model, |tx| tx.set(tx.model().divisor, 4.0))?;
    let run = engine.evaluate(&model, model.published())?;
    assert!(engine.save_with_results(&edited, &run).is_err());
    let exact = RunComparison::default();
    let check = engine.check_upgrade::<Pricing>(&saved, Some(run.archive()), &migrations, exact);
    assert_eq!(
        check.error.as_deref(),
        Some("the earlier run is of another saved model")
    );
    Ok(())
}
