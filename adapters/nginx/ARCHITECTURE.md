# Architecture & Correctness Invariants (`adapters/nginx`)

## 1. Translation-Unit Ownership

The module is organized into seven single-owner C11 units wired in [config](./config):

| Unit | Owns | Memory / State Lifetime |
|---|---|---|
| [module.c](./src/module.c) | Module descriptor, directives, master/worker lifecycle, ABI `9` check, OpenSSL ClientHello hook registration, `50 ms` policy/clock sync timer | Cycle pool (loc conf); worker `.bss` timer (`128 B`) |
| [ctx.c](./src/ctx.c) | Per-request `ngx_http_gateway_ctx_t` (`80 B`), lazy cold sidecars (`req_body`, `egress_buf`), `r->pool` bump allocator, pool cleanup lease release, host & binary `client_ip[16]` (`c->sockaddr`) extraction, monotonic-to-Unix clock anchor, SplitMix64 `request_id` minting (`ngx_worker` + `g_req_seq`) | `r->pool` arena; worker `.bss` clock anchor & seq (`32 B`); zero heap `malloc`/`free` |
| [fingerprint.c](./src/fingerprint.c) | OpenSSL `ClientHello` FoxIO JA4 (`u64` FNV-1a) + 16-bit `tls_traits` extractor (`1x/TLS conn`) and HTTP/2 16-bit `wire_traits` reader (paired with [nginx-aurora-fingerprint.patch](../../scripts/patches/nginx-aurora-fingerprint.patch)) | Stack-only buffers (`0` heap allocs); cached on `c->ssl` & `h2c` |
| [headers.c](./src/headers.c) | `ngx_list_t -> AuroraHeader` collection, saturating length clamps, overflow spill, anti-smuggling invalidation, response header shortcut sync | Caller stack (`64 x 40 B`), cold aligned `r->pool` spill when `> 64` headers |
| [phase_ingress.c](./src/phase_ingress.c) | `NGX_HTTP_ACCESS_PHASE`, request body filter (bounded `32 KiB` prefix + streaming SHA-256), short-circuit finalization, URI rewrite, `$gateway_upstream` | Zero-frame entry gates; full FFI outcome isolated in `AURORA_NOINLINE` frame |
| [phase_egress.c](./src/phase_egress.c) | Output header & body filters, delayed header flush, bounded in-memory body buffering with fail-open streaming | Zero-frame entry gates; `HEAD`/`BODY` FFI frames isolated via `AURORA_NOINLINE` |
| [phase_log.c](./src/phase_log.c) | `NGX_HTTP_LOG_PHASE` duration/retry accounting and `aurora_phase_log` dispatch | Stack `AuroraLogInput` (`128 B`); zero `r->pool` allocations |

---

## 2. Memory Geometry & Design Trade-Offs

All FFI struct sizes and critical offsets are checked at compile time on `LP64` via C11 `_Static_assert` in [ffi.h](./include/ffi.h) and [ctx.c](./src/ctx.c), mirrored in [crates/ffi/src/abi.rs](../../crates/ffi/src/abi.rs):

| Type | Size | Key Layout Invariant |
|---|---:|---|
| `ngx_http_gateway_ctx_t` | **80 B** | `[0..64)`: all hot pass-through fields fit in **1 L1d cache line** (`generation`, `request_id`, `ingress_time_nanos`, `start_ns`, `gateway_ns`, `upstream_target`, `plan_id`, `egress_flags`, `state_flags`); `[64..80)`: cold lazy pointers `req_body`, `egress_buf`. |
| `ngx_http_gateway_loc_conf_t` | **24 B** | `enabled` (`ngx_flag_t`) + `default_upstream` (`ngx_str_t`). |
| `AuroraHeader` | **40 B** | 8-byte aligned; `{name, value, lowcase_name, name_len, value_len, op, _pad[3]}`. |
| `AuroraSha256Ctx` | **256 B** | Opaque POD allocated lazily in `aurora_req_body_t` only when a route requests payload SHA-256. |
| `AuroraIngressInput` / `Outcome` | **176 B** / **2,672 B** | `client_ip[16]` @32, `now_unix_nanos` @144, `request_id` @152, `ja4` @160, `tls_traits` @168, `wire_traits` @170; `headers[64]` @112. |
| `AuroraEgressInput` / `Outcome` | **168 B** / **2,592 B** | `now_unix_nanos` @160; `headers[64]` @16, `out_body` @2576. |
| `AuroraLogInput` | **128 B** | Exact `2 x 64 B` cachelines; `client_ip[16]` @80, `gateway_duration_ns` @120. |

