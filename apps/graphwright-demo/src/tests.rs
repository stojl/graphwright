use super::*;
use crate::domain::DepartmentId;
use graphwright::{
    Engine, Scenario, Targets,
    persistence::{ParamRecordState, ScenarioArtifact, read_json, write_json_atomic},
};
use graphwright_egui::session::Session;
use serde_json::json;
use std::path::PathBuf;

const LEGACY: &[u8] = include_bytes!("../tests/fixtures/workforce-v1.json");

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "graphwright-workforce-{}.json",
            uuid::Uuid::new_v4()
        )))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn workforce_artifact_round_trips_keyed_groups_and_owned_params() -> Result<()> {
    let directory = Directory::new(Duration::ZERO);
    let engine = directory.engine()?;
    let initial = engine.create::<Plan>(Config::default())?;
    let model = initial.model();
    let northwind = model.companies.get("northwind")?;
    let field = northwind.groups.get("field")?;
    let office = northwind.groups.get("office")?;
    let service = model.companies.get("atlas")?.groups.get("service")?;
    assert_eq!(initial.get(model.budget_per_employee)?.get(), 1200);
    for group in [field, office, service] {
        assert_eq!(initial.get(group.headcount)?.get(), 8);
        assert_eq!(
            initial.get(group.department)?,
            &DepartmentId::from("operations")
        );
    }
    let edited = engine.edit(&initial, |tx| {
        tx.set(model.budget_per_employee, Budget::new(1625).unwrap())?;
        tx.set(northwind.code, "atlas".parse().unwrap())?;
        for (group, count, department) in [
            (field, 21, "research"),
            (office, 34, "support"),
            (service, 13, "operations"),
        ] {
            tx.set(group.headcount, Headcount::new(count).unwrap())?;
            tx.set(group.department, DepartmentId::from(department))?;
        }
        Ok(())
    })?;
    let session = Session::new(engine.clone(), edited, || {})?;
    let before = session.view();
    let field_version = before.scenario().param_version(field.headcount)?;
    let mut commands = before.commands();
    commands.edit_config(|config| {
        let groups = &mut config.companies.get_mut("northwind")?.groups;
        groups.insert(
            "temporary",
            "Temporary group",
            GroupConfig::for_added_group(),
        )?;
        groups.get_mut("field")?.initial_headcount = Headcount::new(3).unwrap();
        Ok(())
    });
    let added = session.commit(commands)?.view;
    let group = added
        .model()
        .companies
        .get("northwind")?
        .groups
        .get("temporary")?;
    assert_eq!(added.get(group.headcount)?.get(), 1);
    let mut commands = added.commands();
    commands.edit_config(|config| {
        let groups = &mut config.companies.get_mut("northwind")?.groups;
        groups.remove("temporary")?;
        groups.move_by("office", -1)
    });
    let edited = session.commit(commands)?.view;
    let company = edited.model().companies.get("northwind")?;
    assert_eq!(company.groups.get("field")?.module_id(), field.module_id());
    assert_eq!(
        company.groups.get("office")?.module_id(),
        office.module_id()
    );
    assert_eq!(
        edited
            .scenario()
            .param_version(company.groups.get("field")?.headcount)?,
        field_version
    );
    let path = Scratch::new();
    session.save(&edited, &path.0)?;
    let artifact = read_json(std::fs::File::open(&path.0)?)?;
    let restored = migration::restore_plan(&directory.engine()?, &artifact)?;
    assert_saved_plan(&engine, &directory, &restored)?;
    let restored_model = restored.model();
    let restored_field = restored_model
        .companies
        .get("northwind")?
        .groups
        .get("field")?;
    let reset = engine.edit(&restored, |tx| {
        tx.reset(restored_model.budget_per_employee)?;
        tx.reset(restored_field.department)?;
        tx.reset(restored_field.headcount)
    })?;
    assert_eq!(reset.get(restored_model.budget_per_employee)?.get(), 1200);
    assert_eq!(
        reset.get(restored_field.department)?,
        &DepartmentId::from("operations")
    );
    assert_eq!(reset.get(restored_field.headcount)?.get(), 3);
    let mut commands = edited.commands();
    commands.edit_config(|config| {
        config.companies.get_mut("northwind")?.groups.insert(
            "temporary",
            "Resurrected",
            GroupConfig::for_added_group(),
        )
    });
    assert!(session.commit(commands).is_err());
    assert_eq!(session.view().token(), edited.token());
    Ok(())
}

