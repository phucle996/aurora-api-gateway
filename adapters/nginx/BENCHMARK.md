# Performance Benchmark & Emitted Assembly Audit: NGINX C Adapter (`adapters/nginx`)

This report pairs **Tier-1 C/FFI microbenchmarks**, **Tier-2 single-host pinned-core NGINX HTTP delta runs**, and **verified x86-64 assembly audits** on the refactored `adapters/nginx` module (`module.c`, `bridge.c`, `phase_ingress.c`, `phase_egress.c`, `phase_log.c`).

---

## 1. Test Environment & Measurement Constraints

- **CPU**: `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz` (`6` physical cores / `12` SMT threads; max `4.50 GHz`)
- **Compiler / NGINX**: `GCC 15.2.0` (`-O2` for Tier-1 harness & `.s` emit; NGINX default `-O` for `ngx_http_gateway_module-1.30.4.so`), `oha 1.16.0`
- **Core Pinning (No SMT Overlap)**:
  - Physical Core 0 (`cpu0`): Gateway NGINX worker (`worker_cpu_affinity 000000000001`) / Tier-1 `sched_setaffinity`
  - Physical Core 1 (`cpu1`): Vanilla NGINX upstream static responder (`worker_cpu_affinity 000000000010`)
  - Physical Cores 2–5 (`taskset -c 2-5`): `oha` HTTP/1.1 keep-alive load generator
- **Kernel PMU Limitation**: Host `/proc/sys/kernel/perf_event_paranoid` is `4` (unprivileged PMU access disabled), so hardware `perf stat` / `perf record` PMU counters are omitted here; per-op cycles and wall time are measured directly via `__rdtsc()` + `CLOCK_MONOTONIC_RAW`, heap churn via `mallinfo2()`, and worker RAM via `/proc/<pid>/status` (`VmRSS`).
- **Multi-Node Dual-VM KVM Suite**: Not executed on this single workstation; pattern and snapshot runner live at [references/KVM_DUAL_VM_PATTERN.md](../../.agent/skills/aurora-benchmark/references/KVM_DUAL_VM_PATTERN.md) and [scripts/run_kvm_ab.py](../../.agent/skills/aurora-benchmark/scripts/run_kvm_ab.py).

---

## 2. Tier-1: Pure C vs Real Rust FFI Microbenchmark ([bench_adapter.c](./tests/bench_adapter.c))

Links directly against `objs/addon/src/{module,bridge,phase_ingress,phase_egress,phase_log}.o` and NGINX core `ngx_{palloc,list,string,buf}.o` on Core 0, comparing FFI noop stubs (`-DBENCH_STUB_FFI`) against `target/release/libaurora_ffi.a`.

| Benchmark Case | Iterations | Pure C Stub (`ns` / `cyc`) | Real Rust FFI (`ns` / `cyc`) | Process Heap Delta |
|---|---:|---:|---:|---:|
| `header_filter` fast-skip (`gateway off`) | 2,000,000 | **2.00 ns** (`5.4 cyc`) | **2.01 ns** (`5.4 cyc`) | `0 B` (C) / `57,520 B` (`*`) |
| `ingress_handler` fast-skip (`gateway off`) | 2,000,000 | **1.77 ns** (`4.8 cyc`) | **1.63 ns** (`4.4 cyc`) | `0 B` |
| `body_filter` streaming passthrough (`!need_body`) | 2,000,000 | **3.12 ns** (`8.4 cyc`) | **2.78 ns** (`7.5 cyc`) | `0 B` |
| `collect_headers` (`N=8`) | 1,000,000 | **10.47 ns** (`28.1 cyc`) | **10.11 ns** (`27.2 cyc`) | `0 B` |
| `collect_headers` (`N=32`) | 1,000,000 | **44.74 ns** (`120.3 cyc`) | **44.56 ns** (`119.8 cyc`) | `0 B` |
| `collect_headers` (`N=64`) | 1,000,000 | **81.52 ns** (`219.1 cyc`) | **82.76 ns** (`222.5 cyc`) | `0 B` |
| `apply_header_mutations` (`K=4 SET`, `N=8`) | 200,000 | **480.40 ns** (`1291.3 cyc`) | **487.53 ns** (`1310.5 cyc`) | `0 B` |
| `apply_header_mutations` (`K=4 SET`, `N=32`) | 200,000 | **560.36 ns** (`1506.2 cyc`) | **562.80 ns** (`1512.8 cyc`) | `0 B` |
| `apply_header_mutations` (`K=4 SET`, `N=64`) | 200,000 | **614.47 ns** (`1651.7 cyc`) | **631.60 ns** (`1697.7 cyc`) | `0 B` |
| `full 3-phase net` (`N=8`, excl. harness setup) | 50,000 | **119.27 ns** (`320.6 cyc`) | **402.16 ns** (`1081.0 cyc`) | **`0 B`** |
| `full 3-phase net` (`hm + rhm + gzip 512B`, `N=8`) | 50,000 | — | **54,278.79 ns** (`145,901 cyc`) | `66,688 B` |

