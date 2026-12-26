//! Reuse keys and the bounded store of successful results.

use super::{InvalidationGeneration, ModelLineageId, Provenance};
use crate::{
    Graph, NodeId,
    graph::{Diagnostic, OperationSignature},
    value::Erased,
};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    hash::{BuildHasherDefault, Hash, Hasher},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use uuid::Uuid;

/// Everything that determines whether an earlier result is still valid. The
/// signature names the argument nodes, so their versions suffice here.
#[derive(PartialEq, Eq)]
pub(super) struct CacheKey {
    hash: u64,
    dependencies: Box<[Uuid]>,
    generation: InvalidationGeneration,
    branch: Option<u32>,
    resource_context: Option<Uuid>,
    node: NodeId,
    context: Arc<str>,
    operation: Arc<OperationSignature>,
}

impl CacheKey {
    pub(super) fn new(
        graph: &Graph,
        index: u32,
        context: &Arc<str>,
        generation: InvalidationGeneration,
        branch: Option<u32>,
        dependencies: Box<[Uuid]>,
    ) -> Self {
        let node = graph.node_at(index);
        let mix = |hash: u64, word: u64| {
            (hash.rotate_left(23) ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        };
        let hash = dependencies
            .iter()
            .chain([&generation.0])
            .map(Uuid::as_u64_pair)
            .fold(node.id_hash, |hash, (high, low)| mix(mix(hash, high), low));
        Self {
            hash: hash ^ (hash >> 32),
            dependencies,
            generation,
            branch,
            resource_context: graph.description().resource_context,
            node: graph.id_at(index).clone(),
            context: context.clone(),
            operation: node
                .signature
                .as_ref()
                .expect("computed node has an operation signature")
                .clone(),
        }
    }
}

impl Hash for CacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash);
    }
}

/// Passes through the hash stored in a [CacheKey].
#[derive(Default)]
pub(super) struct StoredHash(u64);

impl Hasher for StoredHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("cache keys hash as one word");
    }
    fn write_u64(&mut self, hash: u64) {
        self.0 = hash;
    }
}

/// How a computed value came about.
pub(super) struct Origin {
    pub(super) provenance: Provenance,
    /// The execution that first produced this version, if a cutoff kept it.
    pub(super) unchanged_from: Option<Uuid>,
    pub(super) diagnostics: Vec<Diagnostic>,
    pub(super) last_used: LastUsed,
}

/// The time of the latest evaluation that used a result. Every copy of a
/// cached result shares it, so a hit is recorded without locking the cache.
pub(super) struct LastUsed(AtomicU64);

impl LastUsed {
    pub(super) fn at(now: u64) -> Self {
        Self(AtomicU64::new(now))
    }

    pub(super) fn touch(&self, now: u64) {
        self.0.fetch_max(now, Ordering::Relaxed);
    }

    fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// Advance the logical clock that orders uses of cached results.
pub(super) fn tick() -> u64 {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.fetch_add(1, Ordering::Relaxed) + 1
}

#[derive(Clone)]
pub(super) struct Cached {
    pub(super) value: Erased,
    pub(super) origin: Arc<Origin>,
    /// Later results of this node are compared with this one.
    pub(super) cutoff: bool,
}

impl Cached {
    fn version(&self) -> Uuid {
        self.origin.provenance.value_revision
    }
}

pub(super) type Keyed<V> = HashMap<Arc<CacheKey>, V, BuildHasherDefault<StoredHash>>;
pub(super) type Cache = Keyed<Cached>;

/// Distinct earlier versions a cutoff compares a new result with.
const CUTOFF_VERSIONS: usize = 8;

/// The results of one model lineage.
#[derive(Clone, Default)]
pub(super) struct Partition {
    entries: Cache,
    /// Recent versions of nodes with a cutoff, oldest first.
    versions: HashMap<NodeId, VecDeque<Arc<CacheKey>>>,
}

impl Partition {
    pub(super) fn get(&self, key: &CacheKey) -> Option<(&Arc<CacheKey>, &Cached)> {
        self.entries.get_key_value(key)
    }

