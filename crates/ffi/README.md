# Aurora FFI v5 (`aurora-ffi`)

```text
+-----------------------------------------------------------------------------------+
|                      AURORA API GATEWAY C ABI v5 ARCHITECTURE                     |
+-----------------------------------------------------------------------------------+
|                                                                                   |
|  [Control Path: aurora-control-worker]                                            |
|     JSON Spec ──► compile_bundle() validate ──► /dev/shm/aurora_bundle.shm (A/B)  |
|                                                         │  (50 ms seqlock sync)   |
|  [Traffic Path: NGINX Worker]                           ▼                         |
|     Client ──► NGX_HTTP_ACCESS_PHASE ──► aurora_phase_ingress()                   |
|                    │  1. Mint x-request-id + ctx->request_id (inbound only)       |
|                    │  2. Run compiled ingress_ids: &[u16] linearly                |
|                    ├─ Action::Respond / Status ──► Immediate Edge Response        |
|                    └─ Action::Continue ──► Proxy Upstream ($gateway_upstream)     |
|                                                 │                                 |
|     Client ◄── header/body_filter ◄── aurora_phase_egress() ◄── Upstream Response |
|                    │  (Always invoked; zero-alloc passthrough if egress_len == 0)   |
|                    ▼                                                              |
|                NGX_HTTP_LOG_PHASE ──► aurora_phase_log() [always invoked]         |
|                                                 │                                 |
|                                                 ▼                                 |
|  [Shadow Thread: aurora-shadow-{id} (SCHED_IDLE)]                                 |
|     Flushes TelemetryStore SPSC rings + reconciles background exporters/probes    |
+-----------------------------------------------------------------------------------+
```

## 1. What This Crate Does

`aurora-ffi` (`crates/ffi`) is the C ABI v5 boundary compiled as `libaurora_ffi.a` (`rlib`, `cdylib`, `staticlib`) and linked into NGINX via `ngx_http_gateway_module` ([adapters/nginx](../../adapters/nginx)). It bridges NGINX request lifecycle hooks to Aurora's zero-copy Rust Dataplane:

- **Worker Bootstrap & A/B Bundle Sync**: Attaches every NGINX worker process (`aurora_process_init`) to the hardcoded A/B shared-memory substrate (`/dev/shm/aurora_bundle.shm`), starts a per-worker `SCHED_IDLE` Tokio shadow thread (`aurora-shadow-{worker_id}`), and hot-swaps compiled gateway bundles every 50 ms (`aurora_policy_sync`).
- **Linear Inline Cacheline Plan Execution**: `aurora-control-worker` compiles readable plugin string IDs (`"qwe"`, `"hm-0"`) into dense `u16` indices (`0..N-1`) packed inside a single 64-byte `#[repr(C, align(64))] CompiledRoutePlan` cache line (`MAX_INLINE_PLUGINS_PER_ROUTE = 26`). C invokes all 3 phase hooks unconditionally without early-skip branching; routes with `ingress_len == 0` or `egress_len == 0` short-circuit in Rust before any `HeaderStore` heap allocation.
- **Unconditional Request Identification**: Mints a W3C 128-bit `x-request-id` (`timestamp_nanos` + SplitMix64 `entropy`) at the start of Phase 1 (`aurora_phase_ingress`) for every incoming request before routing or plugin checks, injects `x-request-id` into inbound upstream request headers only (never injected into client responses), and propagates `request_id` + `ingress_time_nanos` through `ngx_http_gateway_ctx_t` directly into Phase 3 (`aurora_phase_log`).
- **Bounded Egress Filtering**: Supports synchronous header mutation (`STAGE_HEAD`) and delayed-header response compression up to `max_compress_body_bytes` (default 2 MiB, `STAGE_BODY`).
- **Always-Active Accounting & Telemetry**: Phase 3 (`aurora_phase_log`) always records metrics (`record_early_completion`) and unconditionally pushes a 256-byte `TelemetryRecord` into `TelemetryStore` SPSC rings; background shadow flushing discards unsubscribed batches cleanly every 50 ms.