*\*Note: `mallinfo2().uordblks` reports process-wide glibc arena changes; the `57,520 B` delta during the `header_filter` loop in `bench_c_rust` reflects concurrent initialization/flush on background companion thread `aurora-shadow-0` inside the same process, whereas the `full 3-phase net (0-plugin)` request loop recorded `0 B` heap delta.*

### Visual Breakdown (Tier-1 Cost Isolation, `N=8` Headers)

```text
  Fast-path gate check     | ▌                                          2.01 ns
  collect_headers (N=8)    | █                                         10.11 ns
  Pure C 3-phase cycle     | ███                                      119.27 ns
  Rust 0-plugin FFI delta  | ███████                                  282.89 ns  (402.16 - 119.27)
  Total 0-plugin 3-phase   | ██████████                               402.16 ns  (0 B heap churn)
  apply_header_mutations   | ████████████                             487.53 ns  (K=4 SET, r->pool)
  Full hm+rhm+gzip (512 B) | [54,279 ns — gzip deflate + HeaderStore dominates 135x over 0-plugin]
```

---

## 3. Tier-2: Single-Host Pinned-Core NGINX HTTP Delta ([bench-nginx-adapter.sh](../../scripts/bench-nginx-adapter.sh))

Workload: `oha -c 64 -z 5s` after `2s` warmup over HTTP/1.1 keep-alive (`keepalive 128` upstream connections).

| Pinned-Core Scenario | Throughput (req/s) | P50 Latency | P90 Latency | P99 Latency | Success | Worker RSS |
|---|---:|---:|---:|---:|---:|---:|
| **1. Vanilla NGINX** (no `load_module`) | **82,907.5** | `0.729 ms` | `0.852 ms` | `1.286 ms` | 100.0% | `4.34 MB` |
| **2. Module loaded (`gateway off;`)** | **75,374.1** | `0.748 ms` | `1.247 ms` | `1.423 ms` | 100.0% | `11.45 MB` |
| **3. `gateway on;` (0-plugin route `/pass/ping`)** | **73,762.6** | `0.812 ms` | `0.981 ms` | `1.475 ms` | 100.0% | `11.46 MB` |
| **4. `gateway on;` (`hm + rhm` headers `/allow/hello`)** | **58,553.8** | `0.956 ms` | `1.534 ms` | `1.751 ms` | 100.0% | `11.59 MB` |
| **5. `gateway on;` (`hm + rhm + gzip` `/gzip/hello`)** | **11,950.0** | `5.327 ms` | `5.865 ms` | `7.300 ms` | 100.0% | `11.91 MB` |

### Key Analytical Takeaways
1. **Marginal Cost of `gateway on;` (`0-plugin`) vs `gateway off;`**:
   - **Throughput Delta**: $73{,}762.6$ vs $75{,}374.1\text{ req/s} \implies \mathbf{-2.14\%}$ (`+64 µs` P50 end-to-end across all 3 phases including NGINX outbound `x-request-id` header table construction and `TelemetryRecord` ring emission).
   - **RSS Delta**: `11.45 MB` -> `11.46 MB` (`+0.01 MB` flat memory).
