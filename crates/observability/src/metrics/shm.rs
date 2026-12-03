use std::ptr::NonNull;

use super::global::GlobalMetrics;
use super::slot::GatewaySlot;
use super::store::MAX_METRIC_WORKERS;

pub const METRICS_SHM_MAGIC: u64 = 0x4155_524F_5241_4D35;
pub const METRICS_SHM_VERSION: u32 = 2;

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
const _: () = assert!(GLOBAL_SIZE == 64);
const _: () = assert!(SLOTS_OFFSET == 128);
const _: () = assert!(SLOTS_OFFSET.is_multiple_of(std::mem::align_of::<GatewaySlot>()));
const _: () = assert!(std::mem::align_of::<GatewaySlot>() == 64);
const _: () = assert!(std::mem::size_of::<GatewaySlot>().is_multiple_of(64));

pub struct SharedMetricsArena {
    ptr: NonNull<u8>,
    byte_len: usize,
    worker_count: usize,
    unmap_on_drop: bool,
}

// SAFETY: `ptr` addresses a 64B-aligned mapping of `byte_len` bytes whose mutable fields are strictly atomic.
unsafe impl Send for SharedMetricsArena {}
// SAFETY: Concurrent reads/writes operate solely via atomic fields; header is immutable after init.
unsafe impl Sync for SharedMetricsArena {}

impl SharedMetricsArena {
    #[inline]
    fn required_bytes(worker_count: usize) -> Option<usize> {
        let slots_bytes = worker_count.checked_mul(std::mem::size_of::<GatewaySlot>())?;
        SLOTS_OFFSET.checked_add(slots_bytes)
    }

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
        // SAFETY: `ptr` is page/64B-aligned and covers `HEADER_SIZE` writable bytes.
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
        // SAFETY: Anonymous `MAP_SHARED | MAP_ANON` mapping returns zeroed page-aligned memory.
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
            // SAFETY: Verified non-null above.
            ptr: unsafe { NonNull::new_unchecked(ptr) },
            byte_len,
            worker_count,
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
    pub fn global_ptr(&self) -> *const GlobalMetrics {
        // SAFETY: `GLOBAL_OFFSET + GLOBAL_SIZE <= byte_len`, 64B-aligned.
        unsafe { self.ptr.as_ptr().add(GLOBAL_OFFSET).cast::<GlobalMetrics>() }
    }

    #[inline(always)]
    pub fn slots_ptr(&self) -> *const GatewaySlot {
        // SAFETY: `SLOTS_OFFSET` is 64B-aligned and covers `worker_count` contiguous slots.
        unsafe { self.ptr.as_ptr().add(SLOTS_OFFSET).cast::<GatewaySlot>() }
    }
}

impl Drop for SharedMetricsArena {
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
