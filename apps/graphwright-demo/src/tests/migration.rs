use crate::{
    domain::{Budget, CompanyId, Headcount},
    model::{CompanyConfig, Config, GroupConfig, Plan},
};
use graphwright::{
    Engine, Error, KeyedList, ModelDefinition, ModuleDefinition, Result, Scenario, Value,
    graph::Entry,
    persistence::{
        MigrationRegistry, ModuleMigration, ParamRecordState, ScenarioArtifact, UpgradePolicy,
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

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
        |local| numeric_value::<Budget>(local, "budget_per_employee"),
    )?;
    registry.register_module(
        <crate::model::Group as ModuleDefinition>::DEFINITION,
        1,
        2,
        |local| numeric_value::<Headcount>(local, "headcount"),
    )?;
    Ok(registry)
}

fn numeric_value<T: Value + Serialize + DeserializeOwned>(
    local: &mut ModuleMigration<'_>,
    name: &str,
) -> Result<()> {
    let module = local.candidate().inspect_module(local.module_id())?;
    let Some(Entry::Param(id)) = module.entries.get(name) else {
        return Err(Error::State(format!(
            "No {name} parameter in {}",
            module.path
        )));
    };
    let node = &local.candidate().description().nodes[id];
    let path = &node.path;
    let schema = node.schema.clone().expect("checked values are persistent");
    let mut record = local
        .param(id)?
        .cloned()
        .filter(|record| record.schema == "u32@1")
        .ok_or_else(|| Error::State(format!("Missing legacy u32 value at {path}")))?;
    if let ParamRecordState::Present(value) = record.state {
        let checked: T = serde_json::from_value(value)
            .map_err(|error| Error::State(format!("Invalid legacy value at {path}: {error}")))?;
        record.state = ParamRecordState::Present(serde_json::to_value(checked)?);
    }
    record.schema = schema;
    local.replace(record)
}
