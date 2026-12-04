use libc::c_void;

pub const AURORA_ABI_VERSION: u32 = 12;
pub const AURORA_MAX_HEADERS: usize = 64;

pub const AURORA_INGRESS_ALLOW: u32 = 0;
pub const AURORA_INGRESS_RESPOND: u32 = 1;
pub const AURORA_INGRESS_PENDING: u32 = 2;

pub const AURORA_ASYNC_MAX_PENDING: usize = 4096;

pub const AURORA_RESPOND_STATUS: u32 = 0;
pub const AURORA_RESPOND_REDIRECT: u32 = 1;
pub const AURORA_RESPOND_CACHE_HIT: u32 = 2;

pub const AURORA_EGRESS_STAGE_HEAD: u8 = 0;
pub const AURORA_EGRESS_STAGE_BODY: u8 = 1;

pub const AURORA_EGRESS_PASSTHROUGH: u32 = 0;
pub const AURORA_EGRESS_MUTATED: u32 = 1;

pub const AURORA_EGRESS_IN_WEBSOCKET: u8 = 1 << 0;
pub const AURORA_EGRESS_IN_HAS_CONTENT_ENCODING: u8 = 1 << 1;
pub const AURORA_EGRESS_IN_HTTPS: u8 = 1 << 2;

pub const AURORA_HEADER_OP_SET: u8 = 0;
pub const AURORA_HEADER_OP_ADD: u8 = 1;
pub const AURORA_HEADER_OP_REMOVE: u8 = 2;

pub const AURORA_INGRESS_FLAG_BODY: u32 = 1 << 0;
pub const AURORA_INGRESS_FLAG_BODY_SHA256: u32 = 1 << 1;
pub const AURORA_INGRESS_FLAG_REQUIRE_CONTENT_LENGTH: u32 = 1 << 2;
pub const AURORA_INGRESS_FLAG_BODY_LIMIT: u32 = 1 << 3;
pub const AURORA_INGRESS_FLAG_BODY_FULL: u32 = 1 << 4;
pub const AURORA_INGRESS_IN_BODY_TRUNCATED: u32 = 1 << 0;
pub const AURORA_INGRESS_IN_HTTPS: u32 = 1 << 1;
pub const AURORA_INGRESS_IN_HTTP_VER_SHIFT: u32 = 2;
pub const AURORA_INGRESS_IN_HTTP_VER_MASK: u32 = 0x3 << AURORA_INGRESS_IN_HTTP_VER_SHIFT;
pub const AURORA_INGRESS_IN_HTTP_11: u32 = 1 << AURORA_INGRESS_IN_HTTP_VER_SHIFT;
pub const AURORA_INGRESS_IN_HTTP_2: u32 = 2 << AURORA_INGRESS_IN_HTTP_VER_SHIFT;
pub const AURORA_INGRESS_IN_HTTP_3: u32 = 3 << AURORA_INGRESS_IN_HTTP_VER_SHIFT;
pub const AURORA_INGRESS_IN_CHUNKED: u32 = 1 << 4;
pub const AURORA_INGRESS_MAX_BODY_BYTES: usize = 32 * 1024;

pub const AURORA_LOG_FLAG_GATEWAY_RESPONSE: u16 = 1 << 0;
pub const AURORA_LOG_FLAG_TLS: u16 = 1 << 1;
pub const AURORA_LOG_FLAGS_RETRY_SHIFT: u32 = 8;

pub type AuroraSha256Ctx = aurora_plugin::ingress::hmac_auth::canonical::StreamingSha256Storage;

pub type AuroraAllocFn = unsafe extern "C" fn(ctx: *mut c_void, len: usize) -> *mut u8;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AuroraHeader {
    pub name: *const u8,
    pub value: *const u8,
    pub lowcase_name: *const u8,
    pub name_len: u32,
    pub value_len: u32,
    pub op: u8,
    pub _pad: [u8; 3],
}

impl Default for AuroraHeader {
    fn default() -> Self {
        Self {
            name: std::ptr::null(),
            value: std::ptr::null(),
            lowcase_name: std::ptr::null(),
            name_len: 0,
            value_len: 0,
            op: 0,
            _pad: [0; 3],
        }
    }
}

#[repr(C)]
pub struct AuroraIngressInput {
    pub alloc_fn: Option<AuroraAllocFn>,
    pub alloc_ctx: *mut c_void,
    pub in_headers: *const AuroraHeader,
    pub in_headers_count: u32,
    pub in_flags: u32,

    pub client_ip: [u8; 16],
    pub host: *const u8,
    pub host_len: usize,
    pub path: *const u8,
    pub path_len: usize,
    pub method: *const u8,
    pub method_len: usize,
    pub query: *const u8,
    pub query_len: usize,
    pub content_length: u64,
    pub req_body: *const u8,
    pub req_body_len: usize,
    pub req_body_sha256: *const u8,
    pub now_unix_nanos: u64,
    pub request_id: u64,
    pub ja4: u64,
    pub tls_traits: u16,
    pub wire_traits: u16,
    pub _pad_fp: u32,
    pub resume_token: u64,
}

