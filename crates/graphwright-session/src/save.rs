//! Saving a model, optionally together with its published results.

use crate::{Session, Shared, View};
use graphwright::{
    Error, ModelDefinition, Result, Scenario,
    engine::{EvaluationPool, EvaluationScope, ReuseVerifier, ScopedEvaluation},
    persistence::{SavedResultState, SavedResults, ScenarioArtifact, read_json, write_json_atomic},
};
use serde::Serialize;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    thread,
};

impl<M: ModelDefinition> Session<M> {
    /// Save the captured scenario, even if a newer view has since been published.
    pub fn save(&self, view: &View<M>, path: impl AsRef<Path>) -> Result<()>
    where
        M::Config: Serialize,
    {
        let artifact = self.shared.engine.save(view.scenario())?;
        self.shared.write(&artifact, path.as_ref())
    }

    /// The outcome of the earliest [`save_with_results`](Self::save_with_results)
    /// which has finished since the last call.
    pub fn take_finished_save(&self) -> Option<Result<String>> {
        self.shared.state().finished_saves.pop_front()
    }
}

impl<M: ModelDefinition + Send + Sync + 'static> Session<M>
where
    M::Config: Serialize + Send + Sync + 'static,
{
    /// Save the captured scenario, then add everything its modules publish.
    ///
    /// The model is saved when this returns. Results it does not have yet are
    /// calculated in the background, unaffected by later edits, and added to
    /// the file when all are done. A result which fails is saved as its reason.
    /// The file is left alone if another model has been saved to it by then.
    /// The session notifies when [`take_finished_save`](Self::take_finished_save)
    /// has the outcome.
    pub fn save_with_results(&self, view: &View<M>, path: impl Into<PathBuf>) -> Result<()> {
        let path = path.into();
        self.save(view, &path)?;
        let scenario = view.scenario().clone();
        let retained = {
            // Start from the results which the view already has.
            let mut verifier = ReuseVerifier::new(&scenario);
            view.history(&scenario, &mut verifier);
            verifier.finish()
        };
        let pool = {
            let state = self.shared.state();
            let same_model = state.view.token.generation == view.token.generation;
            same_model.then(|| state.scope.pool().clone())
        };
        // A scope of its own, since an edit supersedes the session's.
        let pool = pool.unwrap_or_else(|| EvaluationPool::new(16_384));
        let scope = pool.scope(&scenario, retained)?;
        let shared = self.shared.clone();
        let save = move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                shared.add_results(&scenario, &scope, &path)
            }));
            let panicked = || Err(Error::Query("A computation panicked.".into()));
            let outcome = outcome.unwrap_or_else(|_| panicked()).map_err(|error| {
                let path = path.display();
                Error::Query(format!("Saved {path}, but without results: {error}"))
            });
            let mut state = shared.state();
            if !state.closed {
                state.finished_saves.push_back(outcome);
                drop(state);
                (shared.notify)();
            }
        };
        let name = "graphwright-save".to_owned();
        thread::Builder::new().name(name).spawn(save)?;
        Ok(())
    }
}

impl<M: ModelDefinition> Shared<M> {
    fn write(&self, artifact: &ScenarioArtifact, path: &Path) -> Result<()> {
        let _files = self.files.lock().expect("session file lock poisoned");
        write_json_atomic(artifact, path)
    }

    fn add_results(
        &self,
        scenario: &Scenario<M>,
        scope: &EvaluationScope,
        path: &Path,
    ) -> Result<String>
    where
        M::Config: Serialize,
    {
        let results = self.published_results(scenario, scope)?;
        let count = results.0.len();
        let unavailable =
            |state: &SavedResultState| matches!(state, SavedResultState::Unavailable(_));
        let states = results.0.values().map(|result| &result.state);
        let failed = states.filter(|state| unavailable(state)).count();
        let mut artifact = self.engine.save(scenario)?;
        let revision = artifact.revision()?;
        artifact.results = Some(results);

        // Hold the lock from the check to the write, so that no save of this
        // session comes between them.
        let _files = self.files.lock().expect("session file lock poisoned");
        let current = read_json::<ScenarioArtifact>(path).and_then(|saved| saved.revision());
        if current.ok() != Some(revision) {
            return Err(Error::Conflict("the file has changed since.".into()));
        }
        write_json_atomic(&artifact, path)?;
        let plural = if count == 1 { "" } else { "s" };
        let mut message = format!("Saved {} with {count} result{plural}", path.display());
        if failed > 0 {
            message += &format!(", {failed} of them without a value");
        }
        Ok(message)
    }

    fn published_results(
        &self,
        scenario: &Scenario<M>,
        scope: &EvaluationScope,
    ) -> Result<SavedResults> {
        let progressed = || {
            // As for the workers, wake waiters once they can see the change.
            let _state = self.state();
            self.wake.notify_all();
        };
        loop {
            let targets = scenario.all_published();
            let run = self.engine.evaluate_in_scope(
                scenario,
                targets,
                scope,
                None,
                |_| {},
                progressed,
            )?;
            match run {
                ScopedEvaluation::Complete(run) => return Ok(SavedResults::of(run.archive())),
                ScopedEvaluation::Pending(pending) => {
                    // A worker is calculating something this needs.
                    let mut state = self.state();
                    while !pending.is_ready() {
                        if state.closed {
                            return Err(Error::Query("the session was closed.".into()));
                        }
                        state = self
                            .wake
                            .wait(state)
                            .expect("interactive session lock poisoned");
                    }
                }
                ScopedEvaluation::Superseded => {
                    return Err(Error::Query("the calculation was stopped.".into()));
                }
            }
        }
    }
}
