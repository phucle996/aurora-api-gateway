# Aurora FFI v5 Deep Architecture (`aurora-ffi`)

This document describes the binary interface, memory ownership, synchronization primitives, and failure invariants between `adapters/nginx` (C host) and `crates/ffi` (`libaurora_ffi.a`).

---

## 1. Module Responsibility & Data Flow

```text
  aurora-ffi (crates/ffi/src/)
  ├── abi.rs        ──► Canonical #[repr(C)] structs matching adapters/nginx/include/ffi.h
  │                     + HeaderStore <-> AuroraHeader codecs & OOM-safe arena copy helpers
  ├── lifecycle.rs  ──► aurora_process_init/exit, aurora_policy_sync (A/B SHM), Shadow thread
  ├── ingress.rs    ──► Phase 1: mint x-request-id, route lookup, run ingress_ids, Action mapping
  ├── egress.rs     ──► Phase 2: STAGE_HEAD & STAGE_BODY filters, gzip/br/zstd negotiation
  └── log.rs        ──► Phase 3: atomic in-flight gauges + TelemetryRecord emission (zero parse)
```

---

## 2. Binary C ABI v5 Layout (`#[repr(C)]`)

Every boundary struct uses explicit C padding and `size_of` / `offset_of!` assertions in both [abi.rs](./src/abi.rs) and [ffi_smoke.c](../../adapters/nginx/tests/ffi_smoke.c) on 64-bit targets (`LP64`):

| Struct | Byte Size | Critical Field Offsets | Purpose |
|---|---:|---|---|
| `AuroraHeader` | `40` | `name@0`, `value@8`, `lowcase_name@16`, `name_len@24`, `value_len@28`, `op@32` | Inbound/outbound HTTP header descriptor (`OP_SET=0`, `OP_ADD=1`, `OP_REMOVE=2`) |
| `AuroraIngressInput` | `168` | `alloc_fn@0`, `alloc_ctx@8`, `in_headers@16`, `req_body@136`, `now_unix_nanos@160` | Zero-copy request metadata + NGINX `r->pool` allocator + C-captured ingress nanos |
| `AuroraIngressOutcome` | `2696` | `action@0`, `request_id@56`, `ingress_time_nanos@64`, `headers_count@128`, `headers@136` | Ingress verdict (`ALLOW`/`RESPOND`), minted request ID, upstream/rewrite targets, mutations |
| `AuroraEgressInput` | `216` | `stage@0`, `plan_id@4`, `generation@8`, `req_headers@32`, `resp_headers@48`, `body@168`, `now_unix_nanos@208` | Two-stage egress metadata (`STAGE_HEAD=0` or `STAGE_BODY=1`) + C-captured egress nanos |
| `AuroraEgressOutcome` | `2616` | `action@0`, `compression_algo@4`, `need_body_filter@8`, `headers@24`, `out_body@2600` | Header mutations, body compression state, and pool-allocated transformed payload |
| `AuroraLogInput` | `136` | `generation@0`, `plan_id@8`, `status@12`, `duration_ns@16`, `request_id@104`, `ingress_time_nanos@112`, `upstream_duration_ns@120`, `gateway_duration_ns@128` | Request accounting scalars + C-borrowed slices (`method`, `host`, `path`, `client_ip`) |

### Bounded Header Array
`AURORA_MAX_HEADERS` is capped at `64` headers (`AuroraHeader headers[64]`) per ingress/egress boundary call to keep `AuroraIngressOutcome` and `AuroraEgressOutcome` purely stack-allocated in C without variable-length heap vectors. Headers beyond slot 64 are ignored at the ABI marshalling boundary (`load_header_store`, `emit_dirty_headers`, `emit_all_headers`).

---

## 3. Memory Ownership & `r->pool` Allocation Contract

Rust NEVER passes pointers owned by Rust allocators (`String`, `Vec`, `Bytes`) back to C across hook return boundaries:

