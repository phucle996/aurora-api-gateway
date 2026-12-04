# Performance Benchmark & Assembly Audit (`adapters/nginx`)

## 1. Measurement Environment

- **CPU**: `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz` (6 physical cores / 12 threads, max 4.50 GHz)
- **Compiler**: `GCC 15.2.0` (`-std=gnu11 -O2 -march=x86-64-v3 -fPIC -Wall -Wextra -Werror -Wshadow`)
- **Timing & Heap**: Core 0 pinned via `sched_setaffinity`; wall time via `CLOCK_MONOTONIC_RAW`, cycles via `__rdtsc()`, process heap delta via `mallinfo2()`. Host `/proc/sys/kernel/perf_event_paranoid = 4` (unprivileged hardware PMU counters unavailable).

---

## 2. Tier-1 Microbenchmark: Pure C Stub vs Real Rust FFI ([bench_adapter.c](./tests/bench_adapter.c))

Links all 6 compiled module objects (`{module,ctx,headers,phase_ingress,phase_egress,phase_log}.o`) with NGINX core `ngx_{palloc,list,string,buf}.o`, publishing a binary `AURB` SHM bundle ([shm_bundle_encode.h](./tests/shm_bundle_encode.h)).

| Benchmark Case | Iterations | Pure C Stub (`ns` / `cyc`) | Real Rust FFI (`ns` / `cyc`) | Heap Delta |
|---|---:|---:|---:|---:|
| `ingress_handler` fast-skip (`gateway off`) | 2,000,000 | **1.39 ns** (`3.7 cyc`) | **1.76 ns** (`4.7 cyc`) | `0 B` |
| `header_filter` fast-skip (`gateway off`) | 2,000,000 | **1.93 ns** (`5.2 cyc`) | **1.50 ns** (`4.0 cyc`) | `0 B` (C) / `49,792 B` (`*`) |
| `body_filter` passthrough (`!need_body`) | 2,000,000 | **1.89 ns** (`5.1 cyc`) | **2.31 ns** (`6.2 cyc`) | `0 B` |
| `collect_headers` (`N=8`) | 1,000,000 | **13.17 ns** (`35.4 cyc`) | **14.10 ns** (`37.9 cyc`) | `0 B` |
| `collect_headers` (`N=32`) | 1,000,000 | **55.85 ns** (`150.1 cyc`) | **57.98 ns** (`155.9 cyc`) | `0 B` |
| `collect_headers` (`N=64`) | 1,000,000 | **102.28 ns** (`274.9 cyc`) | **104.55 ns** (`281.0 cyc`) | `0 B` |
| `apply_header_mutations` (`K=4 SET`, `N=8`) | 200,000 | **448.57 ns** (`1,205.8 cyc`) | **526.34 ns** (`1,414.8 cyc`) | `0 B` |
| `apply_header_mutations` (`K=4 SET`, `N=32`) | 200,000 | **511.78 ns** (`1,375.7 cyc`) | **581.57 ns** (`1,563.2 cyc`) | `0 B` |
| `apply_header_mutations` (`K=4 SET`, `N=64`) | 200,000 | **598.05 ns** (`1,607.6 cyc`) | **635.86 ns** (`1,709.2 cyc`) | `0 B` |
| `full 3-phase net` (`N=8`, excl. setup) | 50,000 | **102.42 ns** (`275.3 cyc`) | **274.56 ns** (`738.0 cyc`) | **`0 B`** |
| `full 3-phase net` (`hm + rhm + gzip 512B`, `N=8`) | 50,000 | — | **1,269.17 ns** (`3,411.5 cyc`) | `66,256 B` |

*\*`mallinfo2().uordblks` is process-wide; the one-time `49,792 B` delta during the first Real Rust FFI case reflects background `aurora-shadow-0` thread startup while all steady-state 0-plugin loops measure `0 B`.*

### Impact vs Pre-Refactor Baseline (`N=8` Full 3-Phase Net)

- **Pure C + Stub FFI**: `119.27 ns` → **`102.42 ns`** (**-14.1%**) from `528 B -> 80 B` context shrinkage and removing duplicate C stack zeroing.
- **Real Rust FFI (0-plugin)**: `402.16 ns` → **`274.56 ns`** (**-31.7%**, `0 B` heap delta).
- **`body_filter` streaming passthrough**: `2.78–3.12 ns` → **`1.89–2.31 ns`** (**-25%**).

