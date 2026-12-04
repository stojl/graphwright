use super::{
    ParamState, Snapshot,
    execution::{Cache, Cached},
};
use crate::{Graph, Result, state, value::Erased};
use std::{
    collections::HashMap,
    io::{self, Write},
    sync::{Arc, Mutex, Weak},
};

/// A point-in-time payload estimate for one group of owners.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryUsage {
    /// References from value slots, cache entries, and typed error slots.
    pub payload_references: usize,
    /// Distinct outer allocations among those references.
    pub unique_payloads: usize,
    /// Inline sizes plus registered heap estimates, once per outer allocation.
    pub estimated_payload_bytes: usize,
    /// Compact JSON byte length of inline archived values and error details.
    pub encoded_payload_bytes: usize,
}

/// Engine-owned cache and active request measurements. A payload shared by the
/// two categories is counted in each. Retained executions report independently.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EngineMemoryUsage {
    pub cache_entries: usize,
    pub active_requests: usize,
    pub cache: MemoryUsage,
    pub active: MemoryUsage,
}

#[derive(Default)]
pub(super) struct Payloads {
    sizes: HashMap<usize, usize>,
    references: usize,
}

impl Payloads {
    pub fn add(&mut self, value: &Erased, bytes: usize) {
        let address = Arc::as_ptr(value).cast::<()>() as usize;
        self.references += 1;
        let estimate = self.sizes.entry(address).or_default();
        *estimate = (*estimate).max(bytes);
    }

    pub fn add_value(&mut self, graph: &Graph, value: &Erased) {
        self.add(value, graph.estimated_value_bytes(value));
    }

    pub fn add_graph_sources(&mut self, graph: &Graph) {
        for id in graph.order() {
            let node = graph.compiled(id);
            if let Some(value) = node
                .default
                .as_ref()
                .or(node.constant.as_ref().map(|(value, _)| value))
            {
                self.add_value(graph, value);
            }
        }
    }

    pub fn add_cached<'a>(&mut self, entries: impl Iterator<Item = &'a Cached>) {
        for cached in entries {
            self.add(&cached.value, cached.estimated_bytes);
        }
    }

    pub fn usage(&self) -> MemoryUsage {
        MemoryUsage {
            payload_references: self.references,
            unique_payloads: self.sizes.len(),
            estimated_payload_bytes: self.sizes.values().copied().fold(0, usize::saturating_add),
            encoded_payload_bytes: 0,
        }
    }
}

/// Holds the inputs of a pending or running request. Only the request owns
/// these references. Sampling temporarily borrows them via a weak registration.
pub(super) struct ActiveRequest {
    pub graph: Graph,
    pub params: ParamState,
    pub cache: Option<Arc<Cache>>,
    produced: Mutex<Payloads>,
}

impl ActiveRequest {
    pub fn new(graph: Graph, params: ParamState, cache: Option<Arc<Cache>>) -> Self {
        Self {
            graph,
            params,
            cache,
            produced: Mutex::default(),
        }
    }

    pub fn record(&self, value: &Erased, bytes: usize) {
        self.produced
            .lock()
            .expect("request memory lock poisoned")
            .add(value, bytes);
    }

    fn measure(&self, payloads: &mut Payloads) {
        payloads.add_graph_sources(&self.graph);
        for param in self.params.values().values() {
            payloads.add_value(&self.graph, &param.value);
        }
        if let Some(cache) = &self.cache {
            payloads.add_cached(cache.values());
        }
        let produced = self.produced.lock().expect("request memory lock poisoned");
        payloads.references += produced.references;
        for (address, bytes) in &produced.sizes {
            let estimate = payloads.sizes.entry(*address).or_default();
            *estimate = (*estimate).max(*bytes);
        }
    }
}

#[derive(Default)]
pub(super) struct ActiveRequests(Mutex<Vec<Weak<ActiveRequest>>>);

impl ActiveRequests {
    pub fn track(&self, request: &Arc<ActiveRequest>) -> Result<()> {
        let mut active = self
            .0
            .lock()
            .map_err(|_| state("active request lock poisoned"))?;
        active.retain(|request| request.strong_count() != 0);
        active.push(Arc::downgrade(request));
        Ok(())
    }

    pub fn measure(&self) -> Result<(usize, MemoryUsage)> {
        let active: Vec<_> = self
            .0
            .lock()
            .map_err(|_| state("active request lock poisoned"))?
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        let mut payloads = Payloads::default();
        for request in &active {
            request.measure(&mut payloads);
        }
        Ok((active.len(), payloads.usage()))
    }
}

pub(super) fn encoded_payload_bytes(snapshot: &Snapshot) -> usize {
    #[derive(Default)]
    struct ByteCounter(usize);

    impl Write for ByteCounter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut counter = ByteCounter::default();
    for record in snapshot.records.values() {
        for payload in [&record.value, &record.error_details].into_iter().flatten() {
            serde_json::to_writer(&mut counter, payload).expect("JSON values can be counted");
        }
    }
    counter.0
}
