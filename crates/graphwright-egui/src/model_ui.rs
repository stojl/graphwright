use crate::{Bindings, FrameWork, Notice, host::FileActions};
use egui::{Color32, Id, Response, Ui, UiBuilder};
use graphwright_session::{
    Commands, Demand, ResultView, Session, Status, View,
    core::{
        Error, ModelDefinition, ModuleCollection, ModuleEntry, ModuleId, Node, Result, Value,
        graph::Projection,
    },
};
use serde::{Serialize, de::DeserializeOwned};
use std::cell::{RefCell, RefMut};

/// Typed controls for one captured session view.
///
/// Every method takes the `Ui` to draw in, so controls work inside any native
/// egui container. Demand and staged commands are collected through a shared
/// reference and submitted by the host after rendering.
pub struct ModelUi<'view, M: ModelDefinition> {
    pub(crate) view: &'view View<M>,
    pub(crate) state: RefCell<State<'view, M>>,
    pub(crate) notice: Option<&'view Notice>,
    pub(crate) files: FileActions<M>,
}

/// Work collected while rendering. Never borrow it while application code runs.
pub(crate) struct State<'view, M: ModelDefinition> {
    pub(crate) bindings: &'view mut Bindings,
    pub(crate) demand: Demand,
    pub(crate) commands: Commands<M>,
    pub(crate) editors: Vec<Id>,
    pub(crate) retries: Demand,
    #[cfg(debug_assertions)]
    pub(crate) bound: std::collections::HashSet<Id>,
}

