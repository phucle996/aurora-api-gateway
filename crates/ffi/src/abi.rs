//! C ABI v5 Definitions & Helpers (`aurora_ffi::abi`).

use aurora_engine::header::{
    HEADER_OP_REMOVE, HeaderDirectiveItem, HeaderView, RawHeader,
};
use libc::c_void;
use std::mem::MaybeUninit;
use std::slice;

pub const AURORA_ABI_VERSION: u32 = 5;
pub const AURORA_MAX_HEADERS: usize = 64;

pub const AURORA_INGRESS_ALLOW: u32 = 0;
pub const AURORA_INGRESS_RESPOND: u32 = 1;

pub const AURORA_RESPOND_STATUS: u32 = 0;
pub const AURORA_RESPOND_REDIRECT: u32 = 1;
pub const AURORA_RESPOND_CACHE_HIT: u32 = 2;

pub const AURORA_EGRESS_STAGE_HEAD: u32 = 0;
pub const AURORA_EGRESS_STAGE_BODY: u32 = 1;

pub const AURORA_EGRESS_PASSTHROUGH: u32 = 0;
pub const AURORA_EGRESS_MUTATED: u32 = 1;

pub const AURORA_COMP_NONE: u32 = 0;
pub const AURORA_COMP_ZSTD: u32 = 1;
pub const AURORA_COMP_BR: u32 = 2;
pub const AURORA_COMP_GZIP: u32 = 3;

pub const AURORA_HEADER_OP_SET: u8 = 0;
pub const AURORA_HEADER_OP_ADD: u8 = 1;
pub const AURORA_HEADER_OP_REMOVE: u8 = 2;

pub const AURORA_INGRESS_FLAG_BODY: u32 = 1 << 0;
pub const AURORA_INGRESS_FLAG_BODY_SHA256: u32 = 1 << 1;
pub const AURORA_INGRESS_MAX_BODY_BYTES: usize = 32 * 1024;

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
    pub _pad0: u32,

    pub client_ip: *const u8,
    pub client_ip_len: usize,
    pub host: *const u8,
    pub host_len: usize,
    pub path: *const u8,
    pub path_len: usize,
    pub method: *const u8,
    pub method_len: usize,
    pub query: *const u8,
    pub query_len: usize,
    pub content_length: u64,
    pub header_length: u64,
    pub is_https: u32,
    pub is_websocket: u32,
    pub is_subrequest: u32,
    pub random_seed: u32,
    pub now_ms: u64,
    pub req_body: *const u8,
    pub req_body_len: usize,
    pub req_body_sha256: *const u8,
}

#[repr(C)]
pub struct AuroraIngressOutcome {
    pub action: u32,
    pub respond_kind: u32,
    pub plan_id: u32,
    pub egress_flags: u16,
    pub _pad0: u16,
    pub generation: u64,

    pub target_upstream: *const u8,
    pub target_upstream_len: usize,
    pub rewrite_uri: *const u8,
    pub rewrite_uri_len: usize,
    pub rate_limit_bytes_per_sec: u64,
    pub conn_token: u64,
    pub request_id: u64,
    pub ingress_time_nanos: u64,

    pub respond_status: u32,
    pub www_authenticate: u32,
    pub content_type: *const u8,
    pub content_type_len: usize,
    pub respond_body: *const u8,
    pub respond_body_len: usize,
    pub location: *const u8,
    pub location_len: usize,
    pub cache_pin_ptr: *mut c_void,

    pub headers_count: u32,
    pub _pad1: u32,
    pub headers: [AuroraHeader; AURORA_MAX_HEADERS],
}

#[repr(C)]
pub struct AuroraEgressInput {
    pub stage: u32,
    pub plan_id: u32,
    pub generation: u64,
    pub upstream_status: u32,
    pub is_websocket: u32,
    pub has_content_encoding: u32,
    pub _pad0: u32,

    pub req_headers: *const AuroraHeader,
    pub req_headers_count: u32,
    pub _pad1: u32,
    pub resp_headers: *const AuroraHeader,
    pub resp_headers_count: u32,
    pub _pad2: u32,