---

## 3. ELF Size & x86-64-v3 Assembly Audit (`audit_asm.py`)

| Unit | `.text` (B) | `.data` (B) | `.bss` (B) | Heap Escapes | `lock *` | Multi-Page Probes (`>4 KiB`) | Hot Entry Frame |
|---|---:|---:|---:|---:|---:|---:|---|
| `module.o` | 1,613 | 472 | 128 | **0** | **0** | 0 | `0..8 B` |
| `ctx.o` | 1,113 | 0 | 24 | **0** | **0** | 0 | **0 B** (`ensure_ctx` hit: 8 insns; clock conv: 10 insns) |
| `headers.o` | 2,859 | 0 | 0 | **0** | **0** | 0 | **0 B** (`collect_headers`: 56 insns, AVX2 clamp) |
| `phase_ingress.o` | 4,493 | 0 | 0 | **0** | **0** | 2 (`NOINLINE` slow frame only) | **0 B** (`ingress_handler`: 39 insns; `request_body_filter`: 15 insns) |
| `phase_egress.o` | 4,296 | 0 | 0 | **0** | **0** | 4 (`NOINLINE` slow frames only) | **0 B** (`header_filter`: 20 insns; `body_filter`: 26 insns) |
| `phase_log.o` | 1,756 | 0 | 0 | **0** | **0** | 0 | **8 B** (`log_handler` disabled gate: 16 insns) |
| **Total** | **16,130** | **472** | **152** | **0** | **0** | Isolated from fast paths | `< 50%` of 32 KiB L1i; cold paths in `.text.unlikely` |

### Key Verified Machine Code Patterns

- **80 B context & zero-frame hit (`ctx.s`)**: `ngx_http_gateway_ensure_ctx` executes 8 instructions with 0 stack bytes on cache hit; cold miss branches into `.text.unlikely` and passes `movl $80, %esi` to `ngx_pcalloc`.
- **Zero-frame output filter gates (`phase_egress.s`)**: `ngx_http_gateway_header_filter` checks `state_flags` and `egress_flags` with `testb $2, 62(%rsi)` / `cmpw $0, 60(%rsi)` and sibling tail-jumps directly to `*(ngx_http_next_header_filter)` without touching `%rsp`.
- **Branchless AVX2 length clamp (`headers.s`)**: `ngx_http_gateway_collect_headers` pairs `key.len`/`value.len` into `%xmm0`, saturates to `UINT32_MAX` via `vpcmpgtq` + `vpblendvb` + `vshufps`, and stores `{name, value}` via `vmovdqu` (expected unaligned vector store on 40-byte stride; see [ARCHITECTURE.md](./ARCHITECTURE.md#why-these-trade-offs)).
- **O(1) response shortcut dispatch (`headers.s`)**: `subl $4, %eax; cmpl $12, %eax; ja` followed by PC-relative jump table (`jmp *%rax`).
- **Zero C outcome clearing (`phase_ingress.s`)**: `0` `rep stosq` instructions across the entire ingress translation unit.

---

## 4. Prior Tier-2 Pinned-Core NGINX HTTP Reference

Pre-refactor single-core reference (`oha -c 64 -z 5s`, Core 0 gateway / Core 1 upstream / Cores 2–5 loadgen; see root [COMPARE.md](../../COMPARE.md) and [scripts/bench_compare.py](../../scripts/bench_compare.py) for multi-gateway dual-KVM benchmarks):

| Scenario | Throughput (req/s) | P50 | P99 | Worker RSS |
|---|---:|---:|---:|---:|
| Vanilla NGINX (no `load_module`) | 82,907.5 | `0.729 ms` | `1.286 ms` | `4.34 MB` |
| Module loaded (`gateway off;`) | 75,374.1 | `0.748 ms` | `1.423 ms` | `11.45 MB` |
| `gateway on;` (0-plugin `/pass/ping`) | 73,762.6 | `0.812 ms` | `1.475 ms` | `11.46 MB` |
| `gateway on;` (`hm + rhm` `/allow/hello`) | 58,553.8 | `0.956 ms` | `1.751 ms` | `11.59 MB` |
| `gateway on;` (`hm + rhm + gzip` `/gzip/hello`) | 11,950.0 | `5.327 ms` | `7.300 ms` | `11.91 MB` |