impl<'view, M: ModelDefinition> ModelUi<'view, M> {
    /// The captured model's typed interface.
    pub fn model(&self) -> &'view M {
        self.view.model()
    }

    pub fn view(&self) -> &'view View<M> {
        self.view
    }

    /// Queue commands against this view for the host to commit after rendering.
    /// Release the returned guard before rendering another control.
    pub fn commands(&self) -> RefMut<'_, Commands<M>> {
        RefMut::map(self.state.borrow_mut(), |state| &mut state.commands)
    }

    /// Demand a node and read its result state in the captured view.
    pub fn request_result<T: Value>(&self, node: Node<T>) -> Result<ResultView<'view, T>> {
        self.state.borrow_mut().demand.request(node)?;
        self.view.result(node)
    }

    /// Retry a failed target without advancing its invalidation generation.
    pub fn retry<T: Value>(&self, node: Node<T>) {
        let mut state = self.state.borrow_mut();
        if let Err(error) = state.retries.request(node) {
            state.commands.reject(error);
        }
    }

    pub(crate) fn reject(&self, error: Error) {
        self.commands().reject(error);
    }

    /// Submit queued interactions when rendering without a [Host](crate::Host).
    pub fn finish(self, session: &Session<M>) -> Result<()> {
        let (bindings, work) = self.collect();
        work.apply(session, bindings).map(drop)
    }

    pub(crate) fn collect(self) -> (&'view mut Bindings, FrameWork<M>) {
        let token = self.view.token();
        let state = self.state.into_inner();
        (
            state.bindings,
            FrameWork {
                token,
                demand: state.demand,
                retries: state.retries,
                commands: state.commands,
                editors: state.editors,
            },
        )
    }

    /// Traverse in captured order with a stable module scope for each entry.
    pub fn each<C>(
        &self,
        ui: &mut Ui,
        collection: &'view ModuleCollection<C>,
        mut render: impl FnMut(&mut Ui, ModuleEntry<'view, C>),
    ) {
        match collection.entries(self.view.scenario().graph()) {
            Ok(entries) => {
                for entry in entries {
                    self.scope(ui, entry.module_id(), |ui| render(ui, entry));
                }
            }
            Err(error) => self.reject(error),
        }
    }

    /// Scope widgets to a stable module identity and the active model lifetime.
    /// Use distinct parent UI IDs to show the same module in multiple places.
    pub fn scope<R>(&self, ui: &mut Ui, module: &ModuleId, render: impl FnOnce(&mut Ui) -> R) -> R {
        let id = ui.make_persistent_id(Id::new((self.view.token().generation, module)));
        // The layout slot follows the position. The inner UI and its widgets
        // follow the module, so deleting a preceding row preserves their IDs.
        ui.scope(|slot| slot.scope_builder(UiBuilder::new().id(id), render).inner)
            .inner
    }

    /// The latest command's outcome, if it has one to report.
    pub fn notice(&self) -> Option<&'view Notice> {
        self.notice
    }

    /// Reserve a single line for the latest command's notice.
    pub fn notice_line(&self, ui: &mut Ui, success: Color32) -> Response {
        let (message, color) = match self.notice {
            Some(notice) if notice.error => (&*notice.message, ui.visuals().error_fg_color),
            Some(notice) => (&*notice.message, success),
            None => ("", success),
        };
        ui.add_sized(
            [
                ui.available_width(),
                ui.text_style_height(&egui::TextStyle::Body),
            ],
            egui::Label::new(egui::RichText::new(message).color(color))
                .halign(egui::Align::Min)
                .truncate(),
        )
        .on_hover_text(message)
    }

    /// Edit a path and show New, Open and Save. The path is presentation state.
    /// If the model publishes results, a checkbox offers to keep them.
    pub fn file_controls(&self, ui: &mut Ui, path: &mut String)
    where
        M: Send + Sync + 'static,
        M::Config: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
    {
        ui.label("File path");
        ui.add(
            egui::TextEdit::singleline(path)
                .id_salt("graphwright_file_path")
                .desired_width(f32::INFINITY),
        );
        ui.horizontal(|ui| {
            self.new_button(ui, "New");
            self.open_button(ui, "Open", path);
            let id = ui.id().with("graphwright_keep_results");
            let mut keep = ui.data(|data| data.get_temp(id)).unwrap_or(false);
            if keep {
                self.save_with_results_button(ui, "Save", path);
            } else {
                self.save_button(ui, "Save", path);
            }
            let modules = &self.view.scenario().graph().description().modules;
            if modules.values().any(|module| !module.published.is_empty()) {
                let hint = "Calculate everything the model publishes and save it too.";
                let checkbox = ui.checkbox(&mut keep, "Keep results");
                if checkbox.on_hover_text(hint).changed() {
                    ui.data_mut(|data| data.insert_temp(id, keep));
                }
            }
        });
    }

    pub fn new_button(&self, ui: &mut Ui, label: &str) -> Response
    where
        M: 'static,
    {
        let response = ui.add_enabled(self.files.new.is_some(), egui::Button::new(label));
        if response.clicked()
            && let Some(factory) = self.files.new.clone()
        {
            self.commands().new_model(move |engine| factory(engine));
        }
        response
    }

    pub fn open_button(&self, ui: &mut Ui, label: &str, path: &str) -> Response
    where
        M: 'static,
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        let path = path.trim();
        let response = ui.add_enabled(!path.is_empty(), egui::Button::new(label));
        if response.clicked() {
            match self.files.open.clone() {
                Some(restore) => self
                    .commands()
                    .open_with(path, move |engine, saved| restore(engine, saved)),
                None => self.commands().open(path),
            }
        }
        response
    }

    pub fn save_button(&self, ui: &mut Ui, label: &str, path: &str) -> Response
    where
        M::Config: Serialize,
    {
        let path = path.trim();
        let response = ui.add_enabled(!path.is_empty(), egui::Button::new(label));
        if response.clicked() {
            self.commands().save(path);
        }
        response
    }

    /// Save the model, and add its published results once they are calculated.
    pub fn save_with_results_button(&self, ui: &mut Ui, label: &str, path: &str) -> Response
    where
        M: Send + Sync + 'static,
        M::Config: Serialize + Send + Sync + 'static,
    {
        let path = path.trim();
        let response = ui.add_enabled(!path.is_empty(), egui::Button::new(label));
        if response.clicked() {
            self.commands().save_with_results(path);
        }
        response
    }

    /// Stage invalidation of the projected targets so they can be evaluated on demand.
    /// Empty projections disable the control.
    pub fn refresh_button<T: Value>(
        &self,
        ui: &mut Ui,
        label: &str,
        targets: &Projection<T>,
    ) -> Response {
        let response = ui.add_enabled(targets.iter().len() > 0, egui::Button::new(label));
        if response.clicked() {
            let mut commands = self.commands();
            for (_, target) in targets.iter() {
                commands.invalidate(target);
            }
        }
        response
    }

    /// Retry targets that failed in the captured view. A frame that changes
    /// the scenario revision drops its captured retries and recollects demand.
    pub fn retry_button<T: Value>(
        &self,
        ui: &mut Ui,
        label: &str,
        targets: &Projection<T>,
    ) -> Response {
        let mut failed = Vec::new();
        for (_, node) in targets.iter() {
            match self.view.result(node) {
                Ok(result) if matches!(result.status, Status::Failed { .. }) => failed.push(node),
                Ok(_) => {}
                Err(error) => {
                    return ui
                        .add_enabled(false, egui::Button::new(label))
                        .on_disabled_hover_text(error.to_string());
                }
            }
        }
        let response = ui.add_enabled(!failed.is_empty(), egui::Button::new(label));
        if response.clicked() {
            for target in failed {
                self.retry(target);
            }
        }
        response
    }
}