1. C supplies `alloc_fn = ngx_http_gateway_pool_alloc` and `alloc_ctx = r->pool` (backed by `ngx_pnalloc`).
2. `alloc_and_copy(ctx, alloc_fn, bytes)` allocates inside `r->pool` and performs `copy_nonoverlapping`.
3. **OOM Partial-Allocation Guard**: In `emit_dirty_headers`, `emit_all_headers`, and `emit_single_header`, if allocating either the header name (`np == NULL`) or a non-empty value (`!vb.is_empty() && vp.is_null()`) returns `NULL`, the header mutation entry is skipped cleanly rather than handing C a non-zero `value_len` with a `NULL` data pointer. `bridge.c`'s `ngx_http_gateway_apply_header_mutations` enforces the symmetric check in C.
4. Temporary Rust structures (`HeaderStore`, `L7Request`, `L7Response`, `Bytes`) are dropped before returning from the FFI function. All pointers retained by NGINX (`out.target_upstream`, `out.rewrite_uri`, `out.headers`, `out.out_body`) are automatically reclaimed when NGINX destroys `r->pool`.

---

## 4. Request Identity Propagation & Header Mutation Semantics

```text
  aurora_phase_ingress()
    │
    ├─ 1. ingress_ns = current_unix_nano()
    ├─ 2. (u128_id, hdr_val) = next_request_id(ingress_ns)   ──► out.request_id (low 64b)
    │                                                           out.ingress_time_nanos (high 64b)
    ├─ 3a. No space or no matching route?
    │      └─► emit_single_header("x-request-id", hdr_val) ──► AURORA_INGRESS_ALLOW
    └─ 3b. Route matched:
           └─► headers.insert(X_REQUEST_ID, hdr_val) BEFORE space.run_ingress(...)
               ├─ Action::Continue ──► emit_dirty_headers (includes x-request-id + plugin diffs)
               └─ Action::Respond  ──► returns response without x-request-id auto-injection
```

- **Zero Client Spoofing**: `HeaderStore::insert(X_REQUEST_ID, ...)` overwrites any incoming client `x-request-id` and marks the entry dirty so `ngx_http_gateway_apply_header_mutations` invalidates (`hash = 0`) all pre-existing `x-request-id` occurrences in `r->headers_in.headers`.
- **No Response Injection**: `aurora_phase_egress` never injects `x-request-id` into `r->headers_out.headers`.
- **Multi-Value Dirty Headers**: In `emit_dirty_headers` and `emit_all_headers`, `seen_header_name(&dst[..n], name)` tracks whether a header name has already been emitted in the current output batch:
  - First emission for a header name uses `AURORA_HEADER_OP_SET` (clears existing duplicates in NGINX list to prevent smuggling).
  - Subsequent emissions for the same header name within the same batch use `AURORA_HEADER_OP_ADD` (preserves repeated headers such as `Set-Cookie` appended by plugins).
- **URI Rewrite Coherency**: When `out.rewrite_uri` is returned, `phase_ingress.c` splits path and `?query` into `r->uri` and `r->args` and resets `r->valid_unparsed_uri = 0` so `ngx_http_proxy_module` forwards the rewritten URI rather than stale `r->unparsed_uri`.

---

## 5. A/B SHM Bundle Sync & Shadow Runtime

1. **Fixed Canonical Path**: Both `aurora-control-worker` (`SpecSyncRunner`) and `aurora-ffi` (`aurora_process_init`) bind exclusively to `aurora_engine::BUNDLE_SHM_PATH` (`"/dev/shm/aurora_bundle.shm"`), created with mode `0644`. No CLI flag, env var, NGINX directive, or fallback path exists.
2. **Non-Blocking Reader Sync**: `ngx_http_gateway_policy_sync_timer_handler` invokes `aurora_policy_sync()` every 50 ms on the NGINX worker event loop:
   - Reads seqlock header + active bank via `BundleShmReader::try_read_into` (rejects odd `seq` torn writes, verifies CRC32).
   - Deserializes `CompiledBundleSnapshot` and calls `aurora_plugin::compile_bundle(&snapshot, prev_etps)` **outside** the write lock (ETP connections unchanged across reloads are reused).
   - Swaps `ACTIVE_SPACE` (`parking_lot::RwLock<Option<Arc<CompiledGatewaySpace>>>`) and updates `global_metrics_ref().global().set_active_generation(generation)`.