2. **ASCII Throughput Comparison (`req/s`)**:

```text
  1. Vanilla NGINX (Core 0)   | ████████████████████████████████████████  82,907.5 req/s
  2. Module + gateway off     | ████████████████████████████████████▎     75,374.1 req/s
  3. gateway on (0-plugin)    | ████████████████████████████████████      73,762.6 req/s (-2.1% vs off)
  4. gateway on (hm + rhm)    | ████████████████████████████▎             58,553.8 req/s
  5. gateway on (hm+rhm+gzip) | █████▊                                    11,950.0 req/s (gzip deflate)
```

---

## 4. ELF Binary Size Breakdown (`objs/addon/src/*.o`, NGINX `-O` Build)

Measured via `size build/nginx-source/nginx-1.30.4/objs/addon/src/*.o`:

| Object Unit | `.text` (B) | `.data` (B) | `.bss` (B) | Fast-Path Entry Frame (`-O2 -S`) | Slow / Full Frame (`-O2 -S`) |
|---|---:|---:|---:|---|---|
| `module.o` | 1,082 | 472 | 128 | `0..32 B` | `32 B` |
| `bridge.o` | 1,175 | 0 | 0 | `0 B` (`pool_alloc`, `ensure_ctx` hit) | `40..80 B` |
| `phase_ingress.o` | 2,232 | 0 | 0 | **0 B** (`enabled==0`) / `16 B` | `5,544 B` (`execute_ingress_phase`) |
| `phase_egress.o` | 2,902 | 0 | 0 | **0 B** (`header_filter` tail jump) / `96 B` (`body_filter`) | `8,096 B` (`run_egress_head_phase` / `finalize_egress_body_phase`) |
| `phase_log.o` | 726 | 0 | 0 | `168 B` (`log_handler`) | `168 B` |
| **Total C Adapter** | **8,117** | **472** | **128** | — | Fits `< 25%` of a 32 KiB L1i cache |

---

## 5. Verified Assembly Audit (`audit_asm.py`) & Machine Code Excerpts

Measured after `AURORA_NOINLINE` fast/slow separation (`-O2 -S -Wall -Wextra -Werror`):

| Symbol | Heap Escapes (`malloc`/`__rust_alloc`) | Register Spills (`%rsp` W / R) | Indirect Jumps (`jmpq *%reg`) | `lock *` Fences | Audit Verdict |
|---|---:|---:|---:|---:|---|
| `ngx_http_gateway_ingress_handler` | **0** | **0 W / 0 R** | 0 | 0 | **PASS** (0 heap calls, tail-calls `execute_ingress_phase`) |
| `execute_ingress_phase` (slow path) | **0** (`1` `ngx_pcalloc` on `r->pool`) | 16 W / 18 R | 0 | 0 | `0` `random@PLT` calls; all strings in `r->pool` |
| `ngx_http_gateway_header_filter` | **0** | **0 W / 0 R** | 0 | 0 | **PASS** (`0` stack probes; `jmp` tail-calls `run_egress_head_phase` or `*(next)`) |
| `ngx_http_gateway_body_filter` | **0** (`r->pool` clone on buffering) | 4 W / 8 R | 1 (`next_body_filter` tail `jmp`) | 0 | Reduced from `8,128 B` (`26W/12R`) probe to `96 B` frame |
| `ngx_http_gateway_apply_header_mutations` | **0** (`1` `ngx_pnalloc` `lowcase_key`) | 2 W / 2 R | 0 | 0 | Zero heap escapes; bounded register pressure |
| `ngx_http_gateway_log_handler` | **0** | 21 W / 8 R | 0 | 0 | **PASS** (`168 B` frame, SIMD `movaps` pack) |

### 5.1 Zero-Frame Fast-Path Header Filter (`phase_egress.s`)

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

### 5.2 SSE2 `AuroraHeader` (40 B Stride) Vectorization (`bridge.s`)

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
