use crate::{ModelUi, presentation::Feedback};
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
/// Computed results are requested in one captured view. Parameters read its
/// committed values without requesting work.
pub trait Inputs: sealed::Inputs {
    type Values<'view>;

    #[doc(hidden)]
    fn read<'view, M: ModelDefinition>(
        self,
        gw: &ModelUi<'view, M>,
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
        gw: &ModelUi<'view, M>,
    ) -> Result<&'view T, Placeholder> {
        let result = gw
            .request_result(self)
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
        gw: &ModelUi<'view, M>,
    ) -> Result<&'view T, Placeholder> {
        gw.view
            .get(self)
            .map_err(|error| Placeholder::Failed(error.to_string()))
    }
}

macro_rules! tuples {
    ($(($($type:ident : $value:ident),+)),+ $(,)?) => {$(
        impl<$($type: Inputs),+> sealed::Inputs for ($($type,)+) {}
        impl<$($type: Inputs),+> Inputs for ($($type,)+) {
            type Values<'view> = ($($type::Values<'view>,)+);

            fn read<'view, M: ModelDefinition>(self, gw: &ModelUi<'view, M>) -> Result<Self::Values<'view>, Placeholder> {
                let ($($value,)+) = self;
                $(let $value = $value.read(gw);)+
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

impl<'view, M: ModelDefinition> ModelUi<'view, M> {
    /// Request computed inputs and render when every input is current in this view.
    /// Show a placeholder while an input is pending or has failed.
    pub fn show_when_ready<I: Inputs>(
        &self,
        ui: &mut Ui,
        inputs: I,
        render: impl FnOnce(&mut Ui, I::Values<'view>),
    ) {
        let height = ui.spacing().interact_size.y;
        self.show_when_ready_with(ui, inputs, height, |ui, state| state.show(ui), render);
    }

    /// Request computed inputs and render when every input is current in this view.
    /// Set a minimum height and provide a placeholder for pending or failed inputs.
    pub fn show_when_ready_with<I: Inputs>(
        &self,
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

    /// Configure how a computed result will be displayed. Showing the widget requests it.
    pub fn result_widget<T: Value>(&self, node: Node<T>) -> ResultWidget<'_, 'view, M, T> {
        ResultWidget {
            gw: self,
            node,
            label: self.label(node),
            placement: Id::NULL,
            historical: false,
        }
    }

    /// Request a computed result and display its current state from this view.
    pub fn show_result<T: Value + Display>(&self, ui: &mut Ui, node: Node<T>) {
        self.result_widget(node).show(ui);
    }
}

/// Display options for a computed result. Use [`show`](Self::show) or
/// [`show_formatted`](Self::show_formatted) to request and display the result.
#[must_use = "call show or show_formatted to render the result widget"]
pub struct ResultWidget<'a, 'view, M: ModelDefinition, T> {
    gw: &'a ModelUi<'view, M>,
    node: Node<T>,
    label: &'a str,
    placement: Id,
    historical: bool,
}

impl<'a, M: ModelDefinition, T: Value> ResultWidget<'a, '_, M, T> {
    pub fn label(mut self, label: &'a str) -> Self {
        self.label = label;
        self
    }

    pub fn placement(mut self, id: impl Hash) -> Self {
        self.placement = Id::new(id);
        self
    }

    /// Show a visibly marked previous result when a current value is unavailable.
    pub fn with_last_known(mut self) -> Self {
        self.historical = true;
        self
    }

    /// Request the result and render its value using the formatter when available.
    pub fn show_formatted(self, ui: &mut Ui, display: impl Fn(&T) -> String) {
        self.gw.value_with(
            ui,
            self.placement,
            self.label,
            self.node,
            display,
            self.historical,
        );
    }

    pub fn show(self, ui: &mut Ui)
    where
        T: Display,
    {
        self.show_formatted(ui, ToString::to_string);
    }
}
