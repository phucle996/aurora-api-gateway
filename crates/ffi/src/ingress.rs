use crate::abi::{
    AURORA_INGRESS_ALLOW, AURORA_INGRESS_IN_BODY_TRUNCATED, AURORA_INGRESS_IN_HTTP_VER_MASK,
    AURORA_INGRESS_IN_HTTP_VER_SHIFT, AURORA_INGRESS_IN_HTTPS, AURORA_INGRESS_MAX_BODY_BYTES,
    AURORA_INGRESS_RESPOND, AURORA_RESPOND_CACHE_HIT, AURORA_RESPOND_REDIRECT,
    AURORA_RESPOND_STATUS, AuroraIngressInput, AuroraIngressOutcome, AuroraSha256Ctx,
};
use crate::lifecycle::with_active_space;
use crate::marshal::{
    DropInPlace, RawHeaderStorage, alloc_and_copy, c_slice, emit_directives, emit_single_header,
    fallback_unix_nanos, record_ffi_error,
};
use aurora_engine::request_id::format_hex32_bytes;
use aurora_engine::{Action, Body, L7Request, LocalResponse, X_REQUEST_ID};
use aurora_observability::global_metrics_ref;
use aurora_plugin::CompiledGatewaySpace;
use aurora_plugin::ingress::hmac_auth::canonical::{
    streaming_sha256_finish, streaming_sha256_init, streaming_sha256_update,
};
use bytes::{BufMut, Bytes, BytesMut};
use http::uri::PathAndQuery;
use http::{Method, Uri, Version};
use std::mem::MaybeUninit;

/// # Safety
/// `host`/`path` must be null or readable for their byte lengths; `out_max_sha256_bytes` must be null or valid aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_ingress_body_policy(
    host: *const u8,
    host_len: usize,
    path: *const u8,
    path_len: usize,
    out_max_sha256_bytes: *mut u64,
) -> u32 {
    if !out_max_sha256_bytes.is_null() {
        // SAFETY: Non-null `out_max_sha256_bytes` is valid and aligned per C ABI contract.
        unsafe { *out_max_sha256_bytes = 0 };
    }
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_active_space(|space| {
            let Some(space) = space else {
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
                // SAFETY: Non-null `out_max_sha256_bytes` is valid and aligned per C ABI contract.
                unsafe { *out_max_sha256_bytes = max_hash };
            }
            space
                .plans
                .get(idx)
                .map(|p| p.ingress_flags as u32)
                .unwrap_or(0)
        })
    }));
    match res {
        Ok(rc) => rc,
        Err(_) => {
            record_ffi_error();
            0
        }
    }
}

/// # Safety
/// `ctx` must be null or point to valid aligned `AuroraSha256Ctx` storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_sha256_init(ctx: *mut AuroraSha256Ctx) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: Caller passes valid aligned `AuroraSha256Ctx` storage.
    unsafe { streaming_sha256_init(ctx) };
}

/// # Safety
/// `ctx` must be initialized via `aurora_sha256_init`; `data` must be null or readable for `len` bytes.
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
    // SAFETY: `ctx` was initialized via `aurora_sha256_init`.
    unsafe { streaming_sha256_update(ctx, slice) };
}

/// # Safety
/// `ctx` must be initialized via `aurora_sha256_init`; `out32` must be null or writable for 32 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_sha256_finish(ctx: *mut AuroraSha256Ctx, out32: *mut u8) {
    if ctx.is_null() || out32.is_null() {
        return;
    }
    // SAFETY: `ctx` was initialized via `aurora_sha256_init`; `out32` is writable for 32 bytes.
    let digest = unsafe { streaming_sha256_finish(ctx) };
    unsafe { std::ptr::copy_nonoverlapping(digest.as_ptr(), out32, 32) };
}

/// # Safety
/// `in_ptr` and `out_ptr` must be null or point to valid aligned structs for the call duration.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_phase_ingress(
    in_ptr: *const AuroraIngressInput,
    out_ptr: *mut AuroraIngressOutcome,
) -> u32 {
    if out_ptr.is_null() {
        record_ffi_error();
        return 1;
    }
    // SAFETY: `out_ptr` is valid and aligned for `AuroraIngressOutcome`; C relies on unconditional zeroing.
    unsafe {
        std::ptr::write_bytes(out_ptr, 0, 1);
    }
    if in_ptr.is_null() {
        record_ffi_error();
        return 1;
    }

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        run_ingress_inner(&*in_ptr, &mut *out_ptr)
    }));
    match res {
        Ok(0) => 0,
        Ok(rc) => {
            record_ffi_error();
            rc
        }
        Err(_) => {
            record_ffi_error();
            // SAFETY: Zero outcome so C observes no partial pointers after panic unwind.
            unsafe {
                std::ptr::write_bytes(out_ptr, 0, 1);
            }
            1
        }
    }
}

