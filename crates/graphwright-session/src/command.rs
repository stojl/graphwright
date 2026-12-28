use crate::{Session, View, ViewToken, check_token, restore};
use graphwright::{
    Engine, Error, ModelDefinition, Node, NodeId, Param, Result, Scenario, Transaction, Value,
    engine::ValueVersionId,
    persistence::{ScenarioArtifact, read_json},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{cell::Cell, collections::BTreeMap, path::PathBuf, sync::Arc};

type Apply<M> = Box<dyn FnOnce(&Scenario<M>, &mut Transaction<M>) -> Result<()> + Send>;
type Check<M> = Box<dyn FnOnce(&Transaction<M>) -> Result<()> + Send>;
type Structure<M> =
    Box<dyn FnOnce(&Engine, &Scenario<M>, Changes<M>) -> Result<Scenario<M>> + Send>;
type Replace<M> = Box<dyn FnOnce(&Engine) -> Result<Scenario<M>> + Send>;
type Save<M> = Box<dyn FnOnce(&Session<M>, &View<M>) -> Result<String> + Send>;

struct Changes<M: ModelDefinition> {
    writes: BTreeMap<NodeId, Apply<M>>,
    invalidations: BTreeMap<NodeId, Apply<M>>,
    checks: Vec<Check<M>>,
}

impl<M: ModelDefinition> Changes<M> {
    fn apply(self, base: &Scenario<M>, tx: &mut Transaction<M>) -> Result<()> {
        for edit in self
            .writes
            .into_values()
            .chain(self.invalidations.into_values())
        {
            edit(base, tx)?;
        }
        for check in self.checks {
            check(tx)?;
        }
        Ok(())
    }

    fn any(&self) -> bool {
        !self.writes.is_empty() || !self.invalidations.is_empty()
    }
}

enum File<M: ModelDefinition> {
    Replace(Replace<M>, String),
    Save(Save<M>),
}

/// Intents staged against one captured view. Choose at most one structure
/// change and one file action. Replacement is exclusive. Save captures the
/// accepted post-edit scenario, and file failure leaves an accepted edit intact.
pub struct Commands<M: ModelDefinition> {
    token: ViewToken,
    base: Scenario<M>,
    changes: Changes<M>,
    structure: Option<Structure<M>>,
    file: Option<File<M>>,
    error: Option<Error>,
}

impl<M: ModelDefinition> Commands<M> {
    pub(crate) fn new(view: &View<M>) -> Self {
        Self {
            token: view.token(),
            base: view.scenario().clone(),
            changes: Changes {
                writes: BTreeMap::new(),
                invalidations: BTreeMap::new(),
                checks: Vec::new(),
            },
            structure: None,
            file: None,
            error: None,
        }
    }

    pub fn reject(&mut self, error: Error) {
        if self.error.is_none() {
            self.error = Some(error);
        }
    }

    pub fn has_intents(&self) -> bool {
        self.changes.any()
            || self.structure.is_some()
            || self.file.is_some()
            || self.error.is_some()
    }

    /// Validate the complete candidate after staged writes and structural
    /// edits. Checks alone do not submit an edit or change the active view.
    pub fn check(&mut self, validate: impl FnOnce(&Transaction<M>) -> Result<()> + Send + 'static) {
        self.changes.checks.push(Box::new(validate));
    }

    /// Stage a value based on the given committed occurrence. A draft can
    /// retain this precondition across frames until discard or explicit reapply.
    pub fn set<T: Value>(&mut self, param: Param<T>, version: Option<ValueVersionId>, value: T) {
        let id = match self.base.graph().node_id(param) {
            Ok(id) => id.clone(),
            Err(error) => return self.reject(error),
        };
        let name = self.base.graph().description().nodes[&id].path.clone();
        if self.changes.writes.contains_key(&id) {
            self.reject(Error::Conflict(format!("Multiple editors wrote {name}.")));
            return;
        }
        self.changes.writes.insert(
            id,
            Box::new(move |base, tx| {
                let candidate = tx.refresh_param(base, param).map_err(|_| {
                    Error::Conflict(format!(
                        "The edited parameter {name} was removed or changed type."
                    ))
                })?;
                if base.param_version(param)? != version || tx.param_version(candidate)? != version
                {
                    return Err(Error::Conflict(format!(
                        "{name} changed after this draft was started."
                    )));
                }
                tx.set(candidate, value)
            }),
        );
    }

    /// Stage invalidation so the next demand for this node can evaluate it afresh.
    pub fn invalidate<T: Value>(&mut self, node: Node<T>) {
        let id = match self.base.graph().node_id(node) {
            Ok(id) => id.clone(),
            Err(error) => return self.reject(error),
        };
        self.changes
            .invalidations
            .entry(id)
            .or_insert_with(|| Box::new(move |base, tx| tx.invalidate(tx.refresh(base, node)?)));
    }

    pub fn configure(
        &mut self,
        configure: impl FnOnce(&mut M::Config) -> Result<()> + Send + 'static,
        initialize: impl FnOnce(&mut Transaction<M>) -> Result<()> + Send + 'static,
    ) where
        M::Config: Clone + Send + Sync + 'static,
    {
        self.configure_candidate(configure, move |tx, ()| initialize(tx));
    }

    fn configure_candidate<T>(
        &mut self,
        configure: impl FnOnce(&mut M::Config) -> Result<T> + Send + 'static,
        initialize: impl FnOnce(&mut Transaction<M>, T) -> Result<()> + Send + 'static,
    ) where
        M::Config: Clone + Send + Sync + 'static,
    {
        if self.structure.is_some() {
            self.reject(Error::Conflict(
                "Submit one structural action at a time.".into(),
            ));
            return;
        }
        self.structure = Some(Box::new(move |engine, base, changes| {
            let expected = Cell::new(None);
            engine.reconfigure(
                base,
                |config| {
                    expected.set(Some(configure(config)?));
                    Ok(())
                },
                |tx| {
                    initialize(tx, expected.take().expect("configured candidate"))?;
                    changes.apply(base, tx)
                },
            )
        }));
    }

    /// Stage a configuration change that uses ordinary construction defaults
    /// for new parameters and preserves compatible committed values.
    pub fn edit_config(&mut self, edit: impl FnOnce(&mut M::Config) -> Result<()> + Send + 'static)
    where
        M::Config: Clone + Send + Sync + 'static,
    {
        self.configure(edit, |_| Ok(()));
    }

    /// Stage a configuration-only edit with a check against the compiled
    /// candidate. The edit can return information expected by the check.
    pub fn edit_config_checked<T>(
        &mut self,
        edit: impl FnOnce(&mut M::Config) -> Result<T> + Send + 'static,
        check: impl FnOnce(&Transaction<M>, T) -> Result<()> + Send + 'static,
    ) where
        M::Config: Clone + Send + Sync + 'static,
    {
        self.configure_candidate(edit, move |tx, expected| check(tx, expected));
    }

    pub fn new_model(
        &mut self,
        prepare: impl FnOnce(&Engine) -> Result<Scenario<M>> + Send + 'static,
    ) {
        self.file(File::Replace(
            Box::new(prepare),
            "Created a new model.".into(),
        ));
    }

    pub fn open(&mut self, path: impl Into<PathBuf>)
    where
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        self.open_file(path.into(), |engine, path| restore::<M>(engine, path));
    }

    /// Open with an application-supplied artifact policy, such as an explicit
    /// upgrade. Publication uses the usual exclusive replacement command.
    pub fn open_with(
        &mut self,
        path: impl Into<PathBuf>,
        restore: impl FnOnce(&Engine, &ScenarioArtifact) -> Result<Scenario<M>> + Send + 'static,
    ) {
        self.open_file(path.into(), |engine, path| {
            let artifact = read_json(path)?;
            restore(engine, &artifact)
        });
    }

    fn open_file(
        &mut self,
        path: PathBuf,
        restore: impl FnOnce(&Engine, &std::path::Path) -> Result<Scenario<M>> + Send + 'static,
    ) {
        let message = format!("Opened {}", path.display());
        self.file(File::Replace(
            Box::new(move |engine| restore(engine, &path)),
            message,
        ));
    }

    pub fn save(&mut self, path: impl Into<PathBuf>)
    where
        M::Config: Serialize,
    {
        let path = path.into();
        self.file(File::Save(Box::new(move |session, view| {
            session.save(view, &path)?;
            Ok(format!("Saved {}", path.display()))
        })));
    }

    /// Save the model with the published results which are ready. See
    /// [`Session::save_with_results`].
    pub fn save_with_results(&mut self, path: impl Into<PathBuf>)
    where
        M::Config: Serialize,
    {
        let path = path.into();
        self.file(File::Save(Box::new(move |session, view| {
            let count = session.save_with_results(view, &path)?;
            let plural = if count == 1 { "" } else { "s" };
            Ok(format!(
                "Saved {} with {count} result{plural}",
                path.display()
            ))
        })));
    }

    fn file(&mut self, action: File<M>) {
        if self.file.is_some() {
            self.reject(Error::Conflict("Submit one file action at a time.".into()));
        } else {
            self.file = Some(action);
        }
    }
}

pub struct CommandOutcome<M: ModelDefinition> {
    pub view: Arc<View<M>>,
    pub file: Option<Result<String>>,
}

impl<M: ModelDefinition> Session<M> {
    /// Atomically commit compatible intents. Save uses the accepted view even
    /// if a later command changes the active scenario during file I/O.
    pub fn commit(&self, commands: Commands<M>) -> Result<CommandOutcome<M>> {
        let Commands {
            token,
            changes,
            structure,
            file,
            error,
            ..
        } = commands;
        if let Some(error) = error {
            return Err(error);
        }
        if let Some(File::Replace(prepare, message)) = file {
            if changes.any() || structure.is_some() {
                return Err(Error::Conflict(
                    "New and Open require a frame without model edits.".into(),
                ));
            }
            return Ok(CommandOutcome {
                view: self.change(token, true, |engine, _| prepare(engine))?,
                file: Some(Ok(message)),
            });
        }
        let view = if let Some(configure) = structure {
            self.change(token, false, |engine, base| {
                configure(engine, base, changes)
            })?
        } else if changes.any() {
            self.change(token, false, |engine, base| {
                engine.edit(base, |tx| changes.apply(base, tx))
            })?
        } else {
            let view = self.view();
            check_token(view.token(), token)?;
            view
        };
        let file = match file {
            Some(File::Save(save)) => Some(save(self, &view)),
            _ => None,
        };
        Ok(CommandOutcome { view, file })
    }
}
