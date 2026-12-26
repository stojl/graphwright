use super::{
    Execution, ModelDefinition, ModelLineageId, RetainedCache, Scenario,
    cache::{Cache, CacheKey, Cached, Keyed, RuntimeCache, tick},
    reuse::Pinned,
};
use crate::{NodeId, Result, graph::OperationFailure};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

/// Successful work and in-flight operations shared by one interactive model
/// lifetime. Use a fresh pool when replacing the model.
#[derive(Clone)]
pub struct EvaluationPool(Arc<Pool>);

struct Pool {
    state: Mutex<PoolState>,
    completion: AtomicU64,
}

struct PoolState {
    cache: RuntimeCache,
    flights: HashMap<FlightKey, Flight>,
}

type FlightKey = (ModelLineageId, Arc<CacheKey>);

struct Flight {
    pending: PendingEvaluation,
    waiters: Vec<Weak<Mutex<Outcomes>>>,
}

#[derive(Default)]
struct Outcomes {
    successes: Cache,
    failures: Keyed<(u64, OperationFailure)>,
}

impl EvaluationPool {
    pub fn new(cache_capacity: usize) -> Self {
        Self(Arc::new(Pool {
            state: Mutex::new(PoolState {
                cache: RuntimeCache::new(cache_capacity),
                flights: HashMap::new(),
            }),
            completion: AtomicU64::new(0),
        }))
    }

    pub fn scope<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
        retained: RetainedCache,
    ) -> Result<EvaluationScope> {
        retained.for_scenario(scenario)?;
        Ok(EvaluationScope {
            pool: self.clone(),
            retained,
            outcomes: Arc::default(),
            superseded: Arc::default(),
        })
    }
}

/// A scenario's authoritative operation outcomes. Multiple target requests can
/// share this scope, even when submitted separately.
#[derive(Clone)]
pub struct EvaluationScope {
    pool: EvaluationPool,
    retained: RetainedCache,
    outcomes: Arc<Mutex<Outcomes>>,
    superseded: Arc<AtomicBool>,
}

impl EvaluationScope {
    pub fn pool(&self) -> &EvaluationPool {
        &self.pool
    }

    /// The current completion sequence. A retry ignores failures through this
    /// sequence, preserving successful realizations and newer shared outcomes.
    pub fn retry_after(&self) -> u64 {
        self.pool.0.completion.load(Ordering::Acquire)
    }

    /// Cancel interest in work that has not started. Already executing
    /// operations can finish and may populate this lifetime's reuse cache.
    pub fn supersede(&self) {
        self.superseded.store(true, Ordering::Release);
    }

    pub(super) fn is_superseded(&self) -> bool {
        self.superseded.load(Ordering::Acquire)
    }

    pub(super) fn pins<M: ModelDefinition>(&self, scenario: &Scenario<M>) -> Result<Arc<Pinned>> {
        self.retained.for_scenario(scenario)
    }
}

/// A request yielded to an operation already owned by another request. A
/// scheduler can park the request and immediately use its worker for other work.
#[derive(Clone)]
pub struct PendingEvaluation(Arc<AtomicBool>);

impl PendingEvaluation {
    pub fn is_ready(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// The immutable result of one target request or its pending shared operation.
pub enum ScopedEvaluation {
    Complete(Execution),
    Pending(PendingEvaluation),
    Superseded,
}

pub(super) enum Interrupted {
    Pending(PendingEvaluation),
    Superseded,
}

pub(super) struct ScopedRun<'a> {
    pub(super) scope: &'a EvaluationScope,
    pub(super) retry_after: Option<u64>,
    pub(super) started: &'a dyn Fn(&NodeId),
    pub(super) progressed: &'a dyn Fn(),
}

pub(super) enum WorkClaim<'a> {
    Reuse(Cached),
    Failed(OperationFailure),
    Pending(PendingEvaluation),
    Execute(Claim<'a>),
}

impl ScopedRun<'_> {
    /// Earlier results whose version a new, equal result could keep.
    pub(super) fn earlier(&self, lineage: ModelLineageId, key: &CacheKey) -> Vec<Cached> {
        let state = &self.scope.pool.0.state;
        let state = state.lock().expect("evaluation pool lock poisoned");
        let partition = state.cache.partition(lineage);
        partition
            .map(|cache| cache.earlier(key))
            .unwrap_or_default()
    }

