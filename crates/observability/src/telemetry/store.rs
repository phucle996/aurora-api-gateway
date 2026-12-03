//! Multi-Exporter Fan-Out Telemetry Store (`aurora_observability::telemetry::store`).
//!
//! ```text
//!  ┌────────────────────────────────────────────────────────────────────────────────────────┐
//!  │                    TELEMETRYSTORE MULTI-EXPORTER ARCHITECTURE                          │
//!  │                                                                                        │
//!  │  Backing Modes:                                                                        │
//!  │   |-- Heap   : per-core SpscTelemetryRing[0..N-1] (single-process / standalone)        │
//!  │   '-- Shared : SharedTelemetryArena (MAP_SHARED SWMR Seqlock Rings across fork())      │
//!  │                                                                                        │
//!  │  Worker w Emit:                                                                        │
//!  │   `has_subscribers()` --> 1 CL check (SharedSubscriberGate or local AtomicUsize)       │
//!  │   `emit()`            --> SpscTelemetryRing::push | SharedTelemetryArena::push_worker  │
//!  │                                                                                        │
//!  │  Exporter Worker Drain (lazy OnceLock<Arc<TelemetryBatchPool>> initialized on sub):   │
//!  │   `flush_lane(lane)`  --> acquire SubPool[lane] slot -> drain -> fan-out to K local    │
//!  │                           subscribers (wake on >= 32 batches or interval tick)         │
//!  └────────────────────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Mechanics
//! - **Core Isolation**: Frontline request workers push records into core-local or worker-owned
//!   rings (`_mm256_stream_si256` directly to L3/RAM) without cross-core locks.
//! - **Zero-Allocation Non-Exporter Workers**: In `Shared` mode, `TelemetryBatchPool` is
//!   lazily initialized via `OnceLock` only when `subscribe()` is called, so frontline NGINX
//!   workers without singleton exporter plugins allocate 0 batch pool memory.
//! - **Dual-Trigger Delivery**: Shadow Workers drain up to 32 batches per tick, and
//!   subscribers wake immediately when `>= 32` batches queue up (or on periodic timer).

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};

use crate::metrics::{MAX_METRIC_WORKERS, current_worker_lane};

use super::pool::{SUBPOOL_BATCHES, TelemetryBatch, TelemetryBatchPool};
use super::record::TelemetryRecord;
use super::ring::{DEFAULT_CORE_RING_CAPACITY, SpscTelemetryRing};
use super::shm::SharedTelemetryArena;

/// Queue depth threshold (batches) that wakes waiting background exporters early.
pub const DEFAULT_BATCH_TRIGGER_THRESHOLD: usize = 32;

struct SubscriberQueueState {
    queue: VecDeque<TelemetryBatch>,
    waker: Option<Waker>,
}

struct SubscriberInner {
    id: u64,
    max_batches: usize,
    trigger_batches: usize,
    state: Mutex<SubscriberQueueState>,
    pub dropped_batches: AtomicU64,
}

/// Future resolved as soon as a [`TelemetrySubscriber`] accumulates at least `threshold` batches.
pub struct BatchThresholdFuture<'a> {
    inner: &'a SubscriberInner,
    threshold: usize,
}

