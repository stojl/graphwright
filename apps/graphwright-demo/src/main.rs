mod model;

use eframe::egui::{self, Color32, RichText, Stroke};
use graphwright_egui::{
    Bindings, Frame,
    session::{Session, View, core::Result},
};
use model::{Company, CompanyConfig, Directory, DirectoryMode, Group, GroupAction, Plan, new_plan};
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
    session: Session<Plan>,
    bindings: Bindings,
    directory: Directory,
    path: String,
    notice: Option<(String, bool)>,
}

enum Action {
    New,
    Open,
    Save,
    Refresh,
    Group {
        company: String,
        action: GroupAction,
    },
}

impl WorkforceApp {
    fn new(ctx: &egui::Context) -> Result<Self> {
        configure_style(ctx);
        let directory = Directory::new(Duration::from_millis(1500));
        let engine = directory.engine()?;
        let initial = new_plan(&engine)?;
        let ctx = ctx.clone();
        let session = Session::new(engine, initial, move || ctx.request_repaint())?;
        Ok(Self {
            session,
            bindings: Bindings::default(),
            directory,
            path: "workforce.graphwright.json".into(),
            notice: None,
        })
    }

    fn perform(&self, view: &View<Plan>, action: Action) -> Result<Option<String>> {
        let token = view.token();
        let message = match action {
            Action::New => {
                self.session.replace(token, new_plan)?;
                Some("Created a new workforce plan.".into())
            }
            Action::Open => {
                self.session.open(token, self.path.trim())?;
                Some(format!("Opened {}", self.path.trim()))
            }
            Action::Save => {
                self.session.save(view, self.path.trim())?;
                Some(format!("Saved {}", self.path.trim()))
            }
            Action::Refresh => {
                self.session.edit(token, |tx| {
                    for (_, company) in view.model().companies.iter() {
                        tx.invalidate(company.departments)?;
                    }
                    Ok(())
                })?;
                None
            }
            Action::Group { company, action } => {
                action.apply(&self.session, token, &company)?;
                None
            }
        };
        Ok(message)
    }
}

impl eframe::App for WorkforceApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let view = self.session.view();
        let model = view.model();
        let config = view.scenario().config();
        let mut frame = self.bindings.frame(&view);
        let mut action = None;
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
                let path = ui.add(
                    egui::TextEdit::singleline(&mut self.path)
                        .id_salt("plan_file_path")
                        .desired_width(f32::INFINITY),
                );
                if path.changed() {
                    self.notice = None;
                }
                ui.horizontal(|ui| {
                    if ui.button("New").clicked() {
                        action = Some(Action::New);
                    }
                    let have_path = !self.path.trim().is_empty();
                    if ui
                        .add_enabled(have_path, egui::Button::new("Open"))
                        .clicked()
                    {
                        action = Some(Action::Open);
                    }
                    if ui
                        .add_enabled(have_path, egui::Button::new("Save"))
                        .clicked()
                    {
                        action = Some(Action::Save);
                    }
                });
                let (notice, error) = self
                    .notice
                    .as_ref()
                    .map_or(("", false), |(notice, error)| (notice.as_str(), *error));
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
                let mut mode = self.directory.mode();
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut mode, DirectoryMode::Standard, "Standard");
                    ui.selectable_value(&mut mode, DirectoryMode::Updated, "Updated");
                    ui.selectable_value(&mut mode, DirectoryMode::Offline, "Offline");
                });
                if mode != self.directory.mode() {
                    self.directory.set_mode(mode);
                }
                if ui.button("Refresh").clicked() {
                    action = Some(Action::Refresh);
                }

                ui.add_space(20.0);
                ui.separator();
                ui.add_space(12.0);
                ui.heading("Quick edit");
                frame.text(ui, "quick_budget", "Budget", model.budget_per_employee);
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(PAGE).inner_margin(24))
            .show_inside(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.heading(RichText::new("Workforce plan").size(30.0));
                        ui.add_space(13.0);
                        frame.text(
                            ui,
                            "plan_budget",
                            "Budget / employee",
                            model.budget_per_employee,
                        );
                        ui.add_space(16.0);

                        for (key, company) in model.companies.iter() {
                            let group_action = ui
                                .push_id((view.token().generation, company.module_id()), |ui| {
                                    company_card(ui, &mut frame, company, config.company(key))
                                })
                                .inner;
                            if let Some(group_action) = group_action {
                                action = Some(Action::Group {
                                    company: key.to_owned(),
                                    action: group_action,
                                });
                            }
                            ui.add_space(14.0);
                        }
                    });
            });
        if frame.finish(&self.session).is_err() {
            // Commit errors are stored beside the controls during finish.
            ui.ctx().request_repaint();
        }
        if let Some(action) = action {
            self.notice = match self.perform(&view, action) {
                Ok(message) => message.map(|message| (message, false)),
                Err(error) => Some((error.to_string(), true)),
            };
            ui.ctx().request_repaint();
        }
    }
}

fn company_card(
    ui: &mut egui::Ui,
    frame: &mut Frame<'_, Plan>,
    company: &Company,
    config: &CompanyConfig,
) -> Option<GroupAction> {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(10)
        .inner_margin(16)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let mut action = None;
            ui.horizontal(|ui| {
                ui.heading(&config.name);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Add group").clicked() {
                        action = Some(GroupAction::Add);
                    }
                });
            });
            frame.text(ui, "company_code", "Company code", company.code);
            ui.add_space(6.0);
            if company.groups.is_empty() {
                ui.weak("No groups");
            }
            for (position, (key, group)) in company.groups.iter().enumerate() {
                ui.separator();
                let group_action = ui
                    .push_id(group.module_id(), |ui| {
                        group_row(ui, frame, group, config.group_name(key), company, position)
                    })
                    .inner;
                if let Some(group_action) = group_action {
                    action = Some(match group_action {
                        RowAction::Remove => GroupAction::Remove(key.to_owned()),
                        RowAction::Move(offset) => GroupAction::Move {
                            group: key.to_owned(),
                            offset,
                        },
                    });
                }
            }
            action
        })
        .inner
}

enum RowAction {
    Remove,
    Move(isize),
}

fn group_row(
    ui: &mut egui::Ui,
    frame: &mut Frame<'_, Plan>,
    group: &Group,
    name: &str,
    company: &Company,
    position: usize,
) -> Option<RowAction> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.strong(name);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Remove").clicked() {
                action = Some(RowAction::Remove);
            }
            if ui
                .add_enabled(
                    position + 1 < company.groups.len(),
                    egui::Button::new("Down"),
                )
                .on_hover_text("Move group down")
                .clicked()
            {
                action = Some(RowAction::Move(1));
            }
            if ui
                .add_enabled(position > 0, egui::Button::new("Up"))
                .on_hover_text("Move group up")
                .clicked()
            {
                action = Some(RowAction::Move(-1));
            }
        });
    });
    frame.text(ui, "headcount", "Headcount", group.headcount);
    frame.selector(
        ui,
        "department",
        "Department",
        group.department,
        company.departments,
    );
    frame.value(ui, "Group allocation", group.allocation, |value| {
        format!("${value}")
    });
    ui.add_space(4.0);
    action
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
