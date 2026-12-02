# Operations & Integration Runbook (`aurora-observability`)

## 1. Multi-Process NGINX Master / Worker Lifecycle Contract

When embedding `aurora-observability` across forked processes (via `aurora-ffi`), callers must preserve this exact ownership sequence:

1. **Master Initialization (`aurora_master_init(worker_count)`)**:
   - Allocate `SharedMetricsArena::allocate(worker_count)` and `SharedTelemetryArena::allocate(worker_count, SHARED_TELEMETRY_RING_CAPACITY)`.
   - Extract raw pointers with `.into_raw()` so the master holds the shared `mmap` VMAs open across `fork()` without dropping early (`unmap_on_drop = false`).
   - On master reload (`aurora_master_init` called again before spawning new workers), reclaim previous master VMAs using `SharedMetricsArena::from_raw_owned(old)` / `SharedTelemetryArena::from_raw_owned(old)` so old VMAs unmap on the master **without** disturbing already-forked workers during graceful drain.
2. **Worker Startup (`aurora_process_init(worker_id)`)**:
   - Reclaim read/write handles inside each forked worker with `attach_inherited(ptr)` (`unmap_on_drop = false` so dropping static `OnceLock` stores on worker exit never `munmap`s shared memory unexpectedly).
   - Call `init_global_metrics(Arc::new(MetricsStore::from_shared_arena(m_arena, worker_id)))` and `init_global_telemetry_store(Arc::new(TelemetryStore::from_shared_arena(t_arena, worker_id)))`.
   - Note that `TelemetryStore::from_shared_arena(arena, worker_id)` automatically calls `arena.reset_worker_subscribers(own_worker_id)` so a respawned worker never leaves stale counts in `SharedSubscriberGate::active_subscribers_total`.
3. **Standalone Multi-Threaded Setup**:
   - Call `set_current_worker_lane(core_idx)` and `seed_worker(core_idx)` once per thread during runtime startup so metrics slots shard cleanly and sampled workers stay out of lockstep phase.

---

## 2. Memory Footprint Sizing

### 2.1 `SharedMetricsArena` Formula

$$\text{Metrics SHM Bytes} = 192 + W \times 8,576$$

| `worker_count` ($W$) | Arena Size |
| :---: | :---: |
| `1` | `8,768 B` (`8.56 KiB`) |
| `4` | `34,496 B` (`33.69 KiB`) |
| `8` | `68,800 B` (`67.19 KiB`) |
| `16` | `137,408 B` (`134.19 KiB`) |
| `32` | `274,624 B` (`268.19 KiB`) |
| `128` (`MAX_METRIC_WORKERS`) | `1,097,920 B` (`1.05 MiB`) |

### 2.2 `SharedTelemetryArena` Formula (`ring_capacity = 4096`)

Each slot costs `8 B` (`slot_seq`) + `256 B` (`TelemetryRecord`) = `264 B`; per-worker stride is `64 + 4096 * 264 = 1,081,408 B` (`~1.03 MiB`):

$$\text{Telemetry SHM Bytes} = 640 + W \times \bigl(64 + C \times 264\bigr)$$

| `worker_count` ($W$) | `SharedTelemetryArena` (`C = 4096`) | Lazy `TelemetryBatchPool` (Owning Worker Only) |
| :---: | :---: | :--- |
| `1` | `1.03 MiB` | `16 MiB` (`1` SubPool x `64` slots x `1,024` records) |
| `4` | `4.13 MiB` | Up to `32 MiB` (`4` SubPools x `64` x `512`, capped at `max(16 MiB, RAM / 16)`) |
| `8` | `8.25 MiB` | Up to `64 MiB` (capped at `max(16 MiB, RAM / 16)`) |
| `32` | `33.00 MiB` | Up to `256 MiB` (capped at `max(16 MiB, RAM / 16)`) |

Non-exporter NGINX workers never call `TelemetryStore::subscribe()`, so their `batch_pool: OnceLock<Arc<TelemetryBatchPool>>` remains uninitialized (`0 B` allocated).

---

## 3. Diagnostic Counters & Health Indicators

- **`TelemetryStore::ring_dropped_count()`**: Total producer-side drops when a `Heap` `SpscTelemetryRing` is full, OR total consumer-side seqlock `lag_drops` accumulated in `SharedTelemetryArena` when `flush_all_lanes` falls more than `ring_capacity` (`4,096`) records behind a worker.
- **`TelemetryStore::ring_emitted_count()`**: Total records emitted onto local/shared producer rings.
- **`TelemetrySubscriber::dropped_batches()`**: Front-evicted batches on a specific subscriber when its bounded queue reaches `max_batches` (indicates exporter I/O backpressure, without stalling frontline workers or other healthy exporters).
- **`TelemetryStore::available_pool_slots()`**: Free slots across `SubPool` bitmaps (`0` after lazy init only when no exporter has subscribed yet).
- **`SpscTelemetryRing::backing_kind()`**: Reports `ArenaBackingKind::{HugePages, ContiguousMmap, Heap}` for standalone rings.

---

## 4. Incident Triage Playbook

| Symptom | Root Cause Checklist | Verification / Action |
| :--- | :--- | :--- |
| `lag_drops` rising in `Shared` mode | Worker bursts exceed `4,096` records within a `50 ms` shadow flush interval (~`82K` logged reqs/sec per worker), or background exporter task blocks `flush_all_lanes`. | Inspect downstream log/trace collector latency; tune head-based `TelemetrySampling::from_rate` below `1.0`. |
| `TelemetrySubscriber::dropped_batches()` climbing | Slow external HTTP/Kafka/ClickHouse sink fills subscriber queue past `max_batches` (up to `512`). | Increase exporter concurrency/batch size or drop sampling rate; sibling subscribers remain unaffected. |
| Worker traffic missing from `MetricsStore::snapshot()` | Master did not call `aurora_master_init(worker_count)` before `fork()`, leaving each worker with private `single_worker()` heap memory instead of `SharedMetricsArena`. | Check NGINX worker PIDs and verify `NodeSingleton` exporter reads shared counts via `test_shared_metrics_arena_across_fork`. |
| `requests_in_flight` stuck `> 0` after aborted requests | Caller failed to pair `request_enter()` with cleanup `request_leave()`. | In NGINX C adapter, `ngx_http_gateway_pool_cleanup` (`r->pool` cleanup) guarantees `request_leave()` on client disconnects. |
| `ArenaBackingKind::ContiguousMmap` instead of `HugePages` on Linux | `/proc/sys/vm/nr_hugepages` is `0` or user lacks `hugetlb` quota (normal transparent fallback). | Reserve Linux 2 MB hugepages if explicit `MAP_HUGETLB` TLB pinning is desired. |
