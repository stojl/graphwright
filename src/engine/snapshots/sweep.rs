use super::{Engine, ModelDefinition, Scenario, Targets, Transaction};
use crate::{Execution, Result, state};
use std::{num::NonZeroUsize, sync::Mutex, thread};

/// One successful case, with the scenario captured by the execution.
pub struct SweepEvaluation<M: ModelDefinition> {
    pub scenario: Scenario<M>,
    pub execution: Execution,
}

/// One case in param order. Edit or request failures are local to the case.
pub struct SweepCase<K, M: ModelDefinition> {
    pub key: K,
    pub evaluation: Result<SweepEvaluation<M>>,
}

impl Engine {
    /// Evaluate independent value-only branches using a bounded number of
    /// workers. The resulting cases preserve the caller's order. Each execution
    /// uses the usual target retention and shares the engine cache.
    pub fn sweep<M, K, C>(
        &self,
        base: &Scenario<M>,
        cases: Vec<(K, C)>,
        workers: NonZeroUsize,
        change: impl Fn(&mut Transaction<M>, C) -> Result<()> + Sync,
        targets: impl Fn(&M) -> Targets + Sync,
    ) -> Result<Vec<SweepCase<K, M>>>
    where
        M: ModelDefinition + Send + Sync,
        M::Config: Send + Sync,
        K: Send,
        C: Send,
    {
        let engine = &self.clone().with_workers(NonZeroUsize::MIN);
        let worker_count = workers.get().min(cases.len());
        let queue = Mutex::new(cases.into_iter().enumerate());
        thread::scope(|scope| {
            let change = &change;
            let targets = &targets;
            let mut workers = Vec::with_capacity(worker_count);
            let mut failure = None;
            for _ in 0..worker_count {
                let queue = &queue;
                let worker = thread::Builder::new().spawn_scoped(scope, move || {
                    let mut completed = Vec::new();
                    loop {
                        let task = queue
                            .lock()
                            .map_err(|_| state("sweep queue lock poisoned"))?
                            .next();
                        let Some((index, (key, case))) = task else {
                            return Ok(completed);
                        };
                        let evaluation =
                            engine
                                .edit(base, |tx| change(tx, case))
                                .and_then(|scenario| {
                                    let execution =
                                        engine.evaluate(&scenario, targets(scenario.model()))?;
                                    Ok(SweepEvaluation {
                                        scenario,
                                        execution,
                                    })
                                });
                        completed.push((index, SweepCase { key, evaluation }));
                    }
                });
                match worker {
                    Ok(worker) => workers.push(worker),
                    Err(error) => {
                        failure = Some(error.into());
                        break;
                    }
                }
            }
            let mut completed = Vec::new();
            for worker in workers {
                match worker.join() {
                    Ok(Ok(cases)) => completed.extend(cases),
                    Ok(Err(error)) => failure = Some(error),
                    Err(_) => failure = Some(state("scenario sweep worker panicked")),
                }
            }
            if let Some(error) = failure {
                return Err(error);
            }
            completed.sort_unstable_by_key(|(index, _)| *index);
            Ok(completed.into_iter().map(|(_, case)| case).collect())
        })
    }
}
