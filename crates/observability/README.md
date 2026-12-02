# Aurora Observability (`aurora-observability`)

## 1. Crate Overview

```text
  aurora-observability (dependencies: aurora-engine, libc)
    |
    |-- worker_tls  : Single thread-local slot { lane, lane_set, weyl }
    |
    |-- metrics     : GlobalMetrics (128B) + GatewaySlot[W] (8,576B each)
    |                 |-- SharedMetricsArena (MAP_SHARED | MAP_ANON across fork())
    |                 |-- Branchless 3-layer ns histograms + exact `sum_ns` (request / gateway / upstream)
    |                 '-- Sparse 512-bit status masks + delta_since(&prev)
    |
    |-- telemetry   : TelemetryRecord (256B POD, 4 CLs, zero heap pointers)
    |                 |-- Heap mode   : SpscTelemetryRing[2^k] (2MB HugePage/mmap, AVX2 NT)
    |                 |-- Shared mode : SharedTelemetryArena (SWMR Seqlock Broadcast Rings)
    |                 '-- Lazy fan-out: TelemetryBatchPool (SubPool bitmaps) -> K exporters
    |
    |-- sampling    : TelemetrySampling (3-op Weyl sequence gate; 0 TLS loads when off/always)
    |
    '-- node        : CpuStatSampler (persistent /proc/stat pread) + sysinfo / cgroup v2 RAM
```

`aurora-observability` provides the shared-memory metrics engine, lock-free access-log/trace ring fabric, head-based telemetry sampler, and Linux host/cgroup OS samplers shared across `aurora-ffi` (NGINX frontline workers & companion `aurora-shadow-{i}` threads) and `aurora-plugin` background exporters (`metrics_exporter`, `log_exporter`, `trace_exporter`).

---

## 2. Backing Modes: Heap vs Cross-Process Shared `mmap`

| Subsystem | Multi-Threaded Heap Mode | Multi-Process NGINX Shared Mode (`fork()`) |
| :--- | :--- | :--- |
| **`MetricsStore`** | `MetricsStore::new()` / `with_cores(N)` allocates `Box<[GatewaySlot]>` (`N.next_power_of_two()`); multi-writer `fetch_add` on `slot()` selected by `current_worker_lane()`. | Master calls `SharedMetricsArena::allocate(W)` (`MAP_SHARED \| MAP_ANON`). Each worker calls `MetricsStore::from_shared_arena(arena, w)` (`single_writer = true`, zero `lock` hot path). |
| **`TelemetryStore`** | `TelemetryStore::new()` / `with_hardware(...)` allocates `2^k` `SpscTelemetryRing`s (default `8,192` slots = `2 MiB` each) + eager `TelemetryBatchPool`. | Master calls `SharedTelemetryArena::allocate(W, 4096)`. Each worker attaches via `from_shared_arena(arena, w)`; `TelemetryBatchPool` initializes lazily via `OnceLock` **only** inside processes calling `subscribe()`. |

---

## 3. Quick Start (Rust API)

```rust
use std::sync::Arc;
use aurora_observability::{
    MetricsStore, RequestMetricsSample, ResponseSource, SharedMetricsArena,
    SharedTelemetryArena, TelemetryRecord, TelemetryStore,
};

// 1. Multi-process master bootstrap (before fork())
let m_arena = SharedMetricsArena::allocate(4)?;
let t_arena = SharedTelemetryArena::allocate(4, aurora_observability::SHARED_TELEMETRY_RING_CAPACITY)?;
let m_raw = m_arena.into_raw();
let t_raw = t_arena.into_raw();

// 2. Inside worker w after fork()
let metrics = unsafe { SharedMetricsArena::attach_inherited(m_raw).unwrap() };
let store = MetricsStore::from_shared_arena(metrics, 0);
store.record_request(&RequestMetricsSample {
    http_status: 200,
    source: ResponseSource::Upstream,
    upstream_retries: 0,
    bytes_in: 128,
    bytes_out: 1400,
    request_duration_ns: 420_000,
    gateway_duration_ns: 12_000,
    upstream_duration_ns: 408_000,
});

let telem_arena = unsafe { SharedTelemetryArena::attach_inherited(t_raw).unwrap() };
let tstore = Arc::new(TelemetryStore::from_shared_arena(telem_arena, 0));
if tstore.has_subscribers() {
    let mut rec = TelemetryRecord::zeroed();
    rec.http_status = 200;
    rec.duration_ns = 420_000;
    tstore.emit(&rec);
}
```

---

## 4. Documentation Directory

- [ARCHITECTURE.md](./ARCHITECTURE.md) — Exact `#[repr(C, align(64))]` byte layouts, `const assert!` proofs, SWMR & Seqlock invariants, AVX2 Non-Temporal streaming pipeline, and Weyl sampling math.
- [RUNBOOK.md](./RUNBOOK.md) — Master/worker `fork()` VMA ownership rules, memory footprint tables, subscriber backpressure & lag tuning, and troubleshooting.
- [BENCHMARK.md](./BENCHMARK.md) — Verified `x86-64-v3` release assembly audit, complexity bounds, and links to empirical Dataplane v5 KVM benchmarks.
- [TEST.md](./TEST.md) — Full observed `cargo test` (28 unit tests) and `cargo clippy` verification ledger.
