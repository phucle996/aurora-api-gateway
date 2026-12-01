//! Phase 1 Hook: `aurora_phase_ingress` (`ffi::ingress`).
//!
//! ```text
//!   aurora_phase_ingress(in_ptr, out_ptr)
//!     '-> run_ingress_inner (small stack: ID + space + lookup_plan)
//!           |-- no space / no route / ingress_len == 0 --> emit X-Request-Id, ALLOW (0)
//!           '-- ingress_len > 0 --> run_ingress_plugins [#[inline(never)]]
//!                                     '-> RawHeaderStorage + L7Request + space.run_ingress
//! ```

use crate::abi::{
    AURORA_HEADER_OP_SET, AURORA_INGRESS_ALLOW, AURORA_INGRESS_IN_BODY_TRUNCATED,
    AURORA_INGRESS_MAX_BODY_BYTES, AURORA_INGRESS_RESPOND, AURORA_MAX_HEADERS,
    AURORA_RESPOND_CACHE_HIT, AURORA_RESPOND_REDIRECT, AURORA_RESPOND_STATUS, AuroraHeader,
    AuroraIngressInput, AuroraIngressOutcome, AuroraSha256Ctx, DropInPlace, RawHeaderStorage,
    alloc_and_copy, c_slice, emit_directives,
};
use crate::lifecycle::load_active_space;
use aurora_engine::lut::STATUS_SPECS;
use aurora_engine::request_id::{entropy, next_request_id, timestamp_nanos};
use aurora_engine::{Action, Body, L7Request, X_REQUEST_ID};
use aurora_observability::global_metrics_ref;
use aurora_plugin::ingress::hmac_auth::canonical::{
    streaming_sha256_finish, streaming_sha256_init, streaming_sha256_update,
};
use bytes::{BufMut, Bytes, BytesMut};
use http::uri::PathAndQuery;
use http::{Method, Uri, Version};
use std::mem::MaybeUninit;

/// Returns pre-computed ingress body policy bitmask (`AURORA_INGRESS_FLAG_*`) and maximum
/// payload size (bytes) eligible for streaming SHA-256 verification on the matched route.
///
/// Called by NGINX `ACCESS_PHASE` only when a request carries a body so header-only routes
/// never touch socket request bodies.
///
/// # Safety
/// `host` and `path` must be null or readable for `host_len` and `path_len` bytes;
/// `out_max_sha256_bytes` may be null or must point to a valid aligned `u64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_ingress_body_policy(
    host: *const u8,
    host_len: usize,
    path: *const u8,
    path_len: usize,
    out_max_sha256_bytes: *mut u64,
) -> u32 {
    if !out_max_sha256_bytes.is_null() {
        unsafe { *out_max_sha256_bytes = 0 };
    }
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(space) = load_active_space() else {
            return 0u32;
        };
        let host_bytes = unsafe { c_slice(host, host_len) };
        let path_bytes = unsafe { c_slice(path, path_len) };
        let Some(plan_id) = space.lookup_plan(host_bytes, path_bytes) else {
            return 0u32;
        };
        let idx = plan_id as usize;
        if !out_max_sha256_bytes.is_null() {
            let max_hash = space.route_max_payload_hash.get(idx).copied().unwrap_or(0);
            unsafe { *out_max_sha256_bytes = max_hash };
        }
        space
            .plans
            .get(idx)
            .map(|p| p.ingress_flags as u32)
            .unwrap_or(0)
    }));
    res.unwrap_or(0)
}

/// Initializes a caller-owned `AuroraSha256Ctx` POD buffer for incremental body hashing.
///
/// # Safety
/// `ctx` must be non-null and suitably aligned for `AuroraSha256Ctx`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_sha256_init(ctx: *mut AuroraSha256Ctx) {
    if ctx.is_null() {
        return;
    }
    unsafe { streaming_sha256_init(ctx) };
}

