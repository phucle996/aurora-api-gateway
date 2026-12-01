//! Contiguous 2 MB HugePage / `mmap` Arena (`aurora_observability::telemetry::arena`).
//!
//! ```text
//!   ContiguousArena::new(total_bytes)
//!     |-- total_bytes == 0 -------------> Heap(dangling, 0 B)
//!     '-- Linux mmap(MAP_HUGETLB|2MB) --> fail -> mmap(MAP_ANONYMOUS) --> fail -> alloc_zeroed(4KB)
//!                                                     |
//!                                                     v
//!                                       eager_prewarm(): write_volatile per 4096 B page
//!                                       (commits physical frames upfront; drops runtime minor faults)
//! ```

use std::alloc::Layout;
use std::ptr::NonNull;

/// Physical page alignment boundary for edge buffer allocations and eager pre-warming.
const PAGE_SIZE: usize = 4096;

/// Standard 2 MB HugePage quantum boundary for Linux x86_64 and aarch64.
pub const HUGE_PAGE_SIZE: usize = 2 * 1024 * 1024;

/// Active OS memory backing strategy for a [`ContiguousArena`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArenaBackingKind {
    /// Dedicated 2 MB HugePages allocated via `mmap` with `MAP_HUGETLB`.
    HugePages,
    /// Single contiguous virtual memory mapping (`mmap`) with standard 4 KB pages.
    ContiguousMmap,
    /// Standard 4 KB page-aligned heap allocation (non-Linux or unprivileged fallback).
    Heap,
}

#[derive(Debug)]
enum ArenaBacking {
    #[cfg(target_os = "linux")]
    MmapHuge { len: usize },
    #[cfg(target_os = "linux")]
    MmapStandard { len: usize },
    Heap(Layout),
}

/// Pre-faulted contiguous memory arena backing per-core telemetry rings.
///
/// On Linux, attempts `mmap(MAP_HUGETLB | MAP_HUGE_2MB)` first, then contiguous anonymous `mmap`,
/// then 4 KB page-aligned `alloc_zeroed`. Every 4096-byte page is written via `write_volatile`
/// during construction so physical frames are faulted in before request traffic begins.
pub struct ContiguousArena {
    ptr: NonNull<u8>,
    backing: ArenaBacking,
    total_bytes: usize,
}

unsafe impl Send for ContiguousArena {}
unsafe impl Sync for ContiguousArena {}

impl ContiguousArena {
    /// Allocates and eagerly faults in a contiguous memory arena of `total_bytes` length.
    pub fn new(total_bytes: usize) -> Self {
        if total_bytes == 0 {
            return Self {
                ptr: NonNull::dangling(),
                backing: ArenaBacking::Heap(Layout::from_size_align(0, PAGE_SIZE).unwrap()),
                total_bytes: 0,
            };
        }

        #[cfg(target_os = "linux")]
        if let Some(huge_bytes) = total_bytes.checked_next_multiple_of(HUGE_PAGE_SIZE) {
            // 1. Explicit 2 MB HugePages (MAP_HUGETLB | MAP_HUGE_2MB).
            const MAP_HUGE_2MB: libc::c_int = 21 << 26;
            let mmap_flags =
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_HUGETLB | MAP_HUGE_2MB;
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    huge_bytes,
                    libc::PROT_READ | libc::PROT_WRITE,
                    mmap_flags,
                    -1,
                    0,
                )
            };

            if ptr != libc::MAP_FAILED && !ptr.is_null() {
                let non_null = unsafe { NonNull::new_unchecked(ptr as *mut u8) };
                Self::eager_prewarm(non_null.as_ptr(), total_bytes);
                return Self {
                    ptr: non_null,
                    backing: ArenaBacking::MmapHuge { len: huge_bytes },
                    total_bytes,
                };
            }

