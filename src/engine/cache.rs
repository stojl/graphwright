//! Reuse keys and the bounded store of successful results.

use super::{InvalidationGeneration, ModelLineageId, Provenance};
use crate::{
    Graph, NodeId,
    graph::{Diagnostic, OperationSignature},
    value::Erased,
};
use std::{
    collections::{HashMap, VecDeque},
    hash::{BuildHasherDefault, Hash, Hasher},
    sync::Arc,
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
    pub(super) diagnostics: Vec<Diagnostic>,
}

#[derive(Clone)]
pub(super) struct Cached {
    pub(super) value: Erased,
    pub(super) origin: Arc<Origin>,
}

pub(super) type Keyed<V> = HashMap<Arc<CacheKey>, V, BuildHasherDefault<StoredHash>>;
pub(super) type Cache = Keyed<Cached>;

/// The results of one model lineage.
#[derive(Clone, Default)]
pub(super) struct Partition {
    entries: Cache,
}

impl Partition {
    pub(super) fn get(&self, key: &CacheKey) -> Option<(&Arc<CacheKey>, &Cached)> {
        self.entries.get_key_value(key)
    }
}

pub(super) struct RuntimeCache {
    partitions: HashMap<ModelLineageId, Arc<Partition>>,
    insertion_order: VecDeque<(ModelLineageId, Arc<CacheKey>)>,
    capacity: usize,
}

impl RuntimeCache {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            partitions: HashMap::new(),
            insertion_order: VecDeque::new(),
            capacity,
        }
    }

    pub(super) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(super) fn len(&self) -> usize {
        self.insertion_order.len()
    }

    pub(super) fn partition(&self, lineage: ModelLineageId) -> Option<&Arc<Partition>> {
        self.partitions.get(&lineage)
    }

    /// Store results, keeping any that are already present. Returns the values
    /// this released, so that the caller can drop them outside its lock.
    pub(super) fn insert(
        &mut self,
        lineage: ModelLineageId,
        computed: impl IntoIterator<Item = (Arc<CacheKey>, Cached)>,
    ) -> Vec<Cached> {
        let mut discarded = Vec::new();
        let partition = Arc::make_mut(self.partitions.entry(lineage).or_default());
        for (key, value) in computed {
            if partition.entries.contains_key(&key) {
                discarded.push(value);
            } else {
                partition.entries.insert(key.clone(), value);
                self.insertion_order.push_back((lineage, key));
            }
        }
        while self.insertion_order.len() > self.capacity {
            let (lineage, key) = self
                .insertion_order
                .pop_front()
                .expect("cache exceeds capacity");
            let partition = Arc::make_mut(
                self.partitions
                    .get_mut(&lineage)
                    .expect("cache partition exists"),
            );
            discarded.extend(partition.entries.remove(&key));
            if partition.entries.is_empty() {
                self.partitions.remove(&lineage);
            }
        }
        discarded
    }
}
