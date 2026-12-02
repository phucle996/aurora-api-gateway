# Operations & Configuration Runbook (`metrics_exporter`)

## 1. Configuration Parameter Reference (`MetricsExporterConfig`)

Registered in `spec.json` (`background_plugins`) with `"kind": "metrics_exporter"`. Requires a non-empty `targets` array discriminated by `"mode": "pull" | "push"`.

### 1.1 Pull Target Fields (`mode: "pull"` — Prometheus OpenMetrics Server)

| Field | Type | Validation / Allowed Values | Behavior |
| :--- | :--- | :--- | :--- |
| `mode` | `string` | `"pull"` | Starts an async HTTP/1.1 or HTTPS scrape server on the singleton shadow worker. |
| `listen` | `string` | Valid `SocketAddr` (`"0.0.0.0:9090"`) | Bound directly by `TcpListener::bind`. |
| `path` | `string` | Must begin with `/` (after `.trim()`) | Scrape path (`"/metrics"`). `"/healthz"` is always served without auth. |
| `protocol` | `string` | `"http"`, `"https"` | Case-insensitive; `"https"` requires `tls.mode` = `"tls"` or `"mtls"`. |
| `scrape.timeout_ms` | `u64` | `100..=120_000` | Request read/write deadline (`handshake_timeout` clamped to `min(timeout_ms, 2000)` ms). |
| `scrape.max_concurrency` | `usize` | `1..=1024` | Max concurrent scrape connections (`Semaphore`) and pre-allocated `BufferPool` count. |
| `scrape.max_buffer_size_kb` | `usize` | `8..=4096` | Max OpenMetrics payload buffer (`BufferPool` pre-sizes `kb.max(32) * 1024` B). Exceeding returns `PluginError::BufferOverflow` (`500`). |
| `tls.mode` | `string` | `"none"`, `"tls"`, `"mtls"` | `"tls"` requires `cert_file` + `key_file`; `"mtls"` adds `client_ca_file` (TLS 1.2/1.3). |
| `cors.enabled` | `bool` | `true \| false` | When `true`, `allow_origins` must be non-empty; handles `OPTIONS` preflight (`204`). |
| `cors.allow_origins` | `string[]` | Non-empty when enabled (`"*"` allowed) | Echoes matching `Origin` + `Vary: Origin`. |
| `cors.allow_methods` | `string[]` | Defaults to `GET, OPTIONS` when empty | Emitted in `Access-Control-Allow-Methods`. |
| `cors.allow_headers` | `string[]` | Header list | Emitted in `Access-Control-Allow-Headers`. |
| `auth.mode` | `string` | `"none"`, `"bearer"`, `"basic"` | `"bearer"` requires `token`; `"basic"` requires `username` + `password`. |

### 1.2 Push Target Fields (`mode: "push"` — ETP OTLP / StatsD Exporters)

| Field | Type | Default | Validation / Allowed Values | Behavior |
| :--- | :--- | :---: | :--- | :--- |
| `mode` | `string` | Required | `"push"` | Attaches via `aurora-etp` (`Otlp` or `Statsd`). |
| `etp_id` | `string` | Required | Non-empty trimmed string | Matches an entry in `etps[]`. |
| `etp_kind` | `string \| null` | `null` | Optional string | Verified by control worker against the ETP definition. |
| `interval_secs` | `u64 \| null` | `15` (OTLP) / `2` (StatsD) | `1..=3600` | Periodic flush tick (`MissedTickBehavior::Skip`). |
| `request_timeout_ms` | `u64 \| null` | `5000` *(OTLP)* | `100..=60_000` | Per-RPC HTTP/1.1 or gRPC request timeout. |
| `service_name` | `string \| null` | `"aurora-edge"` *(OTLP)* | Trimmed non-empty string | Baked into OTLP Resource `service.name`. |
| `temporality` | `string \| null` | `"delta"` *(OTLP)* | `"delta"` (`1`), `"cumulative"` (`2`) | Delta computes `curr.delta_since(&prev)` on each tick. |
| `prefix` | `string \| null` | ETP `prefix` or `"aurora"` *(StatsD)* | String | Precedence: target `prefix` (if non-empty) -> ETP `prefix` -> `"aurora"`. |
| `dialect` | `string \| null` | ETP `flavor` or `"standard"` *(StatsD)* | `"dogstatsd"`, `"standard"` | Precedence: explicit target `dialect` -> ETP `flavor` (`DogStatsd`/`Standard`). |
| `max_packet_size` | `usize \| null` | `1432` *(StatsD)* | `256..=65507` | UDP datagram payload ceiling per packed packet. |

---

## 2. Exported Metric Catalog (Exact Wire Names & Units)

### 2.1 Prometheus Pull (`GET /metrics`)

