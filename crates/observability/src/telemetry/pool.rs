use std::cell::UnsafeCell;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use super::record::TelemetryRecord;

pub const SUBPOOL_BATCHES: usize = 64;
pub const MIN_SUBPOOLS: usize = 1;
pub const MAX_SUBPOOLS: usize = 64;
pub const DEFAULT_BATCH_CAPACITY: usize = 512;
pub const SINGLE_CORE_FLOOR_BATCH_CAPACITY: usize = 1024;
pub const MIN_BATCH_CAPACITY: usize = 256;

const POOL_RAM_FRACTION_DIVISOR: usize = 16;
const MIN_RAM_BUDGET_BYTES: usize = 16 * 1024 * 1024;
const RECORD_BYTES: usize = std::mem::size_of::<TelemetryRecord>();

#[repr(C, align(64))]
struct AlignedBitmap(AtomicU64);

#[repr(C, align(64))]
pub struct TelemetryBatchSlot {
    pub records: UnsafeCell<Vec<TelemetryRecord>>,
    pub leases: AtomicU32,
    pub seq_epoch: AtomicU32,
    pub home_subpool: u16,
    pub slot_bit: u8,
    _pad: [u8; 29],
}

const _: () = assert!(std::mem::size_of::<TelemetryBatchSlot>() == 64);
const _: () = assert!(std::mem::align_of::<TelemetryBatchSlot>() == 64);

// SAFETY: Slot mutation occurs exclusively while bitmap bit transitions `0 -> 1` and before lease release.
unsafe impl Send for TelemetryBatchSlot {}
// SAFETY: Concurrent readers observe immutable slices while `leases > 0`; return flips bitmap on last drop.
unsafe impl Sync for TelemetryBatchSlot {}

impl TelemetryBatchSlot {
    fn new(home_subpool: u16, slot_bit: u8, batch_capacity: usize) -> Self {
        Self {
            records: UnsafeCell::new(Vec::with_capacity(batch_capacity)),
            leases: AtomicU32::new(0),
            seq_epoch: AtomicU32::new(0),
            home_subpool,
            slot_bit,
            _pad: [0; 29],
        }
    }
}

pub struct SubPool {
    bitmap: AlignedBitmap,
    slots: Box<[TelemetryBatchSlot]>,
}

// SAFETY: `SubPool` coordinates slot ownership via `AtomicU64` bitmap CAS and `AtomicU32` leases.
unsafe impl Send for SubPool {}
// SAFETY: `SubPool` coordinates slot ownership via `AtomicU64` bitmap CAS and `AtomicU32` leases.
unsafe impl Sync for SubPool {}

impl SubPool {
    fn new(subpool_idx: u16, batch_capacity: usize) -> Self {
        let mut slots = Vec::with_capacity(SUBPOOL_BATCHES);
        for bit in 0..SUBPOOL_BATCHES {
            slots.push(TelemetryBatchSlot::new(
                subpool_idx,
                bit as u8,
                batch_capacity,
            ));
        }
        Self {
            bitmap: AlignedBitmap(AtomicU64::new(0)),
            slots: slots.into_boxed_slice(),
        }
    }

