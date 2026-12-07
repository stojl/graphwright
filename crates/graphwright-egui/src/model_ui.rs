use crate::{Frame, Notice, host::FileActions};
use egui::{Color32, InnerResponse, Response, Ui, scroll_area::ScrollAreaOutput};
use graphwright_session::{
    Commands, Status, View,
    core::{
        ModelDefinition, ModuleCollection, ModuleEntry, ModuleId, Result, Value, graph::Projection,
    },
};
use serde::{Serialize, de::DeserializeOwned};

/// Native egui layout and typed bindings for one captured session view.
pub struct ModelUi<'ui, 'frame, 'view, M: ModelDefinition> {
    pub ui: &'ui mut Ui,
    pub(crate) frame: &'frame mut Frame<'view, M>,
    pub(crate) view: &'view View<M>,
    notice: Option<&'frame Notice>,
    files: &'frame FileActions<M>,
}

impl<'ui, 'frame, 'view, M: ModelDefinition> ModelUi<'ui, 'frame, 'view, M> {
    pub(crate) fn new(
        ui: &'ui mut Ui,
        frame: &'frame mut Frame<'view, M>,
        notice: Option<&'frame Notice>,
        files: &'frame FileActions<M>,
    ) -> Self {
        Self {
            ui,
            view: frame.view,
            frame,
            notice,
            files,
        }
    }

