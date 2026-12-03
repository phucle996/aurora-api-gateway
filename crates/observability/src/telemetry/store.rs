use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};

use crate::metrics::MAX_METRIC_WORKERS;

use super::pool::{SUBPOOL_BATCHES, TelemetryBatch, TelemetryBatchPool};
use super::record::TelemetryRecord;
use super::shm::{
    SHARED_TELEMETRY_RING_CAPACITY, SharedRingMeta, SharedTelemetryArena, push_ring_direct,
};

pub const DEFAULT_BATCH_TRIGGER_THRESHOLD: usize = 32;
const INLINE_WAKER_CAP: usize = 8;

struct SubscriberQueueState {
    queue: VecDeque<TelemetryBatch>,
    waker: Option<Waker>,
}

struct SubscriberInner {
    id: u64,
    max_batches: usize,
    trigger_batches: usize,
    state: Mutex<SubscriberQueueState>,
    dropped_batches: AtomicU64,
}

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

pub struct TelemetrySubscriber {
    inner: Arc<SubscriberInner>,
    store: Arc<TelemetryStore>,
}

impl TelemetrySubscriber {
    pub fn try_recv_batch(&self) -> Option<TelemetryBatch> {
        self.inner.state.lock().unwrap().queue.pop_front()
    }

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

    #[inline]
    pub fn queued_batches(&self) -> usize {
        self.inner.state.lock().unwrap().queue.len()
    }

    #[inline]
    pub fn trigger_threshold(&self) -> usize {
        self.inner.trigger_batches
    }

    #[inline]
    pub fn wait_for_batch_threshold(&self) -> BatchThresholdFuture<'_> {
        BatchThresholdFuture {
            inner: &self.inner,
            threshold: self.inner.trigger_batches,
        }
    }

    #[inline]
    pub fn wait_for_batches(&self, threshold: usize) -> BatchThresholdFuture<'_> {
        BatchThresholdFuture {
            inner: &self.inner,
            threshold: threshold.clamp(1, self.inner.max_batches),
        }
    }

    #[inline]
    pub fn dropped_batches(&self) -> u64 {
        self.inner.dropped_batches.load(Ordering::Relaxed)
    }
}

impl Drop for TelemetrySubscriber {
    fn drop(&mut self) {
        let mut subs = self.store.subscribers.lock().unwrap();
        let prev_len = subs.len();
        let next: Vec<Arc<SubscriberInner>> = subs
            .iter()
            .filter(|s| s.id != self.inner.id)
            .cloned()
            .collect();
        let next_len = next.len();
        *subs = Arc::from(next);
        self.store
            .active_subscriber_count
            .store(next_len, Ordering::Release);
        if next_len < prev_len {
            self.store
                .arena
                .unregister_worker_subscriber(self.store.own_worker_id);
        }
    }
}

pub struct TelemetryStore {
    arena: SharedTelemetryArena,
    gate_ptr: *const AtomicU32,
    own_meta: *const SharedRingMeta,
    own_seq_ptr: *const AtomicU64,
    own_slots_ptr: *mut TelemetryRecord,
    ring_mask: usize,
    own_worker_id: usize,
    pub active_cores: usize,
    memory_bytes: usize,
    cursors: Mutex<Vec<u64>>,
    consumer_lag_drops: AtomicU64,
    subscribers: Mutex<Arc<[Arc<SubscriberInner>]>>,
    pub active_subscriber_count: AtomicUsize,
    next_subscriber_id: AtomicU64,
    batch_pool: OnceLock<Arc<TelemetryBatchPool>>,
}

// SAFETY: Raw ring/gate pointers address `self.arena` which lives for the lifetime of `TelemetryStore`.
unsafe impl Send for TelemetryStore {}
// SAFETY: Concurrent reads/writes use atomic gates, seqlocks, and internal mutexes.
unsafe impl Sync for TelemetryStore {}

