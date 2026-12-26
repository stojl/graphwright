mod migration;

use super::*;
use crate::domain::{Budget, CompanyId, DepartmentId, Headcount};
use graphwright::{
    Engine, ModelDefinition, Result, Scenario,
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
    let artifact = read_json(&path.0)?;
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
    let legacy: ScenarioArtifact = serde_json::from_slice(LEGACY)?;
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
    let execution = engine.evaluate(
        restored,
        (
            atlas.departments,
            field.allocation,
            service.resolved_department,
        ),
    )?;
    let selected = restored.get(service.department)?;
    assert!(
        !execution
            .get(atlas.departments)?
            .iter()
            .any(|entry| &entry.id == selected)
    );
    assert_eq!(
        execution.outcome(service.resolved_department)?,
        graphwright::engine::ResultState::Failed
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
        let mut legacy: ScenarioArtifact = serde_json::from_slice(LEGACY)?;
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
fn default_text_editor_rejects_invalid_headcount_and_commits_a_corrected_draft() -> Result<()> {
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
        host.show(ui, |ui, gw| {
            gw.editor(headcount(gw.model())).show(ui, |ui, binding| {
                binding.set_draft("0".to_owned());
                ui.memory_mut(|memory| memory.request_focus(binding.id().with("text")));
            });
        });
    });
    let press_enter = || {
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
                host.show(ui, |ui, gw| {
                    gw.text(ui, headcount(gw.model()));
                })
            },
        );
    };
    press_enter();
    assert_eq!(host.session().view().token(), start.token());
    let _ = ctx.run_ui(Default::default(), |ui| {
        host.show(ui, |ui, gw| {
            assert!(gw.notice().is_some_and(|notice| notice.error));
            gw.editor(headcount(gw.model())).show(ui, |ui, binding| {
                assert_eq!(binding.draft::<String>().map(String::as_str), Some("0"));
                assert_eq!(binding.committed().get(), 8);
                assert!(
                    binding
                        .error()
                        .is_some_and(|text| text.contains("between 1 and 10,000"))
                );
                binding.set_draft("12".to_owned());
                ui.memory_mut(|memory| memory.request_focus(binding.id().with("text")));
            });
        });
    });
    press_enter();
    let committed = host.session().view();
    assert_ne!(committed.token(), start.token());
    assert_eq!(committed.get(headcount(committed.model()))?.get(), 12);
    Ok(())
}

#[test]
fn nested_group_editors_with_the_same_local_key_have_distinct_widget_ids() -> Result<()> {
    let ctx = egui::Context::default();
    let engine = Directory::new(Duration::ZERO).engine()?;
    let mut config = Config::default();
    config.companies.get_mut("atlas")?.groups.insert(
        "field",
        "Field team",
        GroupConfig::for_added_group(),
    )?;
    let host = Host::new(&ctx, engine.clone(), engine.create::<Plan>(config)?)?;
    let mut widgets = Vec::new();
    let _ = ctx.run_ui(Default::default(), |ui| {
        widgets.clear();
        host.show(ui, |ui, gw| {
            gw.each(ui, &gw.model().companies, |ui, company| {
                gw.collection(&company.module().groups, group_config_source(company.key()))
                    .with_standard_controls(
                        "Add group",
                        str::to_owned,
                        GroupConfig::for_added_group,
                    )
                    .show_entry(ui, "field", |ui, group, _| {
                        widgets.push(gw.text(ui, group.module().headcount).unwrap().id);
                    })
                    .unwrap();
            });
        });
    });
    assert_eq!(widgets.len(), 2);
    assert_ne!(widgets[0], widgets[1]);
    Ok(())
}

