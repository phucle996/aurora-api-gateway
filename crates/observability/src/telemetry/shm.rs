//! Shared Anonymous `mmap` SWMR Seqlock Broadcast Telemetry Arena (`aurora_observability::telemetry::shm`).
//!
//! ```text
//!   SharedTelemetryArena (64-byte aligned MAP_SHARED | MAP_ANON across master -> forked workers)
//!     |-- 0x0000..0x0040 : TelemetryShmHeader (64 B = 1 CL)
//!     |                      |-- magic:         0x4155_524F_5241_5435 ("AURORAT5")
//!     |                      |-- version:       1
//!     |                      |-- worker_count:  1..=MAX_METRIC_WORKERS
//!     |                      |-- ring_capacity: power of two >= 64 (default 4096)
//!     |                      '-- _pad:          [u8; 44]
//!     |-- 0x0040..0x0080 : SharedSubscriberGate (64 B = 1 CL, isolated hot check)
//!     |                      '-- active_subscribers_total: AtomicU32
//!     |-- 0x0080..0x0280 : worker_subscriber_counts: [AtomicU32; 128] (512 B = 8 CLs)
//!     '-- 0x0280..       : worker_count contiguous Seqlock Broadcast Rings (64B-aligned stride)
//!                            |-- SharedRingMeta (64 B): tail (AtomicU64), emitted (AtomicU64)
//!                            |-- slot_seq: [AtomicU64; cap] (cap * 8 B, multiple of 512 B)
//!                            '-- slots:    [TelemetryRecord; cap] (cap * 256 B)
//!
//!   SWMR Seqlock Broadcast Flow:
//!     Producer worker w: slot_seq[idx] = seq*2+1 (odd) -> stream_write_record -> slot_seq[idx] = seq*2+2 (even) -> tail = seq+1
//!     Consumer exporter: s1 = slot_seq[idx] == seq*2+2 -> atomic copy 256B -> fence(Acquire) -> s2 == s1 -> commit (else lag_drops)
//! ```

use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::metrics::MAX_METRIC_WORKERS;

use super::record::{BATCH_FLAG_HAS_ERRORS, MAX_URL_BYTES, TelemetryBatchSummary, TelemetryRecord};
use super::ring::stream_write_record;

/// Magic identifier `"AURORAT5"` stored at byte offset `0` of every shared telemetry arena.
pub const TELEMETRY_SHM_MAGIC: u64 = 0x4155_524F_5241_5435;

/// Binary layout version for [`TelemetryShmHeader`].
pub const TELEMETRY_SHM_VERSION: u32 = 1;

/// Default per-worker shared telemetry ring capacity (4096 records = ~1.03 MiB per worker).
pub const SHARED_TELEMETRY_RING_CAPACITY: usize = 4096;

#[repr(C, align(64))]
struct TelemetryShmHeader {
    magic: u64,
    version: u32,
    worker_count: u32,
    ring_capacity: u32,
    _pad: [u8; 44],
}

#[repr(C, align(64))]
struct SharedSubscriberGate {
    active_subscribers_total: AtomicU32,
    _pad: [u8; 60],
}

#[repr(C, align(64))]
struct WorkerSubscriberTable {
    counts: [AtomicU32; MAX_METRIC_WORKERS],
}

#[repr(C, align(64))]
struct SharedRingMeta {
    tail: AtomicU64,
    emitted: AtomicU64,
    _pad: [u64; 6],
}

const HEADER_SIZE: usize = std::mem::size_of::<TelemetryShmHeader>();
const GATE_OFFSET: usize = HEADER_SIZE;
const GATE_SIZE: usize = std::mem::size_of::<SharedSubscriberGate>();
const WORKER_SUBS_OFFSET: usize = GATE_OFFSET + GATE_SIZE;
const WORKER_SUBS_SIZE: usize = std::mem::size_of::<WorkerSubscriberTable>();
const RINGS_OFFSET: usize = WORKER_SUBS_OFFSET + WORKER_SUBS_SIZE;
const RING_META_SIZE: usize = std::mem::size_of::<SharedRingMeta>();
const RECORD_WORDS: usize = std::mem::size_of::<TelemetryRecord>() / std::mem::size_of::<u64>();