impl Future for BatchThresholdFuture<'_> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.inner.state.lock().unwrap();
        if state.queue.len() >= self.threshold {
            state.waker = None;
            Poll::Ready(())
        } else {
            state.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// RAII handle held by an active background log or trace exporter plugin.
///
/// Dropping a received [`TelemetryBatch`] automatically recycles its contiguous memory
/// pages back into its owning [`super::pool::SubPool`] bitmap (`1 -> 0`) without calling
/// the OS allocator (`__rust_dealloc == 0`). Dropping `TelemetrySubscriber` unregisters it.
pub struct TelemetrySubscriber {
    inner: Arc<SubscriberInner>,
    store: Arc<TelemetryStore>,
}

impl TelemetrySubscriber {
    /// Pops the next batch of [`TelemetryRecord`]s if available.
    pub fn try_recv_batch(&self) -> Option<TelemetryBatch> {
        self.inner.state.lock().unwrap().queue.pop_front()
    }

    /// Drains up to `max_batches` currently queued batches for bulk export.
    pub fn drain_batches(&self, max_batches: usize) -> Vec<TelemetryBatch> {
        let mut guard = self.inner.state.lock().unwrap();
        let take = guard.queue.len().min(max_batches);
        let mut out = Vec::with_capacity(take);
        for _ in 0..take {
            if let Some(b) = guard.queue.pop_front() {
                out.push(b);
            }
        }
        out
    }

    /// Current number of batches waiting in this subscriber's queue.
    #[inline]
    pub fn queued_batches(&self) -> usize {
        self.inner.state.lock().unwrap().queue.len()
    }

    /// Configured batch-count trigger threshold (`min(32, max_batches)`).
    #[inline]
    pub fn trigger_threshold(&self) -> usize {
        self.inner.trigger_batches
    }

    /// Returns a future that resolves once at least `trigger_threshold()` batches are queued.
    #[inline]
    pub fn wait_for_batch_threshold(&self) -> BatchThresholdFuture<'_> {
        BatchThresholdFuture {
            inner: &self.inner,
            threshold: self.inner.trigger_batches,
        }
    }

    /// Returns a future that resolves once at least `threshold` batches (clamped to queue cap) queue up.
    #[inline]
    pub fn wait_for_batches(&self, threshold: usize) -> BatchThresholdFuture<'_> {
        BatchThresholdFuture {
            inner: &self.inner,
            threshold: threshold.clamp(1, self.inner.max_batches),
        }
    }

    /// Number of queued batches evicted from the front due to subscriber backpressure.
    #[inline]
    pub fn dropped_batches(&self) -> u64 {
        self.inner.dropped_batches.load(Ordering::Relaxed)
    }
}

impl Drop for TelemetrySubscriber {
    fn drop(&mut self) {
        let mut subs = self.store.subscribers.lock().unwrap();
        let prev_len = subs.len();
        subs.retain(|s| s.id != self.inner.id);
        self.store
            .active_subscriber_count
            .store(subs.len(), Ordering::Release);
        if subs.len() < prev_len
            && let TelemetryBacking::Shared {
                arena,
                own_worker_id,
                ..
            } = &self.store.mode
        {
            arena.unregister_worker_subscriber(*own_worker_id);
        }
    }
}

enum TelemetryBacking {
    Heap {
        shards: Vec<SpscTelemetryRing>,
        shard_mask: usize,
    },
    Shared {
        arena: SharedTelemetryArena,
        own_worker_id: usize,
        shared_cursors: Mutex<Vec<u64>>,
        consumer_lag_drops: AtomicU64,
    },
}

/// Central Lock-Free Telemetry Store owned by `aurora-observability`.
pub struct TelemetryStore {
    mode: TelemetryBacking,
    pub active_cores: usize,
    memory_bytes: usize,
    subscribers: Mutex<Vec<Arc<SubscriberInner>>>,
    pub active_subscriber_count: AtomicUsize,
    next_subscriber_id: AtomicU64,
    batch_pool: OnceLock<Arc<TelemetryBatchPool>>,
}

impl Default for TelemetryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetryStore {
    pub fn new() -> Self {
        let topo = aurora_engine::hardware::global_hardware_topology();
        Self::with_hardware(
            topo.cpu.available_cores,
            DEFAULT_CORE_RING_CAPACITY,
            topo.memory.total_bytes,
        )
    }

    /// Creates a single-worker telemetry store (1 SPSC ring + 1 SubPool) for standalone workers.
    pub fn single_worker() -> Self {
        Self::with_cores_and_capacity(1, DEFAULT_CORE_RING_CAPACITY)
    }

    /// Creates a store for explicit core count and per-core ring capacity.
    pub fn with_cores_and_capacity(cores: usize, ring_capacity: usize) -> Self {
        Self::with_hardware(cores, ring_capacity, 0)
    }

    /// Creates a store sized continuously from `(cores, memory_bytes)` hardware profile.
    pub fn with_hardware(cores: usize, ring_capacity: usize, memory_bytes: usize) -> Self {
        // Power-of-two shards let hot-path emit() index via 1-cycle bitmask instead of integer div.
        let active_cores = cores.clamp(1, MAX_METRIC_WORKERS).next_power_of_two();
        let shard_mask = active_cores - 1;
        let mut shards = Vec::with_capacity(active_cores);
        for _ in 0..active_cores {
            shards.push(SpscTelemetryRing::new(ring_capacity));
        }

        let batch_pool = OnceLock::new();
        let _ = batch_pool.set(TelemetryBatchPool::for_hardware(active_cores, memory_bytes));

        Self {
            mode: TelemetryBacking::Heap { shards, shard_mask },
            active_cores,
            memory_bytes,
            subscribers: Mutex::new(Vec::new()),
            active_subscriber_count: AtomicUsize::new(0),
            next_subscriber_id: AtomicU64::new(1),
            batch_pool,
        }
    }

