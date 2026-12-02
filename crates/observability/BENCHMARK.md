# Performance & Assembly Verification (`aurora-observability`)

## 1. Standalone Microbenchmarks & KVM Integration Scope

- **Dedicated `criterion` / C microbenchmark harness for `aurora-observability` alone**: `*[TBD]*`
- **Production Dataplane v5 Multi-Process KVM Benchmarks**: End-to-end 2-KVM `tc netem` A/B benchmarks measuring full `SharedMetricsArena` + `GatewaySlot` + `aurora_phase_log` + `metrics_exporter` (6 simultaneous targets) overhead on real 4-worker NGINX traffic are documented in [metrics_exporter/BENCHMARK.md](../plugin/src/background/metrics_exporter/BENCHMARK.md) (`-0.86%` steady-state RPS delta, `+467.9` = `+0.46%` `insns/req`, `0.00%` L1d cache-miss increase).

---

## 2. Verified `x86-64-v3` Release Assembly Audit

Emitted directly from the workspace toolchain:

```bash
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo rustc --release -p aurora-observability --lib -- --emit=asm
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo rustc --release -p aurora-ffi --lib -- --emit=asm
```

Because core hot-path methods (`GatewaySlot::record_request*`, `request_enter*`, `request_leave*`, `TelemetryStore::emit`, `SharedTelemetryArena::push_worker`, `SpscTelemetryRing::push`, `stream_write_record`, `TelemetrySampling::should_sample`, `keep_threshold`) carry `#[inline(always)]`, Rust inlines them straight into callers (`aurora_phase_log`, `emit_telemetry_record`, `aurora_in_flight_enter/leave`) with zero call overhead.

### 2.1 Non-Inlined `aurora-observability` Symbols (`target/release/deps/aurora_observability-bb2542d409a2ef24.s`)

| Symbol | Total Insns | `lock` Insns | `div` / `idiv` | `__rust_alloc` | SIMD / BMI Instructions | Notes |
| :--- | :---: | :---: | :---: | :---: | :--- | :--- |
| **`GatewaySlot::accumulate_status_counts`** | `111` | `0` | `0` | `0` | **`tzcntq` + `blsrq`** | Hardware sparse bit-scan over active HTTP status codes (`100..=599` + `other`). |
| **`MetricsStore::snapshot`** | `602` | `0` | `0` | `2` (`gw/up Box`) | Sparse status bit-scan | Wait-free `Acquire`/`Relaxed` scan over `[GatewaySlot; W]` + `GlobalMetrics`. |
| **`GatewaySnapshot::delta_since`** | `491` | `0` | `0` | `2` (`delta Box`) | **`tzcntq` + `blsrq`** | Emits only status slots with non-zero interval delta. |
| **`SharedTelemetryArena::drain_lane_into`** | `235` | `0` | `0` | `0` | `32x AtomicU64` seqlock verify | Zero locks, zero heap allocs; fills pre-sized `SubPool` vector in place. |
| **`SpscTelemetryRing::drain_batch_into_with_summary`** | `225` | `1` *(spin guard exit)* | `0` | `0` | **`prefetcht1`, `vmovntdqa`, `vmovntdq`, `sfence`** | Non-Temporal L1d-bypass ring drain directly into `SubPool` vector. |
| **`TelemetryStore::emit_cold`** | `84` | `0` | `0` | `0` | **`vmovntdq` + `sfence`** | Outlined slow/reject emission frame; zero heap allocs or locks. |
| **`TelemetryStore::flush_all_lanes`** | `34` | `0` | `0` | `0` | — | Loops active lanes calling `flush_lane`. |
| **`TelemetryBatchSummary::from_slice`** | `45` | `0` | `0` | `0` | — | Vectorized/register summary computation. |
| **`CpuStatSampler::sample`** | `165` | `0` | `0` | `0` | — | Persistent fd `pread(128, 0)` + stack ASCII scan (`0` heap allocs). |
| **`sample_memory_optimal`** | `90` | `0` | `0` | `0` | — | Cgroup v2 read / `libc::sysinfo` syscall (`0` heap allocs). |
| **`sample_node_metrics`** | `78` | `0` | `0` | `0` | — | Combined CPU + memory snapshot (`0` heap allocs). |

### 2.2 Inlined Hot-Path Verification in `aurora-ffi` (`target/release/deps/aurora_ffi.s`)

| Entry Point | Total Insns | Stack Sub | `lock` Insns | `__rust_alloc` | Key Observed Instructions |
| :--- | :---: | :---: | :---: | :---: | :--- |
| **`aurora_phase_log`** | `360` | `24 B` | `7` *(multi-writer branch only)* | `0` | Branchless `set*` histogram bucket summation (`38` `set` ops), SWMR `own_slot` fast path (`0` locks executed per request), `imulq $8576` slot stride on non-SWMR path, zero `* 1000` ns conversion. |
| **`emit_telemetry_record`** *(outlined `#[inline(never)]`)* | `665` | — | `1` *(shared tail / heap guard)* | `0` | `16x` **`vmovntdq`** (`8` per backing branch) + **`sfence`** streaming 256 B `TelemetryRecord` directly to ring memory (`0` L1d write allocate). |
| **`aurora_in_flight_enter`** | `56` | `0 B` | `1` *(multi-writer fallback)* | `0` | SWMR worker fast path increments `GatewaySlot.requests_in_flight` without `lock`. |
| **`aurora_in_flight_leave`** | `65` | `0 B` | `1` *(multi-writer fallback)* | `0` | SWMR worker fast path stores `saturating_sub(1)` without `lock`. |

---

## 3. Complexity & Hardware Scaling Bounds

- **Metrics Recording (`record_request`)**: $\mathcal{O}(1)$ worst case (`<= 14` array/atomic touches across `2` bandwidth + `3` latency buckets + `1` HTTP status slot + `1` bitmask check), zero allocations, zero syscalls.
- **Metrics Aggregation (`snapshot`)**: $\mathcal{O}(W \cdot (24 + K_{\max}))$ where $W \le 128$ workers and $K_{\max} \le 501$ observed status codes; sparse status slots with empty bitmask words skip in `1` instruction.
- **Telemetry Emit (`emit`)**: $\mathcal{O}(1)$ (`1` `ActiveSubscribers` check; if subscribed, `8` AVX2 `vmovntdq` stores = `256 B` contiguous streaming write + `sfence`), zero heap allocation.
- **Weyl Sampling (`should_sample`)**: $\mathcal{O}(1)$ (`0` TLS loads when `off()` or `always()`; `3` ALU ops when probabilistic).