## 2. Where It Sits in Aurora API Gateway

| Component / Phase | NGINX Hook | Rust Entry Point | Execution Context | Responsibilities |
|---|---|---|---|---|
| **Process Init** | `init_process` | `aurora_process_init(worker_id)` | NGINX Worker | Check `AURORA_ABI_VERSION == 5`, map `/dev/shm/aurora_bundle.shm`, spawn shadow thread, arm 50 ms sync timer |
| **Phase 1: Ingress** | `NGX_HTTP_ACCESS_PHASE` | `aurora_phase_ingress(&in, &out)` | NGINX Worker | Mint `x-request-id`, match `(host, path)` in `FlatHostRouter`, execute inline `ingress_slice()`, select upstream / rewrite URI / mutate headers / short-circuit |
| **Phase 2: Egress** | `header_filter` + `body_filter` | `aurora_phase_egress(&ein, &out)` | NGINX Worker | Always invoked; return zero-alloc `PASSTHROUGH` if `egress_len == 0`, else mutate response headers (`STAGE_HEAD`) and buffer/compress body (`STAGE_BODY`) |
| **Phase 3: Log** | `NGX_HTTP_LOG_PHASE` | `aurora_phase_log(&lin)` | NGINX Worker | Always invoked; record exact metrics & unconditionally emit `TelemetryRecord` using saved `ctx->request_id` |
| **Background** | `50 ms` timer + Tokio select | `aurora-shadow-{id}` | Shadow Thread (`SCHED_IDLE`) | Flush telemetry lanes, scrape/push Prometheus, OTLP, StatsD, Kafka/S3/ClickHouse, active health probes |

## 3. Requirements & Prerequisites

- **Rust Toolchain**: Workspace pinned in [Cargo.toml](../../Cargo.toml) (`edition = "2024"`, `rust-version = "1.98.1"`).
- **C Compiler & NGINX Headers**: Required when linking `libaurora_ffi.a` into `ngx_http_gateway_module` (NGINX `1.30.4` supported out of the box via `scripts/build-nginx-module.sh`).
- **Hardcoded SHM Path**: `/dev/shm/aurora_bundle.shm` (`BUNDLE_SHM_PATH` in `aurora-engine`) must be readable by NGINX worker processes (`aurora-control-worker` creates it with mode `0644`). There is no runtime config flag or fallback path.
- **ABI Version Lock**: `aurora_abi_version()` must match `AURORA_ABI_VERSION` (`5`) in [adapters/nginx/include/ffi.h](../../adapters/nginx/include/ffi.h); mismatch aborts worker initialization (`NGX_ERROR`).

## 4. Quick Build & Verification

```bash
# Run Rust FFI unit tests (including C/Rust #[repr(C)] ABI layout checks) and clippy
cargo test -p aurora-ffi
cargo clippy -p aurora-ffi --all-targets -- -D warnings

# Build libaurora_ffi.a (release) + NGINX 1.30.4 dynamic module + run C smoke harness
bash scripts/build-nginx-module.sh 1.30.4
cc -O2 -Wall -Wextra -Werror adapters/nginx/tests/ffi_smoke.c target/release/libaurora_ffi.a \
  -lpthread -ldl -lm -o /tmp/ffi_smoke_v5 && /tmp/ffi_smoke_v5

# End-to-end live test (aurora-control-worker --mode local --once + real NGINX)
bash scripts/test-nginx-live.sh
```

## 5. Documentation Directory

- [ARCHITECTURE.md](./ARCHITECTURE.md): Deep internals, `#[repr(C)]` struct memory layouts, `r->pool` allocation ownership, A/B seqlock sync, header anti-smuggling rules, and egress body buffering state machine.
- [adapters/nginx/README.md](../../adapters/nginx/README.md): NGINX module configuration directives (`gateway`, `gateway_upstream`, `$gateway_upstream`) and build scripts.
