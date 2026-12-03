use aurora_ffi::*;
use libc::c_void;
use std::hint::black_box;
use std::ptr;
use std::time::Instant;

struct BumpArena {
    buf: Vec<u8>,
    pos: usize,
}

impl BumpArena {
    fn new(cap: usize) -> Self {
        Self {
            buf: vec![0u8; cap],
            pos: 0,
        }
    }

    #[inline(always)]
    fn reset(&mut self) {
        self.pos = 0;
    }
}

unsafe extern "C" fn bump_alloc(ctx: *mut c_void, len: usize) -> *mut u8 {
    let arena = unsafe { &mut *(ctx as *mut BumpArena) };
    let aligned = (arena.pos + 7) & !7;
    if aligned + len > arena.buf.len() {
        return ptr::null_mut();
    }
    let ptr = unsafe { arena.buf.as_mut_ptr().add(aligned) };
    arena.pos = aligned + len;
    ptr
}

fn bench(name: &str, iters: u64, mut f: impl FnMut()) {
    for _ in 0..10_000.min(iters / 10).max(1_000) {
        f();
    }
    let t0 = Instant::now();
    for _ in 0..iters {
        f();
    }
    let ns = t0.elapsed().as_nanos() as f64 / iters as f64;
    println!("| {name:<44} | {iters:>10} | {ns:>8.2} ns |");
}

