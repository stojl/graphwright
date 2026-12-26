use crate::ModelUi;
use egui::{Id, Ui};
use graphwright_session::core::{
    Error, Graph, ModelDefinition, NodeId, Param, Result, Value, engine::ValueVersionId,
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
pub struct Binding<'a, 'view, M: ModelDefinition, T: Value> {
    gw: &'a ModelUi<'view, M>,
    id: Id,
    committed: &'view T,
    version: Option<ValueVersionId>,
    param: Param<T>,
    // Held here while the editor renders, so application code can use other
    // controls. Dropping the binding returns it.
    control: Option<Control>,
}

impl<M: ModelDefinition, T: Value> Drop for Binding<'_, '_, M, T> {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            let mut state = self.gw.state.borrow_mut();
            state.bindings.controls.insert(self.id, control);
        }
    }
}

impl<'view, M: ModelDefinition, T: Value> Binding<'_, 'view, M, T> {
    fn control(&self) -> &Control {
        self.control.as_ref().expect("held until drop")
    }

    fn control_mut(&mut self) -> &mut Control {
        self.control.as_mut().expect("held until drop")
    }

    pub fn id(&self) -> Id {
        self.id
    }

    pub fn committed(&self) -> &'view T {
        self.committed
    }

    pub fn draft<D: Send + Sync + 'static>(&self) -> Option<&D> {
        self.control().draft.as_ref()?.value.downcast_ref()
    }

    pub fn set_draft<D: Send + Sync + 'static>(&mut self, value: D) {
        let base = self.base_version();
        self.control_mut().draft = Some(Draft {
            value: Box::new(value),
            base,
        });
        self.control_mut().error = None;
    }

    pub fn conflicted(&self) -> bool {
        self.control()
            .draft
            .as_ref()
            .is_some_and(|draft| draft.base != self.version)
    }

    pub fn error(&self) -> Option<&str> {
        self.control().error.as_deref().or_else(|| {
            self.conflicted()
                .then_some("The committed value changed. Discard or reapply this draft.")
        })
    }

    pub fn discard(&mut self) {
        self.control_mut().draft = None;
        self.control_mut().error = None;
    }

    /// Stage a write checked against the draft's starting version, or the
    /// captured version when there is no draft.
    pub fn stage_write(&mut self, value: T) {
        self.stage(self.base_version(), value);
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
        self.control_mut().error = Some(error.clone());
        self.gw.reject(Error::Query(error));
    }

    fn base_version(&self) -> Option<ValueVersionId> {
        let draft = self.control().draft.as_ref();
        draft.map_or(self.version, |draft| draft.base)
    }

    fn stage(&mut self, version: Option<ValueVersionId>, value: T) {
        let mut state = self.gw.state.borrow_mut();
        state.commands.set(self.param, version, value);
        state.editors.push(self.id);
    }
}

impl<'view, M: ModelDefinition> ModelUi<'view, M> {
    /// Bind one editor per parameter in the current persistent egui scope.
    pub fn bind<T: Value>(&self, ui: &Ui, param: Param<T>) -> Result<Binding<'_, 'view, M, T>> {
        self.bind_at(ui, (), param)
    }

    /// Bind an additional editor of a parameter in the same scope using an
    /// explicit persistent placement.
    pub fn bind_at<T: Value>(
        &self,
        ui: &Ui,
        placement: impl Hash,
        param: Param<T>,
    ) -> Result<Binding<'_, 'view, M, T>> {
        let scenario = self.view.scenario();
        let node = scenario.graph().node_id(param)?;
        let id = ui.make_persistent_id((self.view.token().generation, node, placement));
        let committed = scenario.get(param)?;
        let version = scenario.param_version(param)?;
        let mut state = self.state.borrow_mut();
        #[cfg(debug_assertions)]
        debug_assert!(
            state.bound.insert(id),
            "a repeated editor needs a unique placement"
        );
        let control = state
            .bindings
            .controls
            .remove(&id)
            .unwrap_or_else(|| Control {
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
            gw: self,
            id,
            committed,
            version,
            param,
            control: Some(control),
        })
    }
}