/// Feeds an incremental chunk into an initialized `AuroraSha256Ctx`.
///
/// # Safety
/// `ctx` must have been initialized via `aurora_sha256_init`; `data` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_sha256_update(
    ctx: *mut AuroraSha256Ctx,
    data: *const u8,
    len: usize,
) {
    if ctx.is_null() || data.is_null() || len == 0 {
        return;
    }
    let slice = unsafe { c_slice(data, len) };
    unsafe { streaming_sha256_update(ctx, slice) };
}

/// Finalizes an initialized `AuroraSha256Ctx` into `out32` (32-byte digest).
///
/// # Safety
/// `ctx` must have been initialized via `aurora_sha256_init`; `out32` must be writable for 32 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_sha256_finish(ctx: *mut AuroraSha256Ctx, out32: *mut u8) {
    if ctx.is_null() || out32.is_null() {
        return;
    }
    let digest = unsafe { streaming_sha256_finish(ctx) };
    unsafe { std::ptr::copy_nonoverlapping(digest.as_ptr(), out32, 32) };
}

/// Phase 1 Ingress FFI entry point (`NGX_HTTP_ACCESS_PHASE`).
///
/// # Safety
/// `in_ptr` and `out_ptr` must be null or point to valid aligned `AuroraIngressInput` and
/// `AuroraIngressOutcome` structs for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_phase_ingress(
    in_ptr: *const AuroraIngressInput,
    out_ptr: *mut AuroraIngressOutcome,
) -> u32 {
    if out_ptr.is_null() {
        return 1;
    }
    unsafe {
        std::ptr::write_bytes(out_ptr, 0, 1);
    }
    if in_ptr.is_null() {
        return 1;
    }

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        run_ingress_inner(&*in_ptr, &mut *out_ptr)
    }));
    match res {
        Ok(rc) => rc,
        Err(_) => {
            unsafe {
                std::ptr::write_bytes(out_ptr, 0, 1);
            }
            1
        }
    }
}

unsafe fn run_ingress_inner(input: &AuroraIngressInput, out: &mut AuroraIngressOutcome) -> u32 {
    // Always mint request identity first, before routing or plugin execution.
    let ingress_ns = aurora_engine::clock::now_unix_nanos();
    let (req_id_u128, req_id_hdr) = next_request_id(ingress_ns);
    out.request_id = entropy(req_id_u128);
    out.ingress_time_nanos = timestamp_nanos(req_id_u128);

    let Some(space) = load_active_space() else {
        out.action = AURORA_INGRESS_ALLOW;
        out.plan_id = u32::MAX;
        unsafe {
            emit_single_header(
                input.alloc_ctx,
                input.alloc_fn,
                X_REQUEST_ID.as_str().as_bytes(),
                req_id_hdr.as_bytes(),
                &mut out.headers,
                &mut out.headers_count,
            );
        }
        return 0;
    };

    out.generation = space.generation;

    let host_bytes = unsafe { c_slice(input.host, input.host_len) };
    let path_bytes = unsafe { c_slice(input.path, input.path_len) };
    let Some(plan_id) = space.lookup_plan(host_bytes, path_bytes) else {
        out.action = AURORA_INGRESS_ALLOW;
        out.plan_id = u32::MAX;
        unsafe {
            emit_single_header(
                input.alloc_ctx,
                input.alloc_fn,
                X_REQUEST_ID.as_str().as_bytes(),
                req_id_hdr.as_bytes(),
                &mut out.headers,
                &mut out.headers_count,
            );
        }
        return 0;
    };

    let plan = &space.plans[plan_id as usize];
    out.plan_id = plan_id;
    out.egress_flags = plan.egress_flags;

    if plan.ingress_len == 0 {
        out.action = AURORA_INGRESS_ALLOW;
        unsafe {
            emit_single_header(
                input.alloc_ctx,
                input.alloc_fn,
                X_REQUEST_ID.as_str().as_bytes(),
                req_id_hdr.as_bytes(),
                &mut out.headers,
                &mut out.headers_count,
            );
        }
        return 0;
    }

    let ctx = IngressExecCtx {
        input,
        space: &space,
        plan_id,
        host_bytes,
        path_bytes,
        ingress_ns,
        req_id_hdr: req_id_hdr.as_bytes(),
    };
    unsafe { run_ingress_plugins(&ctx, out) }
}

