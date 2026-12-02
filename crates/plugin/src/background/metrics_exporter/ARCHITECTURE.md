# Internal Architecture Specification (`metrics_exporter`)

## 1. Multi-Process Cross-Worker Architecture

`metrics_exporter` strictly separates wait-free per-worker metric recording (`NGX_HTTP_ACCESS_PHASE` / `NGX_HTTP_LOG_PHASE`) from single-owner background serialization and network I/O:

```text
  [NGINX Master] aurora_master_init(W) -> SharedMetricsArena (MAP_SHARED | MAP_ANON, 192 + W*8576 B)
        |
        v (fork workers w = 0..W-1)
  [Worker w Frontline]
    '-- aurora_phase_log(&AuroraLogInput [ns]) -> MetricsStore (single_writer=true)
          '-- GatewaySlot[w] (8,576 B, zero `lock` instructions on hot path):
                |-- bytes_in/out, compression_bytes_saved, request_dur[7], gateway_dur[7], upstream_dur[7]
                |-- CL 5: lifecycle, 3x duration_sum_ns, upstream_retries_total, ffi_errors_total (0 B pad)
                |-- gateway/upstream_status_counts[501]
                '-- gateway/upstream_status_mask[8] (load-before-store lazy publish)

  [NodeSingleton Owner: Greedy LPT selects 1 worker for pbww = 40]
    '-- aurora-shadow-{owner} (SCHED_IDLE Tokio current-thread runtime):
          '-- MetricsExporterPlugin::execute(shutdown) --> JoinSet per TargetSlot:
                |-- Pull   --> PrometheusExporter -> BufferPool + PrometheusTemplate -> HTTP/HTTPS
                |-- OTLP   --> snapshot / delta_since -> OtlpProtoTemplate | OtlpJsonTemplate -> OtlpEtp
                '-- StatsD --> delta_since -> DogStatsdTemplate | StandardTemplate -> sendmmsg(64)
```

---

## 2. NodeSingleton Scheduling (`coordinator.rs`, `plugin.rs`)

`MetricsExporterPlugin` declares:
- `scope(&self) -> BackgroundScope::NodeSingleton`
- `task_weight(&self) -> 40`

In [`reconcile_plugin_tasks_for_worker`](../../coordinator.rs), control-plane sync collects `NodeSingleton` plugins across the node, sorts descending by `(task_weight, id)`, and assigns each singleton to the least-loaded worker lane using Greedy Longest Processing Time First (LPT) over `worker_count` workers. Only the worker whose `worker_id == assigned_worker` spawns `MetricsExporterPlugin`. Because every forked NGINX worker inherits the exact same `SharedMetricsArena` `mmap` region created in `aurora_master_init`, `MetricsExporterPlugin::metrics_store.snapshot()` on the single owning worker reads every frontline worker's `GatewaySlot` directly without IPC or socket duplication.

---

## 3. Exact HTTP Status Geometry & Sparse Bitmask Scanning

[`GatewaySlot`](../../../observability/src/metrics/slot.rs) (`8,576 B` = `134` cache lines) tracks:
- `HTTP_STATUS_SLOTS = 501` discrete status slots (`100..=599` mapped 1:1 to index `code - 100`, plus catch-all index `500` `"other"`), separated into `gateway_status_counts` (`[AtomicU64; 512]`) and `upstream_status_counts` (`[AtomicU64; 512]`).
- Two 64-byte occupancy bitmasks: `gateway_status_mask` and `upstream_status_mask` (`[AtomicU64; 8]`, `512` bits $\ge 501$).
- **Load-Before-Store Activation**: Frontline writes increment the count first and check `(masks[word].load(Relaxed) & bit) == 0` before setting the bit (`store(..., Release)` in SWMR mode; `fetch_or(..., Release)` in multi-writer mode). Steady-state requests for already-observed status codes skip bitmask writes completely.
- **`O(K)` Sparse Provider Iteration**: Both `GatewaySnapshot::for_each_status` and `delta_source_counts` iterate only set bits via `trailing_zeros()` (`tzcnt`) and `m &= m - 1` (`blsr`):
  $$\text{Visited Slots per Export} = K_{\text{gw}} + K_{\text{up}} \ll 1,002$$
  where $K_{\text{gw}}, K_{\text{up}}$ are the distinct HTTP status codes observed during the cumulative lifetime (pull/cumulative) or active interval (`delta_since`).

---

## 4. `delta_since` Conservation & Timing Resolution

