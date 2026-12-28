use crate::{
    domain::{Budget, CompanyId, Headcount},
    model::{CompanyConfig, Config, GroupConfig, Plan},
};
use graphwright::{
    Engine, Error, KeyedList, ModelDefinition, ModuleDefinition, Result, Scenario,
    persistence::{MigrationRegistry, ScenarioArtifact, UpgradePolicy},
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyConfig {
    companies: Vec<LegacyCompany>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyCompany {
    key: String,
    name: String,
    groups: Vec<LegacyGroup>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyGroup {
    key: String,
    name: String,
}

/// Open current plans strictly and explicitly upgrade the supported legacy schema.
pub fn restore_plan(engine: &Engine, saved: &ScenarioArtifact) -> Result<Scenario<Plan>> {
    if saved.model_definition != Plan::DEFINITION
        || saved.model_schema_version != 1
        || saved.configuration_schema != "workforce-plan-configuration@1"
    {
        return engine.restore::<Plan>(saved);
    }
    let upgraded =
        engine.upgrade_with_policy::<Plan>(saved, &registry()?, UpgradePolicy::RequireComplete)?;
    engine.restore::<Plan>(&upgraded.scenario)
}

fn registry() -> Result<MigrationRegistry> {
    let mut registry = MigrationRegistry::default();
    registry.register(
        Plan::DEFINITION,
        1,
        <Plan as ModelDefinition>::SCHEMA_VERSION,
        |draft| {
            let legacy: LegacyConfig = serde_json::from_value(draft.configuration.clone())?;
            let initial_headcount = Headcount::new(8).expect("valid legacy default");
            let mut companies = KeyedList::default();
            for company in legacy.companies {
                let initial_code = company.key.parse::<CompanyId>().map_err(|error| {
                    Error::State(format!(
                        "Invalid legacy company key {:?}: {error}",
                        company.key
                    ))
                })?;
                let groups = KeyedList::try_from_entries(
                    company
                        .groups
                        .into_iter()
                        .map(|group| (group.key, group.name, GroupConfig { initial_headcount })),
                )?;
                companies.insert(
                    company.key,
                    company.name,
                    CompanyConfig {
                        initial_code,
                        groups,
                    },
                )?;
            }
            draft.configuration = Plan::encode_configuration(&Config { companies })?;
            Ok(())
        },
    )?;
    registry.register_module(
        Plan::DEFINITION,
        1,
        <Plan as ModuleDefinition>::SCHEMA_VERSION,
        |local| local.try_convert("budget", "budget", Budget::new),
    )?;
    registry.register_module(
        <crate::model::Group as ModuleDefinition>::DEFINITION,
        1,
        2,
        |local| local.try_convert("headcount", "headcount", Headcount::new),
    )?;
    Ok(registry)
}
