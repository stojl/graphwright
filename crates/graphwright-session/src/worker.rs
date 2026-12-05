use crate::{
    ModelDefinition, Session, Shared, State, ViewToken,
    demand::{Phase, Target},
};
use graphwright::{
    NodeId, Result, Scenario,
    engine::{EvaluationScope, PendingEvaluation, ScopedEvaluation},
};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
    thread,
};

pub(crate) struct Job {
    pub(crate) id: NodeId,
    pub(crate) target: Target,
    pub(crate) attempt: u64,
    pub(crate) retry_after: Option<u64>,
    pub(crate) waiting: Option<PendingEvaluation>,
}

enum Delivery {
    Complete(Phase),
    Park(PendingEvaluation),
    Superseded,
}

/// Counts of active target requests and queued or parked observations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedulerStats {
    pub workers: usize,
    pub capacity: usize,
    pub active: usize,
    pub queued: usize,
    pub peak_active: usize,
    pub peak_queued: usize,
}

impl<M: ModelDefinition> Session<M> {
    pub fn scheduler_stats(&self) -> SchedulerStats {
        let state = self.shared.state();
        SchedulerStats {
            workers: self.shared.workers,
            capacity: self.shared.capacity,
            active: state.active,
            queued: state.pending.len(),
            peak_active: state.peak_active,
            peak_queued: state.peak_queued,
        }
    }
}

impl<M: ModelDefinition + Send + Sync + 'static> Shared<M>
where
    M::Config: Send + Sync + 'static,
{
    pub(super) fn spawn_workers(self: &Arc<Self>) -> Result<()> {
        for index in 0..self.workers {
            let worker = self.clone();
            thread::Builder::new()
                .name(format!("graphwright-evaluation-{index}"))
                .spawn(move || worker.run())?;
        }
        Ok(())
    }
}

impl<M: ModelDefinition> Shared<M> {
    fn run(&self) {
        while let Some((token, scenario, scope, job)) = self.take_job() {
            let delivery = self.evaluate(token, &scenario, &scope, &job);
            self.deliver(token, job, delivery);
        }
    }

    fn take_job(&self) -> Option<(ViewToken, Scenario<M>, EvaluationScope, Job)> {
        let mut state = self.state();
        while !state.closed {
            if let Some(position) = state
                .pending
                .iter()
                .position(|job| job.waiting.as_ref().is_none_or(PendingEvaluation::is_ready))
            {
                let job = state.pending.remove(position).expect("queued target");
                state.active += 1;
                state.active_current += 1;
                state.peak_active = state.peak_active.max(state.active);
                return Some((
                    state.view.token,
                    state.view.scenario.clone(),
                    state.scope.clone(),
                    job,
                ));
            }
            state = self
                .wake
                .wait(state)
                .expect("interactive session lock poisoned");
        }
        None
    }

    fn evaluate(
        &self,
        token: ViewToken,
        scenario: &Scenario<M>,
        scope: &EvaluationScope,
        job: &Job,
    ) -> Delivery {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let targets = (job.target.bind)(scenario.graph(), &job.id)?;
            self.engine.evaluate_in_scope(
                scenario,
                targets,
                scope,
                job.retry_after,
                |id| {
                    if id == &job.id {
                        self.started(token, job);
                    }
                },
                || {
                    // The readiness condition is read under this mutex. Wake
                    // its waiters after the dependency transition is visible.
                    let _state = self.state();
                    self.wake.notify_all();
                },
            )
        }));
        let phase = match result {
            Ok(Ok(ScopedEvaluation::Pending(pending))) => return Delivery::Park(pending),
            Ok(Ok(ScopedEvaluation::Superseded)) => return Delivery::Superseded,
            Ok(Ok(ScopedEvaluation::Complete(execution))) if execution.is_for(scenario) => {
                match (job.target.outcome)(&execution, &job.id) {
                    Ok(outcome) => Phase::Finished(outcome, Arc::new(execution)),
                    Err(error) => Phase::Error(Arc::from(error.to_string())),
                }
            }
            Ok(Ok(_)) => Phase::Error(Arc::from("Execution belongs to another scenario or graph.")),
            Ok(Err(error)) => Phase::Error(Arc::from(error.to_string())),
            Err(_) => Phase::Error(Arc::from("A computation panicked.")),
        };
        Delivery::Complete(phase)
    }

    fn started(&self, token: ViewToken, job: &Job) {
        let mut state = self.state();
        if !matches_attempt(&state, token, job)
            || matches!(state.view.results[&job.id].phase, Phase::Running)
        {
            return;
        }
        Arc::make_mut(&mut state.view)
            .results
            .get_mut(&job.id)
            .expect("started target")
            .phase = Phase::Running;
        drop(state);
        (self.notify)();
    }

    fn deliver(&self, token: ViewToken, mut job: Job, delivery: Delivery) {
        let mut state = self.state();
        state.active -= 1;
        if !matches_attempt(&state, token, &job) {
            return;
        }
        state.active_current -= 1;
        let mut previous = None;
        let changed = match delivery {
            Delivery::Complete(phase) => {
                let entry = Arc::make_mut(&mut state.view)
                    .results
                    .get_mut(&job.id)
                    .expect("completed target");
                if phase.ready() {
                    previous = entry.outdated.take();
                }
                entry.phase = phase;
                true
            }
            Delivery::Park(waiting) => {
                let changed = matches!(state.view.results[&job.id].phase, Phase::Running);
                if changed {
                    Arc::make_mut(&mut state.view)
                        .results
                        .get_mut(&job.id)
                        .expect("parked target")
                        .phase = Phase::Waiting;
                }
                job.waiting = Some(waiting);
                state.pending.push_back(job);
                state.peak_queued = state.peak_queued.max(state.pending.len());
                changed
            }
            Delivery::Superseded => false,
        };
        drop(state);
        drop(previous);
        if changed {
            (self.notify)();
        }
    }
}

fn matches_attempt<M: ModelDefinition>(state: &State<M>, token: ViewToken, job: &Job) -> bool {
    !state.closed
        && state.view.token == token
        && state
            .view
            .results
            .get(&job.id)
            .is_some_and(|entry| entry.attempt == Some(job.attempt))
}
