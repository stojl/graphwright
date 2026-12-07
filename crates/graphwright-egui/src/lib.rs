//! Typed controls built from a single Graphwright view per egui render.

pub use egui;
pub use graphwright_session as session;
mod binding;
mod collection;
mod editors;
mod host;
mod inputs;
mod model_ui;
mod presentation;
pub use binding::Binding;
pub use collection::{CollectionEditor, ConfigCollection, EditableCollection, EntryActions};
pub use editors::{DefaultEditor, ParamEditor, Params};
pub use host::{Host, HostBuilder, Notice};
pub use inputs::{Inputs, Placeholder, ResultWidget};
pub use model_ui::ModelUi;
pub use presentation::TextCommit;

use binding::Control;
use egui::{Id, Ui, UiBuilder};
use presentation::Busy;
use session::{
    Commands, Generation, ResultView, Session, View,
    core::{Error, Graph, ModelDefinition, ModuleId, Node, Result, Value},
};
use std::collections::HashMap;

/// Transient presentation state for typed controls.
#[derive(Default)]
pub struct Bindings {
    generation: Option<Generation>,
    graph: Option<Graph>,
    controls: HashMap<Id, Control>,
    busy: Busy,
}

impl Bindings {
    pub fn frame<'a, M: ModelDefinition>(&'a mut self, view: &'a View<M>) -> Frame<'a, M> {
        let generation = view.token().generation;
        if self.generation != Some(generation) {
            self.controls.clear();
            self.generation = Some(generation);
            self.graph = None;
        }
        let graph = view.scenario().graph();
        if let Some(previous) = &self.graph
            && previous.revision_id() != graph.revision_id()
        {
            self.controls
                .retain(|_, control| (control.compatible)(graph, previous, &control.node));
        }
        self.graph = Some(graph.clone());
        self.busy.capture(view.token());
        Frame {
            bindings: self,
            view,
            demand: view.demand(),
            commands: view.commands(),
            editors: Vec::new(),
            retries: view.demand(),
            #[cfg(debug_assertions)]
            bound: Default::default(),
        }
    }
}

/// Collects typed edit commands and computation demand alongside ordinary egui.
pub struct Frame<'a, M: ModelDefinition> {
    bindings: &'a mut Bindings,
    view: &'a View<M>,
    demand: session::Demand,
    commands: Commands<M>,
    editors: Vec<Id>,
    retries: session::Demand,
    #[cfg(debug_assertions)]
    bound: std::collections::HashSet<Id>,
}

impl<'a, M: ModelDefinition> Frame<'a, M> {
    /// Scope widgets to a stable module identity and the active model lifetime.
    /// Use distinct parent UI IDs to show the same module in multiple places.
    pub fn scope<R>(
        &mut self,
        ui: &mut Ui,
        module: &ModuleId,
        render: impl FnOnce(&mut Ui, &mut Self) -> R,
    ) -> R {
        let salt = Id::new((self.view.token().generation, module));
        let id = ui.make_persistent_id(salt);
        // The layout slot follows the position. The inner UI and its widgets
        // follow the module, so deleting a preceding row preserves their IDs.
        ui.scope(|slot| {
            slot.scope_builder(UiBuilder::new().id(id), |ui| render(ui, self))
                .inner
        })
        .inner
    }

    /// Register demand for a node and read its result state in this frame's view.
    /// The host submits demand after rendering.
    pub fn request_result<T: Value>(&mut self, node: Node<T>) -> Result<ResultView<'a, T>> {
        self.demand.request(node)?;
        self.view.result(node)
    }

    /// Retry a failed target without advancing its invalidation generation.
    pub fn retry<T: Value>(&mut self, node: Node<T>) {
        if let Err(error) = self.retries.request(node) {
            self.commands.reject(error);
        }
    }

    /// Stage a domain or lifecycle action alongside edits from this view.
    pub fn stage_commands(&mut self, stage: impl FnOnce(&mut Commands<M>)) {
        stage(&mut self.commands);
    }

    pub fn edit_config(&mut self, edit: impl FnOnce(&mut M::Config) -> Result<()> + Send + 'static)
    where
        M::Config: Clone + Send + Sync + 'static,
    {
        self.commands.edit_config(edit);
    }

    /// Submit queued interactions after an explicit host has rendered a frame.
    pub fn finish(self, session: &Session<M>) -> Result<()> {
        let (bindings, work) = self.collect();
        work.apply(session, bindings).map(drop)
    }

    fn collect(self) -> (&'a mut Bindings, FrameWork<M>) {
        (
            self.bindings,
            FrameWork {
                token: self.view.token(),
                demand: self.demand,
                retries: self.retries,
                commands: self.commands,
                editors: self.editors,
            },
        )
    }
}

struct FrameWork<M: ModelDefinition> {
    token: session::ViewToken,
    demand: session::Demand,
    retries: session::Demand,
    commands: Commands<M>,
    editors: Vec<Id>,
}

impl<M: ModelDefinition> FrameWork<M> {
    fn interacted(&self) -> bool {
        self.commands.has_intents() || !self.retries.is_empty()
    }

    fn apply(self, session: &Session<M>, bindings: &mut Bindings) -> Result<Option<String>> {
        if !self.interacted() {
            return match session.submit(self.demand) {
                Ok(()) | Err(Error::Conflict(_)) => Ok(None),
                Err(error) => Err(error),
            };
        }
        let result = session.commit(self.commands);
        for id in self.editors {
            let control = bindings.controls.get_mut(&id).expect("bound control");
            match &result {
                Ok(_) => {
                    control.error = None;
                    control.draft = None;
                }
                Err(error) => control.error = Some(error.to_string()),
            }
        }
        if session.view().token() == self.token {
            // Same-model failures and save-only frames keep the captured
            // demand. Successful edits will collect demand from the next view.
            if let Err(error) = session.submit(self.demand)
                && !matches!(error, Error::Conflict(_))
            {
                return Err(error);
            }
            if result.is_ok()
                && !self.retries.is_empty()
                && let Err(error) = session.retry(self.retries)
            {
                return Err(error);
            }
        }
        result?.file.transpose()
    }
}

#[cfg(test)]
mod tests;