- `aurora_http_requests_total{source="gateway|upstream",code="100..599|other"}` (`counter`) — Exact status counts partitioned by response origin; only non-zero active codes from the bitmask appear.
- `aurora_bytes_in_total` (`counter`), `aurora_bytes_out_total` (`counter`), `aurora_compression_bytes_saved_total` (`counter`), `aurora_upstream_retries_total` (`counter`) — Total client request bytes, wire response bytes, egress compression savings, and upstream retry attempts.
- `aurora_request_duration_nanoseconds_{bucket,sum,count}` (`histogram`) — Cumulative buckets `le` $\in \{1000000, 5000000, 10000000, 50000000, 250000000, 1000000000, +\text{Inf}\}$ (`1 ms..1000 ms` in `ns`).
- `aurora_gateway_duration_nanoseconds_{bucket,sum,count}` (`histogram`) — Cumulative buckets `le` $\in \{100000, 500000, 1000000, 5000000, 10000000, 50000000, +\text{Inf}\}$ (`100 us..50 ms` in `ns`).
- `aurora_upstream_duration_nanoseconds_{bucket,sum,count}` (`histogram`) — Cumulative buckets `le` $\in \{1000000, 5000000, 10000000, 50000000, 250000000, 1000000000, +\text{Inf}\}$; increments only when `source == Upstream`.
- Global gauges/counters: `aurora_requests_in_flight` (`gauge`), `aurora_ingress_rejected_total` (`counter`), `aurora_cache_hits_total` (`counter`), `aurora_ffi_errors_total` (`counter`), `aurora_config_reloads_total` (`counter`), `aurora_config_reload_errors_total` (`counter`), `aurora_active_generation` (`gauge`).

### 2.2 OTLP (`application/x-protobuf`, `application/json`, `application/grpc`)

- Sparse HTTP requests Sum (`unit: "1"`): `aurora.http_requests_total` with attributes `source` (`"gateway"` | `"upstream"`), `http.response.status_code` (`"200"`, ..., `"other"`), and `start_time_unix_nano` / `time_unix_nano`.
- Scalar Metrics (`unit: "By"` / `"1"`): `aurora.bytes_in_total`, `aurora.bytes_out_total`, `aurora.compression_bytes_saved_total`, `aurora.upstream_retries_total`, `aurora.requests_in_flight` (Gauge), `aurora.ingress_rejected_total`, `aurora.cache_hits_total`, `aurora.ffi_errors_total`, `aurora.config_reloads_total`, `aurora.config_reload_errors_total`, `aurora.active_generation` (Gauge).
- Disjoint Histograms (`unit: "ns"`): `aurora.request_duration_nanoseconds`, `aurora.upstream_duration_nanoseconds` (`explicitBounds: [1000000, 5000000, 10000000, 50000000, 250000000, 1000000000]`), `aurora.gateway_duration_nanoseconds` (`explicitBounds: [100000, 500000, 1000000, 5000000, 10000000, 50000000]`). Each data point includes `start_time_unix_nano`, `time_unix_nano`, `count`, `sum` (in nanoseconds), and 7 disjoint `bucket_counts`.

### 2.3 StatsD / DogStatsD (`prefix = "aurora"` default)

| Metric Family | DogStatsD Wire Format | Standard StatsD Wire Format |
| :--- | :--- | :--- |
| HTTP Requests | `{pfx}.http.requests:{n}\|c\|#source:{s},code:{c}` | `{pfx}.http.requests.{s}.{c}:{n}\|c` |
| Bytes In / Out / Saved | `{pfx}.bytes.in:{n}\|c`, `{pfx}.bytes.out:{n}\|c`, `{pfx}.compression.bytes_saved:{n}\|c` | `{pfx}.bytes.in:{n}\|c`, `{pfx}.bytes.out:{n}\|c`, `{pfx}.compression.bytes_saved:{n}\|c` |
| Upstream Retries | `{pfx}.upstream.retries:{n}\|c` | `{pfx}.upstream.retries:{n}\|c` |
| Request Duration (`ns`) | `{pfx}.request_duration_ns.bucket:{n}\|c\|#le:{b}`<br>`{pfx}.request_duration_ns.sum:{sum_ns}\|c` | `{pfx}.request_duration_ns.{b}:{n}\|c`<br>`{pfx}.request_duration_ns.sum:{sum_ns}\|c` |
| Gateway Duration (`ns`) | `{pfx}.gateway_duration_ns.bucket:{n}\|c\|#le:{b}`<br>`{pfx}.gateway_duration_ns.sum:{sum_ns}\|c` | `{pfx}.gateway_duration_ns.{b}:{n}\|c`<br>`{pfx}.gateway_duration_ns.sum:{sum_ns}\|c` |
| Upstream Duration (`ns`) | `{pfx}.upstream_duration_ns.bucket:{n}\|c\|#le:{b}`<br>`{pfx}.upstream_duration_ns.sum:{sum_ns}\|c` | `{pfx}.upstream_duration_ns.{b}:{n}\|c`<br>`{pfx}.upstream_duration_ns.sum:{sum_ns}\|c` |
| Globals | `{pfx}.requests.in_flight\|g`, `{pfx}.ingress.rejected\|c`, `{pfx}.cache.hits\|c`, `{pfx}.ffi.errors\|c`, `{pfx}.config.reloads.total\|c`, `{pfx}.config.reloads.errors\|c`, `{pfx}.config.active_generation\|g` | Same dot names and `\|g` / `\|c` types |

