use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::metrics::MAX_METRIC_WORKERS;

use super::record::TelemetryRecord;

pub const TELEMETRY_SHM_MAGIC: u64 = 0x4155_524F_5241_5435;
pub const TELEMETRY_SHM_VERSION: u32 = 1;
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
pub(super) struct SharedRingMeta {
    pub(super) tail: AtomicU64,
    pub(super) emitted: AtomicU64,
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

#[inline(always)]
unsafe fn stream_write_record(dst: *mut TelemetryRecord, record: &TelemetryRecord) {
    debug_assert!((dst as usize) & 63 == 0);

    #[cfg(target_arch = "x86_64")]
    // SAFETY: `dst` and `record` are valid, 64B-aligned, non-overlapping 256-byte regions.
    unsafe {
        use core::arch::x86_64::*;
        if cfg!(target_feature = "avx2") {
            let s = (record as *const TelemetryRecord).cast::<__m256i>();
            let d = dst.cast::<__m256i>();
            let v0 = _mm256_load_si256(s);
            let v1 = _mm256_load_si256(s.add(1));
            let v2 = _mm256_load_si256(s.add(2));
            let v3 = _mm256_load_si256(s.add(3));
            let v4 = _mm256_load_si256(s.add(4));
            let v5 = _mm256_load_si256(s.add(5));
            let v6 = _mm256_load_si256(s.add(6));
            let v7 = _mm256_load_si256(s.add(7));
            _mm256_stream_si256(d, v0);
            _mm256_stream_si256(d.add(1), v1);
            _mm256_stream_si256(d.add(2), v2);
            _mm256_stream_si256(d.add(3), v3);
            _mm256_stream_si256(d.add(4), v4);
            _mm256_stream_si256(d.add(5), v5);
            _mm256_stream_si256(d.add(6), v6);
            _mm256_stream_si256(d.add(7), v7);
            _mm_sfence();
        } else {
            let s = (record as *const TelemetryRecord).cast::<__m128i>();
            let d = dst.cast::<__m128i>();
            for i in 0..16 {
                let v = _mm_load_si128(s.add(i));
                _mm_stream_si128(d.add(i), v);
            }
            _mm_sfence();
        }
    }

    #[cfg(not(target_arch = "x86_64"))]
    // SAFETY: `dst` and `record` are valid, aligned, non-overlapping 256-byte regions.
    unsafe {
        std::ptr::copy_nonoverlapping(record, dst, 1);
    }
}

#[inline(always)]
pub(super) unsafe fn push_ring_direct(
    meta: *const SharedRingMeta,
    seq_base: *const AtomicU64,
    slots_base: *mut TelemetryRecord,
    mask: usize,
    record: &TelemetryRecord,
) -> bool {
    // SAFETY: Caller guarantees pointers belong to an owned worker ring for the duration of push.
    unsafe {
        let m = &*meta;
        let seq = m.tail.load(Ordering::Relaxed);
        let idx = (seq as usize) & mask;
        let slot_seq = &*seq_base.add(idx);

        slot_seq.store(seq.wrapping_mul(2).wrapping_add(1), Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        #[cfg(target_arch = "x86_64")]
        // QUIRK: `_mm_sfence` orders the prior WB `slot_seq` store ahead of WC `vmovntdq` stores.
        core::arch::x86_64::_mm_sfence();

        stream_write_record(slots_base.add(idx), record);

        slot_seq.store(seq.wrapping_mul(2).wrapping_add(2), Ordering::Release);
        m.tail.store(seq.wrapping_add(1), Ordering::Release);
        m.emitted.store(seq.wrapping_add(1), Ordering::Relaxed);
    }
    true
}

pub(super) struct WorkerRingPointers {
    pub(super) meta: *const SharedRingMeta,
    pub(super) seq_base: *const AtomicU64,
    pub(super) slots_base: *mut TelemetryRecord,
    pub(super) mask: usize,
}

pub struct SharedTelemetryArena {
    ptr: NonNull<u8>,
    byte_len: usize,
    worker_count: usize,
    ring_capacity: usize,
    mask: usize,
    worker_stride: usize,
    unmap_on_drop: bool,
}

// SAFETY: `ptr` addresses a valid 64B-aligned region whose mutable fields are atomic or seqlock-guarded.
unsafe impl Send for SharedTelemetryArena {}
// SAFETY: Concurrent access goes through atomic subscriber counters, seqlocks, and atomic word loads.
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
        // SAFETY: `ptr` is page/64B-aligned and covers `HEADER_SIZE` writable bytes.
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
        // SAFETY: Anonymous `MAP_SHARED | MAP_ANON` returns zeroed page-aligned memory across `fork()`.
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
        // SAFETY: Verified non-null above.
        Ok(unsafe { NonNull::new_unchecked(raw.cast::<u8>()) })
    }

