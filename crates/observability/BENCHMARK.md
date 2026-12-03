# Benchmarks & Release ASM Audit (`aurora-observability`)

## 1. Local Hot-Path Microbenchmarks (`benches/observability_hotpath.rs`)

Measured via `cargo bench -p aurora-observability --bench observability_hotpath`:

| Operation | Iterations | Time / op | Notes |
| :--- | ---: | ---: | :--- |
| `MetricsStore::record_request` (SWMR) | 5,000,000 | **7.40 ns** | Single-writer `own_slot`, zero `lock` prefixes |
| `MetricsStore::record_request` (multi-writer) | 5,000,000 | 43.77 ns | Cold-outlined `*_multi` RMW path (`5.9x` slower) |
| `MetricsStore::request_enter + leave` (SWMR) | 5,000,000 | **3.27 ns** | Combined enter + leave on `own_slot` |
| `MetricsStore::snapshot` (4 workers) | 200,000 | 145.85 ns | Sparse status bitmask scan (`tzcnt` + `blsr`) |
| `TelemetryStore::has_subscribers` (0 subs) | 5,000,000 | **0.54 ns** | Cached `gate_ptr` single `Acquire` load |
| `TelemetryStore::emit` (256 B AVX2 NT) | 1,000,000 | 58.29 ns | Cached `own_*` ring pointers + `8x vmovntdq` |
| `TelemetryStore::flush_lane` (64 recs/batch) | 50,000 | 5,663.01 ns | `88.5 ns/rec` end-to-end (64 emits + drain + fanout + pop) |

---

## 2. Verified Release ASM Audit (`target/release/libaurora_ffi.a`)

Disassembled via `objdump -d -M intel target/release/libaurora_ffi.a` after outlining multi-writer `*_multi` fallbacks (`#[cold] #[inline(never)]`) and unifying `TelemetryStore` onto `SharedTelemetryArena`:

| Symbol | Insns (Before -> After) | `lock` (Before -> After) | Observed Instructions |
| :--- | :---: | :---: | :--- |
| `aurora_phase_log` | `360 -> 227` (`-37%`) | `11 -> 0` | Branchless `set*` histogram buckets, SWMR `own_slot`, single `gate_ptr` load |
| `aurora_ffi::log::emit_telemetry_record` | `665 -> 563` (`-15%`) | `1 -> 0` | Single unified path: `8x vmovntdq` + `2x sfence` (dropped duplicate `Heap` branch) |
| `aurora_in_flight_enter` | `56 -> 18` (`-68%`) | `1 -> 0` | Direct `own_slot.requests_in_flight` SWMR load/add/store |
| `aurora_in_flight_leave` | `65 -> 21` (`-68%`) | `1 -> 0` | Direct `own_slot.requests_in_flight` SWMR saturating sub |

---

## 3. End-to-End Dual-VM Reference

Production multi-process NGINX dual-KVM `tc netem` A/B benchmarks covering `SharedMetricsArena` + `aurora_phase_log` + `metrics_exporter` are recorded in [metrics_exporter/BENCHMARK.md](../plugin/src/background/metrics_exporter/BENCHMARK.md).
