mod directory;
mod domain;
mod migration;
mod model;

#[cfg(test)]
mod tests;

use directory::{Directory, DirectoryMode};
use domain::{Budget, Department, Headcount};
use eframe::egui::{self, Color32, RichText, Stroke};
use graphwright::{ModuleCollection, ModuleEntry, ModuleId, Node, Result};
use graphwright_egui::{ConfigCollection, EntryActions, Host, ModelUi};
use model::{Company, Config, Group, GroupConfig, Plan};
use std::time::Duration;

graphwright_egui::text_editors!(Headcount, Budget, domain::CompanyId,);

const ACCENT: Color32 = Color32::from_rgb(122, 224, 193);
const PAGE: Color32 = Color32::from_rgb(19, 24, 31);
const SURFACE: Color32 = Color32::from_rgb(27, 35, 44);
const LINE: Color32 = Color32::from_rgb(53, 65, 77);
const MUTED: Color32 = Color32::from_rgb(159, 177, 190);

fn main() -> eframe::Result {
    eframe::run_native(
        "Graphwright",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1080.0, 850.0])
                .with_min_inner_size([810.0, 560.0]),
            ..Default::default()
        },
        Box::new(|cc| {
            let ctx = &cc.egui_ctx;
            configure_style(ctx);
            let directory = Directory::new(Duration::from_millis(1500));
            let host = Host::configured(directory.engine()?, Config::default)
                .open_with(migration::restore_plan)
                .build(ctx)?;
            Ok(Box::new(WorkforceApp {
                host,
                directory,
                path: "workforce.graphwright.json".into(),
            }))
        }),
    )
}

struct WorkforceApp {
    host: Host<Plan>,
    directory: Directory,
    path: String,
}

impl eframe::App for WorkforceApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.host.show(ui, |gw| {
            sidebar(gw, &self.directory, &mut self.path);
            plan(gw);
        });
    }
}

fn sidebar(gw: &mut ModelUi<Plan>, directory: &Directory, path: &mut String) {
    let model = gw.model();
    let panel = egui::Panel::left("plan_sidebar")
        .exact_size(296.0)
        .resizable(false)
        .frame(egui::Frame::new().fill(SURFACE).inner_margin(20));
    gw.panel(panel, |gw| {
        gw.ui.label(
            RichText::new("Graphwright")
                .size(21.0)
                .strong()
                .color(ACCENT),
        );
        gw.ui.add_space(24.0);
        gw.ui.heading("Plan file");
        gw.ui.add_space(3.0);
        gw.file_controls(path);
        gw.notice_line(ACCENT);

        section(gw.ui, "Directory simulator");
        directory_controls(gw, directory);
        let departments = model.companies.project(|company| company.departments);
        gw.horizontal(|gw| {
            gw.refresh_button("Refresh", &departments);
            gw.retry_button("Retry", &departments);
        });

        section(gw.ui, "Quick edit");
        gw.param_editor(model.budget_per_employee)
            .label("Budget")
            .show();
    });
}

fn section(ui: &mut egui::Ui, heading: &str) {
    ui.add_space(20.0);
    ui.separator();
    ui.add_space(12.0);
    ui.heading(heading);
}

fn directory_controls(gw: &mut ModelUi<Plan>, directory: &Directory) {
    gw.ui
        .weak("Choose a response, then refresh to fetch department choices.");
    let current = directory.mode();
    let mut mode = current;
    gw.horizontal_wrapped(|gw| {
        let ui = &mut gw.ui;
        ui.selectable_value(&mut mode, DirectoryMode::Standard, "Standard");
        ui.selectable_value(&mut mode, DirectoryMode::Updated, "Updated");
        ui.selectable_value(&mut mode, DirectoryMode::Offline, "Offline");
    });
    if mode != current {
        directory.set_mode(mode);
    }
}

fn plan(gw: &mut ModelUi<Plan>) {
    let model = gw.model();
    let page = egui::CentralPanel::default().frame(egui::Frame::new().fill(PAGE).inner_margin(24));
    let scroll = egui::ScrollArea::vertical().auto_shrink([false, false]);
    gw.central_panel(page, |gw| {
        gw.scroll_area(scroll, |gw| {
            gw.ui.heading(RichText::new("Workforce plan").size(30.0));
            gw.ui.add_space(13.0);
            gw.edit_param(model.budget_per_employee);
            gw.ui.add_space(16.0);
            gw.each(&model.companies, company_card);
        });
    });
}

