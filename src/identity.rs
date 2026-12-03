use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};
use uuid::Uuid;

struct RuntimeIds {
    epoch: u64,
    next: AtomicU64,
}

/// Issue a unique occurrence within this process. The epoch distinguishes
/// evidence from different processes. Restoring evidence allocates fresh IDs.
pub(crate) fn occurrence() -> Uuid {
    static IDS: OnceLock<RuntimeIds> = OnceLock::new();
    let ids = IDS.get_or_init(|| RuntimeIds {
        epoch: Uuid::new_v4().as_u64_pair().0,
        next: AtomicU64::new(1),
    });
    let serial = ids
        .next
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .expect("runtime identity space exhausted");
    Uuid::from_u64_pair(ids.epoch, serial)
}