#[inline(always)]
unsafe fn finish_passthrough(
    input: &AuroraIngressInput,
    out: &mut AuroraIngressOutcome,
    plan_id: u32,
    req_id_hdr: &[u8],
) -> u32 {
    out.action = AURORA_INGRESS_ALLOW;
    out.plan_id = plan_id;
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
    0
}

unsafe fn run_ingress_inner(input: &AuroraIngressInput, out: &mut AuroraIngressOutcome) -> u32 {
    let ingress_ns = if input.now_unix_nanos != 0 {
        input.now_unix_nanos
    } else {
        fallback_unix_nanos()
    };
    let req_id_hex = format_hex32_bytes(ingress_ns, input.request_id);

    with_active_space(|space| {
        let Some(space) = space else {
            return unsafe { finish_passthrough(input, out, u32::MAX, &req_id_hex) };
        };

        out.generation = space.generation;

        let host_bytes = unsafe { c_slice(input.host, input.host_len) };
        let path_bytes = unsafe { c_slice(input.path, input.path_len) };
        let Some(plan_id) = space.lookup_plan(host_bytes, path_bytes) else {
            return unsafe { finish_passthrough(input, out, u32::MAX, &req_id_hex) };
        };

        let plan = &space.plans[plan_id as usize];
        out.plan_id = plan_id;
        out.egress_flags = plan.egress_flags;

        if plan.ingress_len == 0 {
            return unsafe { finish_passthrough(input, out, plan_id, &req_id_hex) };
        }

        let ctx = IngressExecCtx {
            input,
            space,
            plan_id,
            host_bytes,
            path_bytes,
            ingress_ns,
            req_id_hdr: &req_id_hex,
        };
        unsafe { run_ingress_plugins(&ctx, out) }
    })
}

struct IngressExecCtx<'a> {
    input: &'a AuroraIngressInput,
    space: &'a CompiledGatewaySpace,
    plan_id: u32,
    host_bytes: &'a [u8],
    path_bytes: &'a [u8],
    ingress_ns: u64,
    req_id_hdr: &'a [u8],
}

#[cold]
#[inline(never)]
unsafe fn emit_bad_request(
    input: &AuroraIngressInput,
    out: &mut AuroraIngressOutcome,
    req_id_hdr: &[u8],
) -> u32 {
    out.action = AURORA_INGRESS_RESPOND;
    out.respond_kind = AURORA_RESPOND_STATUS;
    out.respond_status = 400;
    global_metrics_ref().ingress_reject();
    if let Ok((cp, cl)) = unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, b"application/json") }
    {
        out.content_type = cp;
        out.content_type_len = cl;
    }
    if let Ok((bp, bl)) =
        unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, b"{\"error\":\"bad_request\"}") }
    {
        out.respond_body = bp;
        out.respond_body_len = bl;
    }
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
    0
}

