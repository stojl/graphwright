use crate::{Bindings, Frame};
use egui::{Id, Label, Response, RichText, Ui};
use graphwright_session::{
    Activity, ResultView, Status, ViewToken,
    core::{ModelDefinition, Node, Param, Result, Value, engine::ResultState},
};
use std::{collections::HashMap, fmt::Display, hash::Hash, str::FromStr, time::Duration};

pub(super) struct Busy {
    token: Option<ViewToken>,
    delay: Duration,
    controls: HashMap<Id, Pending>,
}

struct Pending {
    since: f64,
    attempt: Option<u64>,
    frame: u64,
}

impl Default for Busy {
    fn default() -> Self {
        Self {
            token: None,
            delay: Duration::from_millis(180),
            controls: HashMap::new(),
        }
    }
}

impl Busy {
    pub(super) fn capture(&mut self, token: ViewToken) {
        if self.token != Some(token) {
            self.controls.clear();
            self.token = Some(token);
        }
    }

    fn visible<T>(&mut self, ui: &Ui, id: Id, result: &ResultView<'_, T>) -> bool {
        if result.activity() == Activity::Settled {
            self.controls.remove(&id);
            return false;
        }
        let frame = ui.ctx().cumulative_frame_nr();
        let now = ui.input(|input| input.time);
        let entry = self.controls.entry(id).or_insert(Pending {
            since: now,
            attempt: result.attempt,
            frame,
        });
        if entry.attempt.is_some() && entry.attempt != result.attempt || frame > entry.frame + 1 {
            entry.since = now;
        }
        entry.frame = frame;
        entry.attempt = result.attempt;
        let remaining = self.delay.as_secs_f64() - (now - entry.since).max(0.0);
        if remaining > 0.0 {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(remaining));
            return false;
        }
        true
    }
}

impl Bindings {
    pub fn set_spinner_delay(&mut self, delay: Duration) {
        self.busy.delay = delay;
    }
}

#[derive(Default)]
pub(super) struct Feedback {
    text: String,
    error: bool,
    busy: bool,
}

impl Feedback {
    fn from_result<T>(result: &ResultView<'_, T>, busy: bool, historical: bool) -> Self {
        let (message, error) = match &result.status {
            Status::Missing | Status::Waiting | Status::Running => ("Loading".to_owned(), false),
            Status::Ready(_) => (String::new(), false),
            Status::Failed { outcome, message } => {
                let summary = match outcome {
                    Some(ResultState::Blocked) => "Blocked by a dependency",
                    Some(ResultState::MissingParam) => "Missing input",
                    Some(ResultState::Unavailable | ResultState::NotRequested) => {
                        "Result unavailable"
                    }
                    _ => "Failed",
                };
                (
                    message.map_or_else(
                        || summary.into(),
                        |message| format!("{summary} · {}", message.replace('\n', " ")),
                    ),
                    true,
                )
            }
        };
        let text = if historical && result.outdated.is_some() {
            format!("Historical · {message}")
        } else {
            message
        };
        Self { text, error, busy }
    }

    pub(super) fn error(error: impl Display) -> Self {
        Self {
            text: error.to_string(),
            error: true,
            busy: false,
        }
    }

    pub(super) fn show(self, ui: &mut Ui) {
        let slot = egui::vec2(16.0, ui.text_style_height(&egui::TextStyle::Small));
        let (rect, _) = ui.allocate_exact_size(slot, egui::Sense::hover());
        if self.busy {
            egui::Spinner::new().paint_at(
                ui,
                egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(12.0)),
            );
        }
        let color = if self.error {
            ui.visuals().error_fg_color
        } else {
            ui.visuals().weak_text_color()
        };
        ui.add_sized(
            [
                ui.available_width(),
                ui.text_style_height(&egui::TextStyle::Small),
            ],
            Label::new(RichText::new(&self.text).small().color(color))
                .truncate()
                .halign(egui::Align::Min),
        )
        .on_hover_text(self.text);
    }
}

/// Keep row height and feedback placement fixed for a given viewport width.
pub(super) fn field<R>(
    ui: &mut Ui,
    label: &str,
    body_width: f32,
    body: impl FnOnce(&mut Ui) -> (R, Feedback),
) -> R {
    let width = ui.available_width();
    let wide = width >= 400.0;
    let label_width = (width - body_width - 12.0).clamp(28.0, 120.0);
    let (result, below) = ui
        .horizontal(|ui| {
            ui.add_sized(
                [label_width, ui.spacing().interact_size.y],
                Label::new(label).truncate().halign(egui::Align::Min),
            );
            let (result, feedback) = body(ui);
            if wide {
                feedback.show(ui);
                (result, None)
            } else {
                (result, Some(feedback))
            }
        })
        .inner;
    if let Some(feedback) = below {
        ui.horizontal(|ui| feedback.show(ui));
    }
    result
}