#[test]
fn legacy_upgrade_retains_values_order_ids_lineage_and_tombstones() -> Result<()> {
    let directory = Directory::new(Duration::ZERO);
    let engine = directory.engine()?;
    let legacy: ScenarioArtifact = read_json(LEGACY)?;
    assert!(engine.restore::<Plan>(&legacy).is_err());
    let restored = migration::restore_plan(&engine, &legacy)?;
    assert_saved_plan(&engine, &directory, &restored)?;
    let current = engine.save(&restored)?;
    assert_eq!(current.lineage, legacy.lineage);
    assert_eq!(current.configuration_schema, Plan::CONFIG_SCHEMA);
    assert_eq!(current.migrations, [(1, 2)]);
    assert_eq!(current.module_migrations.len(), 4);
    assert_eq!(current.identity_migrations, legacy.identity_migrations);
    assert_eq!(current.modules.len(), legacy.modules.len());
    for (before, after) in legacy.modules.iter().zip(&current.modules) {
        assert_eq!(
            (&before.id, &before.definition, &before.members),
            (&after.id, &after.definition, &after.members)
        );
    }
    assert_eq!(current.params.len(), legacy.params.len());
    for (before, after) in legacy.params.iter().zip(&current.params) {
        assert_eq!((&before.id, &before.state), (&after.id, &after.state));
        assert_eq!(before.schema != after.schema, before.schema == "u32@1");
    }
    let retired = serde_json::to_value(&legacy)?["retired"].clone();
    assert_eq!(serde_json::to_value(&current)?["retired"], retired);
    assert!(
        retired["modules"]
            .as_array()
            .is_some_and(|ids| !ids.is_empty())
    );
    assert_saved_plan(&engine, &directory, &engine.restore::<Plan>(&current)?)?;
    Ok(())
}

fn assert_saved_plan(
    engine: &Engine,
    directory: &Directory,
    restored: &Scenario<Plan>,
) -> Result<()> {
    let model = restored.model();
    let company = model.companies.get("northwind")?;
    assert_eq!(
        model
            .companies
            .iter()
            .map(|(key, _)| key)
            .collect::<Vec<_>>(),
        ["northwind", "atlas"]
    );
    assert_eq!(
        company
            .groups
            .iter()
            .map(|(key, _)| key)
            .collect::<Vec<_>>(),
        ["office", "field"]
    );
    assert_eq!(restored.get(model.budget_per_employee)?.get(), 1625);
    assert_eq!(restored.get(company.code)?.as_str(), "atlas");
    let atlas = model.companies.get("atlas")?;
    assert_eq!(restored.get(atlas.code)?.as_str(), "atlas");
    let service = atlas.groups.get("service")?;
    let office = company.groups.get("office")?;
    let field = company.groups.get("field")?;
    for (group, count, department) in [
        (field, 21, "research"),
        (office, 34, "support"),
        (service, 13, "operations"),
    ] {
        assert_eq!(restored.get(group.headcount)?.get(), count);
        assert_eq!(
            restored.get(group.department)?,
            &DepartmentId::from(department)
        );
    }
    directory.set_mode(DirectoryMode::Updated);
    let execution = engine.evaluate_targets(
        restored,
        Targets::new()
            .with(atlas.departments)
            .with(field.allocation),
    )?;
    assert!(
        !execution
            .get(atlas.departments)?
            .contains(restored.get(service.department)?)
    );
    assert_eq!(
        restored.get(service.department)?,
        &DepartmentId::from("operations")
    );
    assert_eq!(execution.get(field.allocation)?, &(21 * 1625));
    Ok(())
}