const _: () = assert!(HEADER_SIZE == 64);
const _: () = assert!(std::mem::align_of::<TelemetryShmHeader>() == 64);
const _: () = assert!(GATE_OFFSET == 0x0040);
const _: () = assert!(GATE_SIZE == 64);
const _: () = assert!(std::mem::align_of::<SharedSubscriberGate>() == 64);
const _: () = assert!(WORKER_SUBS_OFFSET == 0x0080);
const _: () = assert!(WORKER_SUBS_SIZE == 512);
const _: () = assert!(std::mem::align_of::<WorkerSubscriberTable>() == 64);
const _: () = assert!(RINGS_OFFSET == 0x0280);
const _: () = assert!(RINGS_OFFSET.is_multiple_of(64));
const _: () = assert!(RING_META_SIZE == 64);
const _: () = assert!(std::mem::align_of::<SharedRingMeta>() == 64);
const _: () = assert!(std::mem::size_of::<TelemetryRecord>() == RECORD_WORDS * 8);

/// Cross-process shared-memory SWMR broadcast ring arena for [`super::TelemetryStore`].
pub struct SharedTelemetryArena {
    ptr: NonNull<u8>,
    byte_len: usize,
    worker_count: usize,
    ring_capacity: usize,
    mask: usize,
    worker_stride: usize,
    unmap_on_drop: bool,
}

// SAFETY: `ptr` addresses a valid, 64B-aligned shared-memory (or non-Unix heap) region of
// `byte_len` bytes whose mutable fields are strictly atomic or seqlock-guarded, and `Drop`
// unmaps/frees only when `unmap_on_drop` is exclusively held.
unsafe impl Send for SharedTelemetryArena {}

// SAFETY: Concurrent access across threads and forked processes goes exclusively through atomic
// subscriber counters, seqlock sequences, and atomic word loads/stores; header bytes are immutable.
unsafe impl Sync for SharedTelemetryArena {}

impl SharedTelemetryArena {
    #[inline]
    fn compute_geometry(worker_count: usize, ring_capacity: usize) -> Option<(usize, usize)> {
        if worker_count == 0
            || worker_count > MAX_METRIC_WORKERS
            || ring_capacity < 64
            || !ring_capacity.is_power_of_two()
        {
            return None;
        }
        let seq_bytes = ring_capacity.checked_mul(std::mem::size_of::<AtomicU64>())?;
        let slot_bytes = ring_capacity.checked_mul(std::mem::size_of::<TelemetryRecord>())?;
        let worker_stride = RING_META_SIZE
            .checked_add(seq_bytes)?
            .checked_add(slot_bytes)?;
        if !worker_stride.is_multiple_of(64) {
            return None;
        }
        let rings_bytes = worker_count.checked_mul(worker_stride)?;
        let byte_len = RINGS_OFFSET.checked_add(rings_bytes)?;
        Some((worker_stride, byte_len))
    }

