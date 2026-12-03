pub mod counter;
pub mod global;
pub mod shm;
pub mod slot;
pub mod snapshot;
pub mod store;
pub mod types;

pub use counter::{GATEWAY_COUNTERS_LEN, add_gateway_counters, add_http_status_counts};
pub use global::GlobalMetrics;
pub use shm::{METRICS_SHM_MAGIC, METRICS_SHM_VERSION, SharedMetricsArena};
pub use slot::{
    GatewaySlot, IDX_BYTES_IN, IDX_BYTES_OUT, IDX_COMPRESSION_BYTES_SAVED, IDX_GW_DUR_BASE,
    IDX_REQ_DUR_BASE, IDX_UP_DUR_BASE,
};
pub use snapshot::{GatewaySnapshot, GlobalSnapshot, LatencyHistogramSnapshot, MetricsSnapshot};
pub use store::{
    MAX_METRIC_WORKERS, MetricsStore, current_worker_lane, global_metrics, global_metrics_ref,
    init_global_metrics, set_current_worker_lane,
};
pub use types::{
    HTTP_STATUS_ARRAY_LEN, HTTP_STATUS_MAX, HTTP_STATUS_MIN, HTTP_STATUS_OTHER_IDX,
    HTTP_STATUS_SLOTS, RequestMetricsSample, ResponseSource, STATUS_MASK_WORDS,
    http_status_to_slot, slot_to_http_status,
};
