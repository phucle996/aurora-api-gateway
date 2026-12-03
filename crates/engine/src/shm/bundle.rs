use std::ffi::CString;
use std::fs::File;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::ptr::{NonNull, copy_nonoverlapping};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

#[cfg(target_os = "linux")]
pub const BUNDLE_SHM_PATH: &str = "/dev/shm/aurora_bundle.shm";
#[cfg(not(target_os = "linux"))]
pub const BUNDLE_SHM_PATH: &str = "/tmp/aurora_bundle.shm";

const BUNDLE_SHM_MAGIC: u32 = 0x4155_5241;
const BUNDLE_SHM_VERSION: u32 = 5;
const BUNDLE_SHM_HEADER_BYTES: usize = 4096;
const BUNDLE_BANK_BYTES: usize = 4 * 1024 * 1024;
const BUNDLE_SHM_TOTAL_BYTES: usize = BUNDLE_SHM_HEADER_BYTES + 2 * BUNDLE_BANK_BYTES;

static WRITER_LOCK: Mutex<()> = Mutex::new(());

#[repr(C, align(4096))]
struct BundleShmHeader {
    magic: AtomicU32,
    version: AtomicU32,
    seq: AtomicU64,
    active_bank: AtomicU32,
    _reserved: u32,
    bank_len: [AtomicU32; 2],
    bank_crc32: [AtomicU32; 2],
    bank_generation: [AtomicU64; 2],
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

// SAFETY: `ptr` references a read-only `MAP_SHARED` region whose header uses atomic loads.
unsafe impl Send for BundleShmReader {}
// SAFETY: Shared references only inspect `last_seq`; mutable access is required to map or read.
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

    pub fn commit_seq(&mut self, seq: u64) {
        self.last_seq = seq;
    }

    fn ensure_mapped(&mut self) -> Result<&BundleShmHeader, ShmError> {
        if self.ptr.is_none() {
            // SAFETY: `self.path` is a valid NUL-terminated `CString`.
            let fd = unsafe { libc::open(self.path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
            if fd < 0 {
                return Err(ShmError::Io(last_errno()));
            }

            // SAFETY: `libc::stat` is POD and `fd` is an open descriptor.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let rc = unsafe { libc::fstat(fd, &mut st) };
            if rc != 0 || (st.st_size as usize) < BUNDLE_SHM_TOTAL_BYTES {
                // SAFETY: `fd` is open and owned exclusively here.
                unsafe { libc::close(fd) };
                return Err(ShmError::InvalidHeader);
            }

            // SAFETY: `fd` is verified >= `BUNDLE_SHM_TOTAL_BYTES` and mapped read-only.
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
            // SAFETY: `fd` is no longer needed after `mmap`.
            unsafe { libc::close(fd) };

            if mapped == libc::MAP_FAILED {
                return Err(ShmError::Io(last_errno()));
            }

            let ptr = NonNull::new(mapped.cast::<u8>()).ok_or(ShmError::InvalidHeader)?;
            self.ptr = Some(ptr);
        }

        let base = self.ptr.unwrap().as_ptr();
        // SAFETY: `mmap` returns page-aligned (>= 4096) readable memory of size `BUNDLE_SHM_TOTAL_BYTES`.
        let header = unsafe { &*(base as *const BundleShmHeader) };
        if header.magic.load(Ordering::Acquire) != BUNDLE_SHM_MAGIC
            || header.version.load(Ordering::Acquire) != BUNDLE_SHM_VERSION
        {
            return Err(ShmError::InvalidHeader);
        }
        Ok(header)
    }

    pub fn try_read_into(&mut self, out_buf: &mut Vec<u8>) -> ShmReadStatus {
        let header_ptr = match self.ensure_mapped() {
            Ok(h) => h as *const BundleShmHeader,
            Err(_) => return ShmReadStatus::NotReady,
        };
        // SAFETY: `self.ptr` remains mapped for `&mut self` lifetime and header is read-only.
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

        // SAFETY: `b <= 1` and `BUNDLE_SHM_HEADER_BYTES + b * BUNDLE_BANK_BYTES + len <= BUNDLE_SHM_TOTAL_BYTES`.
        let bank_ptr = unsafe {
            self.ptr
                .unwrap()
                .as_ptr()
                .add(BUNDLE_SHM_HEADER_BYTES + b * BUNDLE_BANK_BYTES)
        };

        out_buf.clear();
        out_buf.reserve(len);
        // SAFETY: `out_buf` has >= `len` spare bytes and does not alias the read-only SHM mapping.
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
            // SAFETY: `ptr` was mapped with length `BUNDLE_SHM_TOTAL_BYTES`.
            unsafe {
                libc::munmap(ptr.as_ptr().cast(), BUNDLE_SHM_TOTAL_BYTES);
            }
        }
    }
}

pub struct BundleShmWriter;

impl BundleShmWriter {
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

