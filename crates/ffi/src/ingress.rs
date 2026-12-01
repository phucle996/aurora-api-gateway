//! Phase 1 Hook: `aurora_phase_ingress` (`ffi::ingress`).

use crate::abi::{
    AURORA_HEADER_OP_SET, AURORA_INGRESS_ALLOW, AURORA_INGRESS_RESPOND, AURORA_MAX_HEADERS,
    AURORA_RAW_HEADER_STACK_CAP, AURORA_RESPOND_CACHE_HIT, AURORA_RESPOND_REDIRECT,
    AURORA_RESPOND_STATUS, AuroraHeader, AuroraIngressInput, AuroraIngressOutcome, alloc_and_copy,
    c_slice, emit_directives, load_raw_headers, push_synthetic_raw_header, raw_headers_view,
};
use crate::lifecycle::load_active_space;
use aurora_engine::header::RawHeader;
use aurora_engine::lut::STATUS_SPECS;
use aurora_engine::request_id::{entropy, next_request_id, timestamp_nanos};
use aurora_engine::{Action, Body, L7Request, X_REQUEST_ID, current_unix_nano};
use aurora_observability::global_metrics_ref;
use http::{Method, Uri, Version};
use std::mem::MaybeUninit;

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
    let ingress_ns = current_unix_nano();
    let (req_id_u128, req_id_hdr) = next_request_id(ingress_ns);
    out.request_id = entropy(req_id_u128);
    out.ingress_time_nanos = timestamp_nanos(req_id_u128);

    let Some(space) = load_active_space() else {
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

    let method = Method::from_bytes(unsafe { c_slice(input.method, input.method_len) })
        .unwrap_or(Method::GET);
    let query_bytes = unsafe { c_slice(input.query, input.query_len) };

    let orig_uri_str = build_uri_string(path_bytes, query_bytes);
    let uri: Uri = orig_uri_str.parse().unwrap_or_else(|_| Uri::from_static("/"));

    let mut raw_buf: [MaybeUninit<RawHeader<'_>>; AURORA_RAW_HEADER_STACK_CAP] =
        [const { MaybeUninit::uninit() }; AURORA_RAW_HEADER_STACK_CAP];
    let mut raw_len =
        unsafe { load_raw_headers(input.in_headers, input.in_headers_count, &mut raw_buf) };
    push_synthetic_raw_header(&mut raw_buf, &mut raw_len, b"host", host_bytes);

    let mut headers = raw_headers_view(&raw_buf, raw_len);
    headers.insert("x-request-id", req_id_hdr.as_bytes());
    headers.set_ingress_time_nanos(ingress_ns);

    let mut req = L7Request::new(method, uri, Version::HTTP_11, headers, Body::Empty);
    let client_ip_str = std::str::from_utf8(unsafe { c_slice(input.client_ip, input.client_ip_len) })
        .unwrap_or("");
    req.state.client_ip = aurora_engine::lut::ip::parse_ip_u128(client_ip_str.as_bytes()).unwrap_or(0);
    req.state.is_tls = input.is_https != 0;
    req.state.route_id = plan_id as u16;

    let (mut action, chosen_upstream) = space.run_ingress(plan_id, &mut req);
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
            let new_uri = req.uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
            if new_uri != orig_uri_str {
                let (p, l) = unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, new_uri.as_bytes()) };
                out.rewrite_uri = p;
                out.rewrite_uri_len = l;
            }
            unsafe {
                emit_directives(
                    input.alloc_ctx,
                    input.alloc_fn,
                    req.headers.non_bypass_directives(),
                    &mut out.headers,
                    &mut out.headers_count,
                );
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

            unsafe {
                emit_directives(
                    input.alloc_ctx,
                    input.alloc_fn,
                    req.headers.bypass_directives(),
                    &mut out.headers,
                    &mut out.headers_count,
                );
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

            unsafe {
                emit_directives(
                    input.alloc_ctx,
                    input.alloc_fn,
                    req.headers.bypass_directives(),
                    &mut out.headers,
                    &mut out.headers_count,
                );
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

fn build_uri_string(path: &[u8], query: &[u8]) -> String {
    let p = std::str::from_utf8(path).unwrap_or("/");
    let p_clean = if p.is_empty() { "/" } else { p };
    if query.is_empty() {
        p_clean.to_string()
    } else {
        let q = std::str::from_utf8(query).unwrap_or("");
        format!("{p_clean}?{q}")
    }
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
