use crate::{Result, build, identity::occurrence};
use std::{
    any::{Any, TypeId, type_name},
    collections::BTreeMap,
    sync::Arc,
};
use uuid::Uuid;

struct Binding {
    resource: Arc<dyn Any + Send + Sync>,
    version: String,
}

/// Typed application resources available while compiling a model.
///
/// Clones share a cache identity. Adding a binding gives the resulting context
/// a new identity. A resource can observe changing data, but its backend and
/// visibility semantics must remain fixed for the lifetime of the binding.
#[derive(Clone, Default)]
pub struct ExecutionContext {
    bindings: Arc<BTreeMap<TypeId, Arc<Binding>>>,
    id: Option<Uuid>,
}

impl ExecutionContext {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bind one resource of type `T`. Use a newtype for multiple resources of
    /// the same underlying type. The version is an application-defined label.
    pub fn with_resource<T: Send + Sync + 'static>(
        mut self,
        resource: T,
        version: impl Into<String>,
    ) -> Result<Self> {
        let version = version.into();
        if version.trim().is_empty() {
            return Err(build("resource binding version must not be empty"));
        }
        let bindings = Arc::make_mut(&mut self.bindings);
        let std::collections::btree_map::Entry::Vacant(slot) = bindings.entry(TypeId::of::<T>())
        else {
            return Err(build(format!(
                "duplicate resource binding for {}",
                type_name::<T>()
            )));
        };
        slot.insert(Arc::new(Binding {
            resource: Arc::new(resource),
            version,
        }));
        self.id = Some(occurrence());
        Ok(self)
    }

    /// Get a shared application handle without invoking it.
    pub fn resource<T: Send + Sync + 'static>(&self) -> Result<Arc<T>> {
        self.binding::<T>()?
            .resource
            .clone()
            .downcast::<T>()
            .map_err(|_| build(format!("invalid resource binding for {}", type_name::<T>())))
    }

    pub fn resource_version<T: Send + Sync + 'static>(&self) -> Result<&str> {
        Ok(&self.binding::<T>()?.version)
    }

    pub(crate) fn identity(&self) -> Option<Uuid> {
        self.id
    }

    fn binding<T: Send + Sync + 'static>(&self) -> Result<&Binding> {
        self.bindings
            .get(&TypeId::of::<T>())
            .map(Arc::as_ref)
            .ok_or_else(|| build(format!("no resource binding for {}", type_name::<T>())))
    }
}
