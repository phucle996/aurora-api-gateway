# Architecture & Binary Contract (`aurora-ffi`)

## 1. Crate Structure & Ownership

| Path | Responsibility |
|---|---|
| [src/abi.rs](./src/abi.rs) | C ABI v9 constants, `#[repr(C)]` boundary structs, and compile-time `LP64` size/offset `const assert!` checks |
| [src/marshal.rs](./src/marshal.rs) | `c_slice`, fail-closed `r->pool` `alloc_and_copy`, `DropInPlace`, inline+spill `RawHeaderStorage`, `emit_directives`, and `#[cold]` error/clock fallbacks |
| [src/lifecycle.rs](./src/lifecycle.rs) | Master/worker SHM arena lifecycle, `50 ms` binary SHM sync (`compile_bundle_from_shm`), `SPACE_EPOCH` + TLS `CompiledGatewaySpace` cache, and `SCHED_IDLE` shadow runtime |
| [src/ingress.rs](./src/ingress.rs) | Phase 1 ingress execution, streaming SHA-256 wrappers, zero-copy native `L7Request` assembly (binary `client_ip: [u8; 16]`), path byte validation, and `Action` mapping |
| [src/egress.rs](./src/egress.rs) | Phase 2 `STAGE_HEAD` / `STAGE_BODY` dispatch over native `L7Response` and token-aware `Accept-Encoding` negotiation (`q=0` aware) |
| [src/log.rs](./src/log.rs) | In-flight counters, `RequestMetricsSample` recording, and outlined `TelemetryRecord` emission (`u128::from_be_bytes(client_ip)` with zero ASCII IP parsing) |
| [tests/ffi_pipeline.rs](./tests/ffi_pipeline.rs) | End-to-end integration tests exercising only the public C ABI |
| [benches/ffi_hotpath.rs](./benches/ffi_hotpath.rs) | Standalone hot-path benchmark across all three phases and TLS cache hits |

---

## 2. C ABI v9 Memory Layout (`LP64`)

Enforced identically at compile time in [src/abi.rs](./src/abi.rs) and [adapters/nginx/include/ffi.h](../../adapters/nginx/include/ffi.h) (`AURORA_ABI_VERSION == 9`):

| Struct | Size | Critical Offsets | Layout Notes |
|---|---:|---|---|
| `AuroraHeader` | **40 B** | `name@0`, `value@8`, `lowcase_name@16`, `name_len@24`, `value_len@28`, `op@32` | 8-byte aligned; `AURORA_MAX_HEADERS = 64` per call |
| `AuroraSha256Ctx` | **256 B** | `words[32]@0` | Opaque POD for incremental SHA-256 |
| `AuroraIngressInput` | **176 B** | `client_ip@32`, `req_body@120`, `now_unix_nanos@144`, `request_id@152`, `ja4@160`, `tls_traits@168`, `wire_traits@170` | Carries binary 16-byte `client_ip` (IPv4-mapped `::ffff:a.b.c.d` or IPv6), C-minted `request_id`, OpenSSL FoxIO `ja4` + 16-bit `tls_traits`, H2 16-bit `wire_traits`, and `http_version` bits |
| `AuroraIngressOutcome` | **2,672 B** | `headers@112` | `0` dead padding bytes; dropped `request_id` & `ingress_time_nanos` echo fields |
| `AuroraEgressInput` | **168 B** | `body@128`, `now_unix_nanos@160` | 0 dead padding bytes; `upstream_status` (`u16`), `stage` (`u8`), `flags` (`u8`) |
| `AuroraEgressOutcome` | **2,592 B** | `headers@16`, `out_body@2576` | 0 dead padding bytes |
| `AuroraLogInput` | **128 B** | `client_ip@80`, `request_id@96`, `ingress_time_nanos@104`, `upstream_duration_ns@112`, `gateway_duration_ns@120` | Exact `2 x 64 B` cache lines; binary 16-byte `client_ip`, 0 dead padding bytes |

---

## 3. Concurrency, Memory & Failure Invariants

### Zero-Lock Active Space Read (`SPACE_EPOCH` + TLS Cache)
NGINX workers run all traffic hooks and the `50 ms` `aurora_policy_sync` timer on the same worker thread, while `aurora-shadow-{id}` never reads `CompiledGatewaySpace`. Each reload updates `ACTIVE_SPACE` under a write lock and increments `SPACE_EPOCH` (`Ordering::Release`). Hot callers check `SPACE_EPOCH.load(Ordering::Acquire)` against a `thread_local!` `(epoch, Option<Arc<CompiledGatewaySpace>>)` slot and only enter `#[cold]` lock/clone refresh on reload. Steady-state reads execute **0 `lock` instructions** and **0 `Arc` refcount mutations**, while remaining linearizable under multi-threaded Rust tests.