    /// Earlier results of the key's node whose version a new, equal result
    /// could keep, newest first.
    pub(super) fn earlier(&self, key: &CacheKey) -> Vec<Cached> {
        self.versions
            .get(&key.node)
            .into_iter()
            .flatten()
            .rev()
            .filter(|old| {
                old.resource_context == key.resource_context
                    && old.operation.output_type == key.operation.output_type
                    && old.operation.output_schema == key.operation.output_schema
            })
            .map(|old| self.entries[old].clone())
            .collect()
    }

    fn insert(&mut self, key: &Arc<CacheKey>, value: Cached) {
        if value.cutoff {
            let versions = self.versions.entry(key.node.clone()).or_default();
            versions.retain(|old| self.entries[old].version() != value.version());
            if versions.len() == CUTOFF_VERSIONS {
                versions.pop_front();
            }
            versions.push_back(key.clone());
        }
        self.entries.insert(key.clone(), value);
    }

    fn remove(&mut self, key: &CacheKey) -> Option<Cached> {
        let removed = self.entries.remove(key)?;
        if removed.cutoff
            && let Some(versions) = self.versions.get_mut(&key.node)
        {
            versions.retain(|old| **old != *key);
            if versions.is_empty() {
                self.versions.remove(&key.node);
            }
        }
        Some(removed)
    }
}

pub(super) struct RuntimeCache {
    partitions: HashMap<ModelLineageId, Arc<Partition>>,
    /// Every entry by the last use known when it was queued, then by age. A
    /// later use is noticed when the entry comes up for eviction.
    queue: BTreeMap<(u64, u64), (ModelLineageId, Arc<CacheKey>)>,
    queued: u64,
    capacity: usize,
}

impl RuntimeCache {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            partitions: HashMap::new(),
            queue: BTreeMap::new(),
            queued: 0,
            capacity,
        }
    }

    pub(super) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(super) fn len(&self) -> usize {
        self.queue.len()
    }

    pub(super) fn partition(&self, lineage: ModelLineageId) -> Option<&Arc<Partition>> {
        self.partitions.get(&lineage)
    }

    fn enqueue(&mut self, used: u64, entry: (ModelLineageId, Arc<CacheKey>)) {
        self.queue.insert((used, self.queued), entry);
        self.queued += 1;
    }

    /// Store the results of an evaluation that started at `now`, keeping any
    /// that are already present, and evict the least recently used entries
    /// beyond the capacity. Whatever that evaluation used stays, even if it
    /// exceeds the capacity by itself. Returns the values this released, so
    /// that the caller can drop them outside its lock.
    pub(super) fn insert(
        &mut self,
        lineage: ModelLineageId,
        computed: impl IntoIterator<Item = (Arc<CacheKey>, Cached)>,
        now: u64,
    ) -> Vec<Cached> {
        if self.capacity == 0 {
            return computed.into_iter().map(|(_, value)| value).collect();
        }
        let mut discarded = Vec::new();
        for (key, value) in computed {
            let partition = Arc::make_mut(self.partitions.entry(lineage).or_default());
            if let Some(present) = partition.entries.get(&key) {
                present.origin.last_used.touch(now);
                discarded.push(value);
            } else {
                value.origin.last_used.touch(now);
                partition.insert(&key, value);
                self.enqueue(now, (lineage, key));
            }
        }
        while self.queue.len() > self.capacity {
            let oldest = self.queue.first_entry().expect("cache exceeds capacity");
            let queued = oldest.key().0;
            if queued >= now {
                break;
            }
            let (lineage, key) = oldest.remove();
            let partition = self
                .partitions
                .get_mut(&lineage)
                .expect("cache partition exists");
            let used = partition.entries[&key].origin.last_used.get();
            if used > queued {
                self.enqueue(used, (lineage, key));
                continue;
            }
            let partition = Arc::make_mut(partition);
            discarded.extend(partition.remove(&key));
            if partition.entries.is_empty() {
                self.partitions.remove(&lineage);
            }
        }
        discarded
    }
}
