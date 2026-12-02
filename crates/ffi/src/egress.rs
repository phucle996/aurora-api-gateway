//! Phase 2 Hook: `aurora_phase_egress` (`ffi::egress`).
//!
//! ```text
//!   aurora_phase_egress(in_ptr, out_ptr)
//!     '-> run_egress_inner (small stack: space + plan_id resolution)
//!           |-- no space / no route / egress_len == 0 --> PASSTHROUGH (0)
//!           '-- egress_len > 0 --> run_egress_plugins [#[inline(never)]]
//!                                    |-- STAGE_HEAD --> run_egress_head
//!                                    '-- STAGE_BODY --> run_egress_body
//! ```

use crate::abi::{
    AURORA_COMP_BR, AURORA_COMP_GZIP, AURORA_COMP_NONE, AURORA_COMP_ZSTD, AURORA_EGRESS_MUTATED,
    AURORA_EGRESS_PASSTHROUGH, AURORA_EGRESS_STAGE_BODY, AURORA_EGRESS_STAGE_HEAD,
    AuroraEgressInput, AuroraEgressOutcome, DropInPlace, RawHeaderStorage, c_slice,
    emit_directives,
};
use crate::lifecycle::load_active_space;
use aurora_engine::header::HeaderView;
use aurora_engine::{Body, L7Response, RequestState};
use aurora_observability::global_metrics_ref;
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
        global_metrics_ref().ffi_error();
        return 1;
    }
    unsafe {
        std::ptr::write_bytes(out_ptr, 0, 1);
    }
    if in_ptr.is_null() {
        global_metrics_ref().ffi_error();
        return 1;
    }

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        run_egress_inner(&*in_ptr, &mut *out_ptr)
    }));
    match res {
        Ok(0) => 0,
        Ok(rc) => {
            global_metrics_ref().ffi_error();
            rc
        }
        Err(_) => {
            global_metrics_ref().ffi_error();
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

    unsafe { run_egress_plugins(input, out, &space, plan_id) }
}

/// Isolated `#[inline(never)]` slow frame keeps `RawHeaderStorage` and `HeaderView`
/// stack probing out of pass-through `aurora_phase_egress` fast paths.
#[inline(never)]
unsafe fn run_egress_plugins(
    input: &AuroraEgressInput,
    out: &mut AuroraEgressOutcome,
    space: &aurora_plugin::CompiledGatewaySpace,
    plan_id: u32,
) -> u32 {
    let plan = &space.plans[plan_id as usize];
    let mut req_raw_slot = MaybeUninit::<RawHeaderStorage<'_>>::uninit();
    unsafe { RawHeaderStorage::init_at(req_raw_slot.as_mut_ptr()) };
    let _req_raw_guard = DropInPlace(req_raw_slot.as_mut_ptr());
    let req_raw = unsafe { req_raw_slot.assume_init_mut() };
    unsafe { req_raw.load(input.req_headers, input.req_headers_count) };
    let ae_bytes = unsafe { c_slice(input.accept_encoding, input.accept_encoding_len) };
    req_raw.push_synthetic(b"accept-encoding", ae_bytes);

    let egress_nanos = if input.now_unix_nanos != 0 {
        input.now_unix_nanos
    } else {
        aurora_engine::clock::now_unix_nanos()
    };
    let mut req_hdr_slot = MaybeUninit::<HeaderView<'_>>::uninit();
    unsafe { HeaderView::init_at(req_hdr_slot.as_mut_ptr(), req_raw.as_slice(), egress_nanos) };
    let _req_hdr_guard = DropInPlace(req_hdr_slot.as_mut_ptr());
    let req_headers = unsafe { req_hdr_slot.assume_init_ref() };

    let mut req_state = RequestState::new((egress_nanos as u128) << 64 | (plan_id as u128));
    req_state.route_id = plan_id as u16;
    req_state.ingress_time_nanos = egress_nanos;

    let mut resp_raw_slot = MaybeUninit::<RawHeaderStorage<'_>>::uninit();
    unsafe { RawHeaderStorage::init_at(resp_raw_slot.as_mut_ptr()) };
    let _resp_raw_guard = DropInPlace(resp_raw_slot.as_mut_ptr());
    let resp_raw = unsafe { resp_raw_slot.assume_init_mut() };
    unsafe { resp_raw.load(input.resp_headers, input.resp_headers_count) };
    let ct_bytes = unsafe { c_slice(input.content_type, input.content_type_len) };
    resp_raw.push_synthetic(b"content-type", ct_bytes);
    if input.has_content_encoding != 0 {
        resp_raw.push_synthetic(b"content-encoding", b"identity");
    }

    let status = StatusCode::from_u16(input.upstream_status as u16).unwrap_or(StatusCode::OK);

    let stage_ctx = EgressStageCtx {
        space,
        plan_id,
        plan,
        req_state: &req_state,
        req_headers,
        resp_raw: resp_raw.as_slice(),
        status,
        egress_nanos,
    };

    match input.stage {
        AURORA_EGRESS_STAGE_HEAD => unsafe { run_egress_head(input, out, &stage_ctx, ae_bytes) },
        AURORA_EGRESS_STAGE_BODY => unsafe { run_egress_body(input, out, &stage_ctx) },
        _ => 1,
    }
}

struct EgressStageCtx<'a, 'b> {
    space: &'a aurora_plugin::CompiledGatewaySpace,
    plan_id: u32,
    plan: &'a aurora_plugin::CompiledRoutePlan,
    req_state: &'a RequestState,
    req_headers: &'a HeaderView<'b>,
    resp_raw: &'a [aurora_engine::RawHeader<'b>],
    status: StatusCode,
    egress_nanos: u64,
}

