# Architecture, Mathematical Proofs & Resolved Hazard Proofs (`adapters/nginx`)

```text
[ACCESS_PHASE]
   ingress_handler(0B gate) ---> execute_ingress_phase [NOINLINE]
                                     |--> RESPOND -> finalize_request -> NGX_DONE
                                     '--> ALLOW   -> r->uri, upstream -> NGX_DECLINED

[OUTPUT_FILTERS]
   header_filter(0B gate)  ---> run_egress_head_phase [NOINLINE] -> delay? -> copy_filter
   body_filter(96B gate)   ---> buffer <= max_cap (r->pool) -------> finalize_egress_body_phase [NOINLINE]
                            '-> non-in_memory / overflow ----------> flush headers + stream raw chain

[LOG_PHASE & SYNC]
   log_handler(r) ------------> aurora_phase_log(&in)
   timer(50ms) ---------------> aurora_policy_sync()

[SHARED BRIDGE]  bridge.c: r->pool alloc + ctx[152B] + cleanup_t + header hash=0 invalidation
```

---

## 1. Module Taxonomy & Ownership Boundaries

| Translation Unit | Single Responsibility | Stack / Memory Ownership |
|---|---|---|
| [module.c](./src/module.c) | Directive parsing (`gateway`, `gateway_upstream`), phase/filter hook registration, ABI `5` validation, 50 ms worker timer setup | `ngx_cycle_t->pool` (conf), static `.bss` `sync_timer` (`96 B`, 32-byte aligned) |
| [bridge.c](./src/bridge.c) | Request context creation (`ngx_http_gateway_ctx_t`), `r->pool` allocation callback, `ngx_pool_cleanup_t` resource release, header marshaling & anti-smuggling invalidation | `r->pool` (`ngx_pcalloc` / `ngx_pnalloc`), zero heap `malloc`/`free` |
| [phase_ingress.c](./src/phase_ingress.c) | Thin fast-guard entry -> `AURORA_NOINLINE execute_ingress_phase`, short-circuit emission (`ngx_http_finalize_request` + `NGX_HTTP_LAST`), URI rewrite slicing, `$gateway_upstream` | Entry fast guard `0..16 B`; `execute_ingress_phase` slow frame `5,536 B` |
| [phase_egress.c](./src/phase_egress.c) | `0 B`-frame header filter dispatcher (`run_egress_head_phase`), bounded body chunk accumulator (`96 B` frame) with inline raw fail-open, `finalize_egress_body_phase` | Streaming chunks stay `< 100 B`; slow `STAGE_HEAD` / `STAGE_BODY` isolate `8,096 B` frames |
| [phase_log.c](./src/phase_log.c) | 50 ms worker event timer polling `aurora_policy_sync()` and unconditional `NGX_HTTP_LOG_PHASE` telemetry forwarding | Stack `AuroraLogInput` (`168 B` frame) |

---

## 2. ABI v5 Memory Geometry & Footprint