    /// Creates a worker telemetry store backed by a cross-process [`SharedTelemetryArena`].
    ///
    /// Resets any stale subscriber count left by an earlier incarnation of `worker_id` and
    /// leaves the rotating [`TelemetryBatchPool`] unallocated until `subscribe()` is called.
    pub fn from_shared_arena(arena: SharedTelemetryArena, worker_id: usize) -> Self {
        let worker_count = arena.worker_count();
        let own_worker_id = worker_id % worker_count;
        arena.reset_worker_subscribers(own_worker_id);
        let cursors = (0..worker_count).map(|w| arena.tail(w)).collect();

        Self {
            mode: TelemetryBacking::Shared {
                arena,
                own_worker_id,
                shared_cursors: Mutex::new(cursors),
                consumer_lag_drops: AtomicU64::new(0),
            },
            active_cores: worker_count,
            memory_bytes: 0,
            subscribers: Mutex::new(Vec::new()),
            active_subscriber_count: AtomicUsize::new(0),
            next_subscriber_id: AtomicU64::new(1),
            batch_pool: OnceLock::new(),
        }
    }

    #[inline]
    fn batch_pool(&self) -> &Arc<TelemetryBatchPool> {
        self.batch_pool
            .get_or_init(|| TelemetryBatchPool::for_hardware(self.active_cores, self.memory_bytes))
    }

    /// Emits a 256-byte [`TelemetryRecord`] onto the calling worker's or core's telemetry ring.
    #[inline(always)]
    pub fn emit(&self, record: &TelemetryRecord) -> bool {
        match &self.mode {
            TelemetryBacking::Heap { shards, shard_mask } => {
                let idx = current_worker_lane() & *shard_mask;
                // SAFETY: `idx < shards.len()` because `shards.len()` is a non-zero power of two.
                unsafe { shards.get_unchecked(idx).push(record) }
            }
            TelemetryBacking::Shared {
                arena,
                own_worker_id,
                ..
            } => arena.push_worker(*own_worker_id, record),
        }
    }

    /// Returns `true` when at least one background log/trace exporter is subscribed globally.
    #[inline(always)]
    pub fn has_subscribers(&self) -> bool {
        match &self.mode {
            TelemetryBacking::Heap { .. } => {
                self.active_subscriber_count.load(Ordering::Relaxed) > 0
            }
            TelemetryBacking::Shared { arena, .. } => arena.active_subscribers_total() > 0,
        }
    }

    /// Returns `true` when at least one exporter is subscribed locally in this process.
    #[inline(always)]
    pub fn has_local_subscribers(&self) -> bool {
        self.active_subscriber_count.load(Ordering::Relaxed) > 0
    }

    /// Emits a 256-byte [`TelemetryRecord`] onto an explicit worker core's telemetry ring.
    #[inline(always)]
    pub fn emit_on_core(&self, core_id: usize, record: &TelemetryRecord) -> bool {
        match &self.mode {
            TelemetryBacking::Heap { shards, shard_mask } => {
                let idx = core_id & *shard_mask;
                // SAFETY: `idx < shards.len()` because `shards.len()` is a non-zero power of two.
                unsafe { shards.get_unchecked(idx).push(record) }
            }
            TelemetryBacking::Shared { arena, .. } => {
                arena.push_worker(core_id % self.active_cores, record)
            }
        }
    }

    /// Emits a 256-byte [`TelemetryRecord`] on cold error / early-rejection paths.
    #[cold]
    #[inline(never)]
    pub fn emit_cold(&self, record: &TelemetryRecord) -> bool {
        match &self.mode {
            TelemetryBacking::Heap { .. } => {
                self.emit_cold_on_core(current_worker_lane(), record)
            }
            TelemetryBacking::Shared {
                arena,
                own_worker_id,
                ..
            } => arena.push_worker(*own_worker_id, record),
        }
    }

    /// Emits a 256-byte [`TelemetryRecord`] onto an explicit worker core's ring on cold error paths.
    #[cold]
    #[inline(never)]
    pub fn emit_cold_on_core(&self, core_id: usize, record: &TelemetryRecord) -> bool {
        match &self.mode {
            TelemetryBacking::Heap { shards, shard_mask } => {
                let idx = core_id & *shard_mask;
                // SAFETY: `idx < shards.len()` because `shards.len()` is a non-zero power of two.
                unsafe { shards.get_unchecked(idx).push(record) }
            }
            TelemetryBacking::Shared { arena, .. } => {
                arena.push_worker(core_id % self.active_cores, record)
            }
        }
    }

