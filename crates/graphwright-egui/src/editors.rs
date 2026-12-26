use crate::{
    Binding, ModelUi, TextCommit,
    presentation::{Feedback, field, text_editor, text_width},
};
use egui::{Id, Response, Ui};
use graphwright_session::core::{ModelDefinition, Node, Param, Result, Value};
use std::{collections::HashSet, fmt::Display, hash::Hash, str::FromStr};

/// Presentation options for a writable parameter in a captured view. A
/// terminal method chooses the widget and renders it.
#[must_use = "call a method such as text or select to render the editor"]
pub struct ParamEditor<'a, 'view, M: ModelDefinition, T> {
    gw: &'a ModelUi<'view, M>,
    param: Param<T>,
    label: &'a str,
    placement: Id,
}

impl<'view, M: ModelDefinition> ModelUi<'view, M> {
    /// Configure an editor for a parameter.
    pub fn editor<T: Value>(&self, param: Param<T>) -> ParamEditor<'_, 'view, M, T> {
        ParamEditor {
            gw: self,
            param,
            label: self.label(param.node()),
            placement: Id::NULL,
        }
    }

    /// Edit a parameter as text, committed with Apply or Enter.
    pub fn text<T>(&self, ui: &mut Ui, param: Param<T>) -> Option<Response>
    where
        T: Value + Display + FromStr,
        T::Err: Display,
    {
        self.editor(param).text(ui)
    }

    pub fn checkbox(&self, ui: &mut Ui, param: Param<bool>) -> Option<Response> {
        self.editor(param).checkbox(ui)
    }

    /// Select from explicitly supplied variants, including unit enums.
    pub fn select<T>(&self, ui: &mut Ui, param: Param<T>, choices: &[T]) -> Option<Response>
    where
        T: Value + Clone + Display + Eq + Hash,
    {
        self.editor(param).select(ui, choices)
    }

    pub(crate) fn label<T: Value>(&self, node: Node<T>) -> &'view str {
        self.view
            .scenario()
            .graph()
            .inspect_node(node)
            .map_or("Value", |node| {
                let label = node
                    .param
                    .as_ref()
                    .map_or(node.label.as_str(), |param| &param.label);
                if label.is_empty() { &node.name } else { label }
            })
    }
}

impl<'a, 'view, M: ModelDefinition, T: Value> ParamEditor<'a, 'view, M, T> {
    pub fn label(mut self, label: &'a str) -> Self {
        self.label = label;
        self
    }

    /// Distinguish repeated editors of a parameter in one native UI scope.
    pub fn placement(mut self, id: impl Hash) -> Self {
        self.placement = Id::new(id);
        self
    }

    fn bind(&self, ui: &Ui) -> Result<Binding<'a, 'view, M, T>> {
        self.gw.bind_at(ui, self.placement, self.param)
    }

    pub fn text(self, ui: &mut Ui) -> Option<Response>
    where
        T: Display + FromStr,
        T::Err: Display,
    {
        self.text_with(ui, TextCommit::default())
    }

    pub fn text_with(self, ui: &mut Ui, commit: TextCommit) -> Option<Response>
    where
        T: Display + FromStr,
        T::Err: Display,
    {
        match self.bind(ui) {
            Ok(binding) => text_editor(ui, self.label, commit, binding),
            Err(error) => field(ui, self.label, text_width(ui).0, |_| {
                (None, Feedback::error(error))
            }),
        }
    }

    /// Select a stable ID from records in a current graph result. The
    /// parameter stores only the ID. Labels can change independently.
    pub fn select_from<C: Value>(
        self,
        ui: &mut Ui,
        choices: Node<Vec<C>>,
        id: impl Fn(&C) -> T,
        label: impl Fn(&C) -> String,
    ) -> Option<Response>
    where
        T: Display + Eq + Hash,
    {
        let (choices, feedback) = self.choice_result(ui, choices);
        self.render_choices(ui, choices, feedback, id, label, |value| {
            Some(value.to_string())
        })
    }

    /// Select from explicitly supplied variants, including unit enums.
    pub fn select(self, ui: &mut Ui, choices: &[T]) -> Option<Response>
    where
        T: Clone + Display + Eq + Hash,
    {
        self.render_choices(
            ui,
            Some(choices),
            Feedback::default(),
            Clone::clone,
            ToString::to_string,
            |value| Some(value.to_string()),
        )
    }

    fn choice_result<C: Value>(
        &self,
        ui: &Ui,
        choices: Node<Vec<C>>,
    ) -> (Option<&'view [C]>, Feedback) {
        let place = ui.make_persistent_id((
            "selector",
            self.gw.view.scenario().graph().node_id(self.param).ok(),
            self.placement,
        ));
        match self.gw.request_result(choices) {
            Ok(result) => {
                let busy = self.gw.busy(ui, place, &result);
                (
                    result.current().map(Vec::as_slice),
                    Feedback::from_result(&result, busy, false),
                )
            }
            Err(error) => (None, Feedback::error(error)),
        }
    }