### Why These Trade-Offs

- **80 B context with lazy cold pointers (vs 528 B inline struct)**: 13 boolean flags pack into `uint16_t state_flags`, and body capture (`AuroraSha256Ctx` + SHA-256 digest) and egress buffering live behind nullable pointers allocated only on routes that enable them. Normal pass-through requests zero 80 B instead of 528 B (~9 cache lines).
- **40 B `AuroraHeader` with unaligned `vmovdqu` (vs padding to 64 B)**: Because `40 mod 16 = 8`, GCC emits 128-bit `vmovdqu` to pair `name` + `value` writes. On modern x86-64, `vmovdqu` has identical throughput to `vmovdqa` except on 64-byte cache-line splits, which occur on only `1/8` of elements (`(40i) mod 64 == 56`). Padding to `64 B` would expand `AuroraHeader[64]` from `2,560 B` to `4,096 B` (+24 cache lines per request) across both C and Rust stacks for a net loss.
- **Single-side zeroing of FFI outcomes**: Both `aurora_phase_ingress` and `aurora_phase_egress` unconditionally zero `out_ptr` on entry and on panic. C omits redundant `ngx_memzero(&out, sizeof(out))`, avoiding `2,688 B` (ingress) and `2,592 B` (egress) of duplicate stack writes per call.
- **Filter order (`HTTP_AUX_FILTER`)**: NGINX places `ngx_http_gateway_module` ahead of `ngx_http_copy_filter_module`. Setting `r->filter_need_in_memory = 1` in `header_filter` asks NGINX to materialize upstream buffers in RAM before `body_filter`; any non-memory buffer still arriving fails open to raw streaming.

---

## 3. Correctness, Overflow & Security Invariants

### 3.1 UB-Free Unsigned Modular Clock Anchor ([ctx.c](./src/ctx.c), [gateway.h](./include/gateway.h))

At startup and every `50 ms`, the worker samples non-negative nanosecond timestamps $m_0$ (`CLOCK_MONOTONIC`) and $r_0$ (`CLOCK_REALTIME`). Each `timespec` rejects negative fields and caps seconds at $\lfloor (2^{64}-1 - 999{,}999{,}999) / 10^9 \rfloor = 18{,}446{,}744{,}072$ so $s \cdot 10^9 + n \le 2^{64}-1$ cannot overflow.

The anchor stores two unsigned values:
$$\Delta = (r_0 - m_0) \bmod 2^{64}, \qquad m_{\min} = \begin{cases} m_0 - r_0 & \text{if } m_0 > r_0 \\ 0 & \text{otherwise} \end{cases}$$

For any monotonic reading $m \ge m_{\min}$:
- When $r_0 \ge m_0$: $(m + \Delta) \bmod 2^{64} = r_0 + (m - m_0)$ (valid without wrap until year 2554).
- When $m_0 > r_0$: $(m + (2^{64} - (m_0 - r_0))) \bmod 2^{64} = m - (m_0 - r_0) = r_0 + (m - m_0) \ge 0$.
- When $m < m_{\min}$: conversion returns `0` cleanly instead of wrapping near $2^{64}$.

This avoids signed integer overflow UB completely and compiles to a single branchless addition on the steady-state path.

### 3.2 Overflow-Safe Header Marshaling & Anti-Smuggling ([headers.c](./src/headers.c))