struct IngressExecCtx<'a> {
    input: &'a AuroraIngressInput,
    space: &'a aurora_plugin::CompiledGatewaySpace,
    plan_id: u32,
    host_bytes: &'a [u8],
    path_bytes: &'a [u8],
    ingress_ns: u64,
    req_id_hdr: &'a [u8],
}

/// Isolated `#[inline(never)]` slow frame keeps `RawHeaderStorage` and `L7Request`
/// stack probing out of pass-through `aurora_phase_ingress` fast paths.
#[inline(never)]
unsafe fn run_ingress_plugins(ctx: &IngressExecCtx<'_>, out: &mut AuroraIngressOutcome) -> u32 {
    let input = ctx.input;
    let space = ctx.space;
    let plan_id = ctx.plan_id;
    let host_bytes = ctx.host_bytes;
    let path_bytes = ctx.path_bytes;
    let ingress_ns = ctx.ingress_ns;
    let req_id_hdr = ctx.req_id_hdr;

    let method = Method::from_bytes(unsafe { c_slice(input.method, input.method_len) })
        .unwrap_or(Method::GET);
    let query_bytes = unsafe { c_slice(input.query, input.query_len) };

    let Ok(uri) = build_ingress_uri(path_bytes, query_bytes) else {
        out.action = AURORA_INGRESS_RESPOND;
        out.respond_kind = AURORA_RESPOND_STATUS;
        out.respond_status = 400;
        global_metrics_ref().global().ingress_reject();
        let (cp, cl) =
            unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, b"application/json") };
        out.content_type = cp;
        out.content_type_len = cl;
        let msg = b"{\"error\":\"bad_request\"}";
        let (bp, bl) = unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, msg) };
        out.respond_body = bp;
        out.respond_body_len = bl;
        unsafe {
            emit_single_header(
                input.alloc_ctx,
                input.alloc_fn,
                X_REQUEST_ID.as_str().as_bytes(),
                req_id_hdr,
                &mut out.headers,
                &mut out.headers_count,
            );
        }
        return 0;
    };

    let mut raw_slot = MaybeUninit::<RawHeaderStorage<'_>>::uninit();
    unsafe { RawHeaderStorage::init_at(raw_slot.as_mut_ptr()) };
    let _raw_guard = DropInPlace(raw_slot.as_mut_ptr());
    let raw_storage = unsafe { raw_slot.assume_init_mut() };
    unsafe { raw_storage.load(input.in_headers, input.in_headers_count) };
    raw_storage.push_synthetic(b"host", host_bytes);

    let req_body_bytes = unsafe { c_slice(input.req_body, input.req_body_len) };
    let body = if req_body_bytes.is_empty() {
        Body::Empty
    } else {
        let cap = req_body_bytes.len().min(AURORA_INGRESS_MAX_BODY_BYTES);
        Body::Bytes(Bytes::copy_from_slice(&req_body_bytes[..cap]))
    };

    let mut req_slot = MaybeUninit::<L7Request<'_>>::uninit();
    unsafe {
        L7Request::init_at(
            req_slot.as_mut_ptr(),
            method,
            uri,
            Version::HTTP_11,
            raw_storage.as_slice(),
            ingress_ns,
            body,
        );
    }
    let _req_guard = DropInPlace(req_slot.as_mut_ptr());
    let req = unsafe { req_slot.assume_init_mut() };
    req.headers.insert("x-request-id", req_id_hdr);
    req.body_truncated = compute_body_truncated(
        input.in_flags,
        req_body_bytes.len(),
        input.content_length,
        req.body.len(),
    );
    if !input.req_body_sha256.is_null() {
        let mut digest = [0u8; 32];
        unsafe { std::ptr::copy_nonoverlapping(input.req_body_sha256, digest.as_mut_ptr(), 32) };
        req.body_sha256 = Some(digest);
    }
    let client_ip_str = std::str::from_utf8(unsafe { c_slice(input.client_ip, input.client_ip_len) })
        .unwrap_or("");
    req.state.client_ip = aurora_engine::lut::ip::parse_ip_u128(client_ip_str.as_bytes()).unwrap_or(0);
    req.state.is_tls = input.is_https != 0;
    req.state.route_id = plan_id as u16;

    let (mut action, chosen_upstream) = space.run_ingress(plan_id, req);
    while let Action::Delay { and_then, .. } = action {
        action = *and_then;
    }

    match action {
        Action::Continue => {
            out.action = AURORA_INGRESS_ALLOW;
            if let Some(up) = chosen_upstream {
                let (p, l) = unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, up.as_bytes()) };
                out.target_upstream = p;
                out.target_upstream_len = l;
            }
            let orig_p = if path_bytes.is_empty() { b"/".as_slice() } else { path_bytes };
            let new_pq = req.uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
            let uri_changed = req.uri.path().as_bytes() != orig_p
                || req.uri.query().map(str::as_bytes).unwrap_or(&[]) != query_bytes;
            if uri_changed {
                let (p, l) = unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, new_pq.as_bytes()) };
                out.rewrite_uri = p;
                out.rewrite_uri_len = l;
            }
            let emit_ok = unsafe {
                emit_directives(
                    input.alloc_ctx,
                    input.alloc_fn,
                    req.headers.non_bypass_directives(),
                    &mut out.headers,
                    &mut out.headers_count,
                )
            }
            .is_ok();
            if !emit_ok {
                return 1;
            }
        }
        Action::Respond(resp) => {
            out.action = AURORA_INGRESS_RESPOND;
            let status = resp.status.as_u16();
            out.respond_status = status as u32;
            out.www_authenticate = u32::from(status == 401);

            if status == 200
                && req
                    .headers
                    .bypass_get("x-cache")
                    .is_some_and(|v| v == b"HIT")
            {
                out.respond_kind = AURORA_RESPOND_CACHE_HIT;
                global_metrics_ref().global().cache_hit();
            } else if (300..400).contains(&status)
                && let Some(loc) = req.headers.bypass_get("location")
            {
                out.respond_kind = AURORA_RESPOND_REDIRECT;
                let (lp, ll) = unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, loc) };
                out.location = lp;
                out.location_len = ll;
            } else {
                out.respond_kind = AURORA_RESPOND_STATUS;
                global_metrics_ref().global().ingress_reject();
            }

            if let Some(ct) = req.headers.bypass_get("content-type") {
                let (cp, cl) = unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, ct) };
                out.content_type = cp;
                out.content_type_len = cl;
            }
            let body_bytes = resp.body.as_slice();
            let (bp, bl) = unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, body_bytes) };
            out.respond_body = bp;
            out.respond_body_len = bl;

            let emit_ok = unsafe {
                emit_directives(
                    input.alloc_ctx,
                    input.alloc_fn,
                    req.headers.bypass_directives(),
                    &mut out.headers,
                    &mut out.headers_count,
                )
            }
            .is_ok();
            if !emit_ok {
                return 1;
            }
        }
        Action::Status(st) => {
            out.action = AURORA_INGRESS_RESPOND;
            out.respond_kind = AURORA_RESPOND_STATUS;
            let http_status = internal_status_to_http(st);
            let spec = &STATUS_SPECS[st as usize];
            out.respond_status = http_status as u32;
            out.www_authenticate = u32::from(http_status == 401);
            global_metrics_ref().global().ingress_reject();

            let (cp, cl) =
                unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, b"application/json") };
            out.content_type = cp;
            out.content_type_len = cl;

            let msg = format!("{{\"error\":\"{}\"}}", spec.name);
            let (bp, bl) = unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, msg.as_bytes()) };
            out.respond_body = bp;
            out.respond_body_len = bl;

            let emit_ok = unsafe {
                emit_directives(
                    input.alloc_ctx,
                    input.alloc_fn,
                    req.headers.bypass_directives(),
                    &mut out.headers,
                    &mut out.headers_count,
                )
            }
            .is_ok();
            if !emit_ok {
                return 1;
            }
        }
        Action::Delay { .. } => {}
    }

    0
}