    /// Registers a new background exporter subscriber (log shipper or trace exporter).
    ///
    /// Caps per-subscriber queue depth at half of total rotating pool capacity (minimum
    /// `SUBPOOL_BATCHES / 2 = 32` batches) so a slow or stalled exporter drops its oldest
    /// unconsumed leases before starving healthy exporters or filling all core subpools.
    pub fn subscribe(self: &Arc<Self>, max_batches: usize) -> TelemetrySubscriber {
        let pool = self.batch_pool();
        let id = self.next_subscriber_id.fetch_add(1, Ordering::Relaxed);
        let pool_cap = (pool.total_slots() / 2).clamp(SUBPOOL_BATCHES / 2, 512);
        let capped = max_batches.clamp(4, pool_cap);
        let trigger_batches = DEFAULT_BATCH_TRIGGER_THRESHOLD.min(capped);
        let inner = Arc::new(SubscriberInner {
            id,
            max_batches: capped,
            trigger_batches,
            state: Mutex::new(SubscriberQueueState {
                queue: VecDeque::with_capacity(capped),
                waker: None,
            }),
            dropped_batches: AtomicU64::new(0),
        });

        let mut subs = self.subscribers.lock().unwrap();
        let was_empty = subs.is_empty();
        subs.push(Arc::clone(&inner));
        self.active_subscriber_count
            .store(subs.len(), Ordering::Release);
        if let TelemetryBacking::Shared {
            arena,
            own_worker_id,
            shared_cursors,
            ..
        } = &self.mode
        {
            if was_empty {
                let mut cursors = shared_cursors.lock().unwrap();
                for (w, cursor) in cursors.iter_mut().enumerate() {
                    *cursor = arena.tail(w);
                }
            }
            arena.register_worker_subscriber(*own_worker_id);
        }
        drop(subs);

        TelemetrySubscriber {
            inner,
            store: Arc::clone(self),
        }
    }

