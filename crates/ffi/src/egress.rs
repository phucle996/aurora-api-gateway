//! Phase 2 Hook: `aurora_phase_egress` (`ffi::egress`).

use crate::abi::{
    AURORA_COMP_BR, AURORA_COMP_GZIP, AURORA_COMP_NONE, AURORA_COMP_ZSTD, AURORA_EGRESS_MUTATED,
    AURORA_EGRESS_PASSTHROUGH, AURORA_EGRESS_STAGE_BODY, AURORA_EGRESS_STAGE_HEAD,
    AURORA_RAW_HEADER_STACK_CAP, AuroraEgressInput, AuroraEgressOutcome, alloc_and_copy, c_slice,
    emit_directives, load_raw_headers, push_synthetic_raw_header, raw_headers_view,
};
use crate::lifecycle::load_active_space;
use aurora_engine::header::RawHeader;
use aurora_engine::{Body, L7Response, RequestState};
use aurora_plugin::EGRESS_FLAG_BODY;
use bytes::Bytes;
use http::{StatusCode, Version};
use std::mem::MaybeUninit;

/// Phase 2 Egress FFI entry point (`STAGE_HEAD` and `STAGE_BODY`).
///
/// # Safety
/// `in_ptr` and `out_ptr` must be either null (returns `1`) or valid aligned pointers
/// readable/writable for the duration of the FFI call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_phase_egress(
    in_ptr: *const AuroraEgressInput,
    out_ptr: *mut AuroraEgressOutcome,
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
        run_egress_inner(&*in_ptr, &mut *out_ptr)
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

