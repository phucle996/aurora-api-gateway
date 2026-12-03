//! A/B Double-Buffered Shared Memory with Seqlock & CRC32 Integrity (`shm::bundle`).
//!
//! Eliminates torn reads, in-place corruption, and TOCTOU races present in v4:
//! - Writers serialize via intra-process mutex + OS `flock(LOCK_EX)` and write ONLY into the inactive bank.
//! - Readers inspect `seq` (odd = write in progress), copy bytes out of the active bank into a local buffer,
//!   verify `seq` stability (`fence(Acquire)`), and verify `crc32fast::hash`.

use std::ffi::CString;
use std::fs::File;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::ptr::{NonNull, copy_nonoverlapping};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

/// Canonical node-local A/B SHM file shared by `aurora-control-worker` and NGINX workers.
#[cfg(target_os = "linux")]
pub const BUNDLE_SHM_PATH: &str = "/dev/shm/aurora_bundle.shm";
/// Non-Linux workstation fallback (`macOS` / `BSD`) where `/dev/shm` tmpfs is absent.
#[cfg(not(target_os = "linux"))]
pub const BUNDLE_SHM_PATH: &str = "/tmp/aurora_bundle.shm";
pub const BUNDLE_SHM_MAGIC: u32 = 0x4155_5241; // "AURA"
pub const BUNDLE_SHM_VERSION: u32 = 5;
pub const BUNDLE_SHM_HEADER_BYTES: usize = 4096;
pub const BUNDLE_BANK_BYTES: usize = 4 * 1024 * 1024; // 4 MiB per bank
pub const BUNDLE_SHM_TOTAL_BYTES: usize = BUNDLE_SHM_HEADER_BYTES + 2 * BUNDLE_BANK_BYTES;

static WRITER_LOCK: Mutex<()> = Mutex::new(());

#[repr(C, align(4096))]
pub struct BundleShmHeader {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    /// Seqlock counter: odd means a bank switch is in progress; even means quiescent.
    pub seq: AtomicU64,
    /// Currently readable bank index (0 or 1).
    pub active_bank: AtomicU32,
    pub _reserved: u32,
    pub bank_len: [AtomicU32; 2],
    pub bank_crc32: [AtomicU32; 2],
    pub bank_generation: [AtomicU64; 2],
}

const _: () = assert!(std::mem::size_of::<BundleShmHeader>() == BUNDLE_SHM_HEADER_BYTES);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShmReadStatus {
    Updated { generation: u64, seq: u64 },
    Unchanged,
    BusyRetry,
    CorruptRetry,
    NotReady,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ShmError {
    InvalidPath,
    TooLarge,
    Io(i32),
    InvalidHeader,
}

pub struct BundleShmReader {
    path: CString,
    ptr: Option<NonNull<u8>>,
    last_seq: u64,
}

// Safety: Mapped read-only pages and atomic reads inside SHM header are Send+Sync.
unsafe impl Send for BundleShmReader {}
unsafe impl Sync for BundleShmReader {}

impl BundleShmReader {
    pub fn new(path: &str) -> Result<Self, ShmError> {
        let c_path = CString::new(path).map_err(|_| ShmError::InvalidPath)?;
        let mut reader = Self {
            path: c_path,
            ptr: None,
            last_seq: 0,
        };
        let _ = reader.ensure_mapped();
        Ok(reader)
    }

    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// Commits the last synchronized seqlock sequence only after downstream compilation succeeds.
    pub fn commit_seq(&mut self, seq: u64) {
        self.last_seq = seq;
    }

    fn ensure_mapped(&mut self) -> Result<&BundleShmHeader, ShmError> {
        if self.ptr.is_none() {
            let fd = unsafe {
                libc::open(
                    self.path.as_ptr(),
                    libc::O_RDONLY | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                return Err(ShmError::Io(last_errno()));
            }

            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let rc = unsafe { libc::fstat(fd, &mut st) };
            if rc != 0 || (st.st_size as usize) < BUNDLE_SHM_TOTAL_BYTES {
                unsafe { libc::close(fd) };
                return Err(ShmError::InvalidHeader);
            }

            let mapped = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    BUNDLE_SHM_TOTAL_BYTES,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    fd,
                    0,
                )
            };
            unsafe { libc::close(fd) };

            if mapped == libc::MAP_FAILED {
                return Err(ShmError::Io(last_errno()));
            }

            let ptr = NonNull::new(mapped.cast::<u8>()).ok_or(ShmError::InvalidHeader)?;
            self.ptr = Some(ptr);
        }

        let base = self.ptr.unwrap().as_ptr();
        let header = unsafe { &*(base as *const BundleShmHeader) };
        if header.magic.load(Ordering::Acquire) != BUNDLE_SHM_MAGIC
            || header.version.load(Ordering::Acquire) != BUNDLE_SHM_VERSION
        {
            return Err(ShmError::InvalidHeader);
        }
        Ok(header)
    }

    /// Reads the latest snapshot bytes into `out_buf` if `seq` changed and passes seqlock + CRC32 checks.
    /// Does NOT advance `last_seq`; caller invokes `commit_seq(seq)` after applying the bundle cleanly.
    pub fn try_read_into(&mut self, out_buf: &mut Vec<u8>) -> ShmReadStatus {
        let header_ptr = match self.ensure_mapped() {
            Ok(h) => h as *const BundleShmHeader,
            Err(_) => return ShmReadStatus::NotReady,
        };
        let header = unsafe { &*header_ptr };

        let s1 = header.seq.load(Ordering::Acquire);
        if s1 == 0 {
            return ShmReadStatus::NotReady;
        }
        if (s1 & 1) != 0 {
            return ShmReadStatus::BusyRetry;
        }
        if s1 == self.last_seq {
            return ShmReadStatus::Unchanged;
        }

        let bank = header.active_bank.load(Ordering::Acquire);
        if bank > 1 {
            return ShmReadStatus::CorruptRetry;
        }
        let b = bank as usize;
        let len = header.bank_len[b].load(Ordering::Acquire) as usize;
        let expected_crc = header.bank_crc32[b].load(Ordering::Acquire);
        let generation = header.bank_generation[b].load(Ordering::Acquire);

        if len == 0 || len > BUNDLE_BANK_BYTES {
            return ShmReadStatus::CorruptRetry;
        }

        let bank_ptr = unsafe {
            self.ptr
                .unwrap()
                .as_ptr()
                .add(BUNDLE_SHM_HEADER_BYTES + b * BUNDLE_BANK_BYTES)
        };

        out_buf.clear();
        out_buf.reserve(len);
        // Copy out to local heap first so parsing never observes SHM pages directly (zero TOCTOU).
        unsafe {
            copy_nonoverlapping(bank_ptr, out_buf.as_mut_ptr(), len);
            out_buf.set_len(len);
        }

        fence(Ordering::Acquire);
        let s2 = header.seq.load(Ordering::Acquire);
        if s1 != s2 {
            out_buf.clear();
            return ShmReadStatus::BusyRetry;
        }

        if crc32fast::hash(out_buf) != expected_crc {
            out_buf.clear();
            return ShmReadStatus::CorruptRetry;
        }

        ShmReadStatus::Updated {
            generation,
            seq: s2,
        }
    }
}

