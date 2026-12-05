mod model;

use eframe::egui::{self, Color32, RichText, Stroke};
use graphwright_egui::{
    Frame, Host, Notice,
    session::{View, core::Result},
};
use model::{
    Company, CompanyConfig, Directory, DirectoryMode, Group, Plan, add_group, move_group, new_plan,
    remove_group,
};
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
        let engine = directory.engine()?;
        let initial = new_plan(&engine)?;
        let host = Host::new(ctx, engine, initial)?;
        Ok(Self {
            host,
            directory,
            path: "workforce.graphwright.json".into(),
        })
    }
}

impl eframe::App for WorkforceApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.host.render(ui, |ui, view, frame, notice| {
            sidebar(ui, view, frame, &self.directory, &mut self.path, notice);
            plan(ui, view, frame);
        });
    }
}

fn sidebar(
    ui: &mut egui::Ui,
    view: &View<Plan>,
    frame: &mut Frame<'_, Plan>,
    directory: &Directory,
    path: &mut String,
    notice: Option<&Notice>,
) {
    let model = view.model();
    egui::Panel::left("plan_sidebar")
        .exact_size(296.0)
        .resizable(false)
        .frame(egui::Frame::new().fill(SURFACE).inner_margin(20))
        .show_inside(ui, |ui| {
            ui.label(
                RichText::new("Graphwright")
                    .size(21.0)
                    .strong()
                    .color(ACCENT),
            );
            ui.add_space(24.0);
            ui.heading("Plan file");
            ui.add_space(3.0);
            ui.label("File path");
            ui.add(
                egui::TextEdit::singleline(path)
                    .id_salt("plan_file_path")
                    .desired_width(f32::INFINITY),
            );
            ui.horizontal(|ui| {
                if ui.button("New").clicked() {
                    frame.command(|commands| commands.new_model(new_plan));
                }
                let have_path = !path.trim().is_empty();
                if ui
                    .add_enabled(have_path, egui::Button::new("Open"))
                    .clicked()
                {
                    frame.command(|commands| commands.open(path.trim()));
                }
                if ui
                    .add_enabled(have_path, egui::Button::new("Save"))
                    .clicked()
                {
                    frame.command(|commands| commands.save(path.trim()));
                }
            });
            let (notice, error) = notice.map_or(("", false), |notice| {
                (notice.message.as_str(), notice.error)
            });
            let color = if error {
                ui.visuals().error_fg_color
            } else {
                ACCENT
            };
            ui.add_sized(
                [
                    ui.available_width(),
                    ui.text_style_height(&egui::TextStyle::Body),
                ],
                egui::Label::new(RichText::new(notice).color(color))
                    .halign(egui::Align::Min)
                    .truncate(),
            );

            ui.add_space(20.0);
            ui.separator();
            ui.add_space(12.0);
            ui.heading("Directory simulator");
            ui.weak("Choose a response, then refresh to fetch department choices.");
            let mut mode = directory.mode();
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut mode, DirectoryMode::Standard, "Standard");
                ui.selectable_value(&mut mode, DirectoryMode::Updated, "Updated");
                ui.selectable_value(&mut mode, DirectoryMode::Offline, "Offline");
            });
            if mode != directory.mode() {
                directory.set_mode(mode);
            }
            ui.horizontal(|ui| {
                if ui.button("Refresh").clicked() {
                    frame.command(|commands| {
                        for (_, company) in model.companies.iter() {
                            commands.refresh(company.departments);
                        }
                    });
                }
                let failed = |company: &Company| {
                    view.result(company.departments)
                        .is_ok_and(|result| result.diagnostic().is_some())
                };
                if ui
                    .add_enabled(
                        model.companies.iter().any(|(_, company)| failed(company)),
                        egui::Button::new("Retry"),
                    )
                    .clicked()
                {
                    for (_, company) in model
                        .companies
                        .iter()
                        .filter(|(_, company)| failed(company))
                    {
                        frame.retry(company.departments);
                    }
                }
            });

            ui.add_space(20.0);
            ui.separator();
            ui.add_space(12.0);
            ui.heading("Quick edit");
            frame.text(ui, "Budget", model.budget_per_employee);
        });
}

fn plan(ui: &mut egui::Ui, view: &View<Plan>, frame: &mut Frame<'_, Plan>) {
    let model = view.model();
    let config = view.scenario().config();
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(PAGE).inner_margin(24))
        .show_inside(ui, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.heading(RichText::new("Workforce plan").size(30.0));
                    ui.add_space(13.0);
                    frame.text(ui, "Budget / employee", model.budget_per_employee);
                    ui.add_space(16.0);

                    for (key, company) in model.companies.iter() {
                        frame.scope(ui, company.module_id(), |ui, frame| {
                            company_card(ui, frame, key, company, config.company(key));
                        });
                        ui.add_space(14.0);
                    }
                });
        });
}

fn company_card(
    ui: &mut egui::Ui,
    frame: &mut Frame<'_, Plan>,
    company_key: &str,
    company: &Company,
    config: &CompanyConfig,
) {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(10)
        .inner_margin(16)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.heading(&config.name);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Add group").clicked() {
                        frame.command(add_group(company_key));
                    }
                });
            });
            frame.text(ui, "Company code", company.code);
            ui.add_space(6.0);
            if company.groups.is_empty() {
                ui.weak("No groups");
            }
            for (position, (key, group)) in company.groups.iter().enumerate() {
                ui.separator();
                frame.scope(ui, group.module_id(), |ui, frame| {
                    group_row(
                        ui,
                        frame,
                        (company_key, key),
                        group,
                        config.group_name(key),
                        company,
                        position,
                    );
                });
            }
        });
}

fn group_row(
    ui: &mut egui::Ui,
    frame: &mut Frame<'_, Plan>,
    (company_key, group_key): (&str, &str),
    group: &Group,
    name: &str,
    company: &Company,
    position: usize,
) {
    let can_move_up = position > 0;
    let can_move_down = position + 1 < company.groups.len();
    let reorder = |offset| move_group(company_key, group_key, offset);
    ui.horizontal(|ui| {
        ui.strong(name);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Remove").clicked() {
                frame.command(remove_group(company_key, group_key));
            }
            if ui
                .add_enabled(can_move_down, egui::Button::new("Down"))
                .on_hover_text("Move group down. Alt+Down while editing headcount.")
                .clicked()
            {
                frame.command(reorder(1));
            }
            if ui
                .add_enabled(can_move_up, egui::Button::new("Up"))
                .on_hover_text("Move group up. Alt+Up while editing headcount.")
                .clicked()
            {
                frame.command(reorder(-1));
            }
        });
    });
    if frame
        .text(ui, "Headcount", group.headcount)
        .is_some_and(|input| input.has_focus())
    {
        if can_move_up
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::ALT, egui::Key::ArrowUp))
        {
            frame.command(reorder(-1));
        }
        if can_move_down
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::ALT, egui::Key::ArrowDown))
        {
            frame.command(reorder(1));
        }
    }
    frame.selector(ui, "Department", group.department, company.departments);
    frame.value(ui, "Group allocation", group.allocation, |value| {
        format!("${value}")
    });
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
