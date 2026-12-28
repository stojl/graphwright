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
mod published;
pub use binding::Binding;
pub use collection::{CollectionEditor, ConfigCollection, EditableCollection, EntryActions};
pub use editors::ParamEditor;
pub use host::{Host, HostBuilder, Notice};
pub use inputs::{Inputs, Placeholder, ResultWidget};
pub use model_ui::ModelUi;
pub use presentation::TextCommit;
pub use published::show_published_value;

use binding::Control;
use egui::Id;
use model_ui::State;
use presentation::Busy;
use session::{
    Commands, Generation, Session, View,
    core::{Error, Graph, ModelDefinition, Result},
};
use std::{cell::RefCell, collections::HashMap};

/// Transient presentation state for typed controls.
#[derive(Default)]
pub struct Bindings {
    generation: Option<Generation>,
    graph: Option<Graph>,
    controls: HashMap<Id, Control>,
    busy: Busy,
}

impl Bindings {
    /// Start rendering a captured view. [Host] does this for each pass.
    pub fn frame<'a, M: ModelDefinition>(&'a mut self, view: &'a View<M>) -> ModelUi<'a, M> {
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
        ModelUi {
            view,
            state: RefCell::new(State {
                bindings: self,
                demand: view.demand(),
                commands: view.commands(),
                editors: Vec::new(),
                retries: view.demand(),
                #[cfg(debug_assertions)]
                bound: Default::default(),
            }),
            notice: None,
            files: Default::default(),
        }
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