impl Drop for BundleShmReader {
    fn drop(&mut self) {
        if let Some(ptr) = self.ptr.take() {
            unsafe {
                libc::munmap(ptr.as_ptr().cast(), BUNDLE_SHM_TOTAL_BYTES);
            }
        }
    }
}

pub struct BundleShmWriter;

impl BundleShmWriter {
    /// Atomically publishes a compiled snapshot buffer to the inactive SHM bank and flips `active_bank`.
    pub fn publish(path: &str, generation: u64, data: &[u8]) -> Result<u64, ShmError> {
        if data.is_empty() || data.len() > BUNDLE_BANK_BYTES {
            return Err(ShmError::TooLarge);
        }

        let _guard = WRITER_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o644)
            .open(path)
            .map_err(|e| ShmError::Io(e.raw_os_error().unwrap_or(libc::EIO)))?;

        let flock_guard = FlockGuard::acquire(&file)?;

        let current_len = file
            .metadata()
            .map_err(|e| ShmError::Io(e.raw_os_error().unwrap_or(libc::EIO)))?
            .len();
        if (current_len as usize) < BUNDLE_SHM_TOTAL_BYTES {
            file.set_len(BUNDLE_SHM_TOTAL_BYTES as u64)
                .map_err(|e| ShmError::Io(e.raw_os_error().unwrap_or(libc::EIO)))?;
        }

        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                BUNDLE_SHM_TOTAL_BYTES,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(ShmError::Io(last_errno()));
        }
        let _mmap_guard = MmapGuard(mapped.cast::<u8>(), BUNDLE_SHM_TOTAL_BYTES);

        let header = unsafe { &*(mapped as *const BundleShmHeader) };
        if header.magic.load(Ordering::Acquire) != BUNDLE_SHM_MAGIC
            || header.version.load(Ordering::Acquire) != BUNDLE_SHM_VERSION
        {
            unsafe {
                std::ptr::write_bytes(mapped.cast::<u8>(), 0, BUNDLE_SHM_HEADER_BYTES);
            }
            header.version.store(BUNDLE_SHM_VERSION, Ordering::Release);
            header.magic.store(BUNDLE_SHM_MAGIC, Ordering::Release);
            fence(Ordering::Release);
        }

        // Preserve odd seq across crash recovery so concurrent readers keep seeing BusyRetry until bank switch completes.
        let cur_seq = header.seq.load(Ordering::Acquire);
        let recover_odd = (cur_seq & 1) != 0;

        let current_bank = header.active_bank.load(Ordering::Acquire);
        let target_bank = if current_bank == 0 { 1usize } else { 0usize };

        let target_ptr = unsafe {
            mapped
                .cast::<u8>()
                .add(BUNDLE_SHM_HEADER_BYTES + target_bank * BUNDLE_BANK_BYTES)
        };
        unsafe {
            copy_nonoverlapping(data.as_ptr(), target_ptr, data.len());
        }

        let crc = crc32fast::hash(data);
        header.bank_len[target_bank].store(data.len() as u32, Ordering::Release);
        header.bank_crc32[target_bank].store(crc, Ordering::Release);
        header.bank_generation[target_bank].store(generation, Ordering::Release);

        // Odd -> flip active bank -> even.
        if !recover_odd {
            header.seq.store(cur_seq.wrapping_add(1), Ordering::Release);
            fence(Ordering::AcqRel);
        }
        header
            .active_bank
            .store(target_bank as u32, Ordering::Release);
        let new_seq = if recover_odd {
            cur_seq.wrapping_add(1)
        } else {
            cur_seq.wrapping_add(2)
        };
        header.seq.store(new_seq, Ordering::Release);

        drop(flock_guard);
        Ok(new_seq)
    }
}