/// When the default text editor submits a draft.
#[derive(Clone, Copy, Default)]
pub enum TextCommit {
    #[default]
    ApplyOrEnter,
    Apply,
}

impl<'a, M: ModelDefinition> Frame<'a, M> {
    pub fn text<T>(&mut self, ui: &mut Ui, label: &str, param: Param<T>) -> Option<Response>
    where
        T: Value + Display + FromStr,
        T::Err: Display,
    {
        self.text_at(ui, (), label, param)
    }

    /// Apply or Enter stages an ordinary draft. A conflicting draft requires
    /// the explicit Reapply action.
    pub fn text_at<T>(
        &mut self,
        ui: &mut Ui,
        placement: impl Hash,
        label: &str,
        param: Param<T>,
    ) -> Option<Response>
    where
        T: Value + Display + FromStr,
        T::Err: Display,
    {
        self.text_with(ui, placement, label, param, TextCommit::default())
    }

    pub(super) fn text_with<T>(
        &mut self,
        ui: &mut Ui,
        placement: impl Hash,
        label: &str,
        param: Param<T>,
        commit: TextCommit,
    ) -> Option<Response>
    where
        T: Value + Display + FromStr,
        T::Err: Display,
    {
        let narrow = ui.available_width() < 300.0;
        let editor_width = if narrow { 62.0 } else { 80.0 };
        let button_width = if narrow { 55.0 } else { 60.0 };
        let mut binding = match self.bind_at(ui, placement, param) {
            Ok(binding) => binding,
            Err(error) => {
                return field(ui, label, editor_width, |_| (None, Feedback::error(error)));
            }
        };
        let committed = binding.committed().to_string();
        let mut text = binding
            .draft::<String>()
            .cloned()
            .unwrap_or_else(|| committed.clone());
        let id = binding.id();
        field(
            ui,
            label,
            editor_width + button_width * 2.0 + ui.spacing().item_spacing.x * 2.0,
            |ui| {
                let size = [button_width, ui.spacing().interact_size.y];
                let input = ui.add_sized(
                    [editor_width, size[1]],
                    egui::TextEdit::singleline(&mut text)
                        .id(id.with("text"))
                        .hint_text(label),
                );
                if input.changed() {
                    if text == committed {
                        binding.discard();
                    } else {
                        binding.set_draft(text.clone());
                    }
                }
                let dirty = binding.draft::<String>().is_some();
                let conflict = binding.conflicted();
                let apply = ui
                    .push_id(id.with("apply"), |ui| {
                        ui.add_enabled_ui(dirty, |ui| {
                            ui.add_sized(
                                size,
                                egui::Button::new(if conflict { "Reapply" } else { "Apply" }),
                            )
                        })
                        .inner
                    })
                    .inner
                    .clicked();
                let discard = ui
                    .push_id(id.with("discard"), |ui| {
                        let builder = if dirty {
                            egui::UiBuilder::new()
                        } else {
                            egui::UiBuilder::new().invisible()
                        };
                        ui.scope_builder(builder, |ui| {
                            ui.add_sized(size, egui::Button::new("Discard"))
                        })
                        .inner
                    })
                    .inner
                    .clicked();
                let enter = matches!(commit, TextCommit::ApplyOrEnter)
                    && input.lost_focus()
                    && ui.input(|events| events.key_pressed(egui::Key::Enter));
                if discard {
                    binding.discard();
                    ui.ctx().request_repaint();
                } else if apply || (dirty && !conflict && enter) {
                    match text.parse::<T>() {
                        Ok(value) if conflict => binding.stage_overwrite(value),
                        Ok(value) => binding.stage_write(value),
                        Err(error) => binding.reject(format!("Invalid {label}: {error}")),
                    }
                }
                let feedback = match binding.error() {
                    Some(error) => Feedback::error(error),
                    None if binding.draft::<String>().is_some() => Feedback {
                        text: format!("Committed {committed}"),
                        ..Feedback::default()
                    },
                    None => Feedback::default(),
                };
                (Some(input), feedback)
            },
        )
    }

    pub fn value<T: Value>(
        &mut self,
        ui: &mut Ui,
        label: &str,
        node: Node<T>,
        format: impl Fn(&T) -> String,
    ) {
        self.value_at(ui, (), label, node, format);
    }

    pub fn value_at<T: Value>(
        &mut self,
        ui: &mut Ui,
        placement: impl Hash,
        label: &str,
        node: Node<T>,
        format: impl Fn(&T) -> String,
    ) {
        self.value_with(ui, placement, label, node, format, true);
    }