fn main() {
    let _ = std::fs::remove_file(aurora_engine::BUNDLE_SHM_PATH);
    assert_eq!(aurora_process_init(0), 0);

    let snap: aurora_plugin::CompiledBundleSnapshot = serde_json::from_value(serde_json::json!({
        "version": 5,
        "generation": 77,
        "etps": [],
        "ingress_plugins": [
            {"id": "hm0", "kind": "header_mutation", "config": {"set_headers": {"x-gateway": "aurora-v6"}}}
        ],
        "egress_plugins": [
            {"id": "rhm0", "kind": "response_header_mutation", "config": {"remove_headers": [], "set_headers": {"x-served-by": "aurora-v6"}, "append_headers": {}, "set_if_missing": {}}},
            {"id": "comp1", "kind": "response_compression", "config": {"algorithms": ["gzip"], "min_length_bytes": 64, "gzip_level": 6, "brotli_level": 2, "zstd_level": 1, "zstd_dict": null, "content_types": ["application/json"]}}
        ],
        "background_plugins": [],
        "routes": [
            {"name": "pass", "host": "*", "path_prefix": "/pass", "ingress_ids": [], "egress_ids": [], "upstreams": ["up-a"]},
            {"name": "allow", "host": "*", "path_prefix": "/allow", "ingress_ids": [0], "egress_ids": [0, 1], "upstreams": ["up-a"]}
        ]
    }))
    .expect("valid bundle");
    let packed = aurora_plugin::pack_snapshot_to_shm(&snap).expect("pack bundle");
    assert_eq!(
        unsafe { aurora_shm_publish_bundle(77, packed.as_ptr(), packed.len()) },
        0
    );
    aurora_policy_sync();
    assert_eq!(aurora_policy_generation(), 77);

    let mut arena = BumpArena::new(64 * 1024);
    let arena_ptr = (&raw mut arena).cast::<c_void>();
    let now_ns = 1_750_000_000_000_000_000u64;

    let hdrs: [AuroraHeader; 8] = std::array::from_fn(|_| AuroraHeader {
        name: b"x-hdr-00".as_ptr(),
        value: b"aurora-bench-val".as_ptr(),
        lowcase_name: b"x-hdr-00".as_ptr(),
        name_len: 8,
        value_len: 16,
        op: AURORA_HEADER_OP_SET,
        _pad: [0; 3],
    });

    let pass_in = AuroraIngressInput {
        alloc_fn: Some(bump_alloc),
        alloc_ctx: arena_ptr,
        in_headers: hdrs.as_ptr(),
        in_headers_count: hdrs.len() as u32,
        in_flags: AURORA_INGRESS_IN_HTTPS,
        client_ip: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 127, 0, 0, 1],
        host: b"bench.local".as_ptr(),
        host_len: 11,
        path: b"/pass".as_ptr(),
        path_len: 5,
        method: b"GET".as_ptr(),
        method_len: 3,
        query: ptr::null(),
        query_len: 0,
        content_length: 0,
        req_body: ptr::null(),
        req_body_len: 0,
        req_body_sha256: ptr::null(),
        now_unix_nanos: now_ns,
        request_id: 0x1234_5678_9abc_def0,
        ja4: 0,
        tls_traits: 0,
        wire_traits: 0,
        _pad_fp: 0,
    };
    let allow_in = AuroraIngressInput {
        path: b"/allow".as_ptr(),
        path_len: 6,
        ..pass_in
    };

    let body_512 = vec![b'a'; 512];
    let egress_pass = AuroraEgressInput {
        generation: 77,
        plan_id: 0,
        upstream_status: 200,
        stage: AURORA_EGRESS_STAGE_HEAD,
        flags: 0,
        req_headers: hdrs.as_ptr(),
        resp_headers: ptr::null(),
        req_headers_count: hdrs.len() as u32,
        resp_headers_count: 0,
        host: b"bench.local".as_ptr(),
        host_len: 11,
        path: b"/pass".as_ptr(),
        path_len: 5,
        method: b"GET".as_ptr(),
        method_len: 3,
        content_type: b"application/json".as_ptr(),
        content_type_len: 16,
        content_length: body_512.len(),
        accept_encoding: b"gzip".as_ptr(),
        accept_encoding_len: 4,
        body: ptr::null(),
        body_len: 0,
        alloc_ctx: arena_ptr,
        alloc_fn: Some(bump_alloc),
        now_unix_nanos: now_ns,
    };
    let egress_head = AuroraEgressInput {
        plan_id: 1,
        path: b"/allow".as_ptr(),
        path_len: 6,
        ..egress_pass
    };
    let egress_body = AuroraEgressInput {
        stage: AURORA_EGRESS_STAGE_BODY,
        body: body_512.as_ptr(),
        body_len: body_512.len(),
        ..egress_head
    };

    let log_in = AuroraLogInput {
        plan_id: 0,
        status: 200,
        flags: AURORA_LOG_FLAG_TLS,
        duration_ns: 45_000,
        bytes_in: 128,
        bytes_out: 512,
        method: b"GET".as_ptr(),
        method_len: 3,
        host: b"bench.local".as_ptr(),
        host_len: 11,
        path: b"/pass".as_ptr(),
        path_len: 5,
        client_ip: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 127, 0, 0, 1],
        request_id: 0x1234_5678_9abc_def0,
        ingress_time_nanos: now_ns,
        upstream_duration_ns: 30_000,
        gateway_duration_ns: 15_000,
    };

    let mut iout = unsafe { std::mem::zeroed::<AuroraIngressOutcome>() };
    let mut eout = unsafe { std::mem::zeroed::<AuroraEgressOutcome>() };

    println!("| Rust FFI Hot-Path Benchmark (ABI v7)         | Iterations | Time / op |");
    println!("|---|---:|---:|");

    bench("aurora_policy_generation (TLS cache hit)", 2_000_000, || {
        black_box(aurora_policy_generation());
    });
    bench("aurora_phase_ingress (0-plugin /pass)", 500_000, || {
        unsafe { (&mut *(arena_ptr as *mut BumpArena)).reset() };
        black_box(unsafe { aurora_phase_ingress(black_box(&pass_in), &raw mut iout) });
    });
    bench("aurora_phase_ingress (hm /allow, N=8)", 200_000, || {
        unsafe { (&mut *(arena_ptr as *mut BumpArena)).reset() };
        black_box(unsafe { aurora_phase_ingress(black_box(&allow_in), &raw mut iout) });
    });
    bench("aurora_phase_egress (0-plugin passthrough)", 500_000, || {
        unsafe { (&mut *(arena_ptr as *mut BumpArena)).reset() };
        black_box(unsafe { aurora_phase_egress(black_box(&egress_pass), &raw mut eout) });
    });
    bench("aurora_phase_egress (HEAD rhm+comp, N=8)", 100_000, || {
        unsafe { (&mut *(arena_ptr as *mut BumpArena)).reset() };
        black_box(unsafe { aurora_phase_egress(black_box(&egress_head), &raw mut eout) });
    });
    bench("aurora_phase_egress (BODY gzip 512B)", 20_000, || {
        unsafe { (&mut *(arena_ptr as *mut BumpArena)).reset() };
        black_box(unsafe { aurora_phase_egress(black_box(&egress_body), &raw mut eout) });
    });
    bench("aurora_phase_log (no telemetry subscriber)", 500_000, || {
        black_box(unsafe { aurora_phase_log(black_box(&log_in)) });
    });

    aurora_process_exit();
    let _ = std::fs::remove_file(aurora_engine::BUNDLE_SHM_PATH);
}
