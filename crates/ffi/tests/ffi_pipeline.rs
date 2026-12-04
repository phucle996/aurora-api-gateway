use aurora_ffi::*;
use libc::c_void;
use std::ptr;
use std::sync::Mutex;

static FFI_TEST_MUTEX: Mutex<()> = Mutex::new(());

struct VecArena(Vec<Vec<u8>>);

unsafe extern "C" fn test_alloc(ctx: *mut c_void, len: usize) -> *mut u8 {
    let arena = unsafe { &mut *(ctx as *mut VecArena) };
    let mut buf = vec![0u8; len];
    let ptr = buf.as_mut_ptr();
    arena.0.push(buf);
    ptr
}

fn base_ingress_input(arena: &mut VecArena, path: &[u8]) -> AuroraIngressInput {
    AuroraIngressInput {
        alloc_fn: Some(test_alloc),
        alloc_ctx: (arena as *mut VecArena).cast(),
        in_headers: ptr::null(),
        in_headers_count: 0,
        in_flags: AURORA_INGRESS_IN_HTTPS,
        client_ip: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 10, 0, 0, 1],
        host: b"api.test".as_ptr(),
        host_len: 8,
        path: path.as_ptr(),
        path_len: path.len(),
        method: b"GET".as_ptr(),
        method_len: 3,
        query: ptr::null(),
        query_len: 0,
        content_length: 0,
        req_body: ptr::null(),
        req_body_len: 0,
        req_body_sha256: ptr::null(),
        now_unix_nanos: 0,
        request_id: 0x0123_4567_89ab_cdef,
        ja4: 0,
        tls_traits: 0,
        wire_traits: 0,
        _pad_fp: 0,
        resume_token: 0,
    }
}

fn publish_json_bundle(generation: u64, bundle: serde_json::Value) {
    let snap: aurora_plugin::CompiledBundleSnapshot =
        serde_json::from_value(bundle).expect("valid snapshot json");
    let bytes = aurora_plugin::pack_snapshot_to_shm(&snap).expect("pack_snapshot_to_shm");
    assert_eq!(
        unsafe { aurora_shm_publish_bundle(generation, bytes.as_ptr(), bytes.len()) },
        0
    );
    aurora_policy_sync();
    assert_eq!(aurora_policy_generation(), generation);
}