unsafe fn run_egress_inner(input: &AuroraEgressInput, out: &mut AuroraEgressOutcome) -> u32 {
    let Some(space) = load_active_space() else {
        out.action = AURORA_EGRESS_PASSTHROUGH;
        return 0;
    };

    let host = unsafe { c_slice(input.host, input.host_len) };
    let path = unsafe { c_slice(input.path, input.path_len) };

    let plan_id = if space.generation == input.generation
        && (input.plan_id as usize) < space.plans.len()
    {
        input.plan_id
    } else if let Some(pid) = space.lookup_plan(host, path) {
        pid
    } else {
        out.action = AURORA_EGRESS_PASSTHROUGH;
        return 0;
    };

    let plan = &space.plans[plan_id as usize];
    if plan.egress_len == 0 {
        out.action = AURORA_EGRESS_PASSTHROUGH;
        return 0;
    }
    let mut req_raw_buf: [MaybeUninit<RawHeader<'_>>; AURORA_RAW_HEADER_STACK_CAP] =
        [const { MaybeUninit::uninit() }; AURORA_RAW_HEADER_STACK_CAP];
    let mut req_raw_len = unsafe {
        load_raw_headers(input.req_headers, input.req_headers_count, &mut req_raw_buf)
    };
    let ae_bytes = unsafe { c_slice(input.accept_encoding, input.accept_encoding_len) };
    push_synthetic_raw_header(
        &mut req_raw_buf,
        &mut req_raw_len,
        b"accept-encoding",
        ae_bytes,
    );
    let origin_bytes = unsafe { c_slice(input.req_origin, input.req_origin_len) };
    push_synthetic_raw_header(&mut req_raw_buf, &mut req_raw_len, b"origin", origin_bytes);

    let mut req_headers = raw_headers_view(&req_raw_buf, req_raw_len);
    req_headers.set_ingress_time_nanos(input.now_ms.saturating_mul(1_000_000));

    let mut req_state = RequestState::new((input.now_ms as u128) << 64 | (plan_id as u128));
    req_state.route_id = plan_id as u16;
    req_state.ingress_time_nanos = input.now_ms.saturating_mul(1_000_000);

    let mut resp_raw_buf: [MaybeUninit<RawHeader<'_>>; AURORA_RAW_HEADER_STACK_CAP] =
        [const { MaybeUninit::uninit() }; AURORA_RAW_HEADER_STACK_CAP];
    let mut resp_raw_len = unsafe {
        load_raw_headers(
            input.resp_headers,
            input.resp_headers_count,
            &mut resp_raw_buf,
        )
    };
    let ct_bytes = unsafe { c_slice(input.content_type, input.content_type_len) };
    push_synthetic_raw_header(
        &mut resp_raw_buf,
        &mut resp_raw_len,
        b"content-type",
        ct_bytes,
    );
    let cc_bytes = unsafe { c_slice(input.cache_control, input.cache_control_len) };
    push_synthetic_raw_header(
        &mut resp_raw_buf,
        &mut resp_raw_len,
        b"cache-control",
        cc_bytes,
    );
    if input.has_content_encoding != 0 {
        push_synthetic_raw_header(
            &mut resp_raw_buf,
            &mut resp_raw_len,
            b"content-encoding",
            b"identity",
        );
    }
    let resp_headers = raw_headers_view(&resp_raw_buf, resp_raw_len);

    let status = StatusCode::from_u16(input.upstream_status as u16).unwrap_or(StatusCode::OK);

    match input.stage {
        AURORA_EGRESS_STAGE_HEAD => {
            let mut resp = L7Response::new(status, Version::HTTP_11, resp_headers, Body::Empty);
            space.run_egress(plan_id, &req_state, &req_headers, &mut resp);

            unsafe {
                emit_directives(
                    input.alloc_ctx,
                    input.alloc_fn,
                    resp.headers.non_bypass_directives(),
                    &mut out.headers,
                    &mut out.headers_count,
                );
            }

            if (plan.egress_flags & EGRESS_FLAG_BODY) != 0
                && input.is_websocket == 0
                && (200..300).contains(&input.upstream_status)
            {
                let max_cap = plan.max_compress_body_bytes as usize;
                let within_cap =
                    input.content_length == usize::MAX || input.content_length <= max_cap;
                out.max_compress_body_bytes = plan.max_compress_body_bytes;
                if input.has_content_encoding == 0 && within_cap {
                    let algo = negotiate_accept_encoding(ae_bytes);
                    out.compression_algo = algo;
                    if algo != AURORA_COMP_NONE {
                        out.need_body_filter = 1;
                    }
                }
            }

            if out.headers_count > 0 || out.need_body_filter != 0 {
                out.action = AURORA_EGRESS_MUTATED;
            } else {
                out.action = AURORA_EGRESS_PASSTHROUGH;
            }
            0
        }
        AURORA_EGRESS_STAGE_BODY => {
            let raw_body = unsafe { c_slice(input.body, input.body_len) };
            let mut resp = L7Response::new(
                status,
                Version::HTTP_11,
                resp_headers,
                Body::Bytes(Bytes::copy_from_slice(raw_body)),
            );
            space.run_egress(plan_id, &req_state, &req_headers, &mut resp);

            let new_body = resp.body.as_slice();
            let mut mutated = false;

            if (new_body.len() != raw_body.len() || new_body != raw_body)
                && let Some(alloc) = input.alloc_fn
            {
                let dst = unsafe { alloc(input.alloc_ctx, new_body.len()) };
                if !dst.is_null() {
                    unsafe {
                        std::ptr::copy_nonoverlapping(new_body.as_ptr(), dst, new_body.len());
                    }
                    out.out_body = dst;
                    out.out_body_len = new_body.len();
                    mutated = true;
                }
            }

            unsafe {
                emit_directives(
                    input.alloc_ctx,
                    input.alloc_fn,
                    resp.headers.non_bypass_directives(),
                    &mut out.headers,
                    &mut out.headers_count,
                );
            }
            if let Some(ce) = resp.headers.get("content-encoding") {
                let (p, l) = unsafe { alloc_and_copy(input.alloc_ctx, input.alloc_fn, ce) };
                out.content_encoding = p;
                out.content_encoding_len = l;
            }

            if mutated || out.headers_count > 0 {
                out.action = AURORA_EGRESS_MUTATED;
            } else {
                out.action = AURORA_EGRESS_PASSTHROUGH;
            }
            0
        }
        _ => 1,
    }
}

fn negotiate_accept_encoding(ae: &[u8]) -> u32 {
    let Ok(s) = std::str::from_utf8(ae) else {
        return AURORA_COMP_NONE;
    };
    let lower = s.to_ascii_lowercase();
    if lower.contains("zstd") {
        AURORA_COMP_ZSTD
    } else if lower.contains("br") {
        AURORA_COMP_BR
    } else if lower.contains("gzip") {
        AURORA_COMP_GZIP
    } else {
        AURORA_COMP_NONE
    }
}