3. **Shadow Thread (`aurora-shadow-{worker_id}`)**: Spawned inside `aurora_process_init` and pinned to `SCHED_IDLE` (`aurora_engine::set_current_thread_idle_priority()`). Reconciles `background` plugin tasks (`metrics_exporter`, `log_exporter`, `trace_exporter`, `health_probe`) via an unbounded MPSC trigger and flushes per-core telemetry rings every 50 ms.

---

## 6. Phase 2 Egress Buffering & Delay State Machine

In `ngx_http_gateway_header_filter` and `ngx_http_gateway_body_filter`:

1. Always invoked on `gateway on;` requests when `ctx != NULL && ctx->ingress_responded == 0` (no C-side `egress_flags` early-skip branch).
2. **Zero-Alloc Pass-Through**: Inside `aurora_phase_egress`, `&space.plans[plan_id]` (`#[repr(C, align(64))] CompiledRoutePlan`) is inspected **before** calling `load_header_store`. If `plan.egress_len == 0`, returns `AURORA_EGRESS_PASSTHROUGH` with zero `HeaderStore` heap allocation.
3. `STAGE_HEAD`: runs inline `egress_slice()`, writes `out.headers` to `r->headers_out.headers`, checks `(plan.egress_flags & EGRESS_FLAG_BODY) != 0`, non-WebSocket `2xx`, missing upstream `Content-Encoding`, and known `Content-Length <= max_compress_body_bytes` (default `2 MiB`).
   - If body transformation applies (`need_body_filter == 1`), sets `ctx->headers_delayed = 1` and `r->filter_need_in_memory = 1`, returning `NGX_OK` so NGINX delays writing response headers until final body size and `Content-Encoding` are finalized.
4. `STAGE_BODY`: copies chunks into `r->pool` chain up to `max_cap`.
   - **Overflow Guard**: If `ctx->buffered_bytes + blen > max_cap`, clears `need_body_filter`, flushes delayed headers immediately, and streams queued + current chains downstream raw (uncompressed).
   - **Final Chunk (`last_buf == 1`)**: Flattens buffered bytes, invokes `aurora_phase_egress(STAGE_BODY)`, applies `Content-Encoding` + updated `Content-Length` (via `ngx_http_clear_content_length` + `r->headers_out.content_length_n`), flushes delayed headers, and forwards the compressed `ngx_chain_t` downstream.

---

## 7. Failure Isolation & Current Limitations

- **Panic Containment**: Every phase FFI entrypoint (`aurora_phase_ingress`, `aurora_phase_egress`, `aurora_phase_log`) wraps Rust execution in `std::panic::catch_unwind(AssertUnwindSafe(...))`, zeroing outcome structs and returning error status `1` instead of unwinding across C stack frames.
- **In-Flight Accounting Cleanup**: `ngx_http_gateway_pool_cleanup` registered on `r->pool` calls `aurora_in_flight_leave()`, `aurora_release_conn_token()`, and `aurora_release_cache_pin()` on request destruction even when requests abort early (client disconnect / timeout).
- **Current Limitations**:
  - `AURORA_MAX_HEADERS` truncates header vectors passed across a single C↔Rust boundary call at `64` entries.
  - Phase 2 response compression buffers bodies in `r->pool` up to `max_compress_body_bytes` (default `2 MiB`) and falls back to uncompressed pass-through when upstream payload exceeds that bound or for non-`2xx` / pre-compressed responses.
  - Upstream responses rejected by NGINX before `NGX_HTTP_ACCESS_PHASE` (or on locations with `gateway off;`) bypass `ngx_http_gateway_ingress_handler`, leaving `ctx == NULL`.