    pub host: *const u8,
    pub host_len: usize,
    pub path: *const u8,
    pub path_len: usize,
    pub method: *const u8,
    pub method_len: usize,
    pub query: *const u8,
    pub query_len: usize,

    pub content_type: *const u8,
    pub content_type_len: usize,
    pub content_length: usize,
    pub accept_encoding: *const u8,
    pub accept_encoding_len: usize,
    pub cache_control: *const u8,
    pub cache_control_len: usize,
    pub etag: *const u8,
    pub etag_len: usize,
    pub req_origin: *const u8,
    pub req_origin_len: usize,

    pub body: *const u8,
    pub body_len: usize,
    pub is_last_chunk: u32,
    pub compression_algo: u32,
    pub now_ms: u64,
    pub alloc_ctx: *mut c_void,
    pub alloc_fn: Option<AuroraAllocFn>,
}

#[repr(C)]
pub struct AuroraEgressOutcome {
    pub action: u32,
    pub compression_algo: u32,
    pub need_body_filter: u32,
    pub should_cache_body: u32,
    pub max_compress_body_bytes: u32,
    pub headers_count: u32,
    pub headers: [AuroraHeader; AURORA_MAX_HEADERS],
    pub content_encoding: *const u8,
    pub content_encoding_len: usize,
    pub out_body: *mut u8,
    pub out_body_len: usize,
}

#[repr(C)]
pub struct AuroraLogInput {
    pub generation: u64,
    pub plan_id: u32,
    pub status: u16,
    pub _pad0: u16,
    pub duration_us: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub method: *const u8,
    pub method_len: usize,
    pub host: *const u8,
    pub host_len: usize,
    pub path: *const u8,
    pub path_len: usize,
    pub client_ip: *const u8,
    pub client_ip_len: usize,
    pub request_id: u64,
    pub ingress_time_nanos: u64,
}

#[inline]
pub(crate) unsafe fn c_slice<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(ptr, len) }
    }
}

#[inline]
pub(crate) unsafe fn alloc_and_copy(
    ctx: *mut c_void,
    alloc_fn: Option<AuroraAllocFn>,
    bytes: &[u8],
) -> (*const u8, usize) {
    if bytes.is_empty() {
        return (std::ptr::null(), 0);
    }
    let Some(alloc) = alloc_fn else {
        return (std::ptr::null(), 0);
    };
    let dst = unsafe { alloc(ctx, bytes.len()) };
    if dst.is_null() {
        return (std::ptr::null(), 0);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
    }
    (dst as *const u8, bytes.len())
}

pub(crate) const AURORA_RAW_HEADER_STACK_CAP: usize = AURORA_MAX_HEADERS + 4;

/// Populates stack `MaybeUninit<RawHeader>` slots directly from C pointers without
/// heap allocation or copying header bytes.
pub(crate) unsafe fn load_raw_headers<'a, const CAP: usize>(
    ptr: *const AuroraHeader,
    count: u32,
    dst: &mut [MaybeUninit<RawHeader<'a>>; CAP],
) -> usize {
    let n = (count as usize).min(CAP);
    if ptr.is_null() || n == 0 {
        return 0;
    }
    let items = unsafe { slice::from_raw_parts(ptr, n) };
    let mut out_len = 0usize;
    for h in items {
        let name = unsafe { c_slice(h.name, h.name_len as usize) };
        if name.is_empty() {
            continue;
        }
        let lowcase = if h.lowcase_name.is_null() {
            &[][..]
        } else {
            unsafe { slice::from_raw_parts(h.lowcase_name, name.len()) }
        };
        let value = unsafe { c_slice(h.value, h.value_len as usize) };
        dst[out_len].write(RawHeader::with_lowcase(name, lowcase, value));
        out_len += 1;
    }
    out_len
}