    pub(super) fn claim(&self, lineage: ModelLineageId, key: &Arc<CacheKey>) -> WorkClaim<'_> {
        let pool = &self.scope.pool.0;
        let mut state = pool.state.lock().expect("evaluation pool lock poisoned");
        let mut outcomes = self
            .scope
            .outcomes
            .lock()
            .expect("evaluation scope lock poisoned");
        if let Some(value) = outcomes.successes.get(key) {
            return WorkClaim::Reuse(value.clone());
        }
        if let Some((completed, failure)) = outcomes.failures.get(key)
            && self.retry_after.is_none_or(|retry| *completed > retry)
        {
            return WorkClaim::Failed(failure.clone());
        }
        let partition = state.cache.partition(lineage);
        if let Some((_, value)) = partition.and_then(|cache| cache.get(key)) {
            outcomes.successes.insert(key.clone(), value.clone());
            return WorkClaim::Reuse(value.clone());
        }

        let flight_key = (lineage, key.clone());
        let interest = Arc::downgrade(&self.scope.outcomes);
        if let Some(flight) = state.flights.get_mut(&flight_key) {
            flight.waiters.retain(|waiter| waiter.strong_count() > 0);
            if !flight.waiters.iter().any(|waiter| waiter.ptr_eq(&interest)) {
                flight.waiters.push(interest);
            }
            return WorkClaim::Pending(flight.pending.clone());
        }
        state.flights.insert(
            flight_key.clone(),
            Flight {
                pending: PendingEvaluation(Arc::default()),
                waiters: vec![interest],
            },
        );
        WorkClaim::Execute(Claim {
            pool,
            key: Some(flight_key),
            origin: &self.scope.outcomes,
            progressed: self.progressed,
        })
    }
}

pub(super) struct Claim<'a> {
    pool: &'a Pool,
    key: Option<FlightKey>,
    origin: &'a Arc<Mutex<Outcomes>>,
    progressed: &'a dyn Fn(),
}

impl Claim<'_> {
    pub(super) fn publish(mut self, result: std::result::Result<Cached, OperationFailure>) {
        self.complete(Some(result));
    }

    fn complete(&mut self, result: Option<std::result::Result<Cached, OperationFailure>>) {
        let Some((lineage, key)) = self.key.take() else {
            return;
        };
        let mut state = self
            .pool
            .state
            .lock()
            .expect("evaluation pool lock poisoned");
        let flight = state
            .flights
            .remove(&(lineage, key.clone()))
            .expect("active operation");
        let waiters: Vec<_> = flight.waiters.iter().filter_map(Weak::upgrade).collect();
        let (discarded, previous_failure) = match result {
            Some(Ok(value)) => {
                for waiter in &waiters {
                    waiter
                        .lock()
                        .expect("evaluation scope lock poisoned")
                        .successes
                        .entry(key.clone())
                        .or_insert_with(|| value.clone());
                }
                // Scopes hold the results they use, so the pool only has to
                // keep the newest one.
                (state.cache.insert(lineage, [(key, value)], tick()), None)
            }
            Some(Err(failure)) => {
                let sequence = self.pool.completion.fetch_add(1, Ordering::AcqRel) + 1;
                let mut outcomes = self.origin.lock().expect("evaluation scope lock poisoned");
                (
                    Vec::new(),
                    outcomes.failures.insert(key, (sequence, failure)),
                )
            }
            None => (Vec::new(), None),
        };
        drop(state);
        drop(waiters);
        drop(discarded);
        drop(previous_failure);
        flight.pending.0.store(true, Ordering::Release);
        (self.progressed)();
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        // A panic unwinds only this request. Release parked requests even when
        // the owner could not produce a result.
        self.complete(None);
    }
}
