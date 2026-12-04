use crate::abi::{
    AURORA_INGRESS_ALLOW, AURORA_INGRESS_IN_BODY_TRUNCATED, AURORA_INGRESS_IN_CHUNKED,
    AURORA_INGRESS_IN_HTTP_VER_MASK, AURORA_INGRESS_IN_HTTP_VER_SHIFT, AURORA_INGRESS_IN_HTTPS,
    AURORA_INGRESS_MAX_BODY_BYTES, AURORA_INGRESS_PENDING, AURORA_INGRESS_RESPOND,
    AURORA_RESPOND_CACHE_HIT, AURORA_RESPOND_REDIRECT, AURORA_RESPOND_STATUS, AuroraIngressInput,
    AuroraIngressOutcome, AuroraSha256Ctx,
};
use crate::async_hub::{submit_pending, take_completed};
use crate::lifecycle::with_active_space;
use crate::marshal::{
    DropInPlace, RawHeaderStorage, alloc_and_copy, c_slice, emit_directives, emit_single_header,
    fallback_unix_nanos, record_ffi_error,
};
use aurora_engine::request_id::format_hex32_bytes;
use aurora_engine::{
    Action, HEADER_FLAG_BYPASS, HEADER_OP_SET, HeaderDirectiveItem, HttpMethod, HttpVersion,
    L7Request, L7RequestInit, LocalResponse, RequestState, UNASSIGNED_UPSTREAM_ID,
    X_REQUEST_ID_NAME,
};
use aurora_observability::global_metrics_ref;
use aurora_plugin::ingress::hmac_auth::canonical::{
    streaming_sha256_finish, streaming_sha256_init, streaming_sha256_update,
};
use aurora_plugin::{CompiledGatewaySpace, SpaceIngressStep, target_init};
use std::mem::MaybeUninit;