#[cold]
#[inline(never)]
unsafe fn handle_respond_action(
    input: &AuroraIngressInput,
    req: &L7Request<'_>,
    resp: LocalResponse,
    out: &mut AuroraIngressOutcome,
) -> u32 {
    out.action = AURORA_INGRESS_RESPOND;
    let status = resp.status.as_u16();
    out.respond_status = status as u32;
    out.www_authenticate =
        u8::from(status == 401 && req.headers.bypass_get("www-authenticate").is_none());

    if status == 200
        && req
            .headers
            .bypass_get("x-cache")
            .is_some_and(|v| v == b"HIT")
    {
        out.respond_kind = AURORA_RESPOND_CACHE_HIT;
        global_metrics_ref().cache_hit();
    } else if (300..400).contains(&status)
        && let Some(loc) = req.headers.bypass_get("location")
    {
        out.respond_kind = AURORA_RESPOND_REDIRECT;
        let Ok((lp, ll)) = (unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, loc) }) else {
            return 1;
        };
        out.location = lp;
        out.location_len = ll;
    } else {
        out.respond_kind = AURORA_RESPOND_STATUS;
        global_metrics_ref().ingress_reject();
    }

    let body_bytes = resp.body.as_slice();
    if let Some(ct) = req.headers.bypass_get("content-type") {
        let Ok((cp, cl)) = (unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, ct) }) else {
            return 1;
        };
        out.content_type = cp;
        out.content_type_len = cl;
    } else if !body_bytes.is_empty() {
        let Ok((cp, cl)) =
            (unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, b"application/json") })
        else {
            return 1;
        };
        out.content_type = cp;
        out.content_type_len = cl;
    }
    let Ok((bp, bl)) = (unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, body_bytes) })
    else {
        return 1;
    };
    out.respond_body = bp;
    out.respond_body_len = bl;

    // QUIRK: NGINX emits Content-Length, Content-Type, Transfer-Encoding, and extracted Location from dedicated struct fields.
    let has_extracted_loc = out.location_len > 0;
    let filtered = req.headers.bypass_directives().filter(|item| {
        !item.name.eq_ignore_ascii_case(b"content-length")
            && !item.name.eq_ignore_ascii_case(b"content-type")
            && !item.name.eq_ignore_ascii_case(b"transfer-encoding")
            && !(has_extracted_loc && item.name.eq_ignore_ascii_case(b"location"))
    });
    if unsafe {
        emit_directives(
            input.alloc_ctx,
            input.alloc_fn,
            filtered,
            &mut out.headers,
            &mut out.headers_count,
        )
    }
    .is_err()
    {
        return 1;
    }
    0
}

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
        return unsafe { emit_bad_request(input, out, req_id_hdr) };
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

    let http_version = match (input.in_flags & AURORA_INGRESS_IN_HTTP_VER_MASK)
        >> AURORA_INGRESS_IN_HTTP_VER_SHIFT
    {
        2 => Version::HTTP_2,
        3 => Version::HTTP_3,
        _ => Version::HTTP_11,
    };

    let mut req_slot = MaybeUninit::<L7Request<'_>>::uninit();
    unsafe {
        L7Request::init_at(
            req_slot.as_mut_ptr(),
            method,
            uri,
            http_version,
            raw_storage.as_slice(),
            ingress_ns,
            body,
        );
    }
    let _req_guard = DropInPlace(req_slot.as_mut_ptr());
    let req = unsafe { req_slot.assume_init_mut() };
    req.state.request_id = ((ingress_ns as u128) << 64) | (input.request_id as u128);
    req.state.ja4 = input.ja4;
    req.state.tls_traits = input.tls_traits;
    req.state.wire_traits = input.wire_traits;
    req.headers.insert("x-request-id", req_id_hdr);
    req.body_truncated = compute_body_truncated(
        input.in_flags,
        req_body_bytes.len(),
        input.content_length,
        req.body.len(),
    );
    if !input.req_body_sha256.is_null() {
        let mut digest = [0u8; 32];
        // SAFETY: Non-null `req_body_sha256` points to a 32-byte digest in C context.
        unsafe { std::ptr::copy_nonoverlapping(input.req_body_sha256, digest.as_mut_ptr(), 32) };
        req.body_sha256 = Some(digest);
    }
    let client_ip_bytes = unsafe { c_slice(input.client_ip, input.client_ip_len) };
    req.state.client_ip = aurora_engine::lut::ip::parse_ip_u128(client_ip_bytes).unwrap_or(0);
    req.state.is_tls = (input.in_flags & AURORA_INGRESS_IN_HTTPS) != 0;
    req.state.route_id = u16::try_from(plan_id).unwrap_or(u16::MAX);

    let (mut action, chosen_upstream) = space.run_ingress(plan_id, req);
    while let Action::Delay { and_then, .. } = action {
        action = *and_then;
    }

    match action {
        Action::Continue => {
            out.action = AURORA_INGRESS_ALLOW;
            if let Some(up) = chosen_upstream {
                let Ok((p, l)) =
                    (unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, up.as_bytes()) })
                else {
                    return 1;
                };
                out.target_upstream = p;
                out.target_upstream_len = l;
            }
            let orig_p = if path_bytes.is_empty() { b"/".as_slice() } else { path_bytes };
            let new_pq = req.uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
            let uri_changed = req.uri.path().as_bytes() != orig_p
                || req.uri.query().map(str::as_bytes).unwrap_or(&[]) != query_bytes;
            if uri_changed {
                let Ok((p, l)) =
                    (unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, new_pq.as_bytes()) })
                else {
                    return 1;
                };
                out.rewrite_uri = p;
                out.rewrite_uri_len = l;
            }
            if unsafe {
                emit_directives(
                    input.alloc_ctx,
                    input.alloc_fn,
                    req.headers.non_bypass_directives(),
                    &mut out.headers,
                    &mut out.headers_count,
                )
            }
            .is_err()
            {
                return 1;
            }
            0
        }
        Action::Respond(resp) => unsafe { handle_respond_action(input, req, resp, out) },
        Action::Delay { .. } => 0,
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
    let cap = if query.is_empty() {
        p_clean.len()
    } else {
        p_clean
            .len()
            .checked_add(1)
            .and_then(|n| n.checked_add(query.len()))
            .ok_or(())?
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_truncation_flags() {
        let cap = AURORA_INGRESS_MAX_BODY_BYTES;
        assert!(compute_body_truncated(AURORA_INGRESS_IN_BODY_TRUNCATED, cap, 0, cap));
        assert!(!compute_body_truncated(0, 1024, 1024, 1024));
        assert!(compute_body_truncated(0, 0, 50_000, 0));
    }
}
