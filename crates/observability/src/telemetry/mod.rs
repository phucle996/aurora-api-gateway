//! Unified Lock-Free 256-Byte Cacheline Telemetry Subsystem (`aurora_observability::telemetry`).
//!
//! Feeds both access log shippers and distributed trace exporters from a single core-local emit path:
//! - `record`: Canonical 256-byte (`#[repr(C, align(64))]`) pure-integer [`TelemetryRecord`] with
//!   trace fields packed in Cache Line 0 (`0..64` B) and client/URL metadata in Cache Lines 1..3.
//! - `arena`: Pre-faulted 2 MB HugePage / contiguous `mmap` backing [`ContiguousArena`].
//! - `ring`: 2 MB HugePage / contiguous `mmap`, 64-byte aligned per-core [`SpscTelemetryRing`] with
//!   Non-Temporal streaming stores on Frontline push and L2/L3 `_MM_HINT_T1` prefetching on Shadow drain.
//! - `pool`: Pre-allocated rotating [`TelemetryBatchPool`] managed via shared `leases` refcount.
//! - `shm`: Cross-process `MAP_SHARED | MAP_ANON` SWMR seqlock broadcast [`SharedTelemetryArena`].
//! - `store`: Multi-exporter fan-out [`TelemetryStore`] delivering leased [`TelemetryBatch`] handles.

mod arena;
mod pool;
mod record;
mod ring;
mod shm;
mod store;

pub use arena::{ArenaBackingKind, ContiguousArena, HUGE_PAGE_SIZE};

pub use pool::{
    AcquiredSlot, DEFAULT_BATCH_CAPACITY, MAX_SUBPOOLS, MIN_BATCH_CAPACITY, MIN_SUBPOOLS,
    PooledTelemetryBatch, SINGLE_CORE_FLOOR_BATCH_CAPACITY, SUBPOOL_BATCHES, TelemetryBatch,
    TelemetryBatchPool, TelemetryBatchSlot, compute_telemetry_pool_geometry,
};
pub use record::{BATCH_FLAG_HAS_ERRORS, MAX_URL_BYTES, TelemetryBatchSummary, TelemetryRecord};
pub use ring::{DEFAULT_CORE_RING_CAPACITY, SpscTelemetryRing};
pub use shm::{
    SHARED_TELEMETRY_RING_CAPACITY, SharedTelemetryArena, TELEMETRY_SHM_MAGIC,
    TELEMETRY_SHM_VERSION,
};
pub use store::{
    BatchThresholdFuture, DEFAULT_BATCH_TRIGGER_THRESHOLD, TelemetryStore, TelemetrySubscriber,
    global_telemetry_store, init_global_telemetry_store,
};
pub use aurora_engine::lut::ip::{encode_ip_u128, encode_upstream_ip_u32};