    #[cfg(not(unix))]
    fn alloc_region(byte_len: usize) -> Result<NonNull<u8>, std::io::Error> {
        let layout = std::alloc::Layout::from_size_align(byte_len, 64)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid layout"))?;
        // SAFETY: `byte_len > 0` and alignment 64 is a valid power of two.
        let raw = unsafe { std::alloc::alloc_zeroed(layout) };
        NonNull::new(raw)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::OutOfMemory, "allocation failed"))
    }

    /// # Safety
    /// When `ptr` is non-null and passes header validation, it must remain mapped for the arena's lifetime.
    pub unsafe fn attach_inherited(ptr: *mut u8) -> Option<Self> {
        if ptr.is_null() || ((ptr as usize) & 63) != 0 {
            return None;
        }
        // SAFETY: Caller guarantees `ptr` is readable for the 64B header.
        let header = unsafe { std::ptr::read(ptr.cast::<TelemetryShmHeader>()) };
        if header.magic != TELEMETRY_SHM_MAGIC || header.version != TELEMETRY_SHM_VERSION {
            return None;
        }
        let worker_count = header.worker_count as usize;
        let ring_capacity = header.ring_capacity as usize;
        let (worker_stride, byte_len) = Self::compute_geometry(worker_count, ring_capacity)?;
        Some(Self {
            // SAFETY: Verified non-null above.
            ptr: unsafe { NonNull::new_unchecked(ptr) },
            byte_len,
            worker_count,
            ring_capacity,
            mask: ring_capacity - 1,
            worker_stride,
            unmap_on_drop: false,
        })
    }

    /// # Safety
    /// Same preconditions as `attach_inherited`, plus exclusive unmap ownership for this process.
    pub unsafe fn from_raw_owned(ptr: *mut u8) -> Option<Self> {
        let mut arena = unsafe { Self::attach_inherited(ptr)? };
        arena.unmap_on_drop = true;
        Some(arena)
    }

    #[inline]
    pub fn into_raw(mut self) -> *mut u8 {
        let ptr = self.ptr.as_ptr();
        self.unmap_on_drop = false;
        std::mem::forget(self);
        ptr
    }

    #[inline]
    pub fn set_unmap_on_drop(&mut self, unmap: bool) {
        self.unmap_on_drop = unmap;
    }

    #[inline(always)]
    pub fn unmap_on_drop(&self) -> bool {
        self.unmap_on_drop
    }

    #[inline(always)]
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    #[inline(always)]
    pub fn byte_len(&self) -> usize {
        self.byte_len
    }

    #[inline(always)]
    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    #[inline(always)]
    pub fn ring_capacity(&self) -> usize {
        self.ring_capacity
    }

    #[inline(always)]
    pub(super) fn gate_counter_ptr(&self) -> *const AtomicU32 {
        // SAFETY: `GATE_OFFSET` is 64B-aligned and begins with `active_subscribers_total`.
        unsafe { self.ptr.as_ptr().add(GATE_OFFSET).cast::<AtomicU32>() }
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
        // SAFETY: `ring_base(worker_id)` is 64B-aligned and begins with `SharedRingMeta`.
        unsafe { &*self.ring_base(worker_id).cast::<SharedRingMeta>() }
    }

    #[inline(always)]
    fn ring_slot_seq_ptr(&self, worker_id: usize) -> *const AtomicU64 {
        // SAFETY: `slot_seq` immediately follows `SharedRingMeta`.
        unsafe { self.ring_base(worker_id).add(RING_META_SIZE).cast::<AtomicU64>() }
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

    pub(super) fn worker_ring_pointers(&self, worker_id: usize) -> WorkerRingPointers {
        let wid = worker_id % self.worker_count;
        WorkerRingPointers {
            meta: self.ring_base(wid).cast::<SharedRingMeta>(),
            seq_base: self.ring_slot_seq_ptr(wid),
            slots_base: self.ring_slots_ptr(wid),
            mask: self.mask,
        }
    }

    #[inline(always)]
    pub fn active_subscribers_total(&self) -> u32 {
        self.gate().active_subscribers_total.load(Ordering::Acquire)
    }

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

    pub fn register_worker_subscriber(&self, worker_id: usize) {
        if worker_id >= self.worker_count {
            return;
        }
        self.worker_subs()[worker_id].fetch_add(1, Ordering::AcqRel);
        self.gate()
            .active_subscribers_total
            .fetch_add(1, Ordering::AcqRel);
    }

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

    #[inline]
    pub fn tail(&self, worker_id: usize) -> u64 {
        if worker_id >= self.worker_count {
            return 0;
        }
        self.ring_meta(worker_id).tail.load(Ordering::Acquire)
    }

    #[inline]
    pub fn emitted(&self, worker_id: usize) -> u64 {
        if worker_id >= self.worker_count {
            return 0;
        }
        self.ring_meta(worker_id).emitted.load(Ordering::Relaxed)
    }

    #[inline(always)]
    pub fn push_worker(&self, worker_id: usize, record: &TelemetryRecord) -> bool {
        if worker_id >= self.worker_count {
            return false;
        }
        // SAFETY: `worker_id < self.worker_count`.
        unsafe {
            push_ring_direct(
                self.ring_base(worker_id).cast::<SharedRingMeta>(),
                self.ring_slot_seq_ptr(worker_id),
                self.ring_slots_ptr(worker_id),
                self.mask,
                record,
            )
        }
    }

    pub fn drain_lane_into(
        &self,
        lane: usize,
        cursor: &mut u64,
        target: &mut Vec<TelemetryRecord>,
        max_records: usize,
    ) -> (usize, u64) {
        target.clear();
        if lane >= self.worker_count || max_records == 0 || target.capacity() == 0 {
            return (0, 0);
        }

        let meta = self.ring_meta(lane);
        let cur_tail = meta.tail.load(Ordering::Acquire);
        if cur_tail <= *cursor {
            return (0, 0);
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
            return (0, lag_drops);
        }

        let start_seq = *cursor;
        let mask = self.mask;
        let seq_base = self.ring_slot_seq_ptr(lane);
        let slots_base = self.ring_slots_ptr(lane);
        let spare = target.spare_capacity_mut();
        let mut kept: usize = 0;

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
            // SAFETY: Both regions are 64B-aligned 256-byte buffers; atomic u64 loads prevent data-race UB on overwrite.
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

            kept += 1;
        }

        // SAFETY: `spare[..kept]` holds `kept` fully verified `TelemetryRecord` values.
        unsafe {
            target.set_len(kept);
        }
        *cursor = start_seq + to_visit as u64;
        (kept, lag_drops)
    }
}

impl Drop for SharedTelemetryArena {
    fn drop(&mut self) {
        if !self.unmap_on_drop {
            return;
        }
        #[cfg(unix)]
        // SAFETY: `self.ptr` and `self.byte_len` match `libc::mmap` in `allocate()`.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast::<libc::c_void>(), self.byte_len);
        }
        #[cfg(not(unix))]
        // SAFETY: `self.ptr` and `self.byte_len` match `Layout` in `alloc_region()`.
        unsafe {
            if let Ok(layout) = std::alloc::Layout::from_size_align(self.byte_len, 64) {
                std::alloc::dealloc(self.ptr.as_ptr(), layout);
            }
        }
    }
}
