use crate::Frame;
use egui::{Id, Ui};
use graphwright_session::{
    Commands,
    core::{Error, Graph, ModelDefinition, NodeId, Param, Result, Value, engine::ValueVersionId},
};
use std::{any::Any, hash::Hash};

pub(super) struct Control {
    pub(super) node: NodeId,
    pub(super) draft: Option<Draft>,
    pub(super) error: Option<String>,
    pub(super) compatible: fn(&Graph, &Graph, &NodeId) -> bool,
}

pub(super) struct Draft {
    pub(super) value: Box<dyn Any + Send + Sync>,
    pub(super) base: Option<ValueVersionId>,
}

/// Typed state for a native or custom editor. A draft belongs to this editor's
/// placement. Committed values can only be changed through staged writes.
pub struct Binding<'a, M: ModelDefinition, T> {
    id: Id,
    committed: &'a T,
    version: Option<ValueVersionId>,
    param: Param<T>,
    control: &'a mut Control,
    commands: &'a mut Commands<M>,
    editors: &'a mut Vec<Id>,
}

impl<'a, M: ModelDefinition, T: Value> Binding<'a, M, T> {
    pub fn id(&self) -> Id {
        self.id
    }

    pub fn committed(&self) -> &'a T {
        self.committed
    }

    pub fn draft<D: Send + Sync + 'static>(&self) -> Option<&D> {
        self.control.draft.as_ref()?.value.downcast_ref()
    }

    pub fn set_draft<D: Send + Sync + 'static>(&mut self, value: D) {
        let base = self
            .control
            .draft
            .as_ref()
            .map_or(self.version, |draft| draft.base);
        self.control.draft = Some(Draft {
            value: Box::new(value),
            base,
        });
        self.control.error = None;
    }

    pub fn conflicted(&self) -> bool {
        self.control
            .draft
            .as_ref()
            .is_some_and(|draft| draft.base != self.version)
    }

    pub fn error(&self) -> Option<&str> {
        self.control.error.as_deref().or_else(|| {
            self.conflicted()
                .then_some("The committed value changed. Discard or reapply this draft.")
        })
    }

    pub fn discard(&mut self) {
        self.control.draft = None;
        self.control.error = None;
    }

    /// Stage a write checked against the draft's starting version, or the
    /// captured version when there is no draft.
    pub fn stage_write(&mut self, value: T) {
        let version = self
            .control
            .draft
            .as_ref()
            .map_or(self.version, |draft| draft.base);
        self.stage(version, value);
    }

    /// Stage a write against the captured version, overriding a draft conflict.
    /// The captured version still has to match when the host commits the write.
    pub fn stage_overwrite(&mut self, value: T) {
        self.stage(self.version, value);
    }

    /// Report a parsing or construction error and preserve the current draft.
    /// This rejects the staged frame just like other failed edit intents.
    pub fn reject(&mut self, error: impl std::fmt::Display) {
        let error = error.to_string();
        self.control.error = Some(error.clone());
        self.commands.reject(Error::Query(error));
    }

    fn stage(&mut self, version: Option<ValueVersionId>, value: T) {
        self.commands.set(self.param, version, value);
        self.editors.push(self.id);
    }
}

impl<M: ModelDefinition> Frame<'_, M> {
    /// Bind one editor per parameter in the current persistent egui scope.
    pub fn bind<T: Value>(&mut self, ui: &Ui, param: Param<T>) -> Result<Binding<'_, M, T>> {
        self.bind_at(ui, (), param)
    }

    /// Bind an additional editor of a parameter in the same scope using an
    /// explicit persistent placement.
    pub fn bind_at<T: Value>(
        &mut self,
        ui: &Ui,
        placement: impl Hash,
        param: Param<T>,
    ) -> Result<Binding<'_, M, T>> {
        let scenario = self.view.scenario();
        let node = scenario.graph().node_id(param)?;
        let id = ui.make_persistent_id((self.view.token().generation, node, placement));
        #[cfg(debug_assertions)]
        debug_assert!(
            self.bound.insert(id),
            "a repeated editor needs a unique placement"
        );
        let control = self.bindings.controls.entry(id).or_insert_with(|| Control {
            node: node.clone(),
            draft: None,
            error: None,
            compatible: |current, previous, id| {
                previous
                    .rebind_param::<T>(id)
                    .and_then(|param| current.refresh_param(previous, param))
                    .is_ok()
            },
        });
        Ok(Binding {
            id,
            committed: scenario.get(param)?,
            version: scenario.param_version(param)?,
            param,
            control,
            commands: &mut self.commands,
            editors: &mut self.editors,
        })
    }
}