    pub(super) fn value_with<T: Value>(
        &mut self,
        ui: &mut Ui,
        placement: impl Hash,
        label: &str,
        node: Node<T>,
        format: impl Fn(&T) -> String,
        historical: bool,
    ) {
        let id = self.view.scenario().graph().node_id(node).ok();
        let place = ui.make_persistent_id(("value", id, placement));
        let (text, feedback) = match self.request_result(node) {
            Ok(result) => {
                let busy = self.bindings.busy.visible(ui, place, &result);
                let value = result.current().or_else(|| {
                    result
                        .outdated
                        .as_ref()
                        .filter(|_| historical)
                        .map(|old| old.value)
                });
                (
                    value.map_or_else(|| "—".into(), format),
                    Feedback::from_result(&result, busy, historical),
                )
            }
            Err(error) => ("—".into(), Feedback::error(error)),
        };
        let width = 128.0;
        field(ui, label, width, |ui| {
            ui.add_sized(
                [width, ui.spacing().interact_size.y],
                Label::new(&text).truncate().halign(egui::Align::Min),
            )
            .on_hover_text(text);
            ((), feedback)
        });
    }

    pub fn selector<T: Value + Clone + Display + PartialEq>(
        &mut self,
        ui: &mut Ui,
        label: &str,
        param: Param<T>,
        choices: Node<Vec<T>>,
    ) -> Option<Response> {
        self.selector_at(ui, (), label, param, choices)
    }

    /// The stored value remains visible for pending, failed and changed choices.
    pub fn selector_at<T: Value + Clone + Display + PartialEq>(
        &mut self,
        ui: &mut Ui,
        placement: impl Hash,
        label: &str,
        param: Param<T>,
        choices: Node<Vec<T>>,
    ) -> Option<Response> {
        let place = ui.make_persistent_id((
            "selector",
            self.view.scenario().graph().node_id(param).ok(),
            &placement,
        ));
        let result = self.request_result(choices);
        let (current_choices, feedback) = match &result {
            Ok(result) => {
                let busy = self.bindings.busy.visible(ui, place, result);
                (
                    result.current().map(Vec::as_slice),
                    Feedback::from_result(result, busy, true),
                )
            }
            Err(error) => (None, Feedback::error(error)),
        };
        self.select(ui, placement, label, param, current_choices, feedback)
    }

    pub(super) fn select<T: Value + Clone + Display + PartialEq>(
        &mut self,
        ui: &mut Ui,
        placement: impl Hash,
        label: &str,
        param: Param<T>,
        current_choices: Option<&[T]>,
        mut feedback: Feedback,
    ) -> Option<Response> {
        let width = ui.spacing().combo_width;
        let mut binding = match self.bind_at(ui, placement, param) {
            Ok(binding) => binding,
            Err(error) => return field(ui, label, width, |_| (None, Feedback::error(error))),
        };
        let current = binding.committed();
        if let Some(choices) = current_choices {
            if choices.is_empty() {
                feedback.text = "No choices available".into();
            } else if !choices.contains(current) {
                feedback.text = "Selection unavailable".into();
            }
        }
        if let Some(error) = binding.error() {
            feedback = Feedback::error(error);
        }
        let selected = current.to_string();
        field(ui, label, width, |ui| {
            let response = ui
                .add_enabled_ui(
                    current_choices.is_some_and(|choices| !choices.is_empty()),
                    |ui| {
                        egui::ComboBox::from_id_salt(binding.id())
                            .width(width)
                            .truncate()
                            .selected_text(&selected)
                            .show_ui(ui, |ui| {
                                for choice in current_choices.unwrap_or_default() {
                                    if ui
                                        .selectable_label(choice == current, choice.to_string())
                                        .clicked()
                                        && choice != current
                                    {
                                        binding.stage_write(choice.clone());
                                    }
                                }
                            })
                            .response
                            .on_hover_text(&selected)
                            .on_disabled_hover_text(&selected)
                    },
                )
                .inner;
            (Some(response), feedback)
        })
    }

    /// Observe both inputs from this captured view and present the section
    /// only when both values are verified for it.
    pub fn content2<A: Value, B: Value>(
        &mut self,
        ui: &mut Ui,
        height: f32,
        inputs: (Node<A>, Node<B>),
        content: impl FnOnce(&mut Ui, &A, &B),
    ) -> Result<()> {
        self.view.scenario().graph().node_id(inputs.0)?;
        self.view.scenario().graph().node_id(inputs.1)?;
        self.show_inputs(
            ui,
            inputs,
            height,
            |ui, state| state.show(ui),
            |ui, (a, b)| content(ui, a, b),
        );
        Ok(())
    }
}