Histogram bucket suffixes `{b}` are `1000000, 5000000, 10000000, 50000000, 250000000, 1000000000, inf` for `request_duration_ns` / `upstream_duration_ns`, and `100000, 500000, 1000000, 5000000, 10000000, 50000000, inf` for `gateway_duration_ns`. Both StatsD dialects always emit **deltas per `interval_secs`** (`curr.delta_since(&prev)`).

---

## 3. Canonical Multi-Target Recipe (`spec.json`)

```json
{
  "etps": [
    {
      "id": "otlp-http",
      "kind": "otlp",
      "config": {
        "protocol": "http_protobuf",
        "endpoint": "http://192.168.122.20:4318",
        "pool_size": 2,
        "connect_timeout_ms": 2000
      }
    },
    {
      "id": "otlp-grpc",
      "kind": "otlp",
      "config": {
        "protocol": "grpc",
        "endpoint": "http://192.168.122.20:4317",
        "pool_size": 2,
        "connect_timeout_ms": 2000
      }
    },
    {
      "id": "statsd-dog",
      "kind": "statsd",
      "config": {
        "endpoint": "192.168.122.20:8125",
        "flavor": "dogstatsd",
        "prefix": "aurora",
        "pool_size": 2
      }
    }
  ],
  "background_plugins": [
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
          {
            "mode": "push",
            "etp_id": "otlp-http",
            "interval_secs": 15,
            "request_timeout_ms": 5000,
            "service_name": "aurora-edge",
            "temporality": "delta"
          },
          {
            "mode": "push",
            "etp_id": "otlp-grpc",
            "interval_secs": 15,
            "request_timeout_ms": 5000,
            "service_name": "aurora-edge",
            "temporality": "cumulative"
          },
          {
            "mode": "push",
            "etp_id": "statsd-dog",
            "interval_secs": 2,
            "prefix": "aurora",
            "dialect": "dogstatsd",
            "max_packet_size": 1432
          }
        ]
      }
    }
  ]
}
```

---

## 4. Resilience, Backoff & Failure Semantics

- **Prometheus Pull Scrape Protection**:
  - `try_acquire_owned()` runs on the accept loop before TLS handshake or task spawn; exhausted permits immediately reply `503 Service Unavailable` (`Retry-After: 1`) without allocating scrape buffers.
  - Wrong method returns `405 Method Not Allowed`; wrong path returns `404 Not Found`; invalid auth returns `401 Unauthorized`; oversized output (`buf.len() > max_buffer_size_kb * 1024`) returns `500 Internal Server Error` and logs `"Failed to serialize metrics snapshot"`.
- **OTLP Push Backoff & Cool-Down (`plugin.rs`)**:
  - Failed `push_tick` preserves `self.prev_snapshot` so delta counts are not lost across transient collector outages.
  - Attempts `1..=10` apply exponential backoff `min(100 * 2^(attempt - 1), 2000)` ms (skipped if shutting down).
  - After `> 10` consecutive failures, enters a `30 s` cool-down skipping intermediate interval ticks, then resets failures and retries.
- **StatsD Push Retry Semantics (`wire.rs`, `plugin.rs`)**:
  - On send failure, reconnects the pooled `UdpSocket` once (`lease.reconnect().await`); if retry still fails, schedules `lease.recreate_in_background()`, retains `self.prev_snapshot` (so counts roll into the next tick), and waits for the next interval tick.

---

## 5. Incident Triage Playbook

| Symptom | Root Cause Checklist | Verification / Action |
| :--- | :--- | :--- |
| Scrape returns `503 Max Scrape Concurrency Reached` | Concurrent scrapers exceed `scrape.max_concurrency` or slow scraper holds connections until `timeout_ms`. | Check scraper interval overlap; raise `scrape.max_concurrency` (`<= 1024`) or lower `scrape.timeout_ms`. |
| Scrape returns `500` during high status-cardinality traffic | Many distinct HTTP codes caused OpenMetrics payload to exceed `scrape.max_buffer_size_kb * 1024`. | With all `501 × 2` codes populated, output is ~`55 KB`; ensure `max_buffer_size_kb` >= `128` (`<= 4096`). |
| Pull listener logs `Address already in use` | Another host daemon holds the port, OR NGINX master was not initialized via `aurora_master_init`. | Verify NGINX loaded the current `ngx_http_gateway_module.so` calling `aurora_master_init(worker_count)` and check `ss -tulpn`. |
| OTLP collector missing metrics | Check warning `"Failed to push OTLP metrics payload"` or `"in 30s cool-down"`; verify ETP endpoint, protocol (`http_protobuf` vs `http_json` vs `grpc`), and `metrics_path` (`/v1/metrics`). | Test endpoint directly and inspect `spec.json` ETP definition. |
| `aurora_gateway_duration_nanoseconds` stuck in wrong bucket | Verify nanosecond adapter build is deployed (`AuroraLogInput.duration_ns`, `aurora_monotonic_ns()`). | Inspect JSONL `log_exporter` records (`duration_ns == gateway_duration_ns + upstream_duration_ns`). |