impl Default for TelemetryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetryStore {
    fn from_arena_inner(arena: SharedTelemetryArena, worker_id: usize, memory_bytes: usize) -> Self {
        let worker_count = arena.worker_count();
        let own_worker_id = worker_id % worker_count;
        arena.reset_worker_subscribers(own_worker_id);
        let cursors = (0..worker_count).map(|w| arena.tail(w)).collect();
        let gate_ptr = arena.gate_counter_ptr();
        let own = arena.worker_ring_pointers(own_worker_id);

        Self {
            arena,
            gate_ptr,
            own_meta: own.meta,
            own_seq_ptr: own.seq_base,
            own_slots_ptr: own.slots_base,
            ring_mask: own.mask,
            own_worker_id,
            active_cores: worker_count,
            memory_bytes,
            cursors: Mutex::new(cursors),
            consumer_lag_drops: AtomicU64::new(0),
            subscribers: Mutex::new(Arc::from(Vec::new())),
            active_subscriber_count: AtomicUsize::new(0),
            next_subscriber_id: AtomicU64::new(1),
            batch_pool: OnceLock::new(),
        }
    }

    pub fn new() -> Self {
        let topo = aurora_engine::hardware::global_hardware_topology();
        Self::with_hardware(
            topo.cpu.available_cores,
            SHARED_TELEMETRY_RING_CAPACITY,
            topo.memory.total_bytes,
        )
    }

    pub fn single_worker() -> Self {
        Self::with_cores_and_capacity(1, SHARED_TELEMETRY_RING_CAPACITY)
    }

    pub fn with_cores_and_capacity(cores: usize, ring_capacity: usize) -> Self {
        Self::with_hardware(cores, ring_capacity, 0)
    }

    pub fn with_hardware(cores: usize, ring_capacity: usize, memory_bytes: usize) -> Self {
        let workers = cores.clamp(1, MAX_METRIC_WORKERS);
        let cap = ring_capacity.max(64).next_power_of_two();
        let arena = SharedTelemetryArena::allocate(workers, cap)
            .expect("SharedTelemetryArena allocation failed");
        Self::from_arena_inner(arena, 0, memory_bytes)
    }

    pub fn from_shared_arena(arena: SharedTelemetryArena, worker_id: usize) -> Self {
        Self::from_arena_inner(arena, worker_id, 0)
    }

    #[inline]
    fn batch_pool(&self) -> &Arc<TelemetryBatchPool> {
        self.batch_pool
            .get_or_init(|| TelemetryBatchPool::for_hardware(self.active_cores, self.memory_bytes))
    }

    #[inline(always)]
    pub fn emit(&self, record: &TelemetryRecord) -> bool {
        // SAFETY: `own_*` pointers reference `own_worker_id`'s ring inside `self.arena`.
        unsafe {
            push_ring_direct(
                self.own_meta,
                self.own_seq_ptr,
                self.own_slots_ptr,
                self.ring_mask,
                record,
            )
        }
    }

    #[inline(always)]
    pub fn emit_on_core(&self, core_id: usize, record: &TelemetryRecord) -> bool {
        self.arena
            .push_worker(core_id % self.active_cores, record)
    }

    #[inline(always)]
    pub fn has_subscribers(&self) -> bool {
        // SAFETY: `gate_ptr` points to the 64B-aligned global subscriber gate inside `self.arena`.
        unsafe { (*self.gate_ptr).load(Ordering::Acquire) > 0 }
    }

    #[inline(always)]
    pub fn has_local_subscribers(&self) -> bool {
        self.active_subscriber_count.load(Ordering::Relaxed) > 0
    }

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
        let mut next = Vec::with_capacity(subs.len() + 1);
        next.extend(subs.iter().cloned());
        next.push(Arc::clone(&inner));
        let next_len = next.len();
        *subs = Arc::from(next);
        self.active_subscriber_count
            .store(next_len, Ordering::Release);
        if was_empty {
            let mut cursors = self.cursors.lock().unwrap();
            for (w, cursor) in cursors.iter_mut().enumerate() {
                *cursor = self.arena.tail(w);
            }
        }
        self.arena.register_worker_subscriber(self.own_worker_id);
        drop(subs);

