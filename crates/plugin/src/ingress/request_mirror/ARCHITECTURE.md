# Request Mirroring Plugin (`request_mirror`) — Deep Architecture

Architectural specification covering [`aurora-plugin::ingress::request_mirror`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_mirror/) (Phase 4 decision engine) and [`aurora-gateway::pipeline::mirror`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-gateway/src/pipeline/mirror.rs) (Phase 5 asynchronous shadow dispatcher).

---

## 1. End-to-End Execution Pipeline

```text
+---------------------------------------------------------------------------------------------------+
|  PHASE 4: Frontline Traffic Worker `aurora-worker-{i}` (Hot Path, Zero Alloc / Zero I/O)           |
|                                                                                                   |
|  on_upstream_request(req: &mut L7Request, targets: &mut u32) -> Action::Continue                  |
|    1. threshold_u64 == 0? ───────────────────────────────► return false (3 CPU insns)             |
|    2. ignore_mask.matches(&req.method)? ─────────────────► return false (u16 bitwise `&`)         |
|    3. threshold_u64 == u64::MAX? ────────────────────────► set upper 16 bits                      |
|    4. aurora_engine::request_id::entropy(req.state.request_id) < threshold_u64?                      |
|         ├─ true  ──► *targets = (*targets & 0x0000_FFFF) | ((mirror_id as u32) << 16)             |
|         └─ false ──► leave mirror half 0xFFFF                                                     |
+---------------------------------------------------------------------------------------------------+
                                            │
                                            ▼
+---------------------------------------------------------------------------------------------------+
|  PHASE 5: Upstream Dispatch (`http1/2/3`, `grpc/tcp`, `grpc/udp` downstream.rs)  [#[cold]]        |
|                                                                                                   |
|  if let Some(mirror_id) = target_mirror(target_mask).filter(|&m| m != primary_id):               |
|    ├─ Empty / Buffered L7Request ──► dispatch_{http,grpc}_mirror()                                |
|    └─ Streaming H1 / H2 / gRPC-TCP ─► attach_*_mirror() attaches tee on ingress reader (mpsc 65)  |
|                                            │                                                      |
|                                            ▼  try_dispatch_shadow() -> try_send into mpsc(1024)   |
+---------------------------------------------------------------------------------------------------+
                                            │ (non-blocking; drops cleanly on full channel)
                                            ▼
+---------------------------------------------------------------------------------------------------+
|  SHADOW LANE: `aurora-shadow-{i}` (SCHED_IDLE companion thread pinned on Core `i`)                 |
|                                                                                                   |
|  WithTrafficHandle (synchronous poll-only `traffic_handle.enter()`)                               |
|    ├─ timeout(1000 ms, upstream.acquire()) + stale/GOAWAY fresh-conn retry                        |
|    ├─ Verbatim head + zero-copy `Bytes` body write (`sanitize_h1_headers`, `build_h2_uri`)        |
|    └─ Read & drain mirror response body, commit warm keep-alive lease back to pool                |
+---------------------------------------------------------------------------------------------------+
```

---

## 2. Core Data Structures & Register Layout

### 2.1 Bit-Packed Dual-Target Register (`targets: u32`)
Defined in [`targets.rs`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/targets.rs):

```text
  Bits 31..16 (Mirror Target ID)     Bits 15..0 (Primary Target ID)
 ┌──────────────────────────────────┬──────────────────────────────────┐
 │ 0xFFFF = No mirror               │ 0xFFFF = Cancelled (do not proxy)│
 │ 0..=65534 = Dense mirror index   │ 0..=65534 = Dense upstream index │
 └──────────────────────────────────┴──────────────────────────────────┘
```

- Preserves orthogonal composition: `canary` updates only bits `15..0` via `target_set_primary()`, while `request_mirror` updates only bits `31..16` via `target_set_mirror()`.
- Upstream ID `0xFFFF` (`TARGET_UNASSIGNED`) is explicitly rejected during `RequestMirrorPlugin::new()`.

### 2.2 O(1) HTTP Method Bitmask (`MethodMask`)
Defined in [`config.rs`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_mirror/config.rs#L45-L129):
- Maps standard RFC HTTP methods (`GET`, `POST`, `PUT`, `DELETE`, `PATCH`, `HEAD`, `OPTIONS`, `CONNECT`, `TRACE`) into 9 bits of a `u16` register (`BIT_GET = 1 << 0` .. `BIT_TRACE = 1 << 8`).
- Rare extension methods (e.g. `PURGE`, WebDAV) fall into `custom: Box<[Box<str>]>`, checked via case-insensitive slice scan only if the incoming `Method` is not one of the 9 standard constants.
- Fast bypass: when `bits == 0 && custom.is_empty()` (`ignore_methods: []`), `MethodMask::matches` exits immediately without inspecting `req.method`.

### 2.3 SplitMix64 Uniform Sampling
- `compute_threshold_u64(sample_percent)` pre-scales `0.0..=100.0` into `[0, u64::MAX]`, clamping `>= 100.0` to `u64::MAX` (bypassing comparisons) and `<= 0.0` to `0`.
- On the request hot path, [`should_mirror`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_mirror/plugin.rs#L125-L139) reads the pre-computed lower 64 bits of `req.state.request_id` (`aurora_engine::request_id::entropy`), which ingress workers already populate using SplitMix64 (`[WorkerId ^ SeqCounter]`).
- Therefore, Phase 4 needs **zero PRNG state, zero thread-local mutation, and zero syscalls** in production (`fallback_entropy_u64` is `#[cold]` and runs only when `request_id == 0` in synthetic unit tests).

---

## 3. Verbatim Offload & Failure Isolation Invariants (`pipeline::mirror`)

1. **Zero Primary Worker Blocking**:
   - `try_dispatch_shadow` calls `mpsc::Sender::try_send()` into a core-local channel (`cap = 1,024`) feeding `aurora-shadow-{i}` pinned to the same CPU core under `SCHED_IDLE`.
   - If `aurora-shadow-{i}` lags or saturates (`shadow_tasks >= 1,024`), `try_send` returns `Err(task)` immediately on `aurora-worker-{i}` and drops the mirror copy without blocking client request processing.
2. **Stale Connection Retry Parity & Leak Prevention**:
   - Pooled H1/H2/H3 mirror connections are wrapped inside `tokio::time::timeout(1000 ms, ...)`.
   - If a pooled H1 socket was closed remotely by the mirror backend, `send_h1_mirror` and `stream_h1_mirror` retry once on `upstream.acquire_fresh()` before giving up.
   - Mirror response headers and bodies are drained (`drain_h1_response_body`, H2 `recv_chunk` loop) so healthy Keep-Alive connections return cleanly to the upstream pool via `lease_guard.commit()`.
3. **Header Sanitization Without Mutation**:
   - Mirror headers are cloned at Phase 5 only when `target_mirror(target_mask)` actually triggers (`#[cold]`).
   - `prepare_h1_headers` synthesizes `Host` from URI authority if missing and strips hop-by-hop H1 headers via `sanitize_h1_headers`; no `x-velda-mirror` tracking header is injected.
4. **Protocol Matrix Boundaries**:
   - Supported paths: `HttpUpstream::{Http1, Http2, Http3}` (buffered `dispatch_http_mirror` and streaming tee `attach_h1_mirror`, `attach_h2_mirror`) and `GrpcUpstream::{Tcp, Udp}` (`attach_grpc_tcp_mirror`, `dispatch_grpc_mirror`).
   - Explicit limitation: `GrpcUpstream::Rdma` is currently a no-op stub (`GrpcUpstream::Rdma(_) => {}`).
