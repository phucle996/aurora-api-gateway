# Aurora FFI (`aurora-ffi`)

C ABI v6 boundary (`rlib`, `cdylib`, `staticlib`) linking the NGINX C adapter ([adapters/nginx](../../adapters/nginx/README.md)) to Aurora's Rust Dataplane (`aurora-engine`, `aurora-plugin`, `aurora-observability`).

```text
[Master]  aurora_master_init(workers) -> MAP_SHARED metrics + telemetry arenas
            '-- fork()
[Worker]  aurora_process_init(id) -> attach arenas, open /dev/shm/aurora_bundle.shm, spawn shadow thread
            |-- 50 ms timer  --> aurora_policy_sync() -> compile_bundle_from_shm -> bump SPACE_EPOCH
            |-- ACCESS_PHASE --> aurora_phase_ingress() -> TLS space cache -> ALLOW / RESPOND
            |-- OUTPUT       --> aurora_phase_egress(HEAD | BODY) -> header/body transforms
            '-- LOG_PHASE    --> aurora_phase_log() -> MetricsStore + TelemetryStore ring

[Shadow]  aurora-shadow-{id} (SCHED_IDLE, current-thread Tokio)
            |-- reconcile_rx --> background plugin tasks
            '-- 20 ms tick   --> flush TelemetryStore SPSC lanes (budget 512x8)
```

## Public C Entrypoints

| Stage | Exported Symbols | Execution Context |
|---|---|---|
| **Lifecycle** | `aurora_abi_version`, `aurora_master_init`, `aurora_master_exit`, `aurora_process_init`, `aurora_process_exit` | NGINX master (`init_module`/`exit_master`) & worker (`init_process`/`exit_process`) |
| **Bundle Sync** | `aurora_policy_sync`, `aurora_policy_generation`, `aurora_shm_publish_bundle` | Worker 50 ms timer (`/dev/shm/aurora_bundle.shm`) & test harnesses |
| **Phase 1: Ingress** | `aurora_ingress_body_policy`, `aurora_sha256_{init,update,finish}`, `aurora_phase_ingress` | NGINX `NGX_HTTP_ACCESS_PHASE` & request body filter |
| **Phase 2: Egress** | `aurora_phase_egress` | NGINX output `header_filter` (`STAGE_HEAD`) & `body_filter` (`STAGE_BODY`) |
| **Phase 3: Log** | `aurora_in_flight_{enter,leave,count}`, `aurora_phase_log` | NGINX `NGX_HTTP_LOG_PHASE` & `r->pool` cleanup |

## Build, Test & Benchmark

```bash
# Unit tests (src/) + end-to-end FFI integration tests (tests/)
cargo test -p aurora-ffi
cargo clippy -p aurora-ffi --all-targets --no-deps -- -D warnings

# Rust FFI hot-path benchmark (benches/ffi_hotpath.rs)
cargo bench -p aurora-ffi --bench ffi_hotpath

# C ABI v6 _Static_assert + binary SHM smoke harness
cc -std=gnu11 -O2 -Wall -Wextra -Werror -Iadapters/nginx/include \
  adapters/nginx/tests/ffi_smoke.c target/release/libaurora_ffi.a \
  -lpthread -ldl -lm -o /tmp/ffi_smoke_v6 && /tmp/ffi_smoke_v6
```

## Documentation

- [ARCHITECTURE.md](./ARCHITECTURE.md): Module layout, C ABI v6 struct geometry, zero-lock TLS space cache, `r->pool` ownership, fail-closed/fail-open bounds, and release ASM audit.
- [adapters/nginx/README.md](../../adapters/nginx/README.md): NGINX module configuration, directives, and C-side phase invariants.
