//! Typed controls built from a single Graphwright view per egui render.

pub use graphwright_session as session;

use egui::{Id, Ui};
use session::{
    Generation, ResultView, Session, Status, View,
    core::{
        Error, ModelDefinition, Node, NodeId, Param, Result, Transaction, Value,
        engine::ResultState,
    },
};
use std::{
    collections::HashMap,
    fmt::{Display, Write},
    hash::Hash,
    str::FromStr,
};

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
        let (apply, discard) = ui
            .horizontal_wrapped(|ui| {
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
                let discard = dirty
                    && ui
                        .push_id(id.with("discard"), |ui| {
                            ui.add(
                                egui::Button::new("Discard")
                                    .small()
                                    .wrap_mode(egui::TextWrapMode::Extend),
                            )
                        })
                        .inner
                        .clicked();
                (apply, discard)
            })
            .inner;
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
        let control = &self.bindings.controls[&id];
        if control.draft.is_some() {
            ui.small(format!("Committed: {committed}"));
        }
        if let Some(error) = &control.error {
            error_label(ui, error);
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
        match self.observe(node) {
            Ok(result) => {
                if let Status::Ready(value) = result.status {
                    ui.label(format!("{label}: {}", format(value)));
                } else {
                    show_status(ui, label, &result.status);
                    if let Some(old) = result.outdated {
                        ui.weak(format!("{label} (outdated): {}", format(old.value)));
                    }
                }
            }
            Err(error) => {
                error_label(ui, &error.to_string());
            }
        }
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
        match self.observe(choices) {
            Ok(result) => match result.status {
                Status::Ready(choices) => {
                    let available = choices.contains(current);
                    let mut selected = current.to_string();
                    if !available {
                        selected.push_str(" (unavailable)");
                    }
                    ui.horizontal(|ui| {
                        ui.label(label);
                        egui::ComboBox::from_id_salt(id)
                            .selected_text(selected)
                            .show_ui(ui, |ui| {
                                for choice in choices {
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
                            });
                    });
                    if choices.is_empty() {
                        ui.weak("No choices are available.");
                    }
                }
                status => {
                    ui.label(format!("{label}: {current}"));
                    if result.outdated.is_some() {
                        ui.weak(format!("{label} choices are outdated."));
                    }
                    show_status(ui, &format!("{label} choices"), &status);
                }
            },
            Err(error) => {
                ui.label(format!("{label}: {current}"));
                error_label(ui, &error.to_string());
            }
        }
        if let Some(error) = &self.bindings.controls[&id].error {
            error_label(ui, error);
        }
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

fn show_status<T>(ui: &mut Ui, label: &str, status: &Status<'_, T>) {
    match status {
        Status::Missing => ui.weak(format!("{label}: waiting")),
        Status::Waiting => ui.weak(format!("{label}: queued")),
        Status::Running => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("{label}: running"));
            })
            .response
        }
        Status::Failed { outcome, message } => {
            let mut description = format!("{label}: ");
            description.push_str(match outcome {
                Some(ResultState::Blocked) => "blocked by a dependency",
                Some(ResultState::MissingParam) => "missing input",
                Some(ResultState::Unavailable | ResultState::NotRequested) => "result unavailable",
                _ => "failed",
            });
            if let Some(message) = message {
                let _ = write!(description, " ({message})");
            }
            error_label(ui, &description)
        }
        Status::Ready(_) => return,
    };
}

fn error_label(ui: &mut Ui, message: &str) -> egui::Response {
    ui.colored_label(ui.visuals().error_fg_color, message)
}