    #[inline]
    fn try_acquire(&self, subpool_idx: u16) -> Option<AcquiredSlot> {
        let mut cur = self.bitmap.0.load(Ordering::Relaxed);
        loop {
            let free_mask = !cur;
            if free_mask == 0 {
                return None;
            }
            let bit = free_mask.trailing_zeros() as usize;
            let next = cur | (1u64 << bit);
            match self.bitmap.0.compare_exchange_weak(
                cur,
                next,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    let slot = &self.slots[bit];
                    let epoch = slot
                        .seq_epoch
                        .fetch_add(1, Ordering::Relaxed)
                        .wrapping_add(1);
                    return Some(AcquiredSlot {
                        subpool_idx,
                        slot_bit: bit as u8,
                        epoch,
                    });
                }
                Err(observed) => cur = observed,
            }
        }
    }

    #[inline]
    fn release_bit(&self, slot_bit: u8) {
        self.bitmap
            .0
            .fetch_and(!(1u64 << slot_bit), Ordering::Release);
    }

    #[inline]
    fn available_count(&self) -> usize {
        (!self.bitmap.0.load(Ordering::Relaxed)).count_ones() as usize
    }

    #[inline]
    fn raw_bitmap(&self) -> u64 {
        self.bitmap.0.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AcquiredSlot {
    pub subpool_idx: u16,
    pub slot_bit: u8,
    pub epoch: u32,
}

pub const fn compute_telemetry_pool_geometry(cores: usize, memory_bytes: usize) -> (usize, usize) {
    let target_subpools = if cores < MIN_SUBPOOLS {
        MIN_SUBPOOLS
    } else if cores > MAX_SUBPOOLS {
        MAX_SUBPOOLS
    } else {
        cores
    };

    let nominal_batch_cap = if target_subpools == 1 {
        SINGLE_CORE_FLOOR_BATCH_CAPACITY
    } else {
        DEFAULT_BATCH_CAPACITY
    };

    if memory_bytes == 0 {
        return (target_subpools, nominal_batch_cap);
    }

    let raw_budget = memory_bytes / POOL_RAM_FRACTION_DIVISOR;
    let budget = if raw_budget < MIN_RAM_BUDGET_BYTES {
        MIN_RAM_BUDGET_BYTES
    } else {
        raw_budget
    };

    let bytes_per_subpool_nominal = SUBPOOL_BATCHES * nominal_batch_cap * RECORD_BYTES;
    if target_subpools * bytes_per_subpool_nominal <= budget {
        return (target_subpools, nominal_batch_cap);
    }

    let bytes_per_subpool_default = SUBPOOL_BATCHES * DEFAULT_BATCH_CAPACITY * RECORD_BYTES;
    if target_subpools * bytes_per_subpool_default <= budget {
        return (target_subpools, DEFAULT_BATCH_CAPACITY);
    }

    let bytes_per_subpool_min = SUBPOOL_BATCHES * MIN_BATCH_CAPACITY * RECORD_BYTES;
    if target_subpools * bytes_per_subpool_min <= budget {
        return (target_subpools, MIN_BATCH_CAPACITY);
    }

    let max_subpools = budget / bytes_per_subpool_min;
    let clamped = if max_subpools < MIN_SUBPOOLS {
        MIN_SUBPOOLS
    } else if max_subpools > target_subpools {
        target_subpools
    } else {
        max_subpools
    };
    (clamped, MIN_BATCH_CAPACITY)
}

pub struct TelemetryBatchPool {
    sub_pools: Box<[SubPool]>,
    subpool_mask: usize,
    pub batch_capacity: usize,
}

// SAFETY: `TelemetryBatchPool` delegates slot lifecycle to `SubPool` atomic bitmaps and leases.
unsafe impl Send for TelemetryBatchPool {}
// SAFETY: `TelemetryBatchPool` delegates slot lifecycle to `SubPool` atomic bitmaps and leases.
unsafe impl Sync for TelemetryBatchPool {}

impl TelemetryBatchPool {
    pub fn for_hardware(cores: usize, memory_bytes: usize) -> Arc<Self> {
        let (subpool_count, batch_capacity) = compute_telemetry_pool_geometry(cores, memory_bytes);
        Self::with_subpools(subpool_count, batch_capacity)
    }

    pub fn with_subpools(subpool_count: usize, batch_capacity: usize) -> Arc<Self> {
        let count = subpool_count.max(1);
        let cap = batch_capacity.max(64);
        let mut sub_pools = Vec::with_capacity(count);
        for idx in 0..count {
            sub_pools.push(SubPool::new(idx as u16, cap));
        }
        let subpool_mask = if count.is_power_of_two() {
            count - 1
        } else {
            0
        };
        Arc::new(Self {
            sub_pools: sub_pools.into_boxed_slice(),
            subpool_mask,
            batch_capacity: cap,
        })
    }

    pub fn new(slot_count: usize, batch_capacity: usize) -> Arc<Self> {
        let subpool_count = slot_count.div_ceil(SUBPOOL_BATCHES).max(1);
        Self::with_subpools(subpool_count, batch_capacity)
    }

    #[inline]
    pub fn total_slots(&self) -> usize {
        self.sub_pools.len() * SUBPOOL_BATCHES
    }

    #[inline]
    pub fn subpool_count(&self) -> usize {
        self.sub_pools.len()
    }

    #[inline]
    pub fn acquire_slot_for_lane(&self, lane: usize) -> Option<AcquiredSlot> {
        let idx = if self.subpool_mask != 0 || self.sub_pools.len() == 1 {
            lane & self.subpool_mask
        } else {
            lane % self.sub_pools.len()
        };
        self.sub_pools[idx].try_acquire(idx as u16)
    }

    #[inline(always)]
    pub fn slot(&self, subpool_idx: u16, slot_bit: u8) -> &TelemetryBatchSlot {
        &self.sub_pools[subpool_idx as usize].slots[slot_bit as usize]
    }

    #[inline]
    pub fn release_slot(&self, subpool_idx: u16, slot_bit: u8) {
        self.sub_pools[subpool_idx as usize].release_bit(slot_bit);
    }

    pub fn available_count(&self) -> usize {
        self.sub_pools.iter().map(SubPool::available_count).sum()
    }

    pub fn subpool_bitmap(&self, subpool_idx: usize) -> Option<u64> {
        self.sub_pools.get(subpool_idx).map(SubPool::raw_bitmap)
    }
}

pub struct PooledTelemetryBatch {
    subpool_idx: u16,
    slot_bit: u8,
    epoch: u32,
    ptr: *const [TelemetryRecord],
    pool: Arc<TelemetryBatchPool>,
}

// SAFETY: `ptr` references an immutable record slice inside `pool` while `leases > 0`.
unsafe impl Send for PooledTelemetryBatch {}
// SAFETY: `ptr` references an immutable record slice inside `pool` while `leases > 0`.
unsafe impl Sync for PooledTelemetryBatch {}

impl PooledTelemetryBatch {
    #[inline]
    pub fn lease_count(&self) -> usize {
        self.pool
            .slot(self.subpool_idx, self.slot_bit)
            .leases
            .load(Ordering::Acquire) as usize
    }

    #[inline]
    pub fn location(&self) -> (u16, u8, u32) {
        (self.subpool_idx, self.slot_bit, self.epoch)
    }
}

impl Clone for PooledTelemetryBatch {
    fn clone(&self) -> Self {
        self.pool
            .slot(self.subpool_idx, self.slot_bit)
            .leases
            .fetch_add(1, Ordering::Relaxed);
        Self {
            subpool_idx: self.subpool_idx,
            slot_bit: self.slot_bit,
            epoch: self.epoch,
            ptr: self.ptr,
            pool: Arc::clone(&self.pool),
        }
    }
}

impl Drop for PooledTelemetryBatch {
    fn drop(&mut self) {
        let slot = self.pool.slot(self.subpool_idx, self.slot_bit);
        if slot.leases.fetch_sub(1, Ordering::AcqRel) == 1 {
            // SAFETY: Last active lease owns exclusive mutable access prior to flipping bitmap bit `1 -> 0`.
            let records = unsafe { &mut *slot.records.get() };
            records.clear();
            self.pool.release_slot(self.subpool_idx, self.slot_bit);
        }
    }
}

pub enum TelemetryBatch {
    Pooled(PooledTelemetryBatch),
    Arc(Arc<[TelemetryRecord]>),
}

impl Clone for TelemetryBatch {
    fn clone(&self) -> Self {
        match self {
            Self::Pooled(p) => Self::Pooled(p.clone()),
            Self::Arc(a) => Self::Arc(Arc::clone(a)),
        }
    }
}

impl TelemetryBatch {
    #[inline]
    pub fn from_pooled(
        token: AcquiredSlot,
        slice: &[TelemetryRecord],
        pool: Arc<TelemetryBatchPool>,
    ) -> Self {
        Self::Pooled(PooledTelemetryBatch {
            subpool_idx: token.subpool_idx,
            slot_bit: token.slot_bit,
            epoch: token.epoch,
            ptr: slice as *const [TelemetryRecord],
            pool,
        })
    }

    #[inline]
    pub fn from_arc(arc: Arc<[TelemetryRecord]>) -> Self {
        Self::Arc(arc)
    }

    #[inline(always)]
    pub fn as_slice(&self) -> &[TelemetryRecord] {
        match self {
            // SAFETY: `p.ptr` remains valid and immutable for the lifetime of the `PooledTelemetryBatch` lease.
            Self::Pooled(p) => unsafe { &*p.ptr },
            Self::Arc(a) => a.as_ref(),
        }
    }

    #[inline]
    pub fn lease_count(&self) -> usize {
        match self {
            Self::Pooled(p) => p.lease_count(),
            Self::Arc(a) => Arc::strong_count(a),
        }
    }
}

impl Deref for TelemetryBatch {
    type Target = [TelemetryRecord];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[TelemetryRecord]> for TelemetryBatch {
    #[inline(always)]
    fn as_ref(&self) -> &[TelemetryRecord] {
        self.as_slice()
    }
}