    fn render_choices<C>(
        self,
        ui: &mut Ui,
        choices: Option<&[C]>,
        mut feedback: Feedback,
        id: impl Fn(&C) -> T,
        label: impl Fn(&C) -> String,
        display: impl Fn(&T) -> Option<String>,
    ) -> Option<Response>
    where
        T: Eq + Hash,
    {
        let width = ui.spacing().combo_width;
        let mut binding = match self.bind(ui) {
            Ok(binding) => binding,
            Err(error) => {
                return field(ui, self.label, width, |_| (None, Feedback::error(error)));
            }
        };
        let current = binding.committed();
        let mut selected = display(current);
        let mut entries = Vec::new();
        if let Some(choices) = choices {
            let keys: Vec<_> = choices.iter().map(&id).collect();
            let unique: HashSet<_> = keys.iter().collect();
            if unique.len() != keys.len() {
                feedback = Feedback::error("Duplicate choice IDs");
            } else {
                if keys.is_empty() {
                    feedback.text = "No choices available".into();
                } else if let Some(index) = keys.iter().position(|key| key == current) {
                    selected = Some(label(&choices[index]));
                } else if selected.is_some() {
                    feedback.text = "Selection unavailable".into();
                }
                entries = keys.into_iter().zip(choices).collect();
            }
        }
        if let Some(error) = binding.error() {
            feedback = Feedback::error(error);
        }
        let selected = selected.as_deref().unwrap_or("Select an option");
        field(ui, self.label, width, |ui| {
            let response = ui
                .add_enabled_ui(!entries.is_empty(), |ui| {
                    egui::ComboBox::from_id_salt(binding.id())
                        .width(width)
                        .truncate()
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            for (key, choice) in entries {
                                let active = &key == current;
                                if ui.selectable_label(active, label(choice)).clicked() && !active {
                                    binding.stage_write(key);
                                }
                            }
                        })
                        .response
                        .on_hover_text(selected)
                        .on_disabled_hover_text(selected)
                })
                .inner;
            (Some(response), feedback)
        })
    }

    /// Supply a custom widget using the same draft store and edit commands.
    pub fn show<R>(
        self,
        ui: &mut Ui,
        render: impl FnOnce(&mut Ui, &mut Binding<'_, 'view, M, T>) -> R,
    ) -> Option<R> {
        match self.bind(ui) {
            Ok(mut binding) => Some(render(ui, &mut binding)),
            Err(error) => {
                ui.label(self.label);
                Feedback::error(error).show(ui);
                None
            }
        }
    }
}

impl<M: ModelDefinition, T: Value + Display + Eq + Hash> ParamEditor<'_, '_, M, Option<T>> {
    /// Select an ID for an optional parameter. A committed `None` displays
    /// a placeholder. Applications clear the selection with an explicit edit.
    pub fn select_optional_from<C: Value>(
        self,
        ui: &mut Ui,
        choices: Node<Vec<C>>,
        id: impl Fn(&C) -> T,
        label: impl Fn(&C) -> String,
    ) -> Option<Response> {
        let (choices, feedback) = self.choice_result(ui, choices);
        self.render_choices(
            ui,
            choices,
            feedback,
            |choice| Some(id(choice)),
            label,
            |value| value.as_ref().map(ToString::to_string),
        )
    }
}

impl<M: ModelDefinition> ParamEditor<'_, '_, M, bool> {
    pub fn checkbox(self, ui: &mut Ui) -> Option<Response> {
        let label = self.label;
        self.show(ui, |ui, binding| {
            let mut value = *binding.committed();
            field(ui, label, ui.spacing().interact_size.y, |ui| {
                let response = ui
                    .push_id(binding.id(), |ui| ui.checkbox(&mut value, ""))
                    .inner;
                if response.changed() {
                    binding.stage_write(value);
                }
                (
                    response,
                    binding
                        .error()
                        .map_or_else(Feedback::default, Feedback::error),
                )
            })
        })
    }
}

impl<M: ModelDefinition> ParamEditor<'_, '_, M, Vec<String>> {
    /// Edit a list of text items, returning the Apply button's response.
    pub fn text_list(self, ui: &mut Ui) -> Option<Response> {
        let label = self.label;
        self.show(ui, |ui, binding| {
            let mut values = binding
                .draft::<Vec<String>>()
                .unwrap_or_else(|| binding.committed())
                .clone();
            let mut changed = false;
            let mut remove = None;
            ui.push_id(binding.id(), |ui| {
                ui.label(label);
                for (index, text) in values.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        changed |= ui
                            .add(egui::TextEdit::multiline(text).desired_rows(1))
                            .changed();
                        if ui.small_button("Remove").clicked() {
                            remove = Some(index);
                        }
                    });
                }
                if let Some(index) = remove {
                    values.remove(index);
                    changed = true;
                }
                if ui.small_button("Add item").clicked() {
                    values.push(String::new());
                    changed = true;
                }
                if changed {
                    if &values == binding.committed() {
                        binding.discard();
                    } else {
                        binding.set_draft(values.clone());
                    }
                }
                let dirty = binding.draft::<Vec<String>>().is_some();
                let conflict = binding.conflicted();
                let apply = ui
                    .horizontal(|ui| {
                        let apply = ui.add_enabled(
                            dirty,
                            egui::Button::new(if conflict { "Reapply" } else { "Apply" }),
                        );
                        if ui
                            .add_enabled(dirty, egui::Button::new("Discard"))
                            .clicked()
                        {
                            binding.discard();
                        } else if apply.clicked() {
                            if conflict {
                                binding.stage_overwrite(values);
                            } else {
                                binding.stage_write(values);
                            }
                        }
                        apply
                    })
                    .inner;
                binding
                    .error()
                    .map_or_else(Feedback::default, Feedback::error)
                    .show(ui);
                apply
            })
            .inner
        })
    }
}