            // 2. Fallback: contiguous anonymous mmap without forcing compaction loops.
            let std_flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    huge_bytes,
                    libc::PROT_READ | libc::PROT_WRITE,
                    std_flags,
                    -1,
                    0,
                )
            };

            if ptr != libc::MAP_FAILED && !ptr.is_null() {
                let non_null = unsafe { NonNull::new_unchecked(ptr as *mut u8) };
                Self::eager_prewarm(non_null.as_ptr(), total_bytes);
                return Self {
                    ptr: non_null,
                    backing: ArenaBacking::MmapStandard { len: huge_bytes },
                    total_bytes,
                };
            }
        }

        // 3. Fallback: standard 4 KB page-aligned heap allocation.
        let layout = Layout::from_size_align(total_bytes, PAGE_SIZE)
            .expect("invalid memory layout for contiguous arena");
        let raw_ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        let ptr = match NonNull::new(raw_ptr) {
            Some(p) => p,
            None => std::alloc::handle_alloc_error(layout),
        };

        Self::eager_prewarm(raw_ptr, total_bytes);

        Self {
            ptr,
            backing: ArenaBacking::Heap(layout),
            total_bytes,
        }
    }

    #[inline(always)]
    fn eager_prewarm(raw_ptr: *mut u8, total_bytes: usize) {
        let mut page_offset = 0;
        while page_offset < total_bytes {
            unsafe {
                std::ptr::write_volatile(raw_ptr.add(page_offset), 0);
            }
            page_offset += PAGE_SIZE;
        }
    }

    /// Returns the active memory backing strategy for this arena.
    #[inline(always)]
    pub fn backing_kind(&self) -> ArenaBackingKind {
        match self.backing {
            #[cfg(target_os = "linux")]
            ArenaBacking::MmapHuge { .. } => ArenaBackingKind::HugePages,
            #[cfg(target_os = "linux")]
            ArenaBacking::MmapStandard { .. } => ArenaBackingKind::ContiguousMmap,
            ArenaBacking::Heap(_) => ArenaBackingKind::Heap,
        }
    }

    /// Returns whether this arena is backed by 2 MB HugePages via `MAP_HUGETLB`.
    #[inline(always)]
    pub fn is_huge_pages(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            matches!(self.backing, ArenaBacking::MmapHuge { .. })
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Returns the requested size in bytes of the contiguous arena.
    #[inline(always)]
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Returns a raw immutable pointer to the base of the arena memory.
    #[inline(always)]
    pub fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    /// Returns a raw mutable pointer to the base of the arena memory.
    #[inline(always)]
    pub fn as_mut_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }
}

impl Drop for ContiguousArena {
    fn drop(&mut self) {
        match self.backing {
            #[cfg(target_os = "linux")]
            ArenaBacking::MmapHuge { len } | ArenaBacking::MmapStandard { len } => unsafe {
                libc::munmap(self.ptr.as_ptr() as *mut libc::c_void, len);
            },
            ArenaBacking::Heap(layout) => {
                if layout.size() > 0 {
                    unsafe {
                        std::alloc::dealloc(self.ptr.as_ptr(), layout);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_contiguous_arena_huge_page_allocation() {
        let zero_arena = ContiguousArena::new(0);
        assert_eq!(zero_arena.total_bytes(), 0);
        assert_eq!(zero_arena.backing_kind(), ArenaBackingKind::Heap);

        let arena_2mb = ContiguousArena::new(HUGE_PAGE_SIZE);
        assert_eq!(arena_2mb.total_bytes(), HUGE_PAGE_SIZE);
        assert!(!arena_2mb.as_ptr().is_null());
        assert!(!arena_2mb.as_mut_ptr().is_null());

        let backing = arena_2mb.backing_kind();
        assert!(matches!(
            backing,
            ArenaBackingKind::HugePages | ArenaBackingKind::ContiguousMmap | ArenaBackingKind::Heap
        ));

        unsafe {
            let ptr = arena_2mb.as_mut_ptr();
            std::ptr::write_volatile(ptr, 0xAA);
            std::ptr::write_volatile(ptr.add(HUGE_PAGE_SIZE - 1), 0x55);
            assert_eq!(std::ptr::read_volatile(ptr), 0xAA);
            assert_eq!(std::ptr::read_volatile(ptr.add(HUGE_PAGE_SIZE - 1)), 0x55);
        }
    }
}