#[test]
fn group_tabs_render_one_editor_and_follow_the_selected_key() -> Result<()> {
    let ctx = egui::Context::default();
    configure_style(&ctx);
    let host = Host::<Plan>::configured(Directory::new(Duration::ZERO).engine()?, Config::default)
        .build(&ctx)?;
    let render = |events| {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1080.0, 850.0),
                )),
                events,
                ..Default::default()
            },
            |ui| host.show(ui, plan),
        )
    };
    let labels = |output: &egui::FullOutput, label: &str| {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let edit_groups = |edit: fn(&mut graphwright::KeyedList<GroupConfig>) -> Result<()>| {
        let view = host.session().view();
        let mut commands = view.commands();
        commands
            .edit_config(move |config| edit(&mut config.companies.get_mut("northwind")?.groups));
        host.session().commit(commands).map(drop)
    };

    let initial = render(vec![]);
    let field = labels(&initial, "Field team");
    let office = labels(&initial, "Office team");
    assert_eq!(field.len(), 2);
    assert_eq!(office.len(), 1);
    assert!(office[0].x > field[0].x);

    let hovered = render(vec![egui::Event::PointerMoved(office[0])]);
    assert_eq!(labels(&hovered, "Field team"), field);
    assert_eq!(labels(&hovered, "Office team"), office);

    let view = host.session().view();
    let office_allocation = view
        .model()
        .companies
        .get("northwind")?
        .groups
        .get("office")?
        .allocation;
    assert!(matches!(
        view.result(office_allocation)?.status,
        graphwright_egui::session::Status::Missing
    ));

    let pointer = |pressed| egui::Event::PointerButton {
        pos: office[0],
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let _ = render(vec![egui::Event::PointerMoved(office[0]), pointer(true)]);
    let selected = render(vec![pointer(false)]);
    assert_eq!(labels(&selected, "Field team").len(), 1);
    assert_eq!(labels(&selected, "Office team").len(), 2);
    assert!(!matches!(
        host.session().view().result(office_allocation)?.status,
        graphwright_egui::session::Status::Missing
    ));

    edit_groups(|groups| groups.rename("office", "Planning"))?;
    let renamed = render(vec![]);
    assert_eq!(labels(&renamed, "Planning").len(), 2);
    assert!(labels(&renamed, "Office team").is_empty());

    edit_groups(|groups| groups.move_by("office", -1))?;
    let reordered = render(vec![]);
    let planning = labels(&reordered, "Planning");
    assert_eq!(planning.len(), 2);
    assert!(planning[0].x < labels(&reordered, "Field team")[0].x);

    edit_groups(|groups| groups.remove("office").map(drop))?;
    let fallback = render(vec![]);
    assert_eq!(labels(&fallback, "Field team").len(), 2);
    assert!(labels(&fallback, "Planning").is_empty());
    edit_groups(|groups| groups.remove("field").map(drop))?;
    let empty = render(vec![]);
    assert_eq!(labels(&empty, "No groups").len(), 1);
    assert_eq!(labels(&empty, "Service team").len(), 2);
    Ok(())
}

#[cfg(debug_assertions)]
#[test]
fn removing_first_group_does_not_hide_unstable_widgets_elsewhere() -> Result<()> {
    let ctx = egui::Context::default();
    configure_style(&ctx);
    assert!(ctx.global_style().debug.warn_if_rect_changes_id);
    let host = Host::<Plan>::configured(Directory::new(Duration::ZERO).engine()?, Config::default)
        .build(&ctx)?;
    let unstable_rect = egui::Rect::from_min_size(egui::pos2(5.0, 5.0), egui::vec2(20.0, 20.0));
    let render = |probe_id| {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1080.0, 850.0),
                )),
                ..Default::default()
            },
            |ui| {
                ui.interact(unstable_rect, probe_id, egui::Sense::click());
                host.show(ui, plan);
            },
        )
    };
    let _ = render(egui::Id::new("probe before"));
    let view = host.session().view();
    let mut commands = view.commands();
    commands.edit_config(|config| {
        config
            .companies
            .get_mut("northwind")?
            .groups
            .remove("field")?;
        Ok(())
    });
    host.session().commit(commands)?;
    let after = render(egui::Id::new("probe after"));
    let outlined: Vec<_> = after
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect)
                if shape.clip_rect == egui::Rect::EVERYTHING
                    && rect.stroke == Stroke::new(2.0_f32, Color32::RED) =>
            {
                Some(rect.rect)
            }
            _ => None,
        })
        .collect();
    assert_eq!(outlined, [unstable_rect]);
    Ok(())
}
