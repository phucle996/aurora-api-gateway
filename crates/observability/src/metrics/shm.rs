//! Shared Anonymous `mmap` Metrics Arena (`aurora_observability::metrics::shm`).
//!
//! ```text
//!   SharedMetricsArena (64-byte aligned MAP_SHARED | MAP_ANON across master -> forked workers)
//!     |-- 0x0000..0x0040 : MetricsShmHeader (64 B = 1 CL)
//!     |                      |-- magic:        0x4155_524F_5241_4D35 ("AURORAM5")
//!     |                      |-- version:      1
//!     |                      |-- worker_count: 1..=MAX_METRIC_WORKERS
//!     |                      '-- _pad:         [u8; 48]
//!     |-- 0x0040..0x00C0 : GlobalMetrics (128 B = 2 CL)
//!     '-- 0x00C0..       : [GatewaySlot; worker_count] (8,576 B = 134 CL each)
//!
//!   Master process:  allocate(n) --------> unmap_on_drop = true  (munmap on master reload/exit)
//!   Forked worker:   attach_inherited(p) -> unmap_on_drop = false (inherits VMA, zero munmap on drop)
//! ```

use std::ptr::NonNull;

use super::global::GlobalMetrics;
use super::slot::GatewaySlot;
use super::store::MAX_METRIC_WORKERS;

/// Magic identifier `"AURORAM5"` stored at byte offset `0` of every shared metrics arena.
pub const METRICS_SHM_MAGIC: u64 = 0x4155_524F_5241_4D35;

/// Binary layout version for [`MetricsShmHeader`].
pub const METRICS_SHM_VERSION: u32 = 1;

const HEADER_SIZE: usize = std::mem::size_of::<MetricsShmHeader>();
const GLOBAL_OFFSET: usize = HEADER_SIZE;
const GLOBAL_SIZE: usize = std::mem::size_of::<GlobalMetrics>();
const SLOTS_OFFSET: usize = GLOBAL_OFFSET + GLOBAL_SIZE;

#[repr(C, align(64))]
struct MetricsShmHeader {
    magic: u64,
    version: u32,
    worker_count: u32,
    _pad: [u8; 48],
}

const _: () = assert!(std::mem::size_of::<MetricsShmHeader>() == 64);
const _: () = assert!(std::mem::align_of::<MetricsShmHeader>() == 64);
const _: () = assert!(GLOBAL_OFFSET == 64);
const _: () = assert!(GLOBAL_SIZE == 128);
const _: () = assert!(SLOTS_OFFSET == 192);
const _: () = assert!(SLOTS_OFFSET.is_multiple_of(std::mem::align_of::<GatewaySlot>()));
const _: () = assert!(std::mem::align_of::<GatewaySlot>() == 64);
const _: () = assert!(std::mem::size_of::<GatewaySlot>().is_multiple_of(64));

/// Cross-process shared-memory backing arena for [`super::MetricsStore`].
pub struct SharedMetricsArena {
    ptr: NonNull<u8>,
    byte_len: usize,
    worker_count: usize,
    unmap_on_drop: bool,
}

// SAFETY: `ptr` addresses a valid, 64B-aligned shared-memory (or non-Unix heap) region of
// `byte_len` bytes whose mutable contents are strictly atomic (`GlobalMetrics` and `GatewaySlot`),
// and `Drop` unmaps/frees only when `unmap_on_drop` is exclusively held.
unsafe impl Send for SharedMetricsArena {}

// SAFETY: Concurrent access across threads and forked processes goes exclusively through
// `AtomicU64` fields inside `GlobalMetrics` and `GatewaySlot`; header bytes are immutable after init.
unsafe impl Sync for SharedMetricsArena {}

impl SharedMetricsArena {
    #[inline]
    fn required_bytes(worker_count: usize) -> Option<usize> {
        let slots_bytes = worker_count.checked_mul(std::mem::size_of::<GatewaySlot>())?;
        SLOTS_OFFSET.checked_add(slots_bytes)
    }

