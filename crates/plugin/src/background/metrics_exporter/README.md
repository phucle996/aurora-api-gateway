# Metrics Exporter (`metrics_exporter`)

Node-singleton metrics exporter (`BackgroundScope::NodeSingleton`, `task_weight = 40`) serving Prometheus pull scrapes and pushing OTLP / StatsD metrics from `SharedMetricsArena` on `SCHED_IDLE`.

```text
NGINX Frontline (SCHED_OTHER, 0 locks)
  '-- aurora_phase_log --> GatewaySlot[w] in SharedMetricsArena (status_mask + nanosecond histograms)
        |
        v (Greedy LPT picks 1 owning worker)
Shadow Worker (SCHED_IDLE, JoinSet per target)
  '-- MetricsExporterPlugin::execute --> Pull (Prometheus HTTP/HTTPS) | Push (OTLP HTTP/gRPC, StatsD UDP)
```

## 1. Architecture Invariants

- **Cross-Worker Aggregation Without IPC**: `reconcile_plugin_tasks_for_worker` assigns `metrics_exporter` to one worker process; every forked NGINX worker inherits the same `SharedMetricsArena` `mmap`, so `MetricsStore::snapshot()` aggregates all workers lock-free without duplicate pull binds or duplicate pushes.
- **Sparse `O(K)` Status Bitmask Scanning**: `HTTP_STATUS_SLOTS = 501` (`100..=599` + catch-all `other`) per source (`gateway` / `upstream`) backed by an 8-word bitmask so exporters emit only active status codes.
- **`delta_since` Lost-Tick Conservation**: `OtlpMetricsProvider` (when `temporality = "delta"`) and `StatsdMetricsProvider` advance their previous `Box<MetricsSnapshot>` only after transport succeeds, preserving cumulative deltas across transient outages.
- **Contiguous Wire Slabs & Pooled Buffers**: Prometheus pre-allocates `max_concurrency` response buffers gated by a pre-handshake `Semaphore`; OTLP/StatsD store status fragments in flat byte slabs (`Box<[u8]>`) operated via static enum dispatch (Linux StatsD batches up to 64 packets via `libc::sendmmsg` with `try_io(Interest::WRITABLE)` `WouldBlock` recovery).

## 2. Configuration Contract (`MetricsExporterConfig`)

Requires a non-empty `targets` array discriminated by `"mode": "pull" | "push"`.

### Pull Targets (`mode: "pull"`)
- `listen`: valid `SocketAddr` | `path`: must start with `/` (`/healthz` is always unauthenticated).
- `protocol`: `"http"` (requires `tls.mode = "none"`) or `"https"` (requires `tls.mode = "tls"` with `cert_file`+`key_file`, or `"mtls"` + `client_ca_file`).
- `scrape`: `timeout_ms` `100..=120_000`, `max_concurrency` `1..=1024`, `max_buffer_size_kb` `8..=4096`.
- `cors`: `enabled` requires non-empty `allow_origins` (`"*"` permitted) | `auth.mode`: `"none"`, `"bearer"` (`token`), or `"basic"` (`username`, `password`).

### Push Targets (`mode: "push"`)
Requires non-empty `etp_id` pointing to `Otlp` or `Statsd` (`etp_kind`, if set, must match `"otlp"` or `"statsd"`):
- Shared: `interval_secs` `1..=3600` (defaults: OTLP `15`, StatsD `2`).
- OTLP: `request_timeout_ms` `100..=60_000` (`5000`), `service_name` non-empty (`"aurora-edge"`), `temporality` `"delta"` | `"cumulative"` (`"delta"`).
- StatsD: `prefix` (target override -> ETP `prefix` -> `"aurora"`), `dialect` `"dogstatsd"` | `"standard"` (target override -> ETP flavor), `max_packet_size` `256..=65507` (`1432`).

```json
{
  "id": "metrics_exporter",
  "kind": "metrics_exporter",
  "config": {
    "targets": [
      {
        "mode": "pull",
        "listen": "0.0.0.0:9090",
        "path": "/metrics",
        "protocol": "http",
        "scrape": { "timeout_ms": 5000, "max_concurrency": 32, "max_buffer_size_kb": 512 },
        "tls": { "mode": "none", "cert_file": null, "key_file": null, "client_ca_file": null },
        "cors": { "enabled": false, "allow_origins": [], "allow_methods": [], "allow_headers": [] },
        "auth": { "mode": "none", "token": null, "username": null, "password": null }
      },
      { "mode": "push", "etp_id": "otlp-http", "interval_secs": 15, "service_name": "aurora-edge", "temporality": "delta" }
    ]
  }
}
```

## 3. Operational Behavior, Triage & Verification

- **Prometheus HTTP responses**: Saturated `Semaphore` rejects before TLS handshake with `503` (`Retry-After: 1`); non-`GET`/`HEAD`/`OPTIONS` returns `405`; unknown paths return `404`; invalid auth returns `401`; serialized output exceeding `max_buffer_size_kb * 1024` returns `500`.
- **Push retry & cool-down**: OTLP retries failed ticks with exponential backoff `100..2000 ms` up to 10 attempts, then cools down `30 s` without discarding unacknowledged deltas. StatsD reconnects once on UDP send errors and rolls unpushed deltas into the next interval.

| Symptom | Likely Cause | Action |
| :--- | :--- | :--- |
| Scrape returns `503` / `500` | Saturated `max_concurrency` or output > `max_buffer_size_kb` | Raise `max_concurrency` (`<= 1024`) or set `max_buffer_size_kb >= 128` under high status cardinality. |
| Pull bind `Address already in use` | Port already bound or NGINX missing `aurora_master_init` | Verify active `ngx_http_gateway_module.so` initialized `SharedMetricsArena` and check `ss -tulpn`. |
| Config error on `http` + `tls` | `protocol: "http"` paired with `tls.mode: "tls"\|"mtls"` | Switch `protocol` to `"https"` or set `tls.mode: "none"`. |

```bash
cargo test -p aurora-plugin --lib metrics_exporter
```

## 4. Metric Catalog, Benchmarks & Comparisons

- [METRICS.md](./METRICS.md) — Exact wire names, units, nanosecond histogram bounds, and StatsD dialects.
- [BENCHMARK.md](./BENCHMARK.md) — 2-KVM collector ceilings, scrape storm stability, and `x86-64-v3` ASM audit.
- [Prometheus COMPARE.md](./providers/prometheus/COMPARE.md) | [OTLP-JSON COMPARE.md](./providers/otlp/json/COMPARE.md) | [OTLP-Proto COMPARE.md](./providers/otlp/proto/COMPARE.md) | [StatsD COMPARE.md](./providers/statsd/COMPARE.md)