- **Bounded spill & alignment**: If active headers exceed the `64`-entry stack array, total count is capped at `UINT32_MAX` and verified against `SIZE_MAX / sizeof(AuroraHeader)` before allocating with aligned `ngx_palloc` (required because Rust views the slice as `&[AuroraHeader]`).
- **Saturating field lengths**: `key.len` and `value.len` (`size_t`) saturate to `UINT32_MAX` before narrowing to `uint32_t`.
- **Exhaustive invalidation**: On `SET` and `REMOVE`, all matching headers across every `ngx_list_part_t` (skipping empty parts via `while (i >= part->nelts)`) are marked `hash = 0` with no early exit, ensuring no duplicate client/upstream header survives alongside mutated values.
- **Response shortcut sync**: NGINX reads dedicated shortcut fields on `r->headers_out` (`Content-Type`, `ETag`, `Location`, `Cache-Control`, etc.) in addition to `headers_out.headers`. Mutations synchronize those pointers via a `switch (name_len)` dispatch and always keep `Content-Type` synchronized with `r->headers_out.content_type`.

### 3.3 Request Body Capture, URI Rewrite & Variable Bounds ([phase_ingress.c](./src/phase_ingress.c))

- **Bounded body inspection**: Routes without body plugins never invoke `ngx_http_read_client_request_body`. When requested, prefix capture caps at `32 KiB` (`AURORA_INGRESS_MAX_BODY_BYTES`) and streaming SHA-256 stops updating if cumulative bytes exceed the route's `max_sha256_bytes`, setting `AURORA_INGRESS_IN_BODY_TRUNCATED`.
- **Underflow-free URI split**: When `ngx_strlchr(p, p + L, '?')` returns $p_q \neq \text{NULL}$, $0 \le p_q - p \le L - 1$, guaranteeing `uri_len < L` and `L - uri_len - 1 >= 0`. Clearing `r->valid_unparsed_uri = 0` forces `ngx_http_proxy_module` to rebuild the upstream request URI from `(r->uri, r->args)`.
- **Explicit narrow-type guards**: `$gateway_upstream` rejects values exceeding NGINX's 28-bit `ngx_http_variable_value_t.len` bitfield (`(1U << 28) - 1`). All buffer spans verify `last > pos` or `ngx_buf_size > 0` before casting to `size_t`, and response lengths verify `<= NGX_MAX_OFF_T_VALUE` before assigning `content_length_n`.
- **`ACCESS_PHASE` finalization completeness**: Returning `NGX_DONE` from `ACCESS_PHASE` exits NGINX phase dispatch without calling `ngx_http_finalize_request`. Every short-circuit response therefore finalizes explicitly (`ngx_http_send_special(r, NGX_HTTP_LAST)` for empty non-header-only bodies, `ngx_http_output_filter` for non-empty bodies), preserving HTTP/1.1 keep-alive, HTTP/2 `END_STREAM`, and `LOG_PHASE` execution.

### 3.4 Fail-Open Egress Buffering & Pool Lease Safety ([phase_egress.c](./src/phase_egress.c), [ctx.c](./src/ctx.c), [phase_log.c](./src/phase_log.c))

- **Overflow-free buffering**: Each incoming chunk checks `blen > max_cap || buffered_bytes > max_cap - blen` (default `max_cap = 2 MiB`) and rejects non-in-memory buffers before any `ngx_memcpy`. On limit breach or file-backed chunk, delayed headers are flushed untouched and buffered + remaining chains stream raw in exact arrival order.
- **Zero lease leakage**: Context creation attaches a cleanup callback to `r->pool`. Because NGINX destroys `r->pool` on every terminal path (normal finish, client reset, timeout), `aurora_in_flight_leave()` is guaranteed to run at most once and never leak.
- **Monotonic duration split**: Active gateway time saturates at `UINT64_MAX`, `phase_log.c` clamps `gateway_ns <= duration_ns` so `upstream_ns = duration_ns - gateway_ns` cannot underflow, and falls back to unsigned `ngx_timeofday() - start_sec/start_msec` if `ctx == NULL`.
