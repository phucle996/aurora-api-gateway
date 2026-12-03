# Aurora Observability (`aurora-observability`)

Shared-memory metrics store and lock-free telemetry ring fabric used by `aurora-ffi` (NGINX frontline workers + companion `aurora-shadow-{i}` threads) and `aurora-plugin` background exporters (`metrics_exporter`, `log_exporter`, `trace_exporter`).

```text
  aurora-observability (deps: aurora-engine, libc)
    |-- worker_tls  : thread-local fallback lane for multi-writer heap mode
    |-- metrics     : GlobalMetrics (64 B) + GatewaySlot[W] (8,576 B each)
    |                 |-- SharedMetricsArena (MAP_SHARED | MAP_ANON across fork())
    |                 |-- SWMR single-writer hot path (0 lock prefixes; multi-writer cold-outlined)
    |                 '-- Branchless 3-layer ns histograms + 512-bit status masks + delta_since()
    '-- telemetry   : TelemetryRecord (256 B POD, 4 CLs, zero heap pointers)
                      |-- SharedTelemetryArena (SWMR seqlock broadcast rings, AVX2 NT streaming)
                      '-- TelemetryBatchPool (sharded 64-slot SubPools) -> K subscribers (CoW)
```

---

## Public Contract & Process Ownership

- **Multi-process NGINX (`fork()`):**
  1. Master calls `SharedMetricsArena::allocate(W)` and `SharedTelemetryArena::allocate(W, SHARED_TELEMETRY_RING_CAPACITY)`, holding `.into_raw()` across `fork()`.
  2. Each worker attaches via `attach_inherited(raw)` (`unmap_on_drop = false`) and initializes globals with `MetricsStore::from_shared_arena(m_arena, worker_id)` and `TelemetryStore::from_shared_arena(t_arena, worker_id)`.
  3. `TelemetryStore::from_shared_arena` calls `reset_worker_subscribers(own_worker_id)` so a respawned worker never leaks stale counts in the cross-process subscriber gate.
  4. `TelemetryBatchPool` initializes lazily (`OnceLock`) **only** in the process that calls `subscribe()`, keeping non-exporter workers at `0 B` pool RAM.
- **Standalone / tests:** `MetricsStore::single_worker()`, `MetricsStore::with_cores(N)`, and `TelemetryStore::with_cores_and_capacity(W, cap)` back on anonymous shared mmap / heap with identical ring semantics.

---

## Verification & Benchmarks

```bash
cargo test -p aurora-observability
cargo clippy -p aurora-observability --all-targets --no-deps -- -D warnings
cargo bench -p aurora-observability --bench observability_hotpath
```

---

## Companion Docs

- [ARCHITECTURE.md](./ARCHITECTURE.md) — Exact `#[repr(C, align(64))]` SHM layouts, `const assert!` proofs, SWMR/seqlock invariants, memory footprint formulas, and slow-subscriber backpressure rules.
- [BENCHMARK.md](./BENCHMARK.md) — Measured local hot-path latency (`benches/observability_hotpath.rs`) and verified `x86-64` release assembly audit of inlined `aurora-ffi` entrypoints.