fn internal_status_to_http(st: aurora_engine::InternalStatus) -> u16 {
    use aurora_engine::InternalStatus;
    match st {
        InternalStatus::Completed => 200,
        InternalStatus::BadRequest => 400,
        InternalStatus::Unauthorized => 401,
        InternalStatus::Forbidden
        | InternalStatus::WafBlocked
        | InternalStatus::IpBlocked
        | InternalStatus::BotBlocked
        | InternalStatus::SmugglingDetected => 403,
        InternalStatus::RouteNotFound => 404,
        InternalStatus::MethodNotAllowed => 405,
        InternalStatus::RequestTimeout => 408,
        InternalStatus::Conflict => 409,
        InternalStatus::PayloadTooLarge => 413,
        InternalStatus::UriTooLong => 414,
        InternalStatus::UnsupportedMediaType => 415,
        InternalStatus::HeaderFieldsTooLarge => 431,
        InternalStatus::RateLimited => 429,
        InternalStatus::UpstreamError => 502,
        InternalStatus::ServiceUnavailable | InternalStatus::NoEndpointsAvailable => 503,
        InternalStatus::UpstreamTimeout => 504,
        _ => 500,
    }
}

#[inline(always)]
fn compute_body_truncated(
    in_flags: u32,
    raw_len: usize,
    content_length: u64,
    captured_len: usize,
) -> bool {
    (in_flags & AURORA_INGRESS_IN_BODY_TRUNCATED) != 0
        || raw_len > AURORA_INGRESS_MAX_BODY_BYTES
        || content_length > captured_len as u64
}

