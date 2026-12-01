//! Aurora Gateway Engine — Core Primitives, Routing, Hardware & SHM (`aurora-engine`).

pub mod bitfield;
pub mod catalog;
pub mod clock;
pub mod context;
pub mod hardware;
pub mod header;
pub mod l7;
pub mod lifecycle;
pub mod lut;
pub mod radix;
pub mod request_id;
pub mod shm;
pub mod tls;
pub mod worker;

pub use context::{
    RequestState, UNASSIGNED_UPSTREAM_ID, UNMATCHED_ROUTE_ID, ja4_fingerprint_id,
    ja4_fingerprint_id_bytes,
};
pub use header::{
    HEADER_FLAG_BYPASS, HEADER_OP_ADD, HEADER_OP_REMOVE, HEADER_OP_SET, HeaderDirectiveItem,
    HeaderKey, HeaderView, RawHeader, X_REQUEST_ID, X_REQUEST_ID_NAME, header_key,
};
pub use l7::{Body, L7Request, L7Response, LocalResponse};
pub use lifecycle::{Action, Phase};
pub use lut::{HttpMethod, InternalStatus, PipeKind, UaFamily, UaOs, WireProtocol};
pub use radix::*;
pub use shm::*;
pub use worker::{
    LaneTaskLoad, WorkerHeartbeats, create_lane_task_load, register_task_weight,
    select_lightest_lane, try_register_task_weight, unregister_task_weight,
};