#[repr(C)]
pub struct AuroraIngressOutcome {
    pub action: u32,
    pub respond_kind: u32,
    pub plan_id: u32,
    pub headers_count: u32,
    pub generation: u64,

    pub target_upstream: *const u8,
    pub target_upstream_len: usize,
    pub rewrite_uri: *const u8,
    pub rewrite_path_len: usize,
    pub rewrite_uri_len: usize,

    pub respond_status: u32,
    pub egress_flags: u16,
    pub www_authenticate: u8,
    pub _pad0: u8,
    pub content_type: *const u8,
    pub content_type_len: usize,
    pub respond_body: *const u8,
    pub respond_body_len: usize,
    pub location: *const u8,
    pub location_len: usize,

    pub headers: [AuroraHeader; AURORA_MAX_HEADERS],
    pub pending_id: u64,
}

#[repr(C)]
pub struct AuroraEgressInput {
    pub generation: u64,
    pub plan_id: u32,
    pub upstream_status: u16,
    pub stage: u8,
    pub flags: u8,

    pub req_headers: *const AuroraHeader,
    pub resp_headers: *const AuroraHeader,
    pub req_headers_count: u32,
    pub resp_headers_count: u32,

    pub host: *const u8,
    pub host_len: usize,
    pub path: *const u8,
    pub path_len: usize,
    pub method: *const u8,
    pub method_len: usize,

    pub content_type: *const u8,
    pub content_type_len: usize,
    pub content_length: usize,
    pub accept_encoding: *const u8,
    pub accept_encoding_len: usize,

    pub body: *const u8,
    pub body_len: usize,
    pub alloc_ctx: *mut c_void,
    pub alloc_fn: Option<AuroraAllocFn>,
    pub now_unix_nanos: u64,
}

#[repr(C)]
pub struct AuroraEgressOutcome {
    pub action: u32,
    pub need_body_filter: u32,
    pub max_compress_body_bytes: u32,
    pub headers_count: u32,
    pub headers: [AuroraHeader; AURORA_MAX_HEADERS],
    pub out_body: *mut u8,
    pub out_body_len: usize,
}

#[repr(C)]
pub struct AuroraLogInput {
    pub plan_id: u32,
    pub status: u16,
    pub flags: u16,
    pub duration_ns: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub method: *const u8,
    pub method_len: usize,
    pub host: *const u8,
    pub host_len: usize,
    pub path: *const u8,
    pub path_len: usize,
    pub client_ip: [u8; 16],
    pub request_id: u64,
    pub ingress_time_nanos: u64,
    pub upstream_duration_ns: u64,
    pub gateway_duration_ns: u64,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{offset_of, size_of};

    assert!(size_of::<AuroraHeader>() == 40);
    assert!(size_of::<AuroraSha256Ctx>() == 256);
    assert!(size_of::<AuroraIngressInput>() == 184);
    assert!(size_of::<AuroraIngressOutcome>() == 2688);
    assert!(size_of::<AuroraEgressInput>() == 168);
    assert!(size_of::<AuroraEgressOutcome>() == 2592);
    assert!(size_of::<AuroraLogInput>() == 128);

    assert!(offset_of!(AuroraIngressInput, req_body) == 120);
    assert!(offset_of!(AuroraIngressInput, req_body_sha256) == 136);
    assert!(offset_of!(AuroraIngressInput, now_unix_nanos) == 144);
    assert!(offset_of!(AuroraIngressInput, request_id) == 152);
    assert!(offset_of!(AuroraIngressInput, ja4) == 160);
    assert!(offset_of!(AuroraIngressInput, tls_traits) == 168);
    assert!(offset_of!(AuroraIngressInput, wire_traits) == 170);
    assert!(offset_of!(AuroraIngressInput, resume_token) == 176);
    assert!(offset_of!(AuroraIngressOutcome, headers) == 120);
    assert!(offset_of!(AuroraIngressOutcome, pending_id) == 2680);
    assert!(offset_of!(AuroraEgressInput, body) == 128);
    assert!(offset_of!(AuroraEgressInput, now_unix_nanos) == 160);
    assert!(offset_of!(AuroraEgressOutcome, headers) == 16);
    assert!(offset_of!(AuroraEgressOutcome, out_body) == 2576);
    assert!(offset_of!(AuroraLogInput, request_id) == 96);
    assert!(offset_of!(AuroraLogInput, ingress_time_nanos) == 104);
    assert!(offset_of!(AuroraLogInput, upstream_duration_ns) == 112);
    assert!(offset_of!(AuroraLogInput, gateway_duration_ns) == 120);
};
