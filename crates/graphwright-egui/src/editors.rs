use crate::{
    Binding, ModelUi, TextCommit,
    presentation::{Feedback, field},
};
use egui::{Id, Response, Ui};
use graphwright_session::core::{ModelDefinition, Node, Param, Value};
use std::{fmt::Display, hash::Hash, str::FromStr};

/// Opt in to a default egui editor for a value type. Domain types may delegate
/// to the text editor or render an arbitrary native widget over their binding.
pub trait DefaultEditor: Value + Sized {
    fn edit<M: ModelDefinition>(editor: ParamEditor<'_, '_, '_, '_, M, Self>) -> Option<Response>;
}

/// Presentation options for a writable parameter in a captured view.
pub struct ParamEditor<'a, 'ui, 'frame, 'view, M: ModelDefinition, T> {
    gw: &'a mut ModelUi<'ui, 'frame, 'view, M>,
    param: Param<T>,
    label: &'a str,
    placement: Id,
}

impl<'ui, 'frame, 'view, M: ModelDefinition> ModelUi<'ui, 'frame, 'view, M> {
    /// Configure an editor for a parameter. A terminal method renders it.
    pub fn param_editor<T: Value>(
        &mut self,
        param: Param<T>,
    ) -> ParamEditor<'_, 'ui, 'frame, 'view, M, T> {
        let label = self.label(param.node());
        ParamEditor {
            gw: self,
            param,
            label,
            placement: Id::NULL,
        }
    }

    /// Show the parameter's default editor and return its native response when available.
    pub fn edit_param<T: DefaultEditor>(&mut self, param: Param<T>) -> Option<Response> {
        self.param_editor(param).show()
    }

    /// Show a selected tuple of owned parameters using their default editors.
    pub fn edit_params(&mut self, params: impl Params) {
        params.render(self);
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
                    .map_or_else(|| node.label.as_str(), |param| &param.label);
                if label.is_empty() { &node.name } else { label }
            })
    }
}

impl<'a, M: ModelDefinition, T: Value> ParamEditor<'a, '_, '_, '_, M, T> {
    pub fn label(mut self, label: &'a str) -> Self {
        self.label = label;
        self
    }

    /// Distinguish repeated editors of a parameter in one native UI scope.
    pub fn placement(mut self, id: impl Hash) -> Self {
        self.placement = Id::new(id);
        self
    }

    pub fn show(self) -> Option<Response>
    where
        T: DefaultEditor,
    {
        T::edit(self)
    }

    pub fn text(self) -> Option<Response>
    where
        T: Display + FromStr,
        T::Err: Display,
    {
        self.text_with(TextCommit::default())
    }

    pub fn text_with(self, commit: TextCommit) -> Option<Response>
    where
        T: Display + FromStr,
        T::Err: Display,
    {
        self.gw
            .frame
            .text_with(self.gw.ui, self.placement, self.label, self.param, commit)
    }

    /// Render a selector using only verified choices from the captured view.
    pub fn select_from(self, choices: Node<Vec<T>>) -> Option<Response>
    where
        T: Clone + Display + PartialEq,
    {
        self.gw
            .frame
            .selector_at(self.gw.ui, self.placement, self.label, self.param, choices)
    }

    pub fn select(self, choices: &[T]) -> Option<Response>
    where
        T: Clone + Display + PartialEq,
    {
        self.gw.frame.select(
            self.gw.ui,
            self.placement,
            self.label,
            self.param,
            Some(choices),
            Feedback::default(),
        )
    }

    /// Supply a custom widget using the same draft store and edit commands.
    pub fn edit<R>(self, render: impl FnOnce(&mut Ui, &mut Binding<'_, M, T>) -> R) -> Option<R> {
        match self
            .gw
            .frame
            .bind_at(self.gw.ui, self.placement, self.param)
        {
            Ok(mut binding) => Some(render(self.gw.ui, &mut binding)),
            Err(error) => {
                self.gw.ui.label(self.label);
                Feedback::error(error).show(self.gw.ui);
                None
            }
        }
    }
}

/// Opt application-owned value types into the standard text editor.
///
/// Each type must implement `Value`, `Display` and `FromStr` with a
/// displayable parse error. Parsing and validation stay with the type.
#[macro_export]
macro_rules! text_editors {
    ($($type:ty),+ $(,)?) => {$(
        impl $crate::DefaultEditor for $type {
            fn edit<M: $crate::session::core::ModelDefinition>(
                editor: $crate::ParamEditor<'_, '_, '_, '_, M, Self>,
            ) -> ::core::option::Option<$crate::egui::Response> {
                editor.text()
            }
        }
    )+};
}

text_editors!(
    String, char, i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64
);

impl DefaultEditor for bool {
    fn edit<M: ModelDefinition>(editor: ParamEditor<'_, '_, '_, '_, M, Self>) -> Option<Response> {
        let label = editor.label;
        editor.edit(|ui, binding| {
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

impl DefaultEditor for Vec<String> {
    fn edit<M: ModelDefinition>(editor: ParamEditor<'_, '_, '_, '_, M, Self>) -> Option<Response> {
        let label = editor.label;
        editor.edit(|ui, binding| {
            let mut values = binding
                .draft::<Self>()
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
                let dirty = binding.draft::<Self>().is_some();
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

/// A tuple of one to four owned parameters with default editors.
pub trait Params: sealed::Params {
    #[doc(hidden)]
    fn render<M: ModelDefinition>(self, gw: &mut ModelUi<'_, '_, '_, M>);
}

mod sealed {
    pub trait Params {}
}

macro_rules! forms {
    ($(($($type:ident : $index:tt),+)),+ $(,)?) => {$(
        impl<$($type: DefaultEditor),+> sealed::Params for ($(Param<$type>,)+) {}
        impl<$($type: DefaultEditor),+> Params for ($(Param<$type>,)+) {
            fn render<M: ModelDefinition>(self, gw: &mut ModelUi<'_, '_, '_, M>) {
                $(gw.edit_param(self.$index);)+
            }
        }
    )+};
}

forms!((A:0), (A:0, B:1), (A:0, B:1, C:2), (A:0, B:1, C:2, D:3));