    /// Drains one batch from core/worker `lane`'s ring using a subpool slot (or heap fallback)
    /// and distributes read-only leases across active local subscribers.
    pub fn flush_lane(&self, lane: usize, max_batch_size: usize) -> usize {
        if max_batch_size == 0 {
            return 0;
        }

        let (subs, batch) = match &self.mode {
            TelemetryBacking::Heap { shards, shard_mask } => {
                let idx = lane & *shard_mask;
                // SAFETY: `idx < shards.len()` because `shards.len()` is a non-zero power of two.
                let ring = unsafe { shards.get_unchecked(idx) };

                if self.active_subscriber_count.load(Ordering::Acquire) == 0 {
                    return ring.discard_all();
                }

                let subs_guard = self.subscribers.lock().unwrap();
                if subs_guard.is_empty() {
                    return ring.discard_all();
                }
                let subs: Vec<Arc<SubscriberInner>> = subs_guard.iter().cloned().collect();
                drop(subs_guard);

                let pool = self.batch_pool();
                let batch = if let Some(token) = pool.acquire_slot_for_lane(idx) {
                    let slot = pool.slot(token.subpool_idx, token.slot_bit);
                    // SAFETY: Exclusive slot write ownership held via bitmap `0 -> 1`.
                    let records_vec = unsafe { &mut *slot.records.get() };
                    let (count, summary) =
                        ring.drain_batch_into_with_summary(records_vec, max_batch_size);
                    if count == 0 {
                        pool.release_slot(token.subpool_idx, token.slot_bit);
                        return 0;
                    }
                    // SAFETY: Exclusive write ownership prior to publishing leases.
                    unsafe {
                        slot.write_summary(summary);
                    }
                    slot.leases.store(1, Ordering::Release);
                    TelemetryBatch::from_pooled(token, records_vec.as_slice(), Arc::clone(pool))
                } else {
                    let (records, summary) =
                        ring.drain_batch_with_summary(max_batch_size.max(64));
                    if records.is_empty() {
                        return 0;
                    }
                    TelemetryBatch::from_arc_with_summary(Arc::from(records), summary)
                };
                (subs, batch)
            }
            TelemetryBacking::Shared {
                arena,
                shared_cursors,
                consumer_lag_drops,
                ..
            } => {
                if self.active_subscriber_count.load(Ordering::Acquire) == 0 {
                    return 0;
                }

                let subs_guard = self.subscribers.lock().unwrap();
                if subs_guard.is_empty() {
                    return 0;
                }
                let subs: Vec<Arc<SubscriberInner>> = subs_guard.iter().cloned().collect();
                drop(subs_guard);

                let lane_idx = lane % self.active_cores;
                let mut cursors = shared_cursors.lock().unwrap();
                let cursor = &mut cursors[lane_idx];

                let pool = self.batch_pool();
                let batch = if let Some(token) = pool.acquire_slot_for_lane(lane_idx) {
                    let slot = pool.slot(token.subpool_idx, token.slot_bit);
                    // SAFETY: Exclusive slot write ownership held via bitmap `0 -> 1`.
                    let records_vec = unsafe { &mut *slot.records.get() };
                    let (count, lag_drops, summary) =
                        arena.drain_lane_into(lane_idx, cursor, records_vec, max_batch_size);
                    if lag_drops > 0 {
                        consumer_lag_drops.fetch_add(lag_drops, Ordering::Relaxed);
                    }
                    if count == 0 {
                        pool.release_slot(token.subpool_idx, token.slot_bit);
                        return 0;
                    }
                    // SAFETY: Exclusive write ownership prior to publishing leases.
                    unsafe {
                        slot.write_summary(summary);
                    }
                    slot.leases.store(1, Ordering::Release);
                    TelemetryBatch::from_pooled(token, records_vec.as_slice(), Arc::clone(pool))
                } else {
                    let mut records = Vec::with_capacity(max_batch_size.max(64));
                    let (count, lag_drops, summary) =
                        arena.drain_lane_into(lane_idx, cursor, &mut records, max_batch_size);
                    if lag_drops > 0 {
                        consumer_lag_drops.fetch_add(lag_drops, Ordering::Relaxed);
                    }
                    if count == 0 {
                        return 0;
                    }
                    TelemetryBatch::from_arc_with_summary(Arc::from(records), summary)
                };
                drop(cursors);
                (subs, batch)
            }
        };

        let count = batch.len();
        let active_count = subs.len();
        let mut batch_opt = Some(batch);
        let mut wakers_to_wake: Vec<Waker> = Vec::new();

        for (i, sub) in subs.iter().enumerate() {
            let item = if i + 1 == active_count {
                batch_opt.take().unwrap()
            } else {
                batch_opt.as_ref().unwrap().clone()
            };
            let wake = {
                let mut state = sub.state.lock().unwrap();
                if state.queue.len() >= sub.max_batches {
                    state.queue.pop_front();
                    sub.dropped_batches.fetch_add(1, Ordering::Relaxed);
                }
                state.queue.push_back(item);
                if state.queue.len() >= sub.trigger_batches {
                    state.waker.take()
                } else {
                    None
                }
            };
            if let Some(w) = wake {
                wakers_to_wake.push(w);
            }
        }

        for w in wakers_to_wake {
            w.wake();
        }

        count
    }

    /// Drains up to `max_batches` batches in sequence from `lane` until empty or partial batch.
    pub fn flush_lane_budget(
        &self,
        lane: usize,
        max_batch_size: usize,
        max_batches: usize,
    ) -> usize {
        if !self.has_local_subscribers() {
            return 0;
        }
        let mut total = 0;
        let batch_target = max_batch_size.min(self.batch_pool().batch_capacity);
        for _ in 0..max_batches.max(1) {
            let drained = self.flush_lane(lane, max_batch_size);
            if drained == 0 {
                break;
            }
            total += drained;
            if drained < batch_target {
                break;
            }
        }
        total
    }

    /// Flushes all worker core lanes into registered exporter subscribers.
    pub fn flush_all_lanes(&self, max_batch_per_lane: usize) -> usize {
        let mut total = 0;
        for lane in 0..self.active_cores {
            total += self.flush_lane(lane, max_batch_per_lane);
        }
        total
    }

    /// Drains up to `max_batches_per_lane` batches across every worker lane until empty.
    pub fn flush_all_lanes_budget(
        &self,
        max_batch_per_lane: usize,
        max_batches_per_lane: usize,
    ) -> usize {
        if !self.has_local_subscribers() {
            return 0;
        }
        let mut total = 0;
        for lane in 0..self.active_cores {
            total += self.flush_lane_budget(lane, max_batch_per_lane, max_batches_per_lane);
        }
        total
    }