    /// The model reference can be held while staging bindings and commands.
    pub fn model(&self) -> &'view M {
        self.view.model()
    }

    pub fn view(&self) -> &'view View<M> {
        self.view
    }

    /// Render Graphwright bindings in a child `Ui` provided by any native
    /// container. Invoke the supplied renderer once to render the contents.
    pub fn with_ui<R, S>(
        &mut self,
        layout: impl FnOnce(&mut Ui, &mut dyn FnMut(&mut Ui) -> Option<R>) -> S,
        content: impl FnOnce(&mut ModelUi<'_, '_, 'view, M>) -> R,
    ) -> S {
        let mut content = Some(content);
        layout(self.ui, &mut |ui| {
            let render = content.take()?;
            Some(render(&mut ModelUi::new(
                ui,
                self.frame,
                self.notice,
                self.files,
            )))
        })
    }

    // The native containers below take FnOnce content and always render it.

    /// Render a native horizontal layout within the captured view.
    pub fn horizontal<R>(
        &mut self,
        content: impl FnOnce(&mut ModelUi<'_, '_, 'view, M>) -> R,
    ) -> InnerResponse<R> {
        self.with_ui(
            |ui, render| ui.horizontal(|ui| render(ui).unwrap()),
            content,
        )
    }

    /// Render a native horizontal layout that wraps at the available width.
    pub fn horizontal_wrapped<R>(
        &mut self,
        content: impl FnOnce(&mut ModelUi<'_, '_, 'view, M>) -> R,
    ) -> InnerResponse<R> {
        self.with_ui(
            |ui, render| ui.horizontal_wrapped(|ui| render(ui).unwrap()),
            content,
        )
    }

    /// Render a native vertical layout within the captured view.
    pub fn vertical<R>(
        &mut self,
        content: impl FnOnce(&mut ModelUi<'_, '_, 'view, M>) -> R,
    ) -> InnerResponse<R> {
        self.with_ui(|ui, render| ui.vertical(|ui| render(ui).unwrap()), content)
    }

    /// Render the contents with the supplied native layout.
    pub fn with_layout<R>(
        &mut self,
        layout: egui::Layout,
        content: impl FnOnce(&mut ModelUi<'_, '_, 'view, M>) -> R,
    ) -> InnerResponse<R> {
        self.with_ui(
            |ui, render| ui.with_layout(layout, |ui| render(ui).unwrap()),
            content,
        )
    }

    /// Render the contents in a native egui frame.
    pub fn frame<R>(
        &mut self,
        frame: egui::Frame,
        content: impl FnOnce(&mut ModelUi<'_, '_, 'view, M>) -> R,
    ) -> InnerResponse<R> {
        self.with_ui(
            |ui, render| frame.show(ui, |ui| render(ui).unwrap()),
            content,
        )
    }

    /// Render a native scroll area, returning its content and scroll state.
    pub fn scroll_area<R>(
        &mut self,
        area: egui::ScrollArea,
        content: impl FnOnce(&mut ModelUi<'_, '_, 'view, M>) -> R,
    ) -> ScrollAreaOutput<R> {
        self.with_ui(
            |ui, render| area.show(ui, |ui| render(ui).unwrap()),
            content,
        )
    }

    /// Show a side, top or bottom panel inside the current native UI.
    pub fn panel<R>(
        &mut self,
        panel: egui::Panel,
        content: impl FnOnce(&mut ModelUi<'_, '_, 'view, M>) -> R,
    ) -> InnerResponse<R> {
        self.with_ui(
            |ui, render| panel.show_inside(ui, |ui| render(ui).unwrap()),
            content,
        )
    }

    /// Show a central panel inside the current native UI.
    pub fn central_panel<R>(
        &mut self,
        panel: egui::CentralPanel,
        content: impl FnOnce(&mut ModelUi<'_, '_, 'view, M>) -> R,
    ) -> InnerResponse<R> {
        self.with_ui(
            |ui, render| panel.show_inside(ui, |ui| render(ui).unwrap()),
            content,
        )
    }

    /// Traverse in captured order with a stable module scope for each entry.
    pub fn each<C>(
        &mut self,
        collection: &'view ModuleCollection<C>,
        mut render: impl FnMut(&mut ModelUi<'_, '_, 'view, M>, ModuleEntry<'view, C>),
    ) {
        let entries = match collection.entries(self.view.scenario().graph()) {
            Ok(entries) => entries,
            Err(error) => {
                self.reject(error);
                return;
            }
        };
        for entry in entries {
            self.scope(entry.module_id(), |gw| render(gw, entry));
        }
    }

    pub fn scope<R>(
        &mut self,
        module: &ModuleId,
        render: impl FnOnce(&mut ModelUi<'_, '_, 'view, M>) -> R,
    ) -> R {
        self.frame.scope(self.ui, module, |ui, frame| {
            render(&mut ModelUi::new(ui, frame, self.notice, self.files))
        })
    }

    /// Queue commands against this view for the host to commit after rendering.
    pub fn stage_commands(&mut self, stage: impl FnOnce(&mut Commands<M>)) {
        self.frame.stage_commands(stage);
    }

    pub fn edit_config(&mut self, edit: impl FnOnce(&mut M::Config) -> Result<()> + Send + 'static)
    where
        M::Config: Clone + Send + Sync + 'static,
    {
        self.frame.edit_config(edit);
    }

    pub(crate) fn reject(&mut self, error: graphwright_session::core::Error) {
        self.stage_commands(|commands| commands.reject(error));
    }

    pub fn notice(&self) -> Option<&Notice> {
        self.notice
    }

    /// Reserve a single line for the latest command's notice.
    pub fn notice_line(&mut self, success: Color32) -> Response {
        let (message, color) = match self.notice {
            Some(notice) if notice.error => (&*notice.message, self.ui.visuals().error_fg_color),
            Some(notice) => (&*notice.message, success),
            None => ("", success),
        };
        self.ui
            .add_sized(
                [
                    self.ui.available_width(),
                    self.ui.text_style_height(&egui::TextStyle::Body),
                ],
                egui::Label::new(egui::RichText::new(message).color(color))
                    .halign(egui::Align::Min)
                    .truncate(),
            )
            .on_hover_text(message)
    }

    /// Edit a path and show New, Open and Save. The path is presentation state.
    pub fn file_controls(&mut self, path: &mut String)
    where
        M: 'static,
        M::Config: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
    {
        self.ui.label("File path");
        self.ui.add(
            egui::TextEdit::singleline(path)
                .id_salt("graphwright_file_path")
                .desired_width(f32::INFINITY),
        );
        self.horizontal(|gw| {
            gw.new_button("New");
            gw.open_button("Open", path);
            gw.save_button("Save", path);
        });
    }

    pub fn new_button(&mut self, label: &str) -> Response
    where
        M: 'static,
    {
        let response = self
            .ui
            .add_enabled(self.files.new.is_some(), egui::Button::new(label));
        if response.clicked()
            && let Some(factory) = self.files.new.clone()
        {
            self.stage_commands(|commands| commands.new_model(move |engine| factory(engine)));
        }
        response
    }

    pub fn open_button(&mut self, label: &str, path: &str) -> Response
    where
        M: 'static,
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        let path = path.trim();
        let response = self
            .ui
            .add_enabled(!path.is_empty(), egui::Button::new(label));
        if response.clicked() {
            let restore = self.files.open.clone();
            self.stage_commands(|commands| match restore {
                Some(restore) => {
                    commands.open_with(path, move |engine, saved| restore(engine, saved))
                }
                None => commands.open(path),
            });
        }
        response
    }

    pub fn save_button(&mut self, label: &str, path: &str) -> Response
    where
        M::Config: Serialize,
    {
        let path = path.trim();
        let response = self
            .ui
            .add_enabled(!path.is_empty(), egui::Button::new(label));
        if response.clicked() {
            self.stage_commands(|commands| commands.save(path));
        }
        response
    }

    /// Stage invalidation of the projected targets so they can be evaluated on demand.
    /// Empty projections disable the control.
    pub fn refresh_button<T: Value>(&mut self, label: &str, targets: &Projection<T>) -> Response {
        let response = self
            .ui
            .add_enabled(targets.iter().len() > 0, egui::Button::new(label));
        if response.clicked() {
            self.stage_commands(|commands| {
                for (_, target) in targets.iter() {
                    commands.invalidate(target);
                }
            });
        }
        response
    }

    /// Retry targets that failed in the captured view. A frame that changes
    /// the scenario revision drops its captured retries and recollects demand.
    pub fn retry_button<T: Value>(&mut self, label: &str, targets: &Projection<T>) -> Response {
        let mut failed = Vec::new();
        for (_, node) in targets.iter() {
            match self.view.result(node) {
                Ok(result) if matches!(result.status, Status::Failed { .. }) => failed.push(node),
                Ok(_) => {}
                Err(error) => {
                    return self
                        .ui
                        .add_enabled(false, egui::Button::new(label))
                        .on_disabled_hover_text(error.to_string());
                }
            }
        }
        let response = self
            .ui
            .add_enabled(!failed.is_empty(), egui::Button::new(label));
        if response.clicked() {
            for target in failed {
                self.frame.retry(target);
            }
        }
        response
    }
}
