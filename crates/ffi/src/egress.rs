use crate::abi::{
    AURORA_EGRESS_IN_HAS_CONTENT_ENCODING, AURORA_EGRESS_IN_WEBSOCKET, AURORA_EGRESS_MUTATED,
    AURORA_EGRESS_PASSTHROUGH, AURORA_EGRESS_STAGE_BODY, AURORA_EGRESS_STAGE_HEAD,
    AuroraEgressInput, AuroraEgressOutcome,
};
use crate::lifecycle::with_active_space;
use crate::marshal::{
    DropInPlace, RawHeaderStorage, c_slice, emit_directives, fallback_unix_nanos, record_ffi_error,
};
use aurora_engine::header::HeaderView;
use aurora_engine::{Body, L7Response, RequestState};
use aurora_observability::global_metrics_ref;
use aurora_plugin::{CompiledGatewaySpace, CompiledRoutePlan, EGRESS_FLAG_BODY};
use bytes::Bytes;
use http::{StatusCode, Version};
use std::mem::MaybeUninit;

/// # Safety
/// `in_ptr` and `out_ptr` must be null or point to valid aligned structs for the call duration.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_phase_egress(
    in_ptr: *const AuroraEgressInput,
    out_ptr: *mut AuroraEgressOutcome,
) -> u32 {
    if out_ptr.is_null() {
        record_ffi_error();
        return 1;
    }
    // SAFETY: `out_ptr` is valid and aligned for `AuroraEgressOutcome`; C relies on unconditional zeroing.
    unsafe {
        std::ptr::write_bytes(out_ptr, 0, 1);
    }
    if in_ptr.is_null() {
        record_ffi_error();
        return 1;
    }

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        run_egress_inner(&*in_ptr, &mut *out_ptr)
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

unsafe fn run_egress_inner(input: &AuroraEgressInput, out: &mut AuroraEgressOutcome) -> u32 {
    with_active_space(|space| {
        let Some(space) = space else {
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

        unsafe { run_egress_plugins(input, out, space, plan_id) }
    })
}

#[inline(never)]
unsafe fn run_egress_plugins(
    input: &AuroraEgressInput,
    out: &mut AuroraEgressOutcome,
    space: &CompiledGatewaySpace,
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
        fallback_unix_nanos()
    };
    let mut req_hdr_slot = MaybeUninit::<HeaderView<'_>>::uninit();
    unsafe { HeaderView::init_at(req_hdr_slot.as_mut_ptr(), req_raw.as_slice(), egress_nanos) };
    let _req_hdr_guard = DropInPlace(req_hdr_slot.as_mut_ptr());
    let req_headers = unsafe { req_hdr_slot.assume_init_ref() };

    let mut req_state = RequestState::new((egress_nanos as u128) << 64 | (plan_id as u128));
    req_state.route_id = u16::try_from(plan_id).unwrap_or(u16::MAX);
    req_state.ingress_time_nanos = egress_nanos;

    let mut resp_raw_slot = MaybeUninit::<RawHeaderStorage<'_>>::uninit();
    unsafe { RawHeaderStorage::init_at(resp_raw_slot.as_mut_ptr()) };
    let _resp_raw_guard = DropInPlace(resp_raw_slot.as_mut_ptr());
    let resp_raw = unsafe { resp_raw_slot.assume_init_mut() };
    unsafe { resp_raw.load(input.resp_headers, input.resp_headers_count) };
    let ct_bytes = unsafe { c_slice(input.content_type, input.content_type_len) };
    resp_raw.push_synthetic(b"content-type", ct_bytes);
    if (input.flags & AURORA_EGRESS_IN_HAS_CONTENT_ENCODING) != 0 {
        resp_raw.push_synthetic(b"content-encoding", b"identity");
    }

    let status = StatusCode::from_u16(input.upstream_status).unwrap_or(StatusCode::OK);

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
    space: &'a CompiledGatewaySpace,
    plan_id: u32,
    plan: &'a CompiledRoutePlan,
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
    let is_ws = (input.flags & AURORA_EGRESS_IN_WEBSOCKET) != 0;
    let has_ce = (input.flags & AURORA_EGRESS_IN_HAS_CONTENT_ENCODING) != 0;

    if (ctx.plan.egress_flags & EGRESS_FLAG_BODY) != 0
        && !is_head
        && !is_ws
        && input.content_length != 0
        && (200..300).contains(&input.upstream_status)
    {
        let max_cap = ctx.plan.max_compress_body_bytes as usize;
        let within_cap = input.content_length == usize::MAX || input.content_length <= max_cap;
        out.max_compress_body_bytes = ctx.plan.max_compress_body_bytes;
        if !has_ce && within_cap && accepts_supported_encoding(ae_bytes) {
            out.need_body_filter = 1;
        }
    }

    out.action = if out.headers_count > 0 || out.need_body_filter != 0 {
        AURORA_EGRESS_MUTATED
    } else {
        AURORA_EGRESS_PASSTHROUGH
    };
    0
}

#[inline(never)]
unsafe fn run_egress_body(
    input: &AuroraEgressInput,
    out: &mut AuroraEgressOutcome,
    ctx: &EgressStageCtx<'_, '_>,
) -> u32 {
    let raw_body = unsafe { c_slice(input.body, input.body_len) };
    let initial_body = if raw_body.is_empty() {
        Body::Empty
    } else {
        Body::Bytes(Bytes::copy_from_slice(raw_body))
    };
    let mut resp_slot = MaybeUninit::<L7Response<'_>>::uninit();
    unsafe {
        L7Response::init_at(
            resp_slot.as_mut_ptr(),
            ctx.status,
            Version::HTTP_11,
            ctx.resp_raw,
            ctx.egress_nanos,
            initial_body,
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
            // QUIRK: Fail open before emitting Content-Encoding so raw body never ships with mismatched encoding.
            record_ffi_error();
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
    out.action = if mutated || out.headers_count > 0 {
        AURORA_EGRESS_MUTATED
    } else {
        AURORA_EGRESS_PASSTHROUGH
    };
    0
}

fn trim_ows(mut s: &[u8]) -> &[u8] {
    while let Some((&b, rest)) = s.split_first() {
        if b == b' ' || b == b'\t' {
            s = rest;
        } else {
            break;
        }
    }
    while let Some((&b, rest)) = s.split_last() {
        if b == b' ' || b == b'\t' {
            s = rest;
        } else {
            break;
        }
    }
    s
}

fn qvalue_is_zero(params: &[u8]) -> bool {
    for param in params.split(|&b| b == b';') {
        let p = trim_ows(param);
        let Some(eq) = p.iter().position(|&b| b == b'=') else {
            continue;
        };
        let key = trim_ows(&p[..eq]);
        if !key.eq_ignore_ascii_case(b"q") {
            continue;
        }
        let val = trim_ows(&p[eq + 1..]);
        if val.is_empty() {
            return true;
        }
        let has_nonzero = val.iter().any(|&b| (b'1'..=b'9').contains(&b));
        return !has_nonzero;
    }
    false
}

fn accepts_supported_encoding(ae: &[u8]) -> bool {
    for item in ae.split(|&b| b == b',') {
        let (coding_raw, params) = match item.iter().position(|&b| b == b';') {
            Some(semi) => (&item[..semi], &item[semi + 1..]),
            None => (item, &[][..]),
        };
        let coding = trim_ows(coding_raw);
        let supported = coding.eq_ignore_ascii_case(b"zstd")
            || coding.eq_ignore_ascii_case(b"br")
            || coding.eq_ignore_ascii_case(b"gzip");
        if supported && !qvalue_is_zero(params) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::accepts_supported_encoding;

    #[test]
    fn accept_encoding_tokens() {
        assert!(accepts_supported_encoding(b"gzip, deflate, br"));
        assert!(accepts_supported_encoding(b"zstd;q=1.0, gzip;q=0.5"));
        assert!(!accepts_supported_encoding(b"x-broken, abbr"));
        assert!(!accepts_supported_encoding(b"gzip;q=0, br;q=0.000"));
        assert!(accepts_supported_encoding(b"gzip;q=0, br;q=0.1"));
        assert!(!accepts_supported_encoding(b"identity"));
    }
}