Verified against C `_Static_assert`s ([ffi_smoke.c](./tests/ffi_smoke.c#L9-L21)), Rust layout tests ([crates/ffi/src/abi.rs](../../crates/ffi/src/abi.rs)), and emitted x86-64 ELF objects (`build/nginx-source/nginx-1.30.4/objs/addon/src/*.o`):

| Symbol / Type | Measured Size | Alignment / Stride | Source Proof |
|---|---|---|---|
| `AuroraHeader` | **40 B** | 8 B align; stride `5 * 8` (`leaq (%rcx,%rcx,4), %rcx`) | [ffi.h](./include/ffi.h#L39-L47), `bridge.s` |
| `AuroraIngressInput` | **168 B** | `req_body` @136, `now_unix_nanos` @160 | [ffi_smoke.c](./tests/ffi_smoke.c#L11) |
| `AuroraIngressOutcome` | **2,696 B** | `req_id` @56, `ingress_ns` @64, `headers` @136 (`rep stosq` $\times 337$) | [ffi_smoke.c](./tests/ffi_smoke.c#L12), `phase_ingress.s` |
| `AuroraEgressInput` | **216 B** | `body` @168, `now_unix_nanos` @208 | [ffi_smoke.c](./tests/ffi_smoke.c#L13) |
| `AuroraEgressOutcome` | **2,600 B** | `headers` @24 (`rep stosq` $\times 325$) | [ffi_smoke.c](./tests/ffi_smoke.c#L14), `phase_egress.s` |
| `AuroraLogInput` | **136 B** | `req_id` @104, `ingress_ns` @112, `up_ns` @120, `gw_ns` @128 | [ffi_smoke.c](./tests/ffi_smoke.c#L15), `phase_log.s` |
| `ngx_http_gateway_ctx_t` | **152 B** | 8 B align (`movl $152, %esi`) | [gateway.h](./include/gateway.h#L42-L62), `bridge.s` |
| `ngx_http_gateway_loc_conf_t` | **24 B** | 8 B align (`movl $24, %esi`) | [gateway.h](./include/gateway.h#L33-L36), `module.s` |
| Total Adapter `.text` (`-O`) | **8,117 B** | $\approx 7.93\text{ KiB} < 32\text{ KiB}$ L1i cache | `size objs/addon/src/*.o` |

---

## 3. Formal Mathematical Proofs of Correctness Invariants

### Proof 1: Zero-Underflow URI & Query Split Arithmetic ([phase_ingress.c](./src/phase_ingress.c#L195-L210))

Given rewritten URI slice $B = [p, p + L)$ with $p \neq \text{NULL}$ and $L = \text{out.rewrite\_uri\_len} \ge 1$.
Let $p_q = \text{ngx\_strlchr}(p, p + L, \text{'?'})$.

- **Case 1 ($p_q = \text{NULL}$)**: $\text{r->uri.len} = L$, $\text{r->args.len} = 0$. Trivial non-negative lengths.
- **Case 2 ($p_q \neq \text{NULL}$)**: By specification of `ngx_strlchr(start, last, c)`, $p \le p_q < p + L$, therefore:
  $$0 \le p_q - p \le L - 1$$
  Setting $\text{r->uri.len} = p_q - p$ and computing:
  $$\text{r->args.len} = L - \text{r->uri.len} - 1 = (L - 1) - (p_q - p) \ge 0$$
  **Q.E.D.**: Unsigned `size_t` subtraction `out.rewrite_uri_len - r->uri.len - 1` strictly cannot underflow. Clearing `r->valid_unparsed_uri = 0` invalidates `r->unparsed_uri` so `ngx_http_proxy_module` constructs the upstream target solely from `(r->uri, r->args)`.

### Proof 2: Anti-Smuggling Exhaustive Header Invalidation ([bridge.c](./src/bridge.c#L143-L189))

Suppose client/upstream `ngx_list_t` contains multiset of nodes $H = \{h_1, h_2, \dots, h_m\}$ partition-linked across list parts, and plugin emits ordered mutation batch $M = (m_1, \dots, m_k)$.
For any header name $\kappa$ (case-insensitive):

- While advancing across list parts, `while (i >= part->nelts)` checks every transitioned `part` before reading `elts[i]`, proving safe termination even on intermediate parts with `nelts == 0`.
- For $m_j.\text{op} \in \{\text{SET}, \text{REMOVE}\}$: `ngx_http_gateway_apply_header_mutations` scans **all** nodes $h_i \in H$ without early `break` and writes $h_i.\text{hash} \leftarrow 0$, enforcing post-scan $|S(H, \kappa)| = 0$.
- For $m_j.\text{op} = \text{SET}$, appending one new element with `hash = 1` produces $|S(H', \kappa)| = 1$. Combined with Rust's `seen_header_name` (`SET` then `ADD`), an N-value header batch produces exact multiplicity $|S(H', \kappa)| = n$ with zero surviving client/upstream duplicates.

### Proof 3: Overflow-Safe In-Memory Egress Buffering & Fail-Open Streaming ([phase_egress.c](./src/phase_egress.c#L180-L235))

Let $C_{\max} = \text{max\_compress\_body\_bytes} > 0$ (fallback $2\text{ MiB} = 2^{21}\text{ B}$) and current accumulated bytes $B_{i-1} \le C_{\max}$.

1. **Non-In-Memory Safety**: In NGINX, `ngx_buf_size(b)` evaluates `b->file_last - b->file_pos` when `!ngx_buf_in_memory(b)`, even though `b->pos == NULL`. Checking `(blen > 0 && !ngx_buf_in_memory(cl->buf))` triggers the inline raw streaming transition before any `ngx_memcpy`, eliminating null-pointer reads if non-memory buffers appear upstream of `body_filter`.
2. **Overflow-Free Bound**: Checking `blen > max_cap || ctx->buffered_bytes > max_cap - blen` avoids unsigned `size_t` modular addition wraparound; since $B_{i-1} \le C_{\max}$, $C_{\max} - b_i \ge 0$ whenever $b_i \le C_{\max}$.
3. **Stream Order Conservation**: On overflow or file-backed fail-open, the body filter clears `ctx->need_body_filter`, flushes delayed upstream headers (`Content-Encoding`/`Content-Length` intact), splices `ctx->buffered_tail->next = in`, and streams remaining chunks untouched:
   $$\text{Output} = (b_1 \parallel \dots \parallel b_{i-1}) \parallel (b_i \parallel \dots \parallel b_N)$$

### Proof 4: Resource Lease & Telemetry Soundness Under Aborts ([bridge.c](./src/bridge.c#L38-L80), [phase_log.c](./src/phase_log.c#L35-L45))

1. **Zero Lease Leakage**: Whenever `ngx_http_gateway_ensure_ctx(r)` allocates `ctx`, it attaches `ngx_http_gateway_pool_cleanup` to `r->pool` (shared with `r->main->pool` for subrequests). Because NGINX destroys `r->pool` across every terminal path (normal completion, client reset, timeout, `ngx_http_terminate_request`), `in_flight_active`, `conn_token`, and `cache_pin_ptr` perform compare-and-zero release ($\text{state} \leftarrow 0$), guaranteeing leaked leases $= 0$.
2. **Duration Monotonicity Guard**: `phase_log.c` captures vDSO `clock_gettime(CLOCK_MONOTONIC)` nanoseconds (`aurora_monotonic_ns()`), checks `(now_ns >= ctx->start_ns)` before unsigned subtraction, clamps accumulated active `gateway_ns <= duration_ns` so `upstream_ns = duration_ns - gateway_ns` cannot underflow, and falls back to `(ngx_timeofday() - r->start_sec/start_msec) * 1_000_000` when `ctx == NULL`.

### Proof 5: `NGX_HTTP_ACCESS_PHASE` Termination Completeness ([phase_ingress.c](./src/phase_ingress.c#L72-L108))

In NGINX `1.30.4` ([ngx_http_core_module.c:1130-1132](../../build/nginx-source/nginx-1.30.4/src/http/ngx_http_core_module.c#L1130-L1132)), returning `NGX_DONE` exits `ngx_http_core_run_phases` without invoking `ngx_http_finalize_request`. Therefore, `send_ingress_response` completes every transport terminal path explicitly:

| Condition | C Dispatch | Finalize Ownership |
|---|---|---|
| `rc == NGX_ERROR \|\| rc > NGX_OK \|\| r->header_only` | `ngx_http_finalize_request(r, rc); return NGX_DONE;` | Propagates header error, or finalizes header-only (`204`, `304`, `HEAD`) cleanly |
| `out->respond_body_len == 0 && !r->header_only` | `ngx_http_finalize_request(r, ngx_http_send_special(r, NGX_HTTP_LAST)); return NGX_DONE;` | Emits `last_buf=1` (`END_STREAM` on HTTP/2) then triggers `LOG_PHASE` & keep-alive |
| `out->respond_body_len > 0` | `ngx_http_finalize_request(r, ngx_http_output_filter(r, &chain)); return NGX_DONE;` | Handles both synchronous `NGX_OK` (`LOG_PHASE` + keep-alive) and partial `NGX_AGAIN` (`ngx_http_writer`) |

---

## 4. NGINX Phase & Output Filter Ordering

In `build/nginx-source/nginx-1.30.4/auto/module`:
```text
ngx_module_type=HTTP_AUX_FILTER  ==>  ngx_module_order = [ngx_http_gateway_module, ngx_http_copy_filter_module]
```
Because NGINX prepends filter hooks LIFO during `postconfiguration`, `ngx_http_gateway_header_filter` sets `r->filter_need_in_memory = 1` before any `body_filter` executes, instructing `ngx_http_copy_filter` (`ngx_http_copy_filter_module.c:110`) to materialize file/mmap ranges into RAM when upstream transport allows. Any non-memory buffer still reaching `ngx_http_gateway_body_filter` transitions immediately to unbuffered streaming.

---

## 5. Audited Traps & Applied Resolutions

| ID | Trap / Hazard Previously Proven | Resolution Status & Implementation |
|---|---|---|
| **Trap 1** | Missing `ngx_http_finalize_request(r, out_rc)` on non-empty short-circuit (`respond_body_len > 0`) skipped `LOG_PHASE` & stalled HTTP/1.1 keep-alive | **RESOLVED** in `send_ingress_response` ([phase_ingress.c](./src/phase_ingress.c#L76-L108)); verified via single-socket HTTP/1.1 keep-alive `418 -> 204 -> 200` test in [scripts/test-nginx-live.sh](../../scripts/test-nginx-live.sh). |
| **Trap 2** | Empty-body `!r->header_only` omitted `NGX_HTTP_LAST` (`last_buf=1` / HTTP/2 `END_STREAM`) | **RESOLVED** via `ngx_http_send_special(r, NGX_HTTP_LAST)` + `ngx_http_finalize_request`. |
| **Trap 3** | Unchecked `ngx_buf_size` (`in_file` `pos == NULL`) + `buffered_bytes + blen` wraparound risk | **RESOLVED** in `ngx_http_gateway_body_filter` ([phase_egress.c](./src/phase_egress.c#L198-L215)) using `ngx_buf_in_memory` and `max_cap - blen` before streaming raw chains. |
| **Trap 4** | Emitted ASM `8,096..8,128 B` upfront stack probe (`subq $4096; orq $0, (%rsp)`) on pass-through calls | **RESOLVED** via `AURORA_NOINLINE` helpers (`execute_ingress_phase`, `run_egress_head_phase`, `finalize_egress_body_phase`): fast-path `header_filter` & `ingress_handler` now emit `0 B` frames (`tail jmp`). |
| **Trap 5** | Unread `ngx_random()` (`call random@PLT`) acquiring `libc` lock on 100% of ingress requests | **RESOLVED**: `in.random_seed = 0;` ([phase_ingress.c](./src/phase_ingress.c#L155)); verified `random` absent from `phase_ingress.s`. |
| **Trap 6** | `ngx_list_part_t` empty `part->next` dereference assumption + NGINX pool OOM / redirect behavior | **Empty-part guard RESOLVED** via `while (i >= part->nelts)` in [bridge.c](./src/bridge.c#L103-L110); `r->pool` OOM clean-abort & internal-redirect dual-cleanup semantics remain structural NGINX invariants. |