#[test]
fn ffi_pipeline_lifecycle() {
    let _lock = FFI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let _ = std::fs::remove_file(aurora_engine::BUNDLE_SHM_PATH);

    assert_eq!(aurora_abi_version(), AURORA_ABI_VERSION);
    assert_eq!(aurora_process_init(0), 0);

    publish_json_bundle(
        42,
        serde_json::json!({
            "version": 5,
            "generation": 42,
            "etps": [],
            "ingress_plugins": [
                {"id": "hm-0", "kind": "header_mutation", "config": {"set_headers": {"x-gateway": "aurora-v6"}}},
                {"id": "term-1", "kind": "request_termination", "config": {"status_code": 418, "content_type": "text/plain", "body": "teapot", "headers": {}}},
                {"id": "waf-2", "kind": "waf_lite", "config": {"patterns": ["union select", "<script"]}},
                {"id": "redir-3", "kind": "https_redirect", "config": {"status_code": 308, "https_port": 443}},
                {"id": "unauth-4", "kind": "request_termination", "config": {"status_code": 401, "content_type": "application/json", "body": "{\"err\":\"unauth\"}", "headers": {"www-authenticate": "Basic realm=\"aurora\""}}},
                {"id": "rl-5", "kind": "resource_limit", "config": {"max_body_bytes": 128, "require_content_length": true}}
            ],
            "egress_plugins": [
                {"id": "rhm-0", "kind": "response_header_mutation", "config": {"remove_headers": [], "set_headers": {}, "append_headers": {"x-append": "once"}, "set_if_missing": {}}},
                {"id": "comp-1", "kind": "response_compression", "config": {"algorithms": ["gzip"], "min_length_bytes": 64, "gzip_level": 6, "brotli_level": 2, "zstd_level": 1, "zstd_dict": null, "content_types": ["application/json"]}}
            ],
            "background_plugins": [],
            "routes": [
                {"name": "allow-route", "host": "*", "path_prefix": "/allow", "ingress_ids": [0], "egress_ids": [0, 1], "upstreams": ["backend-a"]},
                {"name": "block-route", "host": "*", "path_prefix": "/block", "ingress_ids": [1], "egress_ids": [], "upstreams": []},
                {"name": "waf-route", "host": "*", "path_prefix": "/waf", "ingress_ids": [2], "egress_ids": [], "upstreams": ["backend-a"]},
                {"name": "redir-route", "host": "*", "path_prefix": "/redir", "ingress_ids": [3], "egress_ids": [], "upstreams": []},
                {"name": "unauth-route", "host": "*", "path_prefix": "/unauth", "ingress_ids": [4], "egress_ids": [], "upstreams": []},
                {"name": "rl-route", "host": "*", "path_prefix": "/rl", "ingress_ids": [5], "egress_ids": [], "upstreams": ["backend-a"]}
            ]
        }),
    );

    let mut arena = VecArena(Vec::new());
    let mut out = unsafe { std::mem::zeroed::<AuroraIngressOutcome>() };

    let fixed_ns = 1_750_000_123_456_789_012u64;
    let fixed_req_id = 0xfeed_face_cafe_beefu64;
    let mut allow_in = base_ingress_input(&mut arena, b"/allow");
    allow_in.now_unix_nanos = fixed_ns;
    allow_in.request_id = fixed_req_id;
    assert_eq!(unsafe { aurora_phase_ingress(&allow_in, &raw mut out) }, 0);
    assert_eq!(out.action, AURORA_INGRESS_ALLOW);
    assert_eq!(out.plan_id, 0);
    assert!(out.headers_count >= 2);
    let saved_req_id = fixed_req_id;
    let saved_ingress_ns = fixed_ns;

    let block_in = base_ingress_input(&mut arena, b"/block");
    assert_eq!(unsafe { aurora_phase_ingress(&block_in, &raw mut out) }, 0);
    assert_eq!(out.action, AURORA_INGRESS_RESPOND);
    assert_eq!(out.respond_status, 418);
    assert!(out.headers_count >= 1);
    let first_hdr_name = unsafe {
        std::slice::from_raw_parts(out.headers[0].name, out.headers[0].name_len as usize)
    };
    assert_eq!(first_hdr_name, b"x-request-id");

    let mut redir_in = base_ingress_input(&mut arena, b"/redir");
    redir_in.in_flags = 0;
    assert_eq!(unsafe { aurora_phase_ingress(&redir_in, &raw mut out) }, 0);
    assert_eq!(out.respond_kind, AURORA_RESPOND_REDIRECT);
    assert!(out.location_len > 0);

    let unauth_in = base_ingress_input(&mut arena, b"/unauth");
    assert_eq!(unsafe { aurora_phase_ingress(&unauth_in, &raw mut out) }, 0);
    assert_eq!(out.respond_status, 401);
    assert_eq!(out.www_authenticate, 0);

    let bad_uri_in = base_ingress_input(&mut arena, b"/allow/bad\r\nuri");
    assert_eq!(unsafe { aurora_phase_ingress(&bad_uri_in, &raw mut out) }, 0);
    assert_eq!(out.action, AURORA_INGRESS_RESPOND);
    assert_eq!(out.respond_status, 400);

    let space_uri_in = base_ingress_input(&mut arena, b"/allow/my file.txt");
    assert_eq!(unsafe { aurora_phase_ingress(&space_uri_in, &raw mut out) }, 0);
    assert_eq!(out.action, AURORA_INGRESS_ALLOW);

    let mut max_sha = 0u64;
    let mut max_body = 0u64;
    let policy = unsafe {
        aurora_ingress_body_policy(
            b"api.test".as_ptr(),
            8,
            b"/waf".as_ptr(),
            4,
            &raw mut max_sha,
            &raw mut max_body,
        )
    };
    assert_ne!(policy & AURORA_INGRESS_FLAG_BODY, 0);
    let sqli = b"q=1 union select password from users";
    let mut waf_in = base_ingress_input(&mut arena, b"/waf");
    waf_in.req_body = sqli.as_ptr();
    waf_in.req_body_len = sqli.len();
    assert_eq!(unsafe { aurora_phase_ingress(&waf_in, &raw mut out) }, 0);
    assert_eq!(out.action, AURORA_INGRESS_RESPOND);
    assert_eq!(out.respond_status, 403);

    let rl_policy = unsafe {
        aurora_ingress_body_policy(
            b"api.test".as_ptr(),
            8,
            b"/rl".as_ptr(),
            3,
            &raw mut max_sha,
            &raw mut max_body,
        )
    };
    assert_ne!(rl_policy & AURORA_INGRESS_FLAG_BODY_LIMIT, 0);
    assert_ne!(rl_policy & AURORA_INGRESS_FLAG_REQUIRE_CONTENT_LENGTH, 0);
    assert_eq!(max_body, 128);

    let mut rl_chunked = base_ingress_input(&mut arena, b"/rl");
    rl_chunked.in_flags |= AURORA_INGRESS_IN_CHUNKED;
    assert_eq!(unsafe { aurora_phase_ingress(&rl_chunked, &raw mut out) }, 0);
    assert_eq!(out.action, AURORA_INGRESS_RESPOND);
    assert_eq!(out.respond_status, 411);

    let mut rl_big = base_ingress_input(&mut arena, b"/rl");
    rl_big.content_length = 256;
    assert_eq!(unsafe { aurora_phase_ingress(&rl_big, &raw mut out) }, 0);
    assert_eq!(out.action, AURORA_INGRESS_RESPOND);
    assert_eq!(out.respond_status, 413);

    unsafe extern "C" fn null_alloc(_ctx: *mut c_void, _len: usize) -> *mut u8 {
        ptr::null_mut()
    }
    let mut oom_in = base_ingress_input(&mut arena, b"/allow");
    oom_in.alloc_fn = Some(null_alloc);
    assert_eq!(unsafe { aurora_phase_ingress(&oom_in, &raw mut out) }, 1);

    let body = b"{\"msg\":\"aurora ffi v6 compression test payload repeated repeated repeated aurora ffi v6 compression test payload repeated repeated repeated\"}";
    let mut eout = unsafe { std::mem::zeroed::<AuroraEgressOutcome>() };
    let ein_head = AuroraEgressInput {
        generation: 42,
        plan_id: 0,
        upstream_status: 200,
        stage: AURORA_EGRESS_STAGE_HEAD,
        flags: 0,
        req_headers: ptr::null(),
        resp_headers: ptr::null(),
        req_headers_count: 0,
        resp_headers_count: 0,
        host: b"api.test".as_ptr(),
        host_len: 8,
        path: b"/allow".as_ptr(),
        path_len: 6,
        method: b"GET".as_ptr(),
        method_len: 3,
        content_type: b"application/json".as_ptr(),
        content_type_len: 16,
        content_length: body.len(),
        accept_encoding: b"gzip".as_ptr(),
        accept_encoding_len: 4,
        body: ptr::null(),
        body_len: 0,
        alloc_ctx: (&raw mut arena).cast(),
        alloc_fn: Some(test_alloc),
        now_unix_nanos: fixed_ns,
    };
    assert_eq!(unsafe { aurora_phase_egress(&ein_head, &raw mut eout) }, 0);
    assert_eq!(eout.action, AURORA_EGRESS_MUTATED);
    assert_eq!(eout.need_body_filter, 1);

    let ein_head_method = AuroraEgressInput {
        method: b"HEAD".as_ptr(),
        method_len: 4,
        ..ein_head
    };
    assert_eq!(
        unsafe { aurora_phase_egress(&ein_head_method, &raw mut eout) },
        0
    );
    assert_eq!(eout.need_body_filter, 0);

    let ein_body = AuroraEgressInput {
        stage: AURORA_EGRESS_STAGE_BODY,
        body: body.as_ptr(),
        body_len: body.len(),
        ..ein_head
    };
    assert_eq!(unsafe { aurora_phase_egress(&ein_body, &raw mut eout) }, 0);
    assert_eq!(eout.action, AURORA_EGRESS_MUTATED);
    assert!(!eout.out_body.is_null() && eout.out_body_len > 0 && eout.out_body_len < body.len());
    for h in &eout.headers[..eout.headers_count as usize] {
        let name = unsafe { std::slice::from_raw_parts(h.name, h.name_len as usize) };
        assert!(!name.eq_ignore_ascii_case(b"x-append"));
        assert!(!name.eq_ignore_ascii_case(b"content-length"));
    }

    let ein_body_oom = AuroraEgressInput {
        alloc_ctx: ptr::null_mut(),
        alloc_fn: Some(null_alloc),
        ..ein_body
    };
    assert_eq!(unsafe { aurora_phase_egress(&ein_body_oom, &raw mut eout) }, 0);
    assert_eq!(eout.action, AURORA_EGRESS_PASSTHROUGH);
    assert!(eout.out_body.is_null());

    let before = aurora_observability::global_metrics_ref().snapshot();
    let lin = AuroraLogInput {
        plan_id: 0,
        status: 200,
        flags: 3u16 << AURORA_LOG_FLAGS_RETRY_SHIFT,
        duration_ns: 45_000,
        bytes_in: 64,
        bytes_out: 128,
        method: b"GET".as_ptr(),
        method_len: 3,
        host: b"api.test".as_ptr(),
        host_len: 8,
        path: b"/allow".as_ptr(),
        path_len: 6,
        client_ip: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 10, 0, 0, 1],
        request_id: saved_req_id,
        ingress_time_nanos: saved_ingress_ns,
        upstream_duration_ns: 30_000,
        gateway_duration_ns: 15_000,
    };
    assert_eq!(unsafe { aurora_phase_log(&lin) }, 0);
    assert_eq!(unsafe { aurora_phase_log(ptr::null()) }, 1);
    let delta = aurora_observability::global_metrics_ref()
        .snapshot()
        .delta_since(&before);
    assert_eq!(delta.gateway.request_duration.sum_ns, 45_000);
    assert_eq!(delta.gateway.gateway_duration.sum_ns, 15_000);
    assert_eq!(delta.gateway.upstream_duration.sum_ns, 30_000);
    assert_eq!(delta.gateway.upstream_retries, 3);
    assert_eq!(delta.global.ffi_errors_total, 1);

    aurora_process_exit();
    let _ = std::fs::remove_file(aurora_engine::BUNDLE_SHM_PATH);
}