#[test]
fn invalid_legacy_values_report_errors_without_replacing_the_active_plan() -> Result<()> {
    let engine = Directory::new(Duration::ZERO).engine()?;
    let scenario = engine.create::<Plan>(Config::default())?;
    let session = Session::new(engine, scenario, || {})?;
    let original = session.view();
    let path = Scratch::new();
    for (suffix, invalid, error) in [
        ("/n6:budget", json!(1_000_001), "between 1 and 1,000,000"),
        ("/n9:headcount", json!(0), "between 1 and 10,000"),
        ("/n4:code", json!("Northwind"), "lowercase letters"),
    ] {
        let mut legacy: ScenarioArtifact = read_json(LEGACY)?;
        let record = legacy
            .params
            .iter_mut()
            .find(|param| param.id.as_str().ends_with(suffix))
            .unwrap();
        record.state = ParamRecordState::Present(invalid);
        write_json_atomic(&legacy, &path.0)?;
        let mut commands = original.commands();
        commands.open_with(&path.0, migration::restore_plan);
        match session.commit(commands) {
            Err(actual) => assert!(actual.to_string().contains(error), "{actual}"),
            Ok(_) => panic!("invalid legacy plan was published"),
        }
        assert_eq!(session.view().token(), original.token());
    }
    Ok(())
}

#[test]
fn domain_construction_parsing_and_decoding_enforce_the_same_bounds() {
    assert!(Headcount::new(0).is_err());
    assert!("10001".parse::<Headcount>().is_err());
    assert!(serde_json::from_str::<Headcount>("0").is_err());
    assert_eq!(
        serde_json::from_str::<Headcount>("10000").unwrap().get(),
        10_000
    );
    assert!(Budget::try_from(0).is_err());
    assert!("1000001".parse::<Budget>().is_err());
    assert!(serde_json::from_str::<Budget>("0").is_err());
    assert_eq!(
        serde_json::from_str::<Budget>("1000000").unwrap().get(),
        1_000_000
    );
    assert!(CompanyId::new(String::new()).is_err());
    assert!("Northwind".parse::<CompanyId>().is_err());
    assert!(serde_json::from_value::<CompanyId>(json!("atlas/a")).is_err());
    assert_eq!(
        serde_json::from_value::<CompanyId>(json!("atlas-1"))
            .unwrap()
            .as_str(),
        "atlas-1"
    );
    assert_eq!(
        serde_json::from_value::<DepartmentId>(json!("retired")).unwrap(),
        DepartmentId::from("retired")
    );
}

#[test]
fn rejected_text_edit_reports_the_headcount_error_and_preserves_the_draft() -> Result<()> {
    let ctx = egui::Context::default();
    let host = Host::<Plan>::configured(Directory::new(Duration::ZERO).engine()?, Config::default)
        .build(&ctx)?;
    let start = host.session().view();
    let headcount = |model: &Plan| {
        model
            .companies
            .get("northwind")
            .unwrap()
            .groups
            .get("field")
            .unwrap()
            .headcount
    };
    let _ = ctx.run_ui(Default::default(), |ui| {
        host.show(ui, |gw| {
            gw.bind(headcount(gw.model())).edit(|ui, binding| {
                binding.set_draft("0".to_owned());
                ui.memory_mut(|memory| memory.request_focus(binding.id().with("text")));
            });
        });
    });
    let _ = ctx.run_ui(
        egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        },
        |ui| {
            host.show(ui, |gw| {
                gw.param(headcount(gw.model()));
            })
        },
    );
    let _ = ctx.run_ui(Default::default(), |ui| {
        host.show(ui, |gw| {
            assert!(gw.notice().is_some_and(|notice| notice.error));
            gw.bind(headcount(gw.model())).edit(|_, binding| {
                assert_eq!(binding.draft::<String>().map(String::as_str), Some("0"));
                assert_eq!(binding.committed().get(), 8);
                assert!(
                    binding
                        .error()
                        .is_some_and(|text| text.contains("between 1 and 10,000"))
                );
            });
        });
    });
    assert_eq!(host.session().view().token(), start.token());
    Ok(())
}