/// # Safety
/// `host`/`path` must be null or readable for their byte lengths; `out_max_sha256_bytes` and `out_max_body_bytes` must be null or valid aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_ingress_body_policy(
    host: *const u8,
    host_len: usize,
    path: *const u8,
    path_len: usize,
    out_max_sha256_bytes: *mut u64,
    out_max_body_bytes: *mut u64,
) -> u32 {
    if !out_max_sha256_bytes.is_null() {
        // SAFETY: Non-null `out_max_sha256_bytes` is valid and aligned per C ABI contract.
        unsafe { *out_max_sha256_bytes = 0 };
    }
    if !out_max_body_bytes.is_null() {
        // SAFETY: Non-null `out_max_body_bytes` is valid and aligned per C ABI contract.
        unsafe { *out_max_body_bytes = 0 };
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
            if !out_max_body_bytes.is_null() {
                let max_body = space.route_max_body_bytes.get(idx).copied().unwrap_or(0);
                // SAFETY: Non-null `out_max_body_bytes` is valid and aligned per C ABI contract.
                unsafe { *out_max_body_bytes = max_body };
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
            X_REQUEST_ID_NAME,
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
            X_REQUEST_ID_NAME,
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
    req_id_hdr: &[u8],
    out: &mut AuroraIngressOutcome,
) -> u32 {
    out.action = AURORA_INGRESS_RESPOND;
    let status = resp.status;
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

    let body_bytes = resp.body.as_ref();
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
            && !item.name.eq_ignore_ascii_case(X_REQUEST_ID_NAME)
            && !(has_extracted_loc && item.name.eq_ignore_ascii_case(b"location"))
    });
    let req_id_item = HeaderDirectiveItem {
        name: X_REQUEST_ID_NAME,
        value: req_id_hdr,
        op: HEADER_OP_SET,
        flags: HEADER_FLAG_BYPASS,
    };
    if unsafe {
        emit_directives(
            input.alloc_ctx,
            input.alloc_fn,
            std::iter::once(req_id_item).chain(filtered),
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

struct SuspendedCall<'a> {
    next_idx: usize,
    targets: u32,
    job: aurora_plugin::AsyncIngressJob,
    chosen_upstream: Option<&'a str>,
}

#[cold]
#[inline(never)]
unsafe fn handle_suspend_action(
    ctx: &IngressExecCtx<'_>,
    req: &L7Request<'_>,
    suspended: SuspendedCall<'_>,
    out: &mut AuroraIngressOutcome,
) -> u32 {
    let input = ctx.input;
    let Some(pending_id) = submit_pending(
        ctx.plan_id,
        suspended.next_idx,
        suspended.targets,
        suspended.job,
    ) else {
        out.action = AURORA_INGRESS_RESPOND;
        out.respond_kind = AURORA_RESPOND_STATUS;
        out.respond_status = 503;
        global_metrics_ref().ingress_reject();
        if let Ok((cp, cl)) =
            unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, b"application/json") }
        {
            out.content_type = cp;
            out.content_type_len = cl;
        }
        if let Ok((bp, bl)) = unsafe {
            alloc_and_copy(
                input.alloc_ctx,
                input.alloc_fn,
                br#"{"error":"service_unavailable"}"#,
            )
        } {
            out.respond_body = bp;
            out.respond_body_len = bl;
        }
        let items = [
            HeaderDirectiveItem {
                name: X_REQUEST_ID_NAME,
                value: ctx.req_id_hdr,
                op: HEADER_OP_SET,
                flags: HEADER_FLAG_BYPASS,
            },
            HeaderDirectiveItem {
                name: b"cache-control",
                value: b"no-store",
                op: HEADER_OP_SET,
                flags: HEADER_FLAG_BYPASS,
            },
        ];
        let _ = unsafe {
            emit_directives(
                input.alloc_ctx,
                input.alloc_fn,
                items.into_iter(),
                &mut out.headers,
                &mut out.headers_count,
            )
        };
        return 0;
    };

    out.action = AURORA_INGRESS_PENDING;
    out.pending_id = pending_id;
    if let Some(up) = suspended.chosen_upstream {
        let Ok((p, l)) =
            (unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, up.as_bytes()) })
        else {
            crate::async_hub::cancel_pending(pending_id);
            return 1;
        };
        out.target_upstream = p;
        out.target_upstream_len = l;
    }
    if let Some(ref rw) = req.rewrite_uri {
        let Ok((p, l)) = (unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, &rw.bytes) })
        else {
            crate::async_hub::cancel_pending(pending_id);
            return 1;
        };
        out.rewrite_uri = p;
        out.rewrite_path_len = rw.path_len;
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
        crate::async_hub::cancel_pending(pending_id);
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

    let method = HttpMethod::from_bytes(unsafe { c_slice(input.method, input.method_len) });
    let query_bytes = unsafe { c_slice(input.query, input.query_len) };
    let path_clean = if path_bytes.is_empty() { b"/".as_slice() } else { path_bytes };
    if path_clean[0] != b'/' || path_clean.iter().any(|&b| b < 0x20 || b == 0x7f) {
        return unsafe { emit_bad_request(input, out, req_id_hdr) };
    }

    let mut raw_slot = MaybeUninit::<RawHeaderStorage<'_>>::uninit();
    unsafe { RawHeaderStorage::init_at(raw_slot.as_mut_ptr()) };
    let _raw_guard = DropInPlace(raw_slot.as_mut_ptr());
    let raw_storage = unsafe { raw_slot.assume_init_mut() };
    unsafe { raw_storage.load(input.in_headers, input.in_headers_count) };
    raw_storage.push_synthetic(b"host", host_bytes);

    let req_body_raw = unsafe { c_slice(input.req_body, input.req_body_len) };
    let need_full_body = (space.plans[plan_id as usize].ingress_flags
        & aurora_plugin::bundle::INGRESS_FLAG_BODY_FULL)
        != 0;
    let body = if need_full_body {
        req_body_raw
    } else {
        &req_body_raw[..req_body_raw.len().min(AURORA_INGRESS_MAX_BODY_BYTES)]
    };

    let http_version = HttpVersion::from_u8(
        ((input.in_flags & AURORA_INGRESS_IN_HTTP_VER_MASK) >> AURORA_INGRESS_IN_HTTP_VER_SHIFT)
            as u8,
    );

    let mut state = RequestState::new(((ingress_ns as u128) << 64) | (input.request_id as u128));
    state.ingress_time_nanos = ingress_ns;
    state.client_ip = u128::from_be_bytes(input.client_ip);
    state.ja4 = input.ja4;
    state.tls_traits = input.tls_traits;
    state.wire_traits = input.wire_traits;
    state.method = method;
    state.is_tls = (input.in_flags & AURORA_INGRESS_IN_HTTPS) != 0;
    state.route_id = u16::try_from(plan_id).unwrap_or(u16::MAX);

    let mut req_slot = MaybeUninit::<L7Request<'_>>::uninit();
    unsafe {
        L7Request::init_at(
            req_slot.as_mut_ptr(),
            L7RequestInit {
                method,
                version: http_version,
                host: host_bytes,
                path: path_clean,
                query: query_bytes,
                base_headers: raw_storage.as_slice(),
                body,
                state,
            },
        );
    }
    let _req_guard = DropInPlace(req_slot.as_mut_ptr());
    let req = unsafe { req_slot.assume_init_mut() };
    req.headers.insert(X_REQUEST_ID_NAME, req_id_hdr);
    req.content_length = input.content_length;
    req.body_chunked = (input.in_flags & AURORA_INGRESS_IN_CHUNKED) != 0;
    req.body_truncated = compute_body_truncated(
        input.in_flags,
        req_body_raw.len(),
        input.content_length,
        req.body.len(),
        need_full_body,
    );
    if !input.req_body_sha256.is_null() {
        let mut digest = [0u8; 32];
        // SAFETY: Non-null `req_body_sha256` points to a 32-byte digest in C context.
        unsafe { std::ptr::copy_nonoverlapping(input.req_body_sha256, digest.as_mut_ptr(), 32) };
        req.body_sha256 = Some(digest);
    }

    let (start_idx, init_targets) = if input.resume_token != 0 {
        let Some(completed) = take_completed(input.resume_token) else {
            return unsafe {
                handle_respond_action(
                    input,
                    req,
                    LocalResponse::from_static(502, br#"{"error":"upstream_error"}"#),
                    req_id_hdr,
                    out,
                )
            };
        };
        match completed.outcome.apply_to(req) {
            Action::Continue => {
                if completed.plan_id == plan_id {
                    (completed.next_idx, completed.targets)
                } else {
                    (usize::MAX, completed.targets)
                }
            }
            Action::Respond(resp) => {
                return unsafe { handle_respond_action(input, req, resp, req_id_hdr, out) };
            }
            Action::Delay { and_then, .. } => match *and_then {
                Action::Respond(resp) => {
                    return unsafe { handle_respond_action(input, req, resp, req_id_hdr, out) };
                }
                _ => (completed.next_idx, completed.targets),
            },
        }
    } else {
        (0, target_init(UNASSIGNED_UPSTREAM_ID))
    };

    let (mut action, chosen_upstream) =
        match space.run_ingress_from(plan_id, start_idx, init_targets, req) {
            SpaceIngressStep::Finished(action, chosen_upstream) => (action, chosen_upstream),
            SpaceIngressStep::Suspended {
                next_idx,
                targets,
                job,
                upstream,
            } => {
                return unsafe {
                    handle_suspend_action(
                        ctx,
                        req,
                        SuspendedCall {
                            next_idx,
                            targets,
                            job,
                            chosen_upstream: upstream,
                        },
                        out,
                    )
                };
            }
        };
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
            if let Some(ref rw) = req.rewrite_uri {
                let Ok((p, l)) =
                    (unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, &rw.bytes) })
                else {
                    return 1;
                };
                out.rewrite_uri = p;
                out.rewrite_path_len = rw.path_len;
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
        Action::Respond(resp) => unsafe { handle_respond_action(input, req, resp, req_id_hdr, out) },
        Action::Delay { .. } => 0,
    }
}

#[inline(always)]
fn compute_body_truncated(
    in_flags: u32,
    raw_len: usize,
    content_length: u64,
    captured_len: usize,
    full_body: bool,
) -> bool {
    (in_flags & AURORA_INGRESS_IN_BODY_TRUNCATED) != 0
        || (!full_body && raw_len > AURORA_INGRESS_MAX_BODY_BYTES)
        || content_length > captured_len as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_truncation_flags() {
        let cap = AURORA_INGRESS_MAX_BODY_BYTES;
        assert!(compute_body_truncated(AURORA_INGRESS_IN_BODY_TRUNCATED, cap, 0, cap, false));
        assert!(!compute_body_truncated(0, 1024, 1024, 1024, false));
        assert!(compute_body_truncated(0, 0, 50_000, 0, false));
        assert!(!compute_body_truncated(0, 65_536, 65_536, 65_536, true));
    }
}
