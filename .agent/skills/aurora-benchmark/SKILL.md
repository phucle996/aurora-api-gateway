---
name: aurora-benchmark
description: >-
  First-principles benchmark engineering, ASM inspection, and micro-architectural
  evaluation skill for Aurora API Gateway. Use when designing performance specs,
  writing local C/FFI microbenchmarks or pinned-core NGINX delta tests, auditing
  x86-64/aarch64 emitted assembly (.s / .o), or analyzing Linux perf symbol profiles.
---

# Aurora Benchmark Engineering & Micro-Architectural Verification (`aurora-benchmark`)

This skill guides benchmark design, machine-code verification, and performance documentation across **Aurora API Gateway** (`crates/engine`, `crates/plugin`, `crates/ffi`, `crates/observability`, `adapters/nginx`).

```text
  [1. Classify Physical Constraint]
        Compute / Memory-Cache / Sync-RFO / Kernel-IO / FFI-Marshal
                 |
                 v
  [2. Choose Right Microscope]
        |-- Subsystem / C Adapter  --> Direct C/Rust microbenchmark (ns, cycles, mallinfo2)
        |-- NGINX Integration      --> Pinned-core single-host delta (vanilla vs gateway off/on)
        '-- Full Cluster Throughput --> Dual-node isolated 1:1 pinned testbed (wrk / oha / perf)
                 |
                 v
  [3. Audit Compiler Output (ASM)]
        cc -S -O2 / cargo rustc -- --emit=asm  -->  scripts/audit_asm.py
        Check: malloc escapes, 4KiB stack probes (subq $4096), spills, random@PLT, vmovups
                 |
                 v
  [4. Document Honestly]
        scripts/scaffold_benchmark.py  (leave unexecuted multi-node cells as *[TBD]*)
```

---

## 1. Benchmark Methodology by Layer

### 1.1 Pure Subsystem & C Adapter Microbenchmark
For isolating C ABI marshaling (`adapters/nginx`) or zero-alloc Rust hot paths (`crates/ffi`, `crates/plugin`, `crates/engine`) without virtual-NIC / kernel TCP noise:
- Measure with `CLOCK_MONOTONIC_RAW` + `__rdtsc()` pinned to one physical core (`sched_setaffinity`).
- Verify zero glibc heap allocations via `mallinfo2().uordblks` delta across hot loops (distinguish monotonic NGINX `r->pool` arena bumps from heap `malloc`/`__rust_alloc`).
- Isolate pure C overhead vs Rust FFI by comparing FFI stub linkage (`return 0`) against `target/release/libaurora_ffi.a`.

### 1.2 Single-Host Pinned-Core NGINX Delta (`wrk` / `oha` + `perf`)
When measuring `ngx_http_gateway_module.so` locally without KVM jitter:
- Check SMT siblings (`/sys/devices/system/cpu/cpu*/topology/thread_siblings_list`) and pin NGINX worker (`worker_cpu_affinity`), fast local upstream, and `oha`/`wrk` onto **separate physical cores**.
- Measure 4 baselines: `vanilla NGINX` -> `gateway off;` -> `gateway on; (0-plugin)` -> `gateway on; (hm + gzip)`. The marginal delta isolates real HTTP dispatch + FFI + telemetry cost.
- Check `/proc/sys/kernel/perf_event_paranoid` before running `perf stat` / `perf record` (Ubuntu hosts with value `4` block unprivileged PMU counters; fall back cleanly to `rusage`, `/proc/<pid>/stat`, `oha --output-format json`, and `audit_asm.py` instead of guessing PMU counts).

### 1.3 Isolated Cloud / Dual-Node Profiling
See [references/KERNEL_TUNING_GUIDE.md](references/KERNEL_TUNING_GUIDE.md) and [references/PMU_HARDWARE_COUNTERS.md](references/PMU_HARDWARE_COUNTERS.md) when a dedicated dual-node Linux testbed is available (`performance` governor, SMT off, IRQ affinity isolated from worker cores).

---

## 2. Automated ASM & Perf Tooling

### 2.1 Emit & Audit Assembly (`scripts/audit_asm.py`)
```bash
# Rust crate ASM
RUSTFLAGS="-C target-cpu=x86-64-v3" rtk cargo rustc -p aurora-ffi --lib --release -- --emit asm
python3 .agent/skills/aurora-benchmark/scripts/audit_asm.py target/release/deps/aurora_ffi-*.s --symbol aurora_phase_ingress --markdown

# NGINX C adapter ASM
cc -S -fPIC -O2 -Wall -Wextra -Werror <includes> adapters/nginx/src/phase_egress.c -o /tmp/phase_egress.s
python3 .agent/skills/aurora-benchmark/scripts/audit_asm.py /tmp/phase_egress.s --symbol ngx_http_gateway_header_filter --markdown
```
`audit_asm.py` scans for:
1. True heap allocator escapes (`__rust_alloc`, `exchange_malloc`, `RawVec::reserve`, `malloc`, `calloc`, `realloc`) separately from NGINX `r->pool` primitives (`ngx_palloc`, `ngx_pcalloc`, `ngx_pnalloc`, `ngx_alloc_chain_link`).
2. Multi-page upfront stack guard probes (`subq $4096, %rsp` / `orq $0, (%rsp)`).
3. Register spills (`%rsp` reads/writes).
4. Aligned (`vmovaps`/`vmovdqa`) vs unaligned (`vmovups`/`vmovdqu`) vector ops.
5. Indirect jumps (`jmpq *%reg`), `lock *` atomic bus fences, and explicit `syscall` instructions.

### 2.2 Categorize Linux `perf report` (`scripts/analyze_perf.py`)
```bash
perf record -F 997 -p $(pgrep -n nginx) -g -- sleep 30
perf report --stdio --no-children > /tmp/perf_report.txt
python3 .agent/skills/aurora-benchmark/scripts/analyze_perf.py /tmp/perf_report.txt --markdown
```

### 2.3 Scaffold `BENCHMARK.md` (`scripts/scaffold_benchmark.py`)
```bash
python3 .agent/skills/aurora-benchmark/scripts/scaffold_benchmark.py \
  --name "C ABI Adapter" \
  --id "nginx" \
  --phase "c-adapter" \
  --output adapters/nginx/BENCHMARK.md
```

---

## 3. Factual Reporting Standard
- Record only numbers measured directly in tool output in the current workspace. Keep unrun multi-node/PMU cells marked `*[TBD]*` and never extrapolate hardware counters.