    /// Total records emitted across all rings (computed cold on demand).
    pub fn emitted_total(&self) -> u64 {
        match &self.mode {
            TelemetryBacking::Heap { shards, .. } => {
                shards.iter().map(|s| s.emitted_count()).sum()
            }
            TelemetryBacking::Shared { arena, .. } => {
                (0..arena.worker_count()).map(|w| arena.emitted(w)).sum()
            }
        }
    }

    /// Total records dropped due to ring saturation or shared-ring consumer lag.
    pub fn ring_dropped_total(&self) -> u64 {
        match &self.mode {
            TelemetryBacking::Heap { shards, .. } => {
                shards.iter().map(|s| s.dropped_count()).sum()
            }
            TelemetryBacking::Shared {
                consumer_lag_drops, ..
            } => consumer_lag_drops.load(Ordering::Relaxed),
        }
    }
}

static GLOBAL_TELEMETRY_STORE: OnceLock<Arc<TelemetryStore>> = OnceLock::new();

#[cold]
#[inline(never)]
fn init_default_telemetry_store() -> &'static Arc<TelemetryStore> {
    GLOBAL_TELEMETRY_STORE.get_or_init(|| Arc::new(TelemetryStore::new()))
}

/// Returns a reference to the globally shared in-memory telemetry store without cloning `Arc`.
#[inline(always)]
pub fn global_telemetry_store() -> &'static Arc<TelemetryStore> {
    match GLOBAL_TELEMETRY_STORE.get() {
        Some(store) => store,
        None => init_default_telemetry_store(),
    }
}