    /// Allocates a new zero-initialized shared metrics arena for `worker_count` (`1..=MAX_METRIC_WORKERS`).
    pub fn allocate(worker_count: usize) -> Result<Self, std::io::Error> {
        if worker_count == 0 || worker_count > MAX_METRIC_WORKERS {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "worker_count must be within 1..=MAX_METRIC_WORKERS",
            ));
        }
        let byte_len = Self::required_bytes(worker_count).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "arena size overflow")
        })?;

        let ptr = Self::alloc_region(byte_len)?;
        let header = MetricsShmHeader {
            magic: METRICS_SHM_MAGIC,
            version: METRICS_SHM_VERSION,
            worker_count: worker_count as u32,
            _pad: [0; 48],
        };
        // SAFETY: `ptr` is page/64B-aligned and covers at least `HEADER_SIZE` writable bytes.
        unsafe { std::ptr::write(ptr.as_ptr().cast::<MetricsShmHeader>(), header) };

        Ok(Self {
            ptr,
            byte_len,
            worker_count,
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

    /// Attaches to an inherited shared metrics arena without taking unmap ownership (`unmap_on_drop = false`).
    ///
    /// # Safety
    ///
    /// When `ptr` is non-null and passes header validation, the caller must guarantee `ptr` points
    /// to a live shared metrics arena mapping covering the full `worker_count` byte length for the
    /// lifetime of the returned [`SharedMetricsArena`].
    pub unsafe fn attach_inherited(ptr: *mut u8) -> Option<Self> {
        if ptr.is_null() || ((ptr as usize) & 63) != 0 {
            return None;
        }
        // SAFETY: Caller guarantees `ptr` is valid for reading the 64-byte aligned header.
        let header = unsafe { std::ptr::read(ptr.cast::<MetricsShmHeader>()) };
        if header.magic != METRICS_SHM_MAGIC || header.version != METRICS_SHM_VERSION {
            return None;
        }
        let worker_count = header.worker_count as usize;
        if worker_count == 0 || worker_count > MAX_METRIC_WORKERS {
            return None;
        }
        let byte_len = Self::required_bytes(worker_count)?;
        Some(Self {
            // SAFETY: Checked non-null above.
            ptr: unsafe { NonNull::new_unchecked(ptr) },
            byte_len,
            worker_count,
            unmap_on_drop: false,
        })
    }

    /// Reclaims ownership of an arena from its raw base pointer so dropping it unmaps the region.
    ///
    /// Intended for master-process reload/shutdown cleanup of an arena previously passed via [`Self::into_raw`].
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

    /// Returns the total byte length of the arena (`192 + worker_count * 8576`).
    #[inline(always)]
    pub fn byte_len(&self) -> usize {
        self.byte_len
    }

    /// Returns the number of worker slots hosted in this arena.
    #[inline(always)]
    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    /// Returns a pointer to the shared [`GlobalMetrics`] block at offset `0x0040`.
    #[inline(always)]
    pub fn global_ptr(&self) -> *const GlobalMetrics {
        // SAFETY: `GLOBAL_OFFSET + GLOBAL_SIZE <= byte_len` and `GLOBAL_OFFSET` is 64B-aligned.
        unsafe { self.ptr.as_ptr().add(GLOBAL_OFFSET).cast::<GlobalMetrics>() }
    }

    /// Returns a pointer to the contiguous `[GatewaySlot; worker_count]` array at offset `0x00C0`.
    #[inline(always)]
    pub fn slots_ptr(&self) -> *const GatewaySlot {
        // SAFETY: `SLOTS_OFFSET` is 64B-aligned and `byte_len` covers `worker_count` slots.
        unsafe { self.ptr.as_ptr().add(SLOTS_OFFSET).cast::<GatewaySlot>() }
    }
}

impl Drop for SharedMetricsArena {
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