#[inline]
pub(crate) fn has_raw_header(
    base: &[MaybeUninit<RawHeader<'_>>],
    len: usize,
    lower_name: &[u8],
) -> bool {
    for slot in &base[..len] {
        // SAFETY: Slots in 0..len were initialized by `load_raw_headers` or `push_synthetic_raw_header`.
        let h = unsafe { slot.assume_init_ref() };
        if h.lowcase_name.len() == lower_name.len() {
            if h.lowcase_name == lower_name {
                return true;
            }
        } else if h.name.len() == lower_name.len() && h.name.eq_ignore_ascii_case(lower_name) {
            return true;
        }
    }
    false
}

#[inline]
pub(crate) fn push_synthetic_raw_header<'a, const CAP: usize>(
    dst: &mut [MaybeUninit<RawHeader<'a>>; CAP],
    len: &mut usize,
    lower_name: &'static [u8],
    value: &'a [u8],
) {
    if value.is_empty() || *len >= CAP || has_raw_header(dst, *len, lower_name) {
        return;
    }
    dst[*len].write(RawHeader::with_lowcase(lower_name, lower_name, value));
    *len += 1;
}

#[inline]
pub(crate) fn raw_headers_view<'a>(
    dst: &'a [MaybeUninit<RawHeader<'a>>],
    len: usize,
) -> HeaderView<'a> {
    // SAFETY: Caller guarantees slots 0..len were initialized and outlive the returned HeaderView.
    let base = unsafe { slice::from_raw_parts(dst.as_ptr().cast::<RawHeader<'a>>(), len) };
    HeaderView::new(base)
}

pub(crate) unsafe fn emit_directives<'a>(
    ctx: *mut c_void,
    alloc_fn: Option<AuroraAllocFn>,
    iter: impl Iterator<Item = HeaderDirectiveItem<'a>>,
    dst: &mut [AuroraHeader; AURORA_MAX_HEADERS],
    count_out: &mut u32,
) {
    let mut n = 0usize;
    for item in iter {
        if n >= AURORA_MAX_HEADERS {
            break;
        }
        let (np, nl) = unsafe { alloc_and_copy(ctx, alloc_fn, item.name) };
        if np.is_null() {
            continue;
        }
        let (vp, vl) = if item.op == HEADER_OP_REMOVE {
            (std::ptr::null(), 0)
        } else {
            let (p, l) = unsafe { alloc_and_copy(ctx, alloc_fn, item.value) };
            if !item.value.is_empty() && p.is_null() {
                continue;
            }
            (p, l)
        };
        dst[n] = AuroraHeader {
            name: np,
            value: vp,
            lowcase_name: np,
            name_len: nl as u32,
            value_len: vl as u32,
            op: item.op,
            _pad: [0; 3],
        };
        n += 1;
    }
    *count_out = n as u32;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn test_abi_struct_layout() {
        assert_eq!(size_of::<AuroraHeader>(), 40);
        assert_eq!(size_of::<AuroraSha256Ctx>(), 256);
        assert_eq!(size_of::<AuroraIngressInput>(), 176);
        assert_eq!(size_of::<AuroraIngressOutcome>(), 2720);
        assert_eq!(size_of::<AuroraEgressInput>(), 264);
        assert_eq!(size_of::<AuroraEgressOutcome>(), 2616);
        assert_eq!(size_of::<AuroraLogInput>(), 120);

        assert_eq!(offset_of!(AuroraIngressInput, req_body), 152);
        assert_eq!(offset_of!(AuroraIngressInput, req_body_sha256), 168);
        assert_eq!(offset_of!(AuroraIngressOutcome, request_id), 72);
        assert_eq!(offset_of!(AuroraIngressOutcome, ingress_time_nanos), 80);
        assert_eq!(offset_of!(AuroraIngressOutcome, headers), 160);
        assert_eq!(offset_of!(AuroraEgressInput, body), 216);
        assert_eq!(offset_of!(AuroraEgressOutcome, headers), 24);
        assert_eq!(offset_of!(AuroraLogInput, request_id), 104);
        assert_eq!(offset_of!(AuroraLogInput, ingress_time_nanos), 112);
    }

    unsafe extern "C" fn vec_test_alloc(ctx: *mut c_void, len: usize) -> *mut u8 {
        let arena = unsafe { &mut *(ctx as *mut Vec<Vec<u8>>) };
        let mut buf = vec![0u8; len];
        let ptr = buf.as_mut_ptr();
        arena.push(buf);
        ptr
    }

    #[test]
    fn test_zero_copy_raw_headers_and_directives() {
        let in_hdrs = [
            AuroraHeader {
                name: b"X-Tenant-Id".as_ptr(),
                value: b"acme".as_ptr(),
                lowcase_name: b"x-tenant-id".as_ptr(),
                name_len: 11,
                value_len: 4,
                op: AURORA_HEADER_OP_SET,
                _pad: [0; 3],
            },
            AuroraHeader {
                name: b"X-Fallback".as_ptr(),
                value: b"yes".as_ptr(),
                lowcase_name: std::ptr::null(),
                name_len: 10,
                value_len: 3,
                op: AURORA_HEADER_OP_SET,
                _pad: [0; 3],
            },
        ];

        let mut raw_buf: [MaybeUninit<RawHeader<'_>>; AURORA_RAW_HEADER_STACK_CAP] =
            [const { MaybeUninit::uninit() }; AURORA_RAW_HEADER_STACK_CAP];
        let mut raw_len = unsafe { load_raw_headers(in_hdrs.as_ptr(), 2, &mut raw_buf) };
        push_synthetic_raw_header(&mut raw_buf, &mut raw_len, b"x-tenant-id", b"ignored");
        push_synthetic_raw_header(&mut raw_buf, &mut raw_len, b"host", b"api.local");
        assert_eq!(raw_len, 3);

        let mut view = raw_headers_view(&raw_buf, raw_len);
        assert_eq!(view.get("x-tenant-id"), Some(&b"acme"[..]));
        assert_eq!(view.get("X-FALLBACK"), Some(&b"yes"[..]));
        assert_eq!(view.get("host"), Some(&b"api.local"[..]));

        view.insert("x-tag", b"v1");
        view.append("x-tag", b"v2");
        view.remove("x-fallback");
        view.insert_bypass("retry-after", b"60");

        let mut arena: Vec<Vec<u8>> = Vec::new();
        let mut out_hdrs = [AuroraHeader::default(); AURORA_MAX_HEADERS];
        let mut out_cnt = 0u32;

        unsafe {
            emit_directives(
                (&raw mut arena).cast(),
                Some(vec_test_alloc),
                view.non_bypass_directives(),
                &mut out_hdrs,
                &mut out_cnt,
            );
        }
        assert_eq!(out_cnt, 3);
        unsafe {
            assert_eq!(c_slice(out_hdrs[0].name, out_hdrs[0].name_len as usize), b"x-tag");
            assert_eq!(c_slice(out_hdrs[0].value, out_hdrs[0].value_len as usize), b"v1");
            assert_eq!(out_hdrs[0].op, AURORA_HEADER_OP_SET);
            assert_eq!(c_slice(out_hdrs[1].name, out_hdrs[1].name_len as usize), b"x-tag");
            assert_eq!(c_slice(out_hdrs[1].value, out_hdrs[1].value_len as usize), b"v2");
            assert_eq!(out_hdrs[1].op, AURORA_HEADER_OP_ADD);
            assert_eq!(c_slice(out_hdrs[2].name, out_hdrs[2].name_len as usize), b"x-fallback");
            assert!(out_hdrs[2].value.is_null());
            assert_eq!(out_hdrs[2].op, AURORA_HEADER_OP_REMOVE);
        }

        let mut bypass_cnt = 0u32;
        unsafe {
            emit_directives(
                (&raw mut arena).cast(),
                Some(vec_test_alloc),
                view.bypass_directives(),
                &mut out_hdrs,
                &mut bypass_cnt,
            );
        }
        assert_eq!(bypass_cnt, 1);
        unsafe {
            assert_eq!(
                c_slice(out_hdrs[0].name, out_hdrs[0].name_len as usize),
                b"retry-after"
            );
            assert_eq!(
                c_slice(out_hdrs[0].value, out_hdrs[0].value_len as usize),
                b"60"
            );
            assert_eq!(out_hdrs[0].op, AURORA_HEADER_OP_SET);
        }
    }
}