        // SAFETY: `file` is sized >= `BUNDLE_SHM_TOTAL_BYTES` and locked exclusively under `flock`.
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

        // SAFETY: `mapped` is page-aligned (>= 4096) and valid for `BUNDLE_SHM_TOTAL_BYTES`.
        let header = unsafe { &*(mapped as *const BundleShmHeader) };
        if header.magic.load(Ordering::Acquire) != BUNDLE_SHM_MAGIC
            || header.version.load(Ordering::Acquire) != BUNDLE_SHM_VERSION
        {
            // SAFETY: Exclusive writer lock + `flock` held; zeroing uninitialized 4 KiB header page.
            unsafe {
                std::ptr::write_bytes(mapped.cast::<u8>(), 0, BUNDLE_SHM_HEADER_BYTES);
            }
            header.version.store(BUNDLE_SHM_VERSION, Ordering::Release);
            header.magic.store(BUNDLE_SHM_MAGIC, Ordering::Release);
            fence(Ordering::Release);
        }

        // QUIRK: Preserve odd `seq` across crash recovery so readers keep retrying until bank flip completes.
        let cur_seq = header.seq.load(Ordering::Acquire);
        let recover_odd = (cur_seq & 1) != 0;

        let current_bank = header.active_bank.load(Ordering::Acquire);
        let target_bank = if current_bank == 0 { 1usize } else { 0usize };

        // SAFETY: `target_bank <= 1` and `data.len() <= BUNDLE_BANK_BYTES`; inactive bank has no writers.
        unsafe {
            let target_ptr = mapped
                .cast::<u8>()
                .add(BUNDLE_SHM_HEADER_BYTES + target_bank * BUNDLE_BANK_BYTES);
            copy_nonoverlapping(data.as_ptr(), target_ptr, data.len());
        }

        let crc = crc32fast::hash(data);
        header.bank_len[target_bank].store(data.len() as u32, Ordering::Release);
        header.bank_crc32[target_bank].store(crc, Ordering::Release);
        header.bank_generation[target_bank].store(generation, Ordering::Release);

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
        // SAFETY: `file` holds a valid open file descriptor.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(ShmError::Io(last_errno()));
        }
        Ok(Self(file))
    }
}

impl Drop for FlockGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.0` holds the locked file descriptor acquired in `acquire`.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

struct MmapGuard(*mut u8, usize);

impl Drop for MmapGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` was mapped with length `self.1`.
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
    fn publish_and_read() {
        let path = format!("/tmp/aurora_shm_test_{}.shm", std::process::id());
        let _ = std::fs::remove_file(&path);

        let mut reader = BundleShmReader::new(&path).unwrap();
        let mut buf = Vec::new();
        assert_eq!(reader.try_read_into(&mut buf), ShmReadStatus::NotReady);

        let p1 = br#"{"generation":1}"#;
        let seq1 = BundleShmWriter::publish(&path, 1, p1).unwrap();
        assert_eq!(seq1 & 1, 0);
        assert_eq!(
            reader.try_read_into(&mut buf),
            ShmReadStatus::Updated {
                generation: 1,
                seq: seq1
            }
        );
        assert_eq!(buf.as_slice(), p1);
        reader.commit_seq(seq1);
        assert_eq!(reader.try_read_into(&mut buf), ShmReadStatus::Unchanged);

        let p2 = br#"{"generation":2,"bank":1}"#;
        let seq2 = BundleShmWriter::publish(&path, 2, p2).unwrap();
        assert_eq!(
            reader.try_read_into(&mut buf),
            ShmReadStatus::Updated {
                generation: 2,
                seq: seq2
            }
        );
        assert_eq!(buf.as_slice(), p2);
        reader.commit_seq(seq2);

        let _ = std::fs::remove_file(&path);
    }
}