#[test]
fn phase_log_tls_url_encoding() {
    let _lock = FFI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let store = aurora_observability::global_telemetry_store();
    let sub = store.subscribe(16);

    let tls_in = AuroraLogInput {
        plan_id: 0,
        status: 200,
        flags: AURORA_LOG_FLAG_TLS,
        duration_ns: 10_000,
        bytes_in: 64,
        bytes_out: 128,
        method: b"GET".as_ptr(),
        method_len: 3,
        host: b"api.test".as_ptr(),
        host_len: 8,
        path: b"/v1/tls?a=1".as_ptr(),
        path_len: 11,
        client_ip: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 10, 0, 0, 1],
        request_id: 0xDEAD_BEEF_0000_0001,
        ingress_time_nanos: 1_710_000_000_000_000_001,
        upstream_duration_ns: 8_000,
        gateway_duration_ns: 2_000,
    };
    let plain_in = AuroraLogInput {
        flags: 0,
        path: b"/v1/plain?b=2".as_ptr(),
        path_len: 13,
        request_id: 0xDEAD_BEEF_0000_0002,
        ingress_time_nanos: 1_710_000_000_000_000_002,
        ..tls_in
    };

    assert_eq!(unsafe { aurora_phase_log(&tls_in) }, 0);
    assert_eq!(unsafe { aurora_phase_log(&plain_in) }, 0);
    store.flush_all_lanes(64);

    let mut tls_url = None;
    let mut plain_url = None;
    while let Some(batch) = sub.try_recv_batch() {
        for rec in batch.as_slice() {
            if rec.request_id == 0xDEAD_BEEF_0000_0001 {
                tls_url = Some(rec.url().to_owned());
            } else if rec.request_id == 0xDEAD_BEEF_0000_0002 {
                plain_url = Some(rec.url().to_owned());
            }
        }
    }
    assert_eq!(tls_url.as_deref(), Some("https://api.test/v1/tls?a=1"));
    assert_eq!(plain_url.as_deref(), Some("http://api.test/v1/plain?b=2"));
}