### `r->pool` Arena Ownership & Outcome Zeroing
- Rust never returns heap pointers owned by Rust allocators across the FFI boundary. Every string or payload returned to C (`target_upstream`, `rewrite_uri`, `location`, `content_type`, `respond_body`, `headers`, `out_body`) is copied into NGINX's `r->pool` via `alloc_fn`.
- Both `aurora_phase_ingress` and `aurora_phase_egress` unconditionally zero `out_ptr` on entry and on panic unwind, allowing C callers to skip redundant stack zeroing safely.

### Fail-Closed vs Fail-Open Boundaries
- **Panic containment**: Every phase entrypoint wraps Rust execution in `catch_unwind`, records an FFI error, zeroes `out_ptr`, and returns `1`.
- **Ingress OOM / overflow (fail-closed)**: If `r->pool` allocation fails for `target_upstream`, `rewrite_uri`, `location`, `content_type`, `respond_body`, or any header directive, or if directives exceed `AURORA_MAX_HEADERS` (`64`) or `u32::MAX` length, ingress returns `1` (`500`) instead of silently dropping routing/security mutations.
- **Egress body OOM (fail-open)**: If `STAGE_BODY` fails to allocate `out_body` in `r->pool`, egress records an FFI error and returns `AURORA_EGRESS_PASSTHROUGH` before emitting `Content-Encoding`, preventing raw bodies from shipping with a mismatched encoding header.
- **Accept-Encoding negotiation**: Parses comma-separated RFC codings with optional whitespace and `;q=...` weights, rejecting substring false positives (`x-broken`, `abbr`) and `q=0` opt-outs.
- **Narrow integer safety**: `plan_id` saturates to `u16::MAX` via `u16::try_from` when mapping to `route_id`; ingress validates path bytes inline (non-empty, ASCII `0x21..=0x7e`) and returns `400 Bad Request` on invalid paths.
- **Bundle sync diagnostics**: `aurora_policy_sync` logs `tracing::warn!` and increments `ffi_errors_total` if `compile_bundle_from_shm` rejects a bundle while retaining the previous active space.

---

## 4. Release Assembly Verification (`target/release/libaurora_ffi.a`)

Disassembly of `target/release/libaurora_ffi.a` comparing pre-refactor (`RwLock` + `Arc::clone` + `next_request_id` TLS + inlined multi-writer metrics) vs current ABI v7:

| Symbol | Before (`insns` / `lock*`) | After ABI v7 (`insns` / `lock*`) |
|---|---:|---:|
| `aurora_policy_generation` | `56` / `4` | **`56`** / **`0`** |
| `aurora_ingress_body_policy` | `192` / `6` | **`139`** / **`0`** |
| `aurora_phase_egress` | `348` / `9` | **`170`** / **`0`** |
| `aurora_phase_ingress` | `709` / `10` | **`260`** / **`0`** |
| `aurora_phase_log` | `504` / `13` | **`227`** / **`0`** |
| `aurora_in_flight_enter` | `56` / `1` | **`18`** / **`0`** |
| `aurora_in_flight_leave` | `65` / `1` | **`21`** / **`0`** |

### Hot-Path Benchmark (`cargo bench -p aurora-ffi --bench ffi_hotpath`)

| Benchmark Case | Iterations | Time / op |
|---|---:|---:|
| `aurora_policy_generation` (TLS cache hit) | 2,000,000 | **0.87 ns** |
| `aurora_phase_log` (no subscriber) | 500,000 | **10.83 ns** |
| `aurora_phase_egress` (0-plugin passthrough) | 500,000 | **32.71 ns** |
| `aurora_phase_ingress` (0-plugin `/pass`) | 500,000 | **58.30 ns** |
| `aurora_phase_egress` (`HEAD` rhm+comp, `N=8`) | 100,000 | **162.44 ns** |
| `aurora_phase_ingress` (`hm` `/allow`, `N=8`) | 200,000 | **562.50 ns** |
| `aurora_phase_egress` (`BODY` gzip 512 B) | 20,000 | **61,264.00 ns** |
