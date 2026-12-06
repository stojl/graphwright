mod directory;
mod domain;
mod migration;
mod model;

#[cfg(test)]
mod tests;

use directory::{Directory, DirectoryMode};
use domain::{Budget, CompanyId, Headcount};
use eframe::egui::{self, Color32, RichText, Stroke};
use graphwright::{ModelDefinition, ModuleEntry, Result};
use graphwright_egui::{ConfigCollection, DefaultEditor, Host, ModelUi, ParamEditor};
use model::{Company, Config, GroupConfig, Plan};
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
        Box::new(|cc| Ok(Box::new(WorkforceApp::new(&cc.egui_ctx)?))),
    )
}

struct WorkforceApp {
    host: Host<Plan>,
    directory: Directory,
    path: String,
}

impl WorkforceApp {
    fn new(ctx: &egui::Context) -> Result<Self> {
        configure_style(ctx);
        let directory = Directory::new(Duration::from_millis(1500));
        let host = Host::configured(directory.engine()?, Config::default)
            .open_with(migration::restore_plan)
            .build(ctx)?;
        Ok(Self {
            host,
            directory,
            path: "workforce.graphwright.json".into(),
        })
    }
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
    gw.with_ui(
        |ui, render| {
            egui::Panel::left("plan_sidebar")
                .exact_size(296.0)
                .resizable(false)
                .frame(egui::Frame::new().fill(SURFACE).inner_margin(20))
                .show_inside(ui, |ui| render(ui))
        },
        |gw| {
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
            directory_controls(gw.ui, directory);
            let departments = model.companies.project(|company| company.departments);
            gw.with_ui(
                |ui, render| ui.horizontal(|ui| render(ui)),
                |gw| {
                    gw.refresh_button("Refresh", &departments);
                    gw.retry_button("Retry", &departments);
                },
            );

            section(gw.ui, "Quick edit");
            gw.bind(model.budget_per_employee).label("Budget").show();
        },
    );
}

fn section(ui: &mut egui::Ui, heading: &str) {
    ui.add_space(20.0);
    ui.separator();
    ui.add_space(12.0);
    ui.heading(heading);
}

fn directory_controls(ui: &mut egui::Ui, directory: &Directory) {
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

fn plan(gw: &mut ModelUi<Plan>) {
    let model = gw.model();
    gw.with_ui(
        |ui, render| {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(PAGE).inner_margin(24))
                .show_inside(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| render(ui))
                })
        },
        |gw| {
            gw.ui.heading(RichText::new("Workforce plan").size(30.0));
            gw.ui.add_space(13.0);
            gw.param(model.budget_per_employee);
            gw.ui.add_space(16.0);
            gw.each(&model.companies, |gw, entry| {
                company_card(gw, entry);
                gw.ui.add_space(8.0);
            });
        },
    );
}

fn right_controls<R>(ui: &mut egui::Ui, render: &mut dyn FnMut(&mut egui::Ui) -> Option<R>) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        render(ui)
    });
}

fn company_groups(key: &str) -> ConfigCollection<Config, GroupConfig> {
    ConfigCollection::new(
        key.to_owned(),
        |config: &Config, key| Ok(&config.companies.get(key)?.groups),
        |config, key| Ok(&mut config.companies.get_mut(key)?.groups),
    )
}

fn company_card<'view>(gw: &mut ModelUi<'_, '_, 'view, Plan>, entry: ModuleEntry<'view, Company>) {
    let company = entry.module();
    gw.with_ui(
        |ui, render| {
            egui::Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0_f32, LINE))
                .corner_radius(10)
                .inner_margin(16)
                .show(ui, |ui| render(ui))
        },
        |gw| {
            let groups = gw.collection(&company.groups, company_groups(entry.key()));
            gw.ui.set_min_width(gw.ui.available_width());
            gw.with_ui(
                |ui, render| ui.horizontal(|ui| render(ui)),
                |gw| {
                    gw.ui.heading(entry.name());
                    gw.with_ui(right_controls, |gw| {
                        groups.add_button(
                            gw,
                            "Add group",
                            |key| format!("Group {}", &key[..6]),
                            GroupConfig::for_added_group,
                        );
                    });
                },
            );
            gw.param(company.code);
            gw.ui.add_space(6.0);
            if company.groups.is_empty() {
                gw.ui.weak("No groups");
            }
            groups.rows(gw, |gw, entry, actions| {
                gw.ui.separator();
                gw.with_ui(
                    |ui, render| ui.horizontal(|ui| render(ui)),
                    |gw| {
                        gw.ui.strong(entry.name());
                        gw.with_ui(right_controls, |gw| {
                            actions.remove_button(gw, "Remove");
                            actions.move_button(gw, "Down", 1).on_hover_text(
                                "Move group down. Alt+Down while editing headcount.",
                            );
                            actions
                                .move_button(gw, "Up", -1)
                                .on_hover_text("Move group up. Alt+Up while editing headcount.");
                        });
                    },
                );
                let group = entry.module();
                if gw
                    .param(group.headcount)
                    .is_some_and(|input| input.has_focus())
                {
                    for (key, offset) in [(egui::Key::ArrowUp, -1), (egui::Key::ArrowDown, 1)] {
                        if actions.can_move(offset)
                            && gw
                                .ui
                                .input_mut(|input| input.consume_key(egui::Modifiers::ALT, key))
                        {
                            actions.move_by(gw, offset);
                        }
                    }
                }
                gw.bind(group.department).select_from(company.departments);
                gw.observe(group.allocation)
                    .historical()
                    .format(|value| format!("${value}"));
                gw.ui.add_space(4.0);
            });
        },
    );
}

impl DefaultEditor for Headcount {
    fn edit<M: ModelDefinition>(
        editor: ParamEditor<'_, '_, '_, '_, M, Self>,
    ) -> Option<egui::Response> {
        editor.text()
    }
}

impl DefaultEditor for Budget {
    fn edit<M: ModelDefinition>(
        editor: ParamEditor<'_, '_, '_, '_, M, Self>,
    ) -> Option<egui::Response> {
        editor.text()
    }
}

impl DefaultEditor for CompanyId {
    fn edit<M: ModelDefinition>(
        editor: ParamEditor<'_, '_, '_, '_, M, Self>,
    ) -> Option<egui::Response> {
        editor.text()
    }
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