#[inline(never)]
unsafe fn run_egress_head(
    input: &AuroraEgressInput,
    out: &mut AuroraEgressOutcome,
    ctx: &EgressStageCtx<'_, '_>,
    ae_bytes: &[u8],
) -> u32 {
    let mut resp_slot = MaybeUninit::<L7Response<'_>>::uninit();
    unsafe {
        L7Response::init_at(
            resp_slot.as_mut_ptr(),
            ctx.status,
            Version::HTTP_11,
            ctx.resp_raw,
            ctx.egress_nanos,
            Body::Empty,
        );
    }
    let _resp_guard = DropInPlace(resp_slot.as_mut_ptr());
    let resp = unsafe { resp_slot.assume_init_mut() };
    ctx.space
        .run_egress(ctx.plan_id, ctx.req_state, ctx.req_headers, resp);

    let filtered = resp.headers.non_bypass_directives().filter(|item| {
        !item.name.eq_ignore_ascii_case(b"content-length")
            && !item.name.eq_ignore_ascii_case(b"transfer-encoding")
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

    let method_bytes = unsafe { c_slice(input.method, input.method_len) };
    let is_head = method_bytes.eq_ignore_ascii_case(b"HEAD");
    if (ctx.plan.egress_flags & EGRESS_FLAG_BODY) != 0
        && !is_head
        && input.is_websocket == 0
        && input.content_length != 0
        && (200..300).contains(&input.upstream_status)
    {
        let max_cap = ctx.plan.max_compress_body_bytes as usize;
        let within_cap = input.content_length == usize::MAX || input.content_length <= max_cap;
        out.max_compress_body_bytes = ctx.plan.max_compress_body_bytes;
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

#[inline(never)]
unsafe fn run_egress_body(
    input: &AuroraEgressInput,
    out: &mut AuroraEgressOutcome,
    ctx: &EgressStageCtx<'_, '_>,
) -> u32 {
    let raw_body = unsafe { c_slice(input.body, input.body_len) };
    let mut resp_slot = MaybeUninit::<L7Response<'_>>::uninit();
    unsafe {
        L7Response::init_at(
            resp_slot.as_mut_ptr(),
            ctx.status,
            Version::HTTP_11,
            ctx.resp_raw,
            ctx.egress_nanos,
            Body::Bytes(Bytes::copy_from_slice(raw_body)),
        );
    }
    let _resp_guard = DropInPlace(resp_slot.as_mut_ptr());
    let resp = unsafe { resp_slot.assume_init_mut() };
    ctx.space
        .run_egress_body(ctx.plan_id, ctx.req_state, ctx.req_headers, resp);

    let new_body = resp.body.as_slice();
    let body_changed = new_body.len() != raw_body.len() || new_body != raw_body;
    let mut mutated = false;

    if body_changed {
        let Some(alloc) = input.alloc_fn else {
            out.action = AURORA_EGRESS_PASSTHROUGH;
            return 0;
        };
        let dst = unsafe { alloc(input.alloc_ctx, new_body.len()) };
        if dst.is_null() {
            // Fail open before applying compression headers so raw body never ships with Content-Encoding.
            global_metrics_ref().ffi_error();
            out.action = AURORA_EGRESS_PASSTHROUGH;
            return 0;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(new_body.as_ptr(), dst, new_body.len());
        }
        out.out_body = dst;
        out.out_body_len = new_body.len();
        mutated = true;
    }

    let filtered = resp.headers.non_bypass_directives().filter(|item| {
        !item.name.eq_ignore_ascii_case(b"content-length")
            && !item.name.eq_ignore_ascii_case(b"transfer-encoding")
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
        out.out_body = std::ptr::null_mut();
        out.out_body_len = 0;
        return 1;
    }
    let saved_bytes = raw_body.len().saturating_sub(new_body.len());
    if mutated && saved_bytes > 0 {
        global_metrics_ref().compression_bytes_saved(saved_bytes as u64);
    }
    if mutated || out.headers_count > 0 {
        out.action = AURORA_EGRESS_MUTATED;
    } else {
        out.action = AURORA_EGRESS_PASSTHROUGH;
    }
    0
}

#[inline(always)]
fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

fn negotiate_accept_encoding(ae: &[u8]) -> u32 {
    if contains_ascii_ci(ae, b"zstd") {
        AURORA_COMP_ZSTD
    } else if contains_ascii_ci(ae, b"br") {
        AURORA_COMP_BR
    } else if contains_ascii_ci(ae, b"gzip") {
        AURORA_COMP_GZIP
    } else {
        AURORA_COMP_NONE
    }
}
