//! Aurora Gateway Engine — Core Primitives, Observability, Routing & SHM (`aurora-engine`).

pub mod bitfield;
pub mod buffer;
pub mod catalog;
pub mod clock;
pub mod context;
pub mod decision;
pub mod endpoint;
pub mod hardware;
pub mod header;
pub mod l4;
pub mod l7;
pub mod lifecycle;
pub mod lut;
pub mod protocol;
pub mod radix;
pub mod request;
pub mod request_id;
pub mod shadow;
pub mod shm;
pub mod slab;
pub mod sock;
pub mod streaming;
pub mod tls;
pub mod worker;

pub use context::{
    RequestContext, RequestState, UNASSIGNED_UPSTREAM_ID, UNMATCHED_ROUTE_ID, fnv1a_hash_32,
    ja4_fingerprint_id, ja4_fingerprint_id_bytes,
};
pub use decision::{MAX_BUNDLE_BYTES, MAX_PATH_BYTES, current_unix_ms, current_unix_nano};
pub use endpoint::Endpoint;
pub use header::{
    HEADER_FLAG_BYPASS, HEADER_OP_ADD, HEADER_OP_REMOVE, HEADER_OP_SET, HeaderDirective,
    HeaderDirectiveItem, HeaderKey, HeaderLookupKey, HeaderOpBuf, HeaderView, RawHeader,
    TAG_BYPASS_BIT, TAG_BYTE_BYPASS_BIT, X_REQUEST_ID, X_REQUEST_ID_NAME, fold_tag_hash7,
    header_key,
};
pub use l4::request::{L4Request, TransportProtocol};
pub use l4::response::{L4Action, L4Response};
pub use l7::{Body, L7Request, L7Response, LocalResponse};
pub use lifecycle::{Action, HookPhase, Phase};
pub use lut::{HttpMethod, InternalStatus, PipeKind, StatusSpec, UaFamily, UaOs, WireProtocol};
pub use protocol::ProtocolFamily;
pub use radix::*;
pub use shadow::*;
pub use shm::*;
pub use streaming::StreamingMode;
pub use worker::{
    LaneTaskLoad, WorkerHeartbeats, create_lane_task_load, register_task_weight,
    select_lightest_lane, try_register_task_weight, unregister_task_weight,
};
