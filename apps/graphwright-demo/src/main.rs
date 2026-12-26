mod directory;
mod domain;
mod model;

#[cfg(test)]
mod tests;

use directory::{Directory, DirectoryMode};
use domain::Department;
use eframe::egui::{self, Color32, RichText, Stroke, Ui};
use graphwright::{ModuleCollection, ModuleEntry, ModuleId, Node, Result};
use graphwright_egui::{ConfigCollection, EntryActions, Host, ModelUi};
use model::{Company, Config, Group, GroupConfig, Plan};
use std::time::Duration;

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
            let host = Host::configured(directory.engine()?, Config::default).build(ctx)?;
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
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.host.show(ui, |ui, gw| {
            sidebar(ui, gw, &self.directory, &mut self.path);
            plan(ui, gw);
        });
    }
}

fn sidebar(ui: &mut Ui, gw: &ModelUi<Plan>, directory: &Directory, path: &mut String) {
    let model = gw.model();
    let panel = egui::Panel::left("plan_sidebar")
        .exact_size(296.0)
        .resizable(false)
        .frame(egui::Frame::new().fill(SURFACE).inner_margin(20));
    panel.show_inside(ui, |ui| {
        ui.label(
            RichText::new("Graphwright")
                .size(21.0)
                .strong()
                .color(ACCENT),
        );
        ui.add_space(24.0);
        ui.heading("Plan file");
        ui.add_space(3.0);
        gw.file_controls(ui, path);
        gw.notice_line(ui, ACCENT);

        section(ui, "Directory simulator");
        directory_controls(ui, directory);
        let departments = model.companies.project(|company| company.departments);
        ui.horizontal(|ui| {
            gw.refresh_button(ui, "Refresh", &departments);
            gw.retry_button(ui, "Retry", &departments);
        });

        section(ui, "Quick edit");
        gw.editor(model.budget_per_employee)
            .label("Budget")
            .text(ui);
    });
}

fn section(ui: &mut Ui, heading: &str) {
    ui.add_space(20.0);
    ui.separator();
    ui.add_space(12.0);
    ui.heading(heading);
}

fn directory_controls(ui: &mut Ui, directory: &Directory) {
    ui.weak("Choose a response, then refresh to fetch department choices.");
    let current = directory.mode();
    let mut mode = current;
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut mode, DirectoryMode::Standard, "Standard");
        ui.selectable_value(&mut mode, DirectoryMode::Updated, "Updated");
        ui.selectable_value(&mut mode, DirectoryMode::Offline, "Offline");
    });
    if mode != current {
        directory.set_mode(mode);
    }
}

fn plan(ui: &mut Ui, gw: &ModelUi<Plan>) {
    let model = gw.model();
    let page = egui::CentralPanel::default().frame(egui::Frame::new().fill(PAGE).inner_margin(24));
    let scroll = egui::ScrollArea::vertical().auto_shrink([false, false]);
    page.show_inside(ui, |ui| {
        scroll.show(ui, |ui| {
            ui.heading(RichText::new("Workforce plan").size(30.0));
            ui.add_space(13.0);
            gw.text(ui, model.budget_per_employee);
            ui.add_space(16.0);
            gw.each(ui, &model.companies, |ui, entry| {
                company_card(ui, gw, entry)
            });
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

fn company_card<'view>(ui: &mut Ui, gw: &ModelUi<'view, Plan>, entry: ModuleEntry<'view, Company>) {
    let company = entry.module();
    let frame = egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(10)
        .inner_margin(16);
    frame.show(ui, |ui| {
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
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.heading(entry.name());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                groups.add_button(ui);
            });
        });
        gw.text(ui, company.code);
        ui.add_space(6.0);
        match show_group_tabs(ui, gw, entry.module_id(), &company.groups) {
            Ok(Some(key)) => {
                groups.show_entry(ui, key, |ui, group, actions| {
                    group_editor(ui, gw, group.module(), actions, company.departments);
                });
            }
            Ok(None) => {}
            Err(error) => gw.commands().reject(error),
        }
    });
    ui.add_space(8.0);
}

fn show_group_tabs<'view>(
    ui: &mut Ui,
    gw: &ModelUi<'view, Plan>,
    company: &ModuleId,
    groups: &'view ModuleCollection<Group>,
) -> Result<Option<&'view str>> {
    let graph = gw.view().scenario().graph();
    let mut entries = groups.entries(graph)?.peekable();
    let selection_id =
        ui.make_persistent_id((gw.view().token().generation, company, "active-group"));
    let saved = ui.data(|data| data.get_temp::<String>(selection_id));
    let selected = match saved.as_deref() {
        Some(key) => groups.entry(graph, key)?,
        None => None,
    };
    let Some(mut key) = selected
        .as_ref()
        .or_else(|| entries.peek())
        .map(ModuleEntry::key)
    else {
        ui.data_mut(|data| data.remove::<String>(selection_id));
        ui.weak("No groups");
        return Ok(None);
    };

    ui.horizontal_wrapped(|ui| {
        for entry in entries {
            let selected = key == entry.key();
            let clicked = gw.scope(ui, entry.module_id(), |ui| {
                if !selected {
                    // Keep the frame's space when its fill and stroke are hidden.
                    let inactive = &mut ui.style_mut().visuals.widgets.inactive;
                    inactive.weak_bg_fill = Color32::TRANSPARENT;
                    inactive.bg_stroke.color = Color32::TRANSPARENT;
                }
                ui.add(egui::Button::selectable(selected, entry.name()).frame_when_inactive(true))
                    .clicked()
            });
            if clicked && !selected {
                key = entry.key();
                ui.ctx().request_repaint();
            }
        }
    });

    if saved.as_deref() != Some(key) {
        ui.data_mut(|data| data.insert_temp(selection_id, key.to_owned()));
    }
    Ok(Some(key))
}

fn group_editor(
    ui: &mut Ui,
    gw: &ModelUi<Plan>,
    group: &Group,
    actions: EntryActions<'_, Plan>,
    departments: Node<Vec<Department>>,
) {
    let input = gw.text(ui, group.headcount);
    actions.reorder_on_focus(ui, input.as_ref());
    gw.editor(group.department).select_from(
        ui,
        departments,
        |department| department.id.clone(),
        |department| department.name.clone(),
    );
    gw.show_result(ui, group.resolved_department);
    gw.result_widget(group.allocation)
        .with_last_known()
        .show_formatted(ui, |value| format!("${value}"));
    ui.add_space(4.0);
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