/// Initializes the globally shared telemetry store at bootstrap.
pub fn init_global_telemetry_store(store: Arc<TelemetryStore>) -> Result<(), Arc<TelemetryStore>> {
    GLOBAL_TELEMETRY_STORE.set(store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::Barrier;

    #[test]
    fn proof_observability_bug_concurrent_emit_aliased_shard_and_zero_flush() {
        let store = Arc::new(TelemetryStore::single_worker());
        assert!(!store.has_subscribers());
        let sub = store.subscribe(256);
        assert!(store.has_subscribers());

        // Exhaust subpool slots to also exercise heap-fallback flush_lane(0, 0) path.
        let mut held = Vec::new();
        for _ in 0..64 {
            let mut rec = TelemetryRecord::zeroed();
            rec.request_id = 1;
            store.emit_on_core(0, &rec);
            store.flush_lane(0, 1);
            if let Some(b) = sub.try_recv_batch() {
                held.push(b);
            }
        }
        let mut probe = TelemetryRecord::zeroed();
        probe.request_id = 99;
        assert!(store.emit_on_core(0, &probe));
        assert_eq!(
            store.flush_lane(0, 0),
            0,
            "flush_lane(..., 0) must drain 0 records even on heap fallback"
        );
        let _ = store.flush_lane(0, 64);
        while sub.try_recv_batch().is_some() {}
        held.clear();

        // 4 producer threads hashing to single shard (cores = 1, mask = 0)
        // concurrently pushing 500 records each => must preserve all 2000 records.
        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for tid in 0..4u64 {
            let s = Arc::clone(&store);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                for seq in 0..500u64 {
                    let mut rec = TelemetryRecord::zeroed();
                    rec.request_id = (tid << 32) | seq;
                    assert!(s.emit_on_core(tid as usize, &rec));
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let mut drained = 0usize;
        loop {
            let n = store.flush_lane(0, 256);
            if n == 0 {
                break;
            }
            drained += n;
            while sub.try_recv_batch().is_some() {}
        }
        assert_eq!(
            drained, 2000,
            "aliased multi-thread emitters on 1-shard TelemetryStore must never lose records"
        );
    }

    #[test]
    fn test_telemetry_has_subscribers_lifecycle() {
        let store = Arc::new(TelemetryStore::single_worker());
        assert!(!store.has_subscribers());
        let sub = store.subscribe(16);
        assert!(store.has_subscribers());
        drop(sub);
        assert!(!store.has_subscribers());
    }

    #[test]
    fn test_shared_telemetry_arena_4_worker_fanout_to_independent_exporters() {
        let arena = SharedTelemetryArena::allocate(4, 256).expect("allocate 4-worker telemetry shm");
        let base_ptr = arena.as_ptr();

        let stores: Vec<Arc<TelemetryStore>> = (0..4)
            .map(|worker_id| {
                let inherited = unsafe { SharedTelemetryArena::attach_inherited(base_ptr) }
                    .expect("attach inherited telemetry arena");
                Arc::new(TelemetryStore::from_shared_arena(inherited, worker_id))
            })
            .collect();

        for store in &stores {
            assert!(!store.has_subscribers());
            assert!(!store.has_local_subscribers());
            assert!(
                store.batch_pool.get().is_none(),
                "non-exporter worker must not allocate TelemetryBatchPool eagerly"
            );
        }

        // Worker 0 hosts log_exporter; Worker 1 hosts trace_exporter; Workers 2..3 have none.
        let sub_log = stores[0].subscribe(64);
        let sub_trace = stores[1].subscribe(64);

        assert!(stores[0].has_local_subscribers());
        assert!(stores[1].has_local_subscribers());
        assert!(!stores[2].has_local_subscribers());
        assert!(!stores[3].has_local_subscribers());
        assert!(stores[2].batch_pool.get().is_none());
        assert!(stores[3].batch_pool.get().is_none());

        for store in &stores {
            assert!(
                store.has_subscribers(),
                "every worker must observe global subscriber gate"
            );
        }

        // All 4 workers emit 10 distinct records each (40 total).
        let mut expected_ids = BTreeSet::new();
        for (w, store) in stores.iter().enumerate() {
            for seq in 0..10u64 {
                let id = ((w as u64 + 1) << 32) | seq;
                expected_ids.insert(id);
                let mut rec = TelemetryRecord::zeroed();
                rec.request_id = id;
                rec.ingress_time_nanos = 10_000 + id;
                rec.http_status = if seq % 3 == 0 { 502 } else { 200 };
                rec.bytes_rx = 100;
                rec.bytes_tx = 250;
                rec.set_url(&format!("/w{w}/req/{seq}"));
                assert!(store.emit(&rec));
            }
        }

        // Non-exporter workers must perform zero draining/discarding and zero pool allocation.
        assert_eq!(stores[2].flush_all_lanes(64), 0);
        assert_eq!(stores[3].flush_lane_budget(0, 64, 4), 0);
        assert!(stores[2].batch_pool.get().is_none());
        assert!(stores[3].batch_pool.get().is_none());

        // Worker 0 and Worker 1 independently drain 100% of all 4 workers' rings.
        assert_eq!(stores[0].flush_all_lanes(64), 40);
        assert_eq!(stores[1].flush_all_lanes(64), 40);

        let collect_records = |sub: &TelemetrySubscriber| {
            let mut got = Vec::new();
            while let Some(batch) = sub.try_recv_batch() {
                got.extend_from_slice(batch.as_slice());
            }
            got
        };

        let log_records = collect_records(&sub_log);
        let trace_records = collect_records(&sub_trace);
        assert_eq!(log_records.len(), 40);
        assert_eq!(trace_records.len(), 40);

        for records in [&log_records, &trace_records] {
            let mut seen = BTreeSet::new();
            for rec in records {
                seen.insert(rec.request_id);
                let w = (rec.request_id >> 32) - 1;
                let seq = rec.request_id & 0xFFFF_FFFF;
                assert_eq!(rec.url(), format!("/w{w}/req/{seq}"));
            }
            assert_eq!(seen, expected_ids);
        }

        assert_eq!(stores[0].emitted_total(), 40);
        assert_eq!(stores[0].ring_dropped_total(), 0);
        assert_eq!(stores[1].ring_dropped_total(), 0);

        drop(sub_log);
        assert!(stores[0].has_subscribers());
        drop(sub_trace);
        assert!(!stores[0].has_subscribers());
        assert!(!stores[3].has_subscribers());
    }

    #[test]
    fn test_shared_telemetry_arena_worker_respawn_resets_stale_subscribers() {
        let arena = SharedTelemetryArena::allocate(2, 64).expect("allocate 2-worker telemetry shm");
        let base_ptr = arena.as_ptr();

        let store0 = Arc::new(TelemetryStore::from_shared_arena(
            unsafe { SharedTelemetryArena::attach_inherited(base_ptr) }.unwrap(),
            0,
        ));
        let store1_crashed = Arc::new(TelemetryStore::from_shared_arena(
            unsafe { SharedTelemetryArena::attach_inherited(base_ptr) }.unwrap(),
            1,
        ));

        let sub0 = store0.subscribe(16);
        let leaked_sub1 = store1_crashed.subscribe(16);
        // Simulate abrupt worker 1 exit without running Drop on `leaked_sub1`.
        std::mem::forget(leaked_sub1);
        assert_eq!(arena.active_subscribers_total(), 2);

        // Respawning worker 1 clears its stale slot count cleanly without disturbing worker 0.
        let store1_respawned = Arc::new(TelemetryStore::from_shared_arena(
            unsafe { SharedTelemetryArena::attach_inherited(base_ptr) }.unwrap(),
            1,
        ));
        assert_eq!(arena.active_subscribers_total(), 1);
        assert!(store0.has_subscribers());
        assert!(store1_respawned.has_subscribers());

        // An extra unregister on an already-zeroed worker slot must not underflow worker 0's count.
        arena.unregister_worker_subscriber(1);
        assert_eq!(arena.active_subscribers_total(), 1);

        drop(sub0);
        assert_eq!(arena.active_subscribers_total(), 0);
        assert!(!store0.has_subscribers());
        assert!(!store1_respawned.has_subscribers());
    }

    #[cfg(unix)]
    #[test]
    fn test_shared_telemetry_arena_across_fork() {
        let master_arena = SharedTelemetryArena::allocate(2, 256).expect("allocate shared arena");
        let base_ptr = master_arena.as_ptr();

        let parent_inherited =
            unsafe { SharedTelemetryArena::attach_inherited(base_ptr) }.expect("parent attach");
        let parent_store = Arc::new(TelemetryStore::from_shared_arena(parent_inherited, 0));
        let parent_sub = parent_store.subscribe(64);
        assert!(parent_store.has_subscribers());

        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");

        if pid == 0 {
            let Some(child_arena) = (unsafe { SharedTelemetryArena::attach_inherited(base_ptr) })
            else {
                unsafe { libc::_exit(2) };
            };
            let child_store = TelemetryStore::from_shared_arena(child_arena, 1);
            if !child_store.has_subscribers() {
                unsafe { libc::_exit(3) };
            }
            for seq in 0..8u64 {
                let mut rec = TelemetryRecord::zeroed();
                rec.request_id = 0xCAFE_0000 + seq;
                rec.ingress_time_nanos = 50_000 + seq;
                rec.http_status = 201;
                rec.bytes_rx = 64;
                rec.bytes_tx = 128;
                rec.set_url(&format!("/forked/{seq}"));
                if !child_store.emit(&rec) {
                    unsafe { libc::_exit(4) };
                }
            }
            drop(child_store);
            unsafe { libc::_exit(0) };
        }

        let mut status: libc::c_int = 0;
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(waited, pid);
        assert!(libc::WIFEXITED(status));
        assert_eq!(libc::WEXITSTATUS(status), 0);

        assert!(parent_store.has_subscribers());
        assert_eq!(parent_store.flush_lane(1, 64), 8);

        let batch = parent_sub
            .try_recv_batch()
            .expect("parent worker 0 must drain child worker 1's records");
        assert_eq!(batch.len(), 8);
        for (seq, rec) in batch.iter().enumerate() {
            assert_eq!(rec.request_id, 0xCAFE_0000 + seq as u64);
            assert_eq!(rec.http_status, 201);
            assert_eq!(rec.url(), format!("/forked/{seq}"));
        }
    }

    #[test]
    fn test_flush_all_lanes_budget_drains_over_2000_records_zero_drops() {
        let arena = SharedTelemetryArena::allocate(4, 4096).expect("allocate 4-worker telemetry shm");
        let base_ptr = arena.as_ptr();

        let stores: Vec<Arc<TelemetryStore>> = (0..4)
            .map(|worker_id| {
                let inherited = unsafe { SharedTelemetryArena::attach_inherited(base_ptr) }
                    .expect("attach inherited telemetry arena");
                Arc::new(TelemetryStore::from_shared_arena(inherited, worker_id))
            })
            .collect();

        let sub = stores[0].subscribe(128);
        assert!(stores[0].has_local_subscribers());

        // Emit 600 records per worker (2,400 total > 256*4 = 1,024 single-batch cap).
        for (w, store) in stores.iter().enumerate() {
            for seq in 0..600u64 {
                let mut rec = TelemetryRecord::zeroed();
                rec.request_id = ((w as u64 + 1) << 32) | seq;
                rec.ingress_time_nanos = 10_000 + seq;
                rec.http_status = 200;
                rec.set_url(&format!("/budget/w{w}/{seq}"));
                assert!(store.emit(&rec));
            }
        }

        let drained = stores[0].flush_all_lanes_budget(512, 8);
        assert_eq!(drained, 2400);
        assert_eq!(stores[0].ring_dropped_total(), 0);

        let mut received = 0usize;
        while let Some(batch) = sub.try_recv_batch() {
            received += batch.len();
        }
        assert_eq!(received, 2400);
    }
}
