mod pool;
mod record;
mod shm;
mod store;

pub use aurora_engine::lut::ip::{encode_ip_u128, encode_upstream_ip_u32};
pub use pool::{
    AcquiredSlot, DEFAULT_BATCH_CAPACITY, MAX_SUBPOOLS, MIN_BATCH_CAPACITY, MIN_SUBPOOLS,
    PooledTelemetryBatch, SINGLE_CORE_FLOOR_BATCH_CAPACITY, SUBPOOL_BATCHES, TelemetryBatch,
    TelemetryBatchPool, TelemetryBatchSlot, compute_telemetry_pool_geometry,
};
pub use record::{MAX_URL_BYTES, TelemetryRecord};
pub use shm::{
    SHARED_TELEMETRY_RING_CAPACITY, SharedTelemetryArena, TELEMETRY_SHM_MAGIC,
    TELEMETRY_SHM_VERSION,
};
pub use store::{
    BatchThresholdFuture, DEFAULT_BATCH_TRIGGER_THRESHOLD, TelemetryStore, TelemetrySubscriber,
    global_telemetry_store, init_global_telemetry_store,
};
