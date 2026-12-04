//! Typed controls built from a single Graphwright view per egui render.

pub use graphwright_session as session;

use egui::{Id, Label, RichText, Ui};
use session::{
    Generation, ResultView, Session, Status, View,
    core::{
        Error, ModelDefinition, Node, NodeId, Param, Result, Transaction, Value,
        engine::ResultState,
    },
};
use std::{collections::HashMap, fmt::Display, hash::Hash, str::FromStr};

/// Transient presentation state for typed controls.
#[derive(Default)]
pub struct Bindings {
    generation: Option<Generation>,
    controls: HashMap<Id, Control>,
}

struct Control {
    node: NodeId,
    draft: Option<String>,
    error: Option<String>,
}

impl Bindings {
    pub fn frame<'a, M: ModelDefinition>(&'a mut self, view: &'a View<M>) -> Frame<'a, M> {
        let generation = view.token().generation;
        if self.generation != Some(generation) {
            self.controls.clear();
            self.generation = Some(generation);
        }
        let nodes = &view.scenario().graph().description().nodes;
        self.controls
            .retain(|_, control| nodes.contains_key(&control.node));
        Frame {
            bindings: self,
            view,
            demand: view.demand(),
            edits: Vec::new(),
        }
    }
}

type Edit<M> = Box<dyn FnOnce(&mut Transaction<M>) -> Result<()>>;

/// Collects typed edit commands and computation demand alongside ordinary egui.
pub struct Frame<'a, M: ModelDefinition> {
    bindings: &'a mut Bindings,
    view: &'a View<M>,
    demand: session::Demand,
    edits: Vec<(Id, Edit<M>)>,
}

impl<'a, M: ModelDefinition> Frame<'a, M> {
    /// Display a parameter with a local text draft. Apply or Enter submits the
    /// parsed value. Other controls bound to the parameter read the same view.
    pub fn text<T>(&mut self, ui: &mut Ui, placement: impl Hash, label: &str, param: Param<T>)
    where
        T: Value + Display + FromStr,
        T::Err: Display,
    {
        let committed = match self.view.get(param) {
            Ok(value) => value.to_string(),
            Err(error) => {
                error_label(ui, &error.to_string());
                return;
            }
        };
        let id = self.control_id(ui, placement, param);
        let control = self.bindings.controls.get_mut(&id).expect("bound control");
        let mut text = control.draft.clone().unwrap_or_else(|| committed.clone());
        let inline_feedback = ui.available_width() >= 400.0;
        let editor = |ui: &mut Ui| {
            ui.label(label);
            let input = ui.add(
                egui::TextEdit::singleline(&mut text)
                    .id(id.with("text"))
                    .desired_width(78.0)
                    .hint_text(label),
            );
            if input.changed() {
                control.draft = (text != committed).then(|| text.clone());
                control.error = None;
            }
            let dirty = control.draft.is_some();
            let enter =
                input.lost_focus() && ui.input(|events| events.key_pressed(egui::Key::Enter));
            let apply = ui
                .push_id(id, |ui| {
                    ui.add_enabled(
                        dirty,
                        egui::Button::new("Apply").wrap_mode(egui::TextWrapMode::Extend),
                    )
                })
                .inner
                .clicked()
                || (dirty && enter);
            let discard = ui
                .push_id(id.with("discard"), |ui| {
                    ui.add_visible(
                        dirty,
                        egui::Button::new("Discard")
                            .small()
                            .wrap_mode(egui::TextWrapMode::Extend),
                    )
                })
                .inner
                .clicked();
            if discard {
                control.draft = None;
                control.error = None;
                ui.ctx().request_repaint();
            } else if apply {
                match text.parse::<T>() {
                    Ok(value) => self
                        .edits
                        .push((id, Box::new(move |tx| tx.set(param, value)))),
                    Err(error) => control.error = Some(format!("Invalid {label}: {error}")),
                }
            }
            if inline_feedback {
                ui.add(text_feedback(ui, control, &committed));
            }
        };
        if inline_feedback {
            ui.horizontal(editor);
        } else {
            ui.horizontal_wrapped(editor);
            // Reserve a feedback line beside narrow controls, even when clean.
            ui.add_sized(
                [
                    ui.available_width(),
                    ui.text_style_height(&egui::TextStyle::Small),
                ],
                text_feedback(ui, control, &committed),
            );
        }
    }

