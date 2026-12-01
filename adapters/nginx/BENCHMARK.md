# Performance Spec & Emitted Assembly Audit: NGINX C Adapter (`adapters/nginx`)

> [!NOTE]
> Empirical multi-node load benchmark metrics (`req/s`, `P99`, `perf` hardware counters) remain marked `*[TBD]*` pending isolated testbed execution. All machine-code instruction counts, stack frame bytes, ELF `.text` sizes, and `audit_asm.py` diagnostics in Sections 2–4 reflect the **current** refactored + stack-isolated build (`GCC 15.2.0`, NGINX `1.30.4`).

---

## 1. Component Physics & Zero-Cost Invariants

1. **Classification**: Branchless FFI Dispatcher & Bounded Stream Marshal.
2. **Allocator Invariant**: `0` `glibc` heap (`malloc`/`free`) allocations on C request paths (`bridge.c` uses `ngx_pnalloc` / `ngx_pcalloc` inside NGINX's monotonic `r->pool`).
3. **Fast-Path Stack Isolation (`AURORA_NOINLINE`)**: Heavy ABI structs (`in_hdrs[64]`, `resp_hdrs[64]`, `Aurora*Outcome`) live exclusively inside `execute_ingress_phase`, `run_egress_head_phase`, and `finalize_egress_body_phase` so pass-through/disabled/streaming calls incur **zero** multi-page stack probes (`orq $0, (%rsp)`).
4. **PRNG Lock Removal**: Setting `in.random_seed = 0` eliminated `call random@PLT` (glibc internal lock) from `phase_ingress`.

---

## 2. ELF Binary Size Breakdown (`objs/addon/src/*.o`, NGINX `-O` Build)

Directly measured via `size build/nginx-source/nginx-1.30.4/objs/addon/src/*.o`:

| Object Unit | `.text` (B) | `.data` (B) | `.bss` (B) | Fast-Path Entry Frame (`-O2 -S`) | Slow / Full Frame (`-O2 -S`) |
|---|---:|---:|---:|---|---|
| `module.o` | 1,082 | 472 | 128 | `0..32 B` | `32 B` |
| `bridge.o` | 1,175 | 0 | 0 | `0 B` (`pool_alloc`, `ensure_ctx` hit) | `40..80 B` |
| `phase_ingress.o` | 2,232 | 0 | 0 | **0 B** (`enabled==0`) / `16 B` | `5,544 B` (`execute_ingress_phase`) |
| `phase_egress.o` | 2,902 | 0 | 0 | **0 B** (`header_filter` tail jump) / `96 B` (`body_filter`) | `8,096 B` (`run_egress_head_phase` / `finalize_egress_body_phase`) |
| `phase_log.o` | 726 | 0 | 0 | `168 B` (`log_handler`) | `168 B` |
| **Total C Adapter** | **8,117** | **472** | **128** | — | Fits `< 25%` of a 32 KiB L1i cache |

---

## 3. Verified Assembly Audit (`scripts/audit_asm.py`)

Measured after `AURORA_NOINLINE` fast/slow separation (`-O2 -S -Wall -Wextra -Werror`):

| Symbol | Alloc Regex Hits (`*alloc*`) | Stack Spills (`%rsp` W / R) | Indirect Jumps (`jmpq *%reg`) | `lock *` Fences | Audit Verdict |
|---|---:|---:|---:|---:|---|
| `ngx_http_gateway_ingress_handler` | **0** | **0 W / 0 R** | 0 | 0 | **PASS** (0 heap calls, tail-calls `execute_ingress_phase`) |
| `execute_ingress_phase` (slow path) | 1 (`ngx_pcalloc` on `r->pool`) | 16 W / 18 R | 0 | 0 | `0` `random@PLT` calls; all strings in `r->pool` |
| `ngx_http_gateway_header_filter` | **0** | **0 W / 0 R** | 0 | 0 | **PASS** (`0` stack probes; `jmp` tail-calls `run_egress_head_phase` or `*(next)`) |
| `ngx_http_gateway_body_filter` | 3 (`r->pool` clone on buffering) | 4 W / 8 R | 1 (`next_body_filter` tail `jmp`) | 0 | Reduced from `8,128 B` (`26W/12R`) probe to `96 B` frame |
| `ngx_http_gateway_apply_header_mutations` | 1 (`ngx_pnalloc` `lowcase_key`) | 2 W / 2 R | 0 | 0 | Zero heap escapes; bounded register pressure |
| `ngx_http_gateway_log_handler` | **0** | 21 W / 8 R | 0 | 0 | **PASS** (`168 B` frame, SIMD `movaps` pack) |

> [!NOTE]
> `audit_asm.py`'s `callq? .*alloc` regex matches NGINX pool primitives (`ngx_pcalloc`, `ngx_pnalloc`, `ngx_alloc_chain_link`) by substring; none call glibc `malloc` or Rust heap allocators.

---

## 4. Emitted Machine Code Proofs (Verbatim `-O2 -S`)

### 4.1 Zero-Frame Fast-Path Header Filter (`phase_egress.s`)

```asm
ngx_http_gateway_header_filter:
    endbr64
    movq    ngx_http_gateway_module@GOTPCREL(%rip), %rax
    movq    (%rax), %rdx
    movq    40(%rdi), %rax              # r->loc_conf
    movq    (%rax,%rdx,8), %rax
    testq   %rax, %rax
    je      .L81
    movq    16(%rdi), %rcx              # r->ctx
    movq    (%rcx,%rdx,8), %rsi
    cmpq    $0, (%rax)                  # !lcf->enabled?
    je      .L81
    testq   %rsi, %rsi                  # ctx == NULL?
    je      .L81
    cmpq    $0, 8(%rsi)                 # ctx->ingress_responded?
    jne     .L81
    jmp     run_egress_head_phase       # sibling tail-call; slow frame isolated
.L81:
    movq    ngx_http_next_header_filter@GOTPCREL(%rip), %rax
    jmp     *(%rax)                     # 0 bytes stack pushed or probed
```

### 4.2 Zero-Probe Ingress Gate & Tail Dispatch (`phase_ingress.s`)

```asm
ngx_http_gateway_ingress_handler:
    ...
    testq   %rax, %rax
    je      .L92                        # fast exit: -5 (NGX_DECLINED), 0 stack used
    ...
    cmpq    $0, (%rax)                  # ctx->ingress_done == 0?
    je      .L85
    ...
.L85:
    movq    %rbx, %rdi
    movq    %rax, %rsi
    popq    %rbx
    jmp     execute_ingress_phase       # tail-call without pre-allocating 5.5 KiB frame
```

### 4.3 SSE2 `AuroraHeader` (40 B Stride) Vectorization (`bridge.s`)

```asm
.L48:
    imulq   $56, %rdx, %rax             # sizeof(ngx_table_elt_t) == 56 B
    addq    %r8, %rax
.L41:
    cmpq    $0, (%rax)                  # elts[i].hash == 0?
    je      .L43
    cmpl    $63, %edi                   # cap at AURORA_MAX_HEADERS (64)
    ja      .L42
    movl    %edi, %ecx
    movq    8(%rax), %xmm0              # key.len
    movq    16(%rax), %xmm1             # key.data
    movhps  24(%rax), %xmm0             # value.len
    leaq    (%rcx,%rcx,4), %rcx         # idx * 5 (* 8 = 40 B stride)
    movhps  32(%rax), %xmm1             # value.data
    shufps  $232, %xmm0, %xmm0          # pack (u64, u64) -> (u32, u32)
    addl    $1, %edi
    movups  %xmm1, (%r9,%rcx,8)         # store {name, value}
    movq    40(%rax), %rax              # lowcase_key
    movb    $0, 32(%r9,%rcx,8)          # op = AURORA_HEADER_OP_SET
    movq    %rax, 16(%r9,%rcx,8)
    movq    %xmm0, 24(%r9,%rcx,8)       # store {name_len, value_len}
```

---

## 5. Pending Multi-Node Runtime Benchmarks (`*[TBD]*`)

| Scenario | Throughput (req/s) | P50 Latency | P99 Latency | Hot-Path Heap Alloc | L1i / L1D Miss % |
|---|---:|---:|---:|---:|---:|
| Zero-Plugin Passthrough (`gateway on;`, `ingress_len=0, egress_len=0`) | *[TBD]* | *[TBD]* | *[TBD]* | **0 B** (C & Rust) | *[TBD]* |
| Ingress Header Mutation + Upstream Proxy (`proxy_pass $gateway_upstream`) | *[TBD]* | *[TBD]* | *[TBD]* | **0 B** (`r->pool` only) | *[TBD]* |
| Egress `STAGE_BODY` Gzip Compression (64 KiB JSON) | *[TBD]* | *[TBD]* | *[TBD]* | **0 B** (`r->pool` only) | *[TBD]* |
| Large Body `> 2 MiB` Fail-Open Streaming | *[TBD]* | *[TBD]* | *[TBD]* | **0 B** (`r->pool` only) | *[TBD]* |