fn group_config_source(key: &str) -> ConfigCollection<Config, GroupConfig> {
    ConfigCollection::new(
        key.to_owned(),
        |config: &Config, key| Ok(&config.companies.get(key)?.groups),
        |config, key| Ok(&mut config.companies.get_mut(key)?.groups),
    )
}

fn company_card<'view>(gw: &mut ModelUi<'_, '_, 'view, Plan>, entry: ModuleEntry<'view, Company>) {
    let company = entry.module();
    let frame = egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(10)
        .inner_margin(16);
    gw.frame(frame, |gw| {
        let groups = gw
            .collection(&company.groups, group_config_source(entry.key()))
            .with_standard_controls(
                "Add group",
                |key| format!("Group {}", &key[..6]),
                GroupConfig::for_added_group,
            )
            .move_hints(
                "Move group up. Alt+Up while editing headcount.",
                "Move group down. Alt+Down while editing headcount.",
            );
        gw.ui.set_min_width(gw.ui.available_width());
        gw.horizontal(|gw| {
            gw.ui.heading(entry.name());
            gw.with_layout(egui::Layout::right_to_left(egui::Align::Center), |gw| {
                groups.add_button(gw);
            });
        });
        gw.edit_param(company.code);
        gw.ui.add_space(6.0);
        match show_group_tabs(gw, entry.module_id(), &company.groups) {
            Ok(Some(key)) => {
                groups.show_entry(gw, key, |gw, group, actions| {
                    group_editor(gw, group.module(), actions, company.departments);
                });
            }
            Ok(None) => {}
            Err(error) => gw.stage_commands(|commands| commands.reject(error)),
        }
    });
    gw.ui.add_space(8.0);
}

fn show_group_tabs<'view>(
    gw: &mut ModelUi<'_, '_, 'view, Plan>,
    company: &ModuleId,
    groups: &'view ModuleCollection<Group>,
) -> Result<Option<&'view str>> {
    let graph = gw.view().scenario().graph();
    let mut entries = groups.entries(graph)?.peekable();
    let selection_id =
        gw.ui
            .make_persistent_id((gw.view().token().generation, company, "active-group"));
    let saved = gw.ui.data(|data| data.get_temp::<String>(selection_id));
    let selected = match saved.as_deref() {
        Some(key) => groups.entry(graph, key)?,
        None => None,
    };
    let Some(mut key) = selected
        .as_ref()
        .or_else(|| entries.peek())
        .map(ModuleEntry::key)
    else {
        gw.ui.data_mut(|data| data.remove::<String>(selection_id));
        gw.ui.weak("No groups");
        return Ok(None);
    };

    gw.horizontal_wrapped(|gw| {
        for entry in entries {
            let selected = key == entry.key();
            let clicked = gw.scope(entry.module_id(), |gw| {
                if !selected {
                    // Keep the frame's space when its fill and stroke are hidden.
                    let inactive = &mut gw.ui.style_mut().visuals.widgets.inactive;
                    inactive.weak_bg_fill = Color32::TRANSPARENT;
                    inactive.bg_stroke.color = Color32::TRANSPARENT;
                }
                gw.ui
                    .add(egui::Button::selectable(selected, entry.name()).frame_when_inactive(true))
                    .clicked()
            });
            if clicked && !selected {
                key = entry.key();
                gw.ui.ctx().request_repaint();
            }
        }
    });

    if saved.as_deref() != Some(key) {
        gw.ui
            .data_mut(|data| data.insert_temp(selection_id, key.to_owned()));
    }
    Ok(Some(key))
}

fn group_editor(
    gw: &mut ModelUi<Plan>,
    group: &Group,
    actions: EntryActions<'_, Plan>,
    departments: Node<Vec<Department>>,
) {
    let input = gw.edit_param(group.headcount);
    actions.reorder_on_focus(gw, input.as_ref());
    gw.param_editor(group.department).select_from(
        departments,
        |department| department.id.clone(),
        |department| department.name.clone(),
    );
    gw.show_result(group.resolved_department);
    gw.result_widget(group.allocation)
        .with_last_known()
        .show_formatted(|value| format!("${value}"));
    gw.ui.add_space(4.0);
}

fn configure_style(ctx: &egui::Context) {
    ctx.global_style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(8.0, 4.0);
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = PAGE;
        visuals.window_fill = SURFACE;
        visuals.extreme_bg_color = PAGE;
        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(41, 54, 65);
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, MUTED);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
        visuals.selection.bg_fill = Color32::from_rgb(38, 97, 88);
        visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
        style.visuals = visuals;
    });
}