    /// Allocates a new zero-initialized shared telemetry arena for `worker_count` workers.
    pub fn allocate(worker_count: usize, ring_capacity: usize) -> Result<Self, std::io::Error> {
        let (worker_stride, byte_len) =
            Self::compute_geometry(worker_count, ring_capacity).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "worker_count must be 1..=MAX_METRIC_WORKERS and ring_capacity a power of two >= 64",
                )
            })?;

        let ptr = Self::alloc_region(byte_len)?;
        let header = TelemetryShmHeader {
            magic: TELEMETRY_SHM_MAGIC,
            version: TELEMETRY_SHM_VERSION,
            worker_count: worker_count as u32,
            ring_capacity: ring_capacity as u32,
            _pad: [0; 44],
        };
        // SAFETY: `ptr` is page/64B-aligned and covers at least `HEADER_SIZE` writable bytes.
        unsafe { std::ptr::write(ptr.as_ptr().cast::<TelemetryShmHeader>(), header) };

        Ok(Self {
            ptr,
            byte_len,
            worker_count,
            ring_capacity,
            mask: ring_capacity - 1,
            worker_stride,
            unmap_on_drop: true,
        })
    }

    #[cfg(unix)]
    fn alloc_region(byte_len: usize) -> Result<NonNull<u8>, std::io::Error> {
        // SAFETY: Anonymous shared mapping with `MAP_SHARED | MAP_ANON` returns page-aligned,
        // zero-initialized memory shared across subsequent `fork()` calls.
        let raw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                byte_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if raw == libc::MAP_FAILED || raw.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: Checked non-null above.
        Ok(unsafe { NonNull::new_unchecked(raw.cast::<u8>()) })
    }

    #[cfg(not(unix))]
    fn alloc_region(byte_len: usize) -> Result<NonNull<u8>, std::io::Error> {
        let layout = std::alloc::Layout::from_size_align(byte_len, 64)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid layout"))?;
        // SAFETY: `byte_len > 0` and alignment `64` is a valid power of two.
        let raw = unsafe { std::alloc::alloc_zeroed(layout) };
        NonNull::new(raw)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::OutOfMemory, "allocation failed"))
    }

    /// Attaches to an inherited shared telemetry arena without taking unmap ownership (`unmap_on_drop = false`).
    ///
    /// # Safety
    ///
    /// When `ptr` is non-null and passes header validation, the caller must guarantee `ptr` points
    /// to a live shared telemetry arena mapping covering the full header geometry for the
    /// lifetime of the returned [`SharedTelemetryArena`].
    pub unsafe fn attach_inherited(ptr: *mut u8) -> Option<Self> {
        if ptr.is_null() || ((ptr as usize) & 63) != 0 {
            return None;
        }
        // SAFETY: Caller guarantees `ptr` is valid for reading the 64-byte aligned header.
        let header = unsafe { std::ptr::read(ptr.cast::<TelemetryShmHeader>()) };
        if header.magic != TELEMETRY_SHM_MAGIC || header.version != TELEMETRY_SHM_VERSION {
            return None;
        }
        let worker_count = header.worker_count as usize;
        let ring_capacity = header.ring_capacity as usize;
        let (worker_stride, byte_len) = Self::compute_geometry(worker_count, ring_capacity)?;
        Some(Self {
            // SAFETY: Checked non-null above.
            ptr: unsafe { NonNull::new_unchecked(ptr) },
            byte_len,
            worker_count,
            ring_capacity,
            mask: ring_capacity - 1,
            worker_stride,
            unmap_on_drop: false,
        })
    }

    /// Reclaims ownership of an arena from its raw base pointer so dropping it unmaps the region.
    ///
    /// # Safety
    ///
    /// Same requirements as [`Self::attach_inherited`], plus the caller must hold exclusive
    /// unmap responsibility for this process's mapping.
    pub unsafe fn from_raw_owned(ptr: *mut u8) -> Option<Self> {
        let mut arena = unsafe { Self::attach_inherited(ptr)? };
        arena.unmap_on_drop = true;
        Some(arena)
    }

    /// Releases unmap ownership and returns the raw arena base pointer without unmapping it.
    #[inline]
    pub fn into_raw(mut self) -> *mut u8 {
        let ptr = self.ptr.as_ptr();
        self.unmap_on_drop = false;
        std::mem::forget(self);
        ptr
    }

    /// Controls whether dropping this handle unmaps/frees the underlying region.
    #[inline]
    pub fn set_unmap_on_drop(&mut self, unmap: bool) {
        self.unmap_on_drop = unmap;
    }

    /// Returns whether dropping this handle unmaps/frees the underlying region.
    #[inline(always)]
    pub fn unmap_on_drop(&self) -> bool {
        self.unmap_on_drop
    }

    /// Returns the base pointer of the shared arena.
    #[inline(always)]
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    /// Returns the total byte length of the shared arena.
    #[inline(always)]
    pub fn byte_len(&self) -> usize {
        self.byte_len
    }

    /// Returns the number of worker rings hosted in this arena.
    #[inline(always)]
    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    /// Returns the per-worker ring slot capacity.
    #[inline(always)]
    pub fn ring_capacity(&self) -> usize {
        self.ring_capacity
    }

    #[inline(always)]
    fn gate(&self) -> &SharedSubscriberGate {
        // SAFETY: `GATE_OFFSET` is 64B-aligned and within `byte_len`.
        unsafe { &*self.ptr.as_ptr().add(GATE_OFFSET).cast::<SharedSubscriberGate>() }
    }

    #[inline(always)]
    fn worker_subs(&self) -> &[AtomicU32; MAX_METRIC_WORKERS] {
        // SAFETY: `WORKER_SUBS_OFFSET` is 64B-aligned and within `byte_len`.
        unsafe {
            &(*self
                .ptr
                .as_ptr()
                .add(WORKER_SUBS_OFFSET)
                .cast::<WorkerSubscriberTable>())
            .counts
        }
    }

    #[inline(always)]
    fn ring_base(&self, worker_id: usize) -> *mut u8 {
        debug_assert!(worker_id < self.worker_count);
        // SAFETY: Caller ensures `worker_id < self.worker_count`; stride is 64B-aligned.
        unsafe { self.ptr.as_ptr().add(RINGS_OFFSET + worker_id * self.worker_stride) }
    }

    #[inline(always)]
    fn ring_meta(&self, worker_id: usize) -> &SharedRingMeta {
        // SAFETY: `ring_base(worker_id)` is 64B-aligned and starts with `SharedRingMeta`.
        unsafe { &*self.ring_base(worker_id).cast::<SharedRingMeta>() }
    }

    #[inline(always)]
    fn ring_slot_seq_ptr(&self, worker_id: usize) -> *const AtomicU64 {
        // SAFETY: `slot_seq` sits immediately after the 64-byte `SharedRingMeta`.
        unsafe {
            self.ring_base(worker_id)
                .add(RING_META_SIZE)
                .cast::<AtomicU64>()
        }
    }

    #[inline(always)]
    fn ring_slots_ptr(&self, worker_id: usize) -> *mut TelemetryRecord {
        let seq_bytes = self.ring_capacity * std::mem::size_of::<AtomicU64>();
        // SAFETY: `RING_META_SIZE + seq_bytes` is 64B-aligned because `ring_capacity >= 64` is power-of-two.
        unsafe {
            self.ring_base(worker_id)
                .add(RING_META_SIZE + seq_bytes)
                .cast::<TelemetryRecord>()
        }
    }

    /// Returns the total active subscriber count across all workers in 1 cacheline load.
    #[inline(always)]
    pub fn active_subscribers_total(&self) -> u32 {
        self.gate().active_subscribers_total.load(Ordering::Acquire)
    }

    /// Clears stale subscriber count for `worker_id` on worker startup/respawn and subtracts it
    /// atomically from `active_subscribers_total`.
    pub fn reset_worker_subscribers(&self, worker_id: usize) {
        if worker_id >= self.worker_count {
            return;
        }
        let old = self.worker_subs()[worker_id].swap(0, Ordering::AcqRel);
        if old > 0 {
            let _ = self.gate().active_subscribers_total.fetch_update(
                Ordering::AcqRel,
                Ordering::Acquire,
                |cur| Some(cur.saturating_sub(old)),
            );
        }
    }

    /// Increments the subscriber count for `worker_id` and the global active subscriber gate.
    pub fn register_worker_subscriber(&self, worker_id: usize) {
        if worker_id >= self.worker_count {
            return;
        }
        self.worker_subs()[worker_id].fetch_add(1, Ordering::AcqRel);
        self.gate()
            .active_subscribers_total
            .fetch_add(1, Ordering::AcqRel);
    }

    /// Decrements the subscriber count for `worker_id` and decrements `active_subscribers_total`
    /// only if the worker's slot actually decremented from `> 0`.
    pub fn unregister_worker_subscriber(&self, worker_id: usize) {
        if worker_id >= self.worker_count {
            return;
        }
        let decremented = self.worker_subs()[worker_id]
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| cur.checked_sub(1))
            .is_ok();
        if decremented {
            let _ = self.gate().active_subscribers_total.fetch_update(
                Ordering::AcqRel,
                Ordering::Acquire,
                |cur| Some(cur.saturating_sub(1)),
            );
        }
    }

    /// Returns the monotonic producer tail sequence for `worker_id` (0 if out of bounds).
    #[inline]
    pub fn tail(&self, worker_id: usize) -> u64 {
        if worker_id >= self.worker_count {
            return 0;
        }
        self.ring_meta(worker_id).tail.load(Ordering::Acquire)
    }

    /// Returns the total records emitted by `worker_id` (0 if out of bounds).
    #[inline]
    pub fn emitted(&self, worker_id: usize) -> u64 {
        if worker_id >= self.worker_count {
            return 0;
        }
        self.ring_meta(worker_id).emitted.load(Ordering::Relaxed)
    }

    /// Lock-free SWMR seqlock broadcast push for `worker_id` using Non-Temporal streaming stores.
    #[inline(always)]
    pub fn push_worker(&self, worker_id: usize, record: &TelemetryRecord) -> bool {
        if worker_id >= self.worker_count {
            return false;
        }
        let meta = self.ring_meta(worker_id);
        let seq = meta.tail.load(Ordering::Relaxed);
        let idx = (seq as usize) & self.mask;
        // SAFETY: `idx < self.ring_capacity` because `self.mask == self.ring_capacity - 1`.
        let slot_seq = unsafe { &*self.ring_slot_seq_ptr(worker_id).add(idx) };

        slot_seq.store(seq.wrapping_mul(2).wrapping_add(1), Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `_mm_sfence()` orders the prior `slot_seq` WB store ahead of WC streaming stores.
        unsafe {
            core::arch::x86_64::_mm_sfence();
        }

        // SAFETY: `dst` is 64B-aligned and exclusively written by `worker_id`.
        unsafe {
            let dst = self.ring_slots_ptr(worker_id).add(idx);
            stream_write_record(dst, record);
        }

        slot_seq.store(seq.wrapping_mul(2).wrapping_add(2), Ordering::Release);
        meta.tail.store(seq.wrapping_add(1), Ordering::Release);
        meta.emitted.store(seq.wrapping_add(1), Ordering::Relaxed);
        true
    }

    /// Lock-free seqlock consumer drain from `lane` starting at `*cursor` into `target`.
    ///
    /// Returns `(kept_count, lag_drops, TelemetryBatchSummary)` and advances `*cursor`.
    pub fn drain_lane_into(
        &self,
        lane: usize,
        cursor: &mut u64,
        target: &mut Vec<TelemetryRecord>,
        max_records: usize,
    ) -> (usize, u64, TelemetryBatchSummary) {
        target.clear();
        if lane >= self.worker_count || max_records == 0 || target.capacity() == 0 {
            return (0, 0, TelemetryBatchSummary::default());
        }

        let meta = self.ring_meta(lane);
        let cur_tail = meta.tail.load(Ordering::Acquire);
        if cur_tail <= *cursor {
            return (0, 0, TelemetryBatchSummary::default());
        }

        let mut lag_drops: u64 = 0;
        let pending = cur_tail.saturating_sub(*cursor);
        if pending > self.ring_capacity as u64 {
            let oldest = cur_tail - self.ring_capacity as u64;
            lag_drops = oldest.saturating_sub(*cursor);
            *cursor = oldest;
        }

        let avail = (cur_tail - *cursor) as usize;
        let to_visit = avail.min(max_records).min(target.capacity());
        if to_visit == 0 {
            return (0, lag_drops, TelemetryBatchSummary::default());
        }

        let start_seq = *cursor;
        let mask = self.mask;
        let seq_base = self.ring_slot_seq_ptr(lane);
        let slots_base = self.ring_slots_ptr(lane);
        let spare = target.spare_capacity_mut();

        let mut kept: usize = 0;
        let mut first_ts_ns: u64 = 0;
        let mut last_ts_ns: u64 = 0;
        let mut error_count: u32 = 0;
        let mut payload_bytes: u32 = 0;
        let mut url_bytes_sum: u32 = 0;

        for offset in 0..to_visit {
            let seq = start_seq + offset as u64;
            let idx = (seq as usize) & mask;
            // SAFETY: `idx < self.ring_capacity`.
            let slot_seq = unsafe { &*seq_base.add(idx) };
            let s1 = slot_seq.load(Ordering::Acquire);
            let expected = seq.wrapping_mul(2).wrapping_add(2);
            if s1 != expected {
                lag_drops += 1;
                continue;
            }

            let dst = spare[kept].as_mut_ptr();
            // SAFETY: `src` and `dst` each cover 256 bytes (`32 * 8`) and are 64B-aligned.
            // Reading atomic 64-bit words avoids Rust data-race/enum-discriminant UB if a
            // concurrent writer overwrites the slot before `s2 == s1` is verified.
            unsafe {
                let src_words = &*slots_base.add(idx).cast::<[AtomicU64; RECORD_WORDS]>();
                let dst_words = dst.cast::<u64>();
                for (w, atom) in src_words.iter().enumerate() {
                    std::ptr::write(dst_words.add(w), atom.load(Ordering::Relaxed));
                }
            }

            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = slot_seq.load(Ordering::Relaxed);
            if s2 != s1 {
                lag_drops += 1;
                continue;
            }

            // SAFETY: `s2 == s1 == expected` confirms no producer wrote to `slots[idx]` during copy.
            let rec = unsafe { &*dst };
            if kept == 0 {
                first_ts_ns = rec.ingress_time_nanos;
            }
            last_ts_ns = rec.ingress_time_nanos;
            if rec.http_status >= 400 {
                error_count += 1;
            }
            payload_bytes =
                payload_bytes.saturating_add(rec.bytes_rx.saturating_add(rec.bytes_tx));
            url_bytes_sum =
                url_bytes_sum.saturating_add((rec.url_len as u32).min(MAX_URL_BYTES as u32));
            kept += 1;
        }

        // SAFETY: `kept` elements in `spare[..kept]` were fully initialized and verified clean.
        unsafe {
            target.set_len(kept);
        }
        *cursor = start_seq + to_visit as u64;

        let flags = if error_count > 0 {
            BATCH_FLAG_HAS_ERRORS
        } else {
            0
        };
        let summary = TelemetryBatchSummary {
            first_ts_ns,
            last_ts_ns,
            error_count,
            payload_bytes,
            url_bytes_sum,
            flags,
        };
        (kept, lag_drops, summary)
    }
}

impl Drop for SharedTelemetryArena {
    fn drop(&mut self) {
        if !self.unmap_on_drop {
            return;
        }
        #[cfg(unix)]
        // SAFETY: `self.ptr` and `self.byte_len` come from `libc::mmap` in `allocate()`.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast::<libc::c_void>(), self.byte_len);
        }
        #[cfg(not(unix))]
        // SAFETY: `self.ptr` and `self.byte_len` match the `Layout` used in `alloc_region()`.
        unsafe {
            if let Ok(layout) = std::alloc::Layout::from_size_align(self.byte_len, 64) {
                std::alloc::dealloc(self.ptr.as_ptr(), layout);
            }
        }
    }
}