fn build_ingress_uri(path: &[u8], query: &[u8]) -> Result<Uri, ()> {
    let p_clean = if path.is_empty() { b"/".as_slice() } else { path };
    if p_clean == b"/" && query.is_empty() {
        return Ok(Uri::from_static("/"));
    }
    let cap = p_clean.len() + if query.is_empty() { 0 } else { 1 + query.len() };
    let mut buf = BytesMut::with_capacity(cap);
    buf.put_slice(p_clean);
    if !query.is_empty() {
        buf.put_u8(b'?');
        buf.put_slice(query);
    }
    let pq = PathAndQuery::from_maybe_shared(buf.freeze()).map_err(|_| ())?;
    if !pq.path().starts_with('/') {
        return Err(());
    }
    let mut parts = http::uri::Parts::default();
    parts.path_and_query = Some(pq);
    Uri::from_parts(parts).map_err(|_| ())
}

unsafe fn emit_single_header(
    ctx: *mut libc::c_void,
    alloc_fn: Option<crate::abi::AuroraAllocFn>,
    name: &[u8],
    val: &[u8],
    dst: &mut [AuroraHeader; AURORA_MAX_HEADERS],
    count_out: &mut u32,
) {
    let (np, nl) = unsafe { alloc_and_copy(ctx, alloc_fn, name) };
    let (vp, vl) = unsafe { alloc_and_copy(ctx, alloc_fn, val) };
    if np.is_null() || (!val.is_empty() && vp.is_null()) {
        return;
    }
    dst[0] = AuroraHeader {
        name: np,
        value: vp,
        lowcase_name: np,
        name_len: nl as u32,
        value_len: vl as u32,
        op: AURORA_HEADER_OP_SET,
        _pad: [0; 3],
    };
    *count_out = 1;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_bug_5_chunked_truncated_32kb_detected() {
        let chunked_buf_len = AURORA_INGRESS_MAX_BODY_BYTES;
        assert!(compute_body_truncated(
            AURORA_INGRESS_IN_BODY_TRUNCATED,
            chunked_buf_len,
            0,
            chunked_buf_len
        ));
        assert!(!compute_body_truncated(0, 1024, 1024, 1024));
        assert!(compute_body_truncated(0, 0, 50_000, 0));
    }
}