- **Monotonic Differencing**: On every `OtlpTemporality::Delta` or StatsD push tick, [`MetricsSnapshot::delta_since(&prev)`](../../../observability/src/metrics/snapshot.rs) computes `curr.saturating_sub(prev)` across `bytes_in`, `bytes_out`, `compression_bytes_saved`, `upstream_retries`, cumulative histogram buckets (converted via `disjoint_buckets()` for OTLP/StatsD), active status slots (setting delta bitmask bits **only** when `delta > 0`), and monotonic global counters (`ingress_rejected_total`, `cache_hits_total`, `ffi_errors_total`, `config_reloads_total`, `config_reload_errors`).
- **Gauge Pass-Through**: `requests_in_flight` and `active_generation` are copied verbatim from the current snapshot without differencing.
- **Lost-Tick Conservation**: `self.prev_snapshot` in both `OtlpMetricsProvider` and `StatsdMetricsProvider` advances **only after** `push_metrics` / `flush_snapshot` returns `Ok(...)`, conserving sums across transient network errors:
  $$\sum_{t \in \text{succeeded}} \Delta_t = C(T_{\text{last\_ok}})$$
- **Sub-Millisecond Histograms & Exact `sum_ns`**: `aurora_phase_log` receives true nanosecond durations directly (`AuroraLogInput.duration_ns`, `gateway_duration_ns`, `upstream_duration_ns`), populating all `7` `gateway_duration` buckets (`100_000..50_000_000 ns`) and `7` `request/upstream_duration` buckets (`1_000_000..1_000_000_000 ns`) via branchless predicate summation (`setg`/`setb` instructions, zero `jb` branch ladders) while summing exact nanosecond durations into CL 5 (`request_duration_sum_ns`, `gateway_duration_sum_ns`, `upstream_duration_sum_ns`).

---

## 5. Pre-Baked Wire Templates & Transport Engines

| Provider | Pre-Baked State | Runtime Serialization | Transport & Kernel Path |
| :--- | :--- | :--- | :--- |
| **Prometheus Pull** (`providers/prometheus/`) | Static `HELP`/`TYPE` lines + OpenMetrics prefixes (`template.rs`); `BufferPool` of `max_concurrency` pre-sized `Vec<u8>` scratch buffers (`server.rs`). | `format_snapshot_into` writes active status codes, bytes/compression savings/retries, 3 cumulative `_nanoseconds` histograms (`_bucket`, `_sum`, `_count`), and 7 globals via `fast_write_u64`/`fast_write_u128` into a `PooledBuffer` (`0` steady-state heap allocs). | Direct Tokio `TcpListener` (+ optional `rustls` TLS/mTLS), pre-handshake `Semaphore`, CORS + pre-encoded Basic/Bearer `Authorization` header check. |
| **OTLP Protobuf** (`providers/otlp/proto/`) | Pre-encoded `Resource`, `InstrumentationScope`, `[501 × 2]` `PrebakedDpFragment` status slabs, and pre-encoded static `static_metrics_wire` with fixed `start_ts_offset`/`ts_offset`/`val_offset`/`hist_offsets` (`count_offset`, `sum_offset`, `buckets_offset`). | Splices only active status fragments into `sum_dps_buf`, writes `fixed64` `start_time_unix_nano` / `time_unix_nano` / values / counts / double `sum` (`sum_ns as f64`) / disjoint buckets in place, and patches outer varint length prefixes without calling `prost::Message::encode`. | `OtlpEtp` lease over HTTP/1.1 keep-alive (`POST {base_path}/v1/metrics`, `httparse::Response`) or native HTTP/2 `h2` (`MetricsService/Export`), with one reconnect-and-retry attempt on transport errors. |
| **OTLP JSON** (`providers/otlp/json/`) | `root_header`, temporality scalars (`1`/`2`), and nanosecond histogram `explicitBounds` suffixes. | Uses `fast_format_ts_19digits_simd` for 19-digit Unix-nano `startTimeUnixNano` + `timeUnixNano` and `fast_write_u64` with `sum` and disjoint histogram bucket arrays. | Same `OtlpEtp` wire layer (`Content-Type: application/json`). |
| **StatsD / DogStatsD** (`providers/statsd/`) | `DogStatsdTemplate` / `StandardTemplate` pre-baked in thread-local caches per metric prefix. | `StatsdBatchWriter` writes `{pfx}.*_duration_ns` buckets + `.sum` counters directly into a contiguous buffer chunked by `max_packet_size` (`1432 B` default) without intermediate allocations. | `StatsdEtp` UDP lease: on `#[cfg(target_os = "linux")]`, stack `[iovec; 64]` + `[mmsghdr; 64]` sent via `libc::sendmmsg`; non-Linux uses sequential `lease.send().await`. |