    /// Declare typed demand and inspect the state from this frame's snapshot.
    pub fn observe<T: Value>(&mut self, node: Node<T>) -> Result<ResultView<'a, T>> {
        self.demand.request(node)?;
        self.view.result(node)
    }

    /// Display the current value or its execution status and last known value.
    pub fn value<T: Value>(
        &mut self,
        ui: &mut Ui,
        label: &str,
        node: Node<T>,
        format: impl Fn(&T) -> String,
    ) {
        let text = match self.observe(node) {
            Ok(ResultView {
                status: Status::Ready(value),
                ..
            }) => RichText::new(format!("{label}: {}", format(value))),
            Ok(result) => {
                let status = status_text(&result.status);
                let text = match result.outdated {
                    Some(old) => RichText::new(format!(
                        "{label}: {} (outdated · {status})",
                        format(old.value),
                    )),
                    None => RichText::new(format!("{label}: {status}")),
                };
                if matches!(result.status, Status::Failed { .. }) {
                    text.color(ui.visuals().error_fg_color)
                } else {
                    text.weak()
                }
            }
            Err(error) => {
                RichText::new(format!("{label}: {error}")).color(ui.visuals().error_fg_color)
            }
        };
        ui.add(Label::new(text).truncate());
    }

    /// Keep a stored selection visible while its computed choices are pending.
    /// Only a choice explicitly selected by the user changes the parameter.
    pub fn selector<T: Value + Clone + Display + PartialEq>(
        &mut self,
        ui: &mut Ui,
        placement: impl Hash,
        label: &str,
        param: Param<T>,
        choices: Node<Vec<T>>,
    ) {
        let current = match self.view.get(param) {
            Ok(value) => value,
            Err(error) => {
                error_label(ui, &error.to_string());
                return;
            }
        };
        let id = self.control_id(ui, placement, param);
        let (choices, feedback) = match self.observe(choices) {
            Ok(result) => match result.status {
                Status::Ready(choices) => {
                    let feedback = if choices.is_empty() {
                        RichText::new("No choices available").weak()
                    } else if !choices.contains(current) {
                        RichText::new("Selection unavailable").weak()
                    } else {
                        RichText::default()
                    };
                    (Some(choices.as_slice()), feedback)
                }
                status => {
                    let feedback = RichText::new(format!("Choices: {}", status_text(&status)));
                    let feedback = if matches!(status, Status::Failed { .. }) {
                        feedback.color(ui.visuals().error_fg_color)
                    } else {
                        feedback.weak()
                    };
                    (None, feedback)
                }
            },
            Err(error) => (
                None,
                RichText::new(error.to_string()).color(ui.visuals().error_fg_color),
            ),
        };
        let feedback = match &self.bindings.controls[&id].error {
            Some(error) => RichText::new(error).color(ui.visuals().error_fg_color),
            None => feedback,
        };
        let selected = current.to_string();
        ui.horizontal(|ui| {
            let label = ui.label(label);
            let enabled = choices.is_some_and(|choices| !choices.is_empty());
            ui.add_enabled_ui(enabled, |ui| {
                let width = ui.spacing().combo_width;
                ui.set_width(width);
                egui::ComboBox::from_id_salt(id)
                    .width(width)
                    .truncate()
                    .selected_text(&selected)
                    .show_ui(ui, |ui| {
                        for choice in choices.unwrap_or_default() {
                            if ui
                                .selectable_label(choice == current, choice.to_string())
                                .clicked()
                                && choice != current
                            {
                                let value = choice.clone();
                                self.edits
                                    .push((id, Box::new(move |tx| tx.set(param, value))));
                            }
                        }
                    })
                    .response
                    .labelled_by(label.id)
                    .on_hover_text(&selected)
                    .on_disabled_hover_text(&selected);
            });
            ui.add(Label::new(feedback).truncate());
        });
    }

    fn control_id<T: Value>(&mut self, ui: &Ui, placement: impl Hash, param: Param<T>) -> Id {
        let node = self
            .view
            .scenario()
            .graph()
            .node_id(param)
            .expect("parameter was read from the view");
        let id = ui.make_persistent_id((self.view.token().generation, node, placement));
        self.bindings.controls.entry(id).or_insert_with(|| Control {
            node: node.clone(),
            draft: None,
            error: None,
        });
        id
    }

    /// Submit queued interactions atomically or submit the captured demand.
    /// A successful edit schedules a render of the new view via the session.
    pub fn finish(self, session: &Session<M>) -> Result<()> {
        if self.edits.is_empty() {
            return session.submit(self.demand);
        }
        let (ids, edits): (Vec<_>, Vec<_>) = self.edits.into_iter().unzip();
        let result = session.edit(self.view.token(), |tx| {
            for edit in edits {
                edit(tx)?;
            }
            Ok(())
        });
        let error = result.as_ref().err().map(|error| match error {
            Error::Validation(violations) => violations
                .iter()
                .map(|violation| violation.message.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            error => error.to_string(),
        });
        for id in ids {
            let control = self.bindings.controls.get_mut(&id).expect("bound control");
            control.error.clone_from(&error);
            if error.is_none() {
                control.draft = None;
            }
        }
        result
    }
}

fn text_feedback(ui: &Ui, control: &Control, committed: &str) -> Label {
    let feedback = match (&control.error, &control.draft) {
        (Some(error), Some(_)) => format!("{error} · Committed: {committed}"),
        (Some(error), None) => error.clone(),
        (None, Some(_)) => format!("Committed: {committed}"),
        (None, None) => String::new(),
    };
    let color = if control.error.is_some() {
        ui.visuals().error_fg_color
    } else {
        ui.visuals().weak_text_color()
    };
    Label::new(RichText::new(feedback).small().color(color))
        .halign(egui::Align::Min)
        .truncate()
}

fn status_text<T>(status: &Status<'_, T>) -> String {
    match status {
        Status::Missing | Status::Waiting | Status::Running => "loading".into(),
        Status::Failed { outcome, message } => {
            let status = match outcome {
                Some(ResultState::Blocked) => "blocked by a dependency",
                Some(ResultState::MissingParam) => "missing input",
                Some(ResultState::Unavailable | ResultState::NotRequested) => "result unavailable",
                _ => "failed",
            };
            match message {
                Some(message) => format!("{status} · {}", message.replace('\n', " ")),
                None => status.into(),
            }
        }
        Status::Ready(_) => String::new(),
    }
}

fn error_label(ui: &mut Ui, message: &str) -> egui::Response {
    ui.colored_label(ui.visuals().error_fg_color, message)
}

#[cfg(test)]
mod tests;
