use crate::{Frame, ModelUi, presentation::Feedback};
use egui::{Id, Ui};
use graphwright_session::{
    Status,
    core::{ModelDefinition, Node, Param, Value},
};
use std::{fmt::Display, hash::Hash};

/// The captured inputs for a presentation are still waiting or have failed.
#[derive(Debug)]
pub enum Placeholder {
    Pending,
    Failed(String),
}

impl Placeholder {
    pub fn show(self, ui: &mut Ui) {
        match self {
            Self::Pending => {
                ui.weak("Waiting for inputs");
            }
            Self::Failed(message) => {
                ui.horizontal(|ui| Feedback::error(message).show(ui));
            }
        }
    }
}

/// A typed node, parameter, or tuple of up to four handles to read together.
/// Computations are observed in one captured view. Parameters read its
/// committed values without requesting work.
pub trait Inputs: sealed::Inputs {
    type Values<'view>;

    #[doc(hidden)]
    fn read<'view, M: ModelDefinition>(
        self,
        frame: &mut Frame<'view, M>,
    ) -> Result<Self::Values<'view>, Placeholder>;
}

mod sealed {
    pub trait Inputs {}
}

impl<T: Value> sealed::Inputs for Node<T> {}
impl<T: Value> Inputs for Node<T> {
    type Values<'view> = &'view T;

    fn read<'view, M: ModelDefinition>(
        self,
        frame: &mut Frame<'view, M>,
    ) -> Result<&'view T, Placeholder> {
        let result = frame
            .observe(self)
            .map_err(|error| Placeholder::Failed(error.to_string()))?;
        match result.status {
            Status::Ready(value) => Ok(value),
            Status::Failed { message, .. } => Err(Placeholder::Failed(
                message.unwrap_or("An input failed").into(),
            )),
            _ => Err(Placeholder::Pending),
        }
    }
}

impl<T: Value> sealed::Inputs for Param<T> {}
impl<T: Value> Inputs for Param<T> {
    type Values<'view> = &'view T;

    fn read<'view, M: ModelDefinition>(
        self,
        frame: &mut Frame<'view, M>,
    ) -> Result<&'view T, Placeholder> {
        frame
            .view
            .get(self)
            .map_err(|error| Placeholder::Failed(error.to_string()))
    }
}

macro_rules! tuples {
    ($(($($type:ident : $value:ident),+)),+ $(,)?) => {$(
        impl<$($type: Inputs),+> sealed::Inputs for ($($type,)+) {}
        impl<$($type: Inputs),+> Inputs for ($($type,)+) {
            type Values<'view> = ($($type::Values<'view>,)+);

            fn read<'view, M: ModelDefinition>(self, frame: &mut Frame<'view, M>) -> Result<Self::Values<'view>, Placeholder> {
                let ($($value,)+) = self;
                $(let $value = $value.read(frame);)+
                // Read every input even when an earlier one is unavailable.
                $(if let Err(Placeholder::Failed(message)) = &$value {
                    return Err(Placeholder::Failed(message.clone()));
                })+
                Ok(($($value?,)+))
            }
        }
    )+};
}

tuples!((A:a), (A:a, B:b), (A:a, B:b, C:c), (A:a, B:b, C:c, D:d));

impl<'ui, 'frame, 'view, M: ModelDefinition> ModelUi<'ui, 'frame, 'view, M> {
    /// Render once every required input is current in this view.
    pub fn show<I: Inputs>(&mut self, inputs: I, render: impl FnOnce(&mut Ui, I::Values<'view>)) {
        self.show_with(
            inputs,
            self.ui.spacing().interact_size.y,
            |ui, state| state.show(ui),
            render,
        );
    }

    /// Set a reserved minimum height and customize pending/failed presentation.
    pub fn show_with<I: Inputs>(
        &mut self,
        inputs: I,
        height: f32,
        placeholder: impl FnOnce(&mut Ui, Placeholder),
        render: impl FnOnce(&mut Ui, I::Values<'view>),
    ) {
        self.frame
            .show_inputs(self.ui, inputs, height, placeholder, render);
    }

    pub fn observe<T: Value>(
        &mut self,
        node: Node<T>,
    ) -> ObservedNode<'_, 'ui, 'frame, 'view, M, T> {
        let label = self.label(node);
        ObservedNode {
            gw: self,
            node,
            label,
            placement: Id::NULL,
            historical: false,
        }
    }

    pub fn value<T: Value + Display>(&mut self, node: Node<T>) {
        self.observe(node).show();
    }
}

impl<'view, M: ModelDefinition> Frame<'view, M> {
    pub(super) fn show_inputs<I: Inputs>(
        &mut self,
        ui: &mut Ui,
        inputs: I,
        height: f32,
        placeholder: impl FnOnce(&mut Ui, Placeholder),
        render: impl FnOnce(&mut Ui, I::Values<'view>),
    ) {
        let values = inputs.read(self);
        ui.allocate_ui(egui::vec2(ui.available_width(), height), |ui| {
            ui.set_min_height(height);
            match values {
                Ok(values) => render(ui, values),
                Err(state) => placeholder(ui, state),
            }
        });
    }
}

/// Display options for a computed value. The default shows a current result
/// only. Historical values can be enabled and are visibly marked.
pub struct ObservedNode<'a, 'ui, 'frame, 'view, M: ModelDefinition, T> {
    gw: &'a mut ModelUi<'ui, 'frame, 'view, M>,
    node: Node<T>,
    label: &'a str,
    placement: Id,
    historical: bool,
}

impl<'a, M: ModelDefinition, T: Value> ObservedNode<'a, '_, '_, '_, M, T> {
    pub fn label(mut self, label: &'a str) -> Self {
        self.label = label;
        self
    }

    pub fn placement(mut self, id: impl Hash) -> Self {
        self.placement = Id::new(id);
        self
    }

    pub fn historical(mut self) -> Self {
        self.historical = true;
        self
    }

    pub fn format(self, display: impl Fn(&T) -> String) {
        self.gw.frame.value_with(
            self.gw.ui,
            self.placement,
            self.label,
            self.node,
            display,
            self.historical,
        );
    }

    pub fn show(self)
    where
        T: Display,
    {
        self.format(ToString::to_string);
    }
}
