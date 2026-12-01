//! Aurora Gateway Shared Memory (SHM) Substrate (`shm`).
//!
//! Uses A/B double-buffered SHM with seqlock and CRC32 verification (`bundle.rs`).

pub mod bundle;

pub use bundle::{
    BUNDLE_BANK_BYTES, BUNDLE_SHM_HEADER_BYTES, BUNDLE_SHM_MAGIC, BUNDLE_SHM_PATH,
    BUNDLE_SHM_TOTAL_BYTES, BUNDLE_SHM_VERSION, BundleShmHeader, BundleShmReader, BundleShmWriter,
    ShmError, ShmReadStatus,
};
