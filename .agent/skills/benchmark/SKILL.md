---
name: benchmark
description: >-
  First-principles benchmark engineering, ASM inspection, and micro-architectural
  evaluation skill for Aurora API Gateway. Use when designing benchmarks, running
  local C/FFI microbenchmarks, pinned-core NGINX delta tests, dual-VM KVM
  comparisons (`COMPARE.md`), auditing x86-64/aarch64 emitted assembly (.s / .o),
  or analyzing Linux perf symbol profiles.
---

# Aurora Benchmark Engineering & Micro-Architectural Verification (`benchmark`)

Evaluate and verify performance across **Aurora API Gateway** (`crates/engine`, `crates/plugin`, `crates/ffi`, `crates/observability`, `adapters/nginx`) using only measured numbers.

```text
  [1. Classify Physical Constraint]
        Compute / Memory-Cache / Sync-RFO / Kernel-IO / FFI-Marshal
                 |
                 v
  [2. Choose Right Microscope]
        |-- Subsystem / C Adapter  --> Direct C/Rust microbenchmark (ns, cycles, mallinfo2)
        |-- NGINX Integration      --> Pinned-core single-host delta (vanilla vs gateway off/on)
        '-- Dual-VM Proxy Compare  --> Isolated 2-KVM 3-phase + 4-pass tc-shaped matrix
                 |
                 v
  [3. Audit Compiler Output (ASM)]
        cc -S -O2 / cargo rustc -- --emit=asm  -->  scripts/audit_asm.py
        Check: malloc escapes, 4KiB stack probes (subq $4096), spills, random@PLT, vmovups
                 |
                 v
  [4. Document Verified Results Only]
        Record actual numbers inline in README.md or context-named benchmark docs (no placeholders)
```

---

## 1. Benchmark Methodology by Layer

### 1.1 Pure Subsystem & C Adapter Microbenchmark
For isolating C ABI marshaling (`adapters/nginx`) or zero-alloc Rust hot paths (`crates/ffi`, `crates/plugin`, `crates/engine`) without virtual-NIC or kernel TCP noise:
- Measure with `CLOCK_MONOTONIC_RAW` + `__rdtsc()` pinned to one physical core (`sched_setaffinity`).
- Verify zero glibc heap allocations via `mallinfo2().uordblks` delta across hot loops (distinguish monotonic NGINX `r->pool` arena bumps from heap `malloc`/`__rust_alloc`).
- Isolate pure C overhead vs Rust FFI by comparing FFI stub linkage (`return 0`) against `target/release/libaurora_ffi.a`.

### 1.2 Single-Host Pinned-Core NGINX Delta (`wrk` / `oha` + `perf`)
When measuring `ngx_http_gateway_module.so` locally without KVM jitter:
- Check SMT siblings (`/sys/devices/system/cpu/cpu*/topology/thread_siblings_list`) and pin NGINX worker (`worker_cpu_affinity`), fast local upstream, and `oha`/`wrk` onto **separate physical cores**.
- Measure 4 baselines: `vanilla NGINX` -> `gateway off;` -> `gateway on; (0-plugin)` -> `gateway on; (hm + gzip)`. The marginal delta isolates real HTTP dispatch + FFI + telemetry cost.
- Check `/proc/sys/kernel/perf_event_paranoid` before running `perf stat` / `perf record` (Ubuntu hosts with value `4` block unprivileged PMU counters; fall back cleanly to `rusage`, `/proc/<pid>/stat`, `oha --output-format json`, and `audit_asm.py` instead of guessing PMU counts).

### 1.3 Dual-VM KVM Comparative Benchmark (`COMPARE.md`)
When comparing **Aurora** natively on Linux against peer gateways (`Vanilla NGINX`, `Envoy`, `Kong`, `APISIX`, `HAProxy`, `Traefik`) across isolated KVM VMs (`VM_SUT` + `VM_AUX`)—see [references/COMPARE_BENCHMARK_STANDARD.md](references/COMPARE_BENCHMARK_STANDARD.md) as the single dual-VM standard, alongside [references/KVM_DUAL_VM_PATTERN.md](references/KVM_DUAL_VM_PATTERN.md) (`tc netem` shaping & fabric floor), [references/KERNEL_TUNING_GUIDE.md](references/KERNEL_TUNING_GUIDE.md), and [references/PMU_HARDWARE_COUNTERS.md](references/PMU_HARDWARE_COUNTERS.md):
- **Isolate cleanly & run 100% Linux-native peak**: Benchmark one capability/provider per comparison (disable unrelated plugins/aux services), run all gateways natively on `VM_SUT` at newest verified releases with peak settings, re-apply deterministic `tc prio + netem` after every `virsh snapshot-revert <vm> <clean_snap>`, and ensure all VMs end `shut off`.
- **Parameterize the 3-phase workload**: Tailor Phase 1 (raw proxy pass-through baseline `P1`), Phase 2 (realistic production traffic for the feature under test), and Phase 3 (feature-specific bottleneck stress) dynamically to the domain—never hardcode another domain's workload.
- **Run the isolated 4-pass telemetry protocol**: Separate macro + `/proc` kernel counters (`Pass 1`), domain probe, `:u/:k` PMU (`Pass 2`), and syscall/softirq tracepoints (`Pass 3`). Keep primary dataplane metrics strictly separated from secondary/auxiliary request traffic.
- **Format deterministically**: Render from raw checkpoint JSON with **1 transposed table per domain** (columns = proxies, rows = metrics), `(±X.X%)` / `(±X.XX pp)` deltas vs Phase 1 baseline, zero rankings/opinions, and **Sources of Measurement Variance / Error** immediately after each section.

---

## 2. Automated ASM, Perf & KVM Tooling

### 2.1 Emit & Audit Assembly (`scripts/audit_asm.py`)
```bash
# Rust crate ASM
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo rustc -p aurora-ffi --lib --release -- --emit asm
python3 .agent/skills/benchmark/scripts/audit_asm.py target/release/deps/aurora_ffi-*.s --symbol aurora_phase_ingress --markdown

# NGINX C adapter ASM
cc -S -fPIC -O2 -Wall -Wextra -Werror <includes> adapters/nginx/src/phase_egress.c -o /tmp/phase_egress.s
python3 .agent/skills/benchmark/scripts/audit_asm.py /tmp/phase_egress.s --symbol ngx_http_gateway_header_filter --markdown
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
python3 .agent/skills/benchmark/scripts/analyze_perf.py /tmp/perf_report.txt --markdown
```

### 2.3 Run KVM Dual-VM A/B Suite (`scripts/run_kvm_ab.py`)
```bash
python3 .agent/skills/benchmark/scripts/run_kvm_ab.py --print-default-config > /tmp/kvm_suite.json
python3 .agent/skills/benchmark/scripts/run_kvm_ab.py --config /tmp/kvm_suite.json --dry-run
```

---

## 3. Factual Reporting & Context-Driven Files

- Record only numbers directly measured in tool output in the current workspace; never extrapolate hardware counters or fabricate cells.
- Do **not** scaffold empty benchmark docs or leave `*[TBD]*` / `*[Pending Setup]*` placeholder tables—only create/update benchmark docs once real measurements exist.
- Choose markdown placement naturally per context: inline a compact ASM or microbenchmark table directly in `README.md`, or split into `BENCHMARK.md`, `COMPARE.md`, or a context-specific `.md` filename when scope warrants it.