struct FlockGuard<'a>(&'a File);

impl<'a> FlockGuard<'a> {
    fn acquire(file: &'a File) -> Result<Self, ShmError> {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(ShmError::Io(last_errno()));
        }
        Ok(Self(file))
    }
}

impl Drop for FlockGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

struct MmapGuard(*mut u8, usize);

impl Drop for MmapGuard {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.0.cast(), self.1);
        }
    }
}

#[inline]
fn last_errno() -> i32 {
    std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_shm_ab_double_buffer_publish_and_read() {
        let path = format!(
            "/tmp/aurora_v5_shm_test_{}.shm",
            std::process::id()
        );
        let _ = std::fs::remove_file(&path);

        let mut reader = BundleShmReader::new(&path).unwrap();
        let mut buf = Vec::new();
        assert_eq!(reader.try_read_into(&mut buf), ShmReadStatus::NotReady);

        let payload1 = br#"{"version":5,"generation":1}"#;
        let seq1 = BundleShmWriter::publish(&path, 1, payload1).unwrap();
        assert_eq!(seq1 % 2, 0);

        let status1 = reader.try_read_into(&mut buf);
        assert_eq!(status1, ShmReadStatus::Updated { generation: 1, seq: seq1 });
        assert_eq!(buf.as_slice(), payload1);
        reader.commit_seq(seq1);

        assert_eq!(reader.try_read_into(&mut buf), ShmReadStatus::Unchanged);

        let payload2 = br#"{"version":5,"generation":2,"extra":"second-bank"}"#;
        let seq2 = BundleShmWriter::publish(&path, 2, payload2).unwrap();
        let status2 = reader.try_read_into(&mut buf);
        assert_eq!(status2, ShmReadStatus::Updated { generation: 2, seq: seq2 });
        assert_eq!(buf.as_slice(), payload2);
        reader.commit_seq(seq2);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn proof_engine_bug_odd_seq_crash_recovery_no_intermediate_even() {
        let path = format!(
            "/tmp/aurora_v5_shm_recovery_test_{}.shm",
            std::process::id()
        );
        let _ = std::fs::remove_file(&path);

        let p1 = br#"{"generation":10}"#;
        let seq1 = BundleShmWriter::publish(&path, 10, p1).unwrap();
        assert_eq!(seq1, 2);

        // Simulate a writer that crashed mid-publish after advancing seq to 3 (odd).
        {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            let mapped = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    BUNDLE_SHM_TOTAL_BYTES,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    file.as_raw_fd(),
                    0,
                )
            };
            assert_ne!(mapped, libc::MAP_FAILED);
            let header = unsafe { &*(mapped as *const BundleShmHeader) };
            header.seq.store(3, Ordering::Release);
            unsafe { libc::munmap(mapped, BUNDLE_SHM_TOTAL_BYTES) };
        }

        let p2 = br#"{"generation":20}"#;
        let recovered_seq = BundleShmWriter::publish(&path, 20, p2).unwrap();
        // Recovery from odd seq=3 must complete directly to seq=4 without stepping through 4->5->6.
        assert_eq!(recovered_seq, 4);

        let mut reader = BundleShmReader::new(&path).unwrap();
        let mut buf = Vec::new();
        assert_eq!(
            reader.try_read_into(&mut buf),
            ShmReadStatus::Updated {
                generation: 20,
                seq: 4
            }
        );
        assert_eq!(buf.as_slice(), p2);
        let _ = std::fs::remove_file(&path);
    }
}