        TelemetrySubscriber {
            inner,
            store: Arc::clone(self),
        }
    }

    pub fn flush_lane(&self, lane: usize, max_batch_size: usize) -> usize {
        if max_batch_size == 0 || self.active_subscriber_count.load(Ordering::Acquire) == 0 {
            return 0;
        }

        let subs = Arc::clone(&*self.subscribers.lock().unwrap());
        if subs.is_empty() {
            return 0;
        }

        let lane_idx = lane % self.active_cores;
        let mut cursors = self.cursors.lock().unwrap();
        let cursor = &mut cursors[lane_idx];

        let pool = self.batch_pool();
        let batch = if let Some(token) = pool.acquire_slot_for_lane(lane_idx) {
            let slot = pool.slot(token.subpool_idx, token.slot_bit);
            // SAFETY: Exclusive write ownership held via `0 -> 1` bitmap transition.
            let records_vec = unsafe { &mut *slot.records.get() };
            let (count, lag_drops) =
                self.arena
                    .drain_lane_into(lane_idx, cursor, records_vec, max_batch_size);
            if lag_drops > 0 {
                self.consumer_lag_drops
                    .fetch_add(lag_drops, Ordering::Relaxed);
            }
            if count == 0 {
                pool.release_slot(token.subpool_idx, token.slot_bit);
                return 0;
            }
            slot.leases.store(1, Ordering::Release);
            TelemetryBatch::from_pooled(token, records_vec.as_slice(), Arc::clone(pool))
        } else {
            let mut records = Vec::with_capacity(max_batch_size.max(64));
            let (count, lag_drops) =
                self.arena
                    .drain_lane_into(lane_idx, cursor, &mut records, max_batch_size);
            if lag_drops > 0 {
                self.consumer_lag_drops
                    .fetch_add(lag_drops, Ordering::Relaxed);
            }
            if count == 0 {
                return 0;
            }
            TelemetryBatch::from_arc(Arc::from(records))
        };
        drop(cursors);

        let count = batch.len();
        let active_count = subs.len();
        let mut batch_opt = Some(batch);
        let mut inline_wakers: [Option<Waker>; INLINE_WAKER_CAP] = Default::default();
        let mut inline_len = 0usize;
        let mut overflow_wakers: Vec<Waker> = Vec::new();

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
                if inline_len < INLINE_WAKER_CAP {
                    inline_wakers[inline_len] = Some(w);
                    inline_len += 1;
                } else {
                    overflow_wakers.push(w);
                }
            }
        }

        for w in inline_wakers[..inline_len].iter_mut().filter_map(Option::take) {
            w.wake();
        }
        for w in overflow_wakers {
            w.wake();
        }

        count
    }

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

    pub fn flush_all_lanes(&self, max_batch_per_lane: usize) -> usize {
        let mut total = 0;
        for lane in 0..self.active_cores {
            total += self.flush_lane(lane, max_batch_per_lane);
        }
        total
    }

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

    pub fn emitted_total(&self) -> u64 {
        (0..self.arena.worker_count())
            .map(|w| self.arena.emitted(w))
            .sum()
    }

    pub fn ring_dropped_total(&self) -> u64 {
        self.consumer_lag_drops.load(Ordering::Relaxed)
    }
}

static GLOBAL_TELEMETRY_STORE: OnceLock<Arc<TelemetryStore>> = OnceLock::new();

#[cold]
#[inline(never)]
fn init_default_telemetry_store() -> &'static Arc<TelemetryStore> {
    GLOBAL_TELEMETRY_STORE.get_or_init(|| Arc::new(TelemetryStore::new()))
}

#[inline(always)]
pub fn global_telemetry_store() -> &'static Arc<TelemetryStore> {
    match GLOBAL_TELEMETRY_STORE.get() {
        Some(store) => store,
        None => init_default_telemetry_store(),
    }
}

pub fn init_global_telemetry_store(store: Arc<TelemetryStore>) -> Result<(), Arc<TelemetryStore>> {
    GLOBAL_TELEMETRY_STORE.set(store)
}
