# Background Metrics Exporter Plugin (`metrics_exporter`)

## Architecture Overview

```text
  NGINX Frontline Workers (w = 0..W-1, SCHED_OTHER, zero socket I/O)
    '-- NGX_HTTP_LOG_PHASE --> aurora_phase_log(&AuroraLogInput [ns])
          '-- MetricsStore (SWMR SharedMetricsArena, single_writer = true, 0 lock)
                '-- GatewaySlot[w] (8,576 B, 134 CLs):
                      |-- gateway/upstream_status_mask ([AtomicU64; 8], load-before-store)
                      |-- gateway/upstream_status_counts (100..=599 + other)
                      '-- counters[24] (bytes_in/out, compression_bytes_saved + 3x 7-bucket ns histograms) + CL 5 sums/retries/ffi_errors

  NodeSingleton Owner (1 worker selected by Greedy LPT, task_weight = 40, SCHED_IDLE):
    '-- MetricsExporterPlugin::execute(shutdown) --> JoinSet per TargetSlot:
          |-- mode == "pull" --> PrometheusExporter (HTTP/1.1 or HTTPS GET /metrics, /healthz)
          '-- mode == "push" --> attach_etp(etp_id)
                |-- EtpKind::Otlp   --> OtlpMetricsProvider (HTTP Proto/JSON, gRPC h2c/TLS)
                '-- EtpKind::Statsd --> StatsdMetricsProvider (DogStatsD / Standard UDP)
```

---

## 1. What This Plugin Does

`metrics_exporter` exports Aurora Dataplane v5 L7 gateway metrics from `aurora_observability::MetricsStore` over both local Prometheus pull scraping and outbound OTLP/StatsD push pipelines without blocking request serving:

- **Cross-Process Single-Node Singleton (`BackgroundScope::NodeSingleton`)**: In multi-worker NGINX deployments (`worker_processes > 1`), `reconcile_plugin_tasks_for_worker` assigns `metrics_exporter` (`task_weight = 40`) to a single worker shadow thread via deterministic Greedy LPT bin-packing, preventing `EADDRINUSE` port conflicts on pull listeners and duplicate pushes on remote sinks while still aggregating every worker's `GatewaySlot` via the inherited `MAP_SHARED | MAP_ANON` [`SharedMetricsArena`](../../../observability/src/metrics/shm.rs).
- **Exact HTTP Status Sparse Scanning**: Tracks exact HTTP codes `100..=599` (plus `other` catch-all slot `500`) partitioned by `ResponseSource` (`gateway` vs `upstream`), using an 8-word bitmask (`TZCNT` / `BLSR`) so wire serializers only emit status codes that actually received traffic.
- **True Nanosecond 3-Layer Latency Histograms**: Records end-to-end `aurora_request_duration_nanoseconds`, gateway-only `aurora_gateway_duration_nanoseconds` (`100_000..50_000_000 ns` sub-millisecond scale), and `aurora_upstream_duration_nanoseconds` (including exact `_sum` / `sum` / `.sum` accumulators) directly from `clock_gettime(CLOCK_MONOTONIC)` nanoseconds in `aurora_phase_log`.
- **Pre-Baked Wire Serialization**: Uses pre-baked OpenMetrics headers + pooled buffers (`BufferPool`), OTLP protobuf `PrebakedDpFragment` binary skeletons, SIMD-formatted OTLP JSON timestamps, and MTU-packed StatsD datagrams batched up to `64` packets per `libc::sendmmsg` syscall on Linux.

---

## 2. Where It Sits in Aurora

- **Phase & Scope**: Background plugin (`BackgroundScope::NodeSingleton`, `task_weight = 40`, `Direction::Background`), executed on the winning worker's companion runtime thread `aurora-shadow-{worker_id}` (`SCHED_IDLE`).
- **Frontline Recording Path**: Executed inline during `NGX_HTTP_ACCESS_PHASE` (`aurora_in_flight_enter`, `ingress_reject`, `cache_hit`) and `NGX_HTTP_LOG_PHASE` (`aurora_phase_log`), writing wait-free into the worker's own cacheline-aligned `GatewaySlot`.
- **Supported Protocols**: `SupportedProtocols::empty()` (aggregates all HTTP traffic processed by `ngx_http_gateway_module.so`).

---

## 3. Prerequisites

- **Pull Mode (`mode: "pull"`)**: No `etp.json` entry required. Binds `listen` directly inside the owning shadow worker's Tokio runtime (`PrometheusExporter::run_server`).
- **Push Mode (`mode: "push"`)**: Requires matching entries in `spec.json` `etps[]` whose `kind` is `otlp` (`HttpJson`, `HttpProtobuf`, `Grpc`) or `statsd` (`Standard`, `DogStatsd`). Non-metrics ETP kinds fail fast in [`EtpMetricsAttachment::from_etp_instance`](./providers/mod.rs).

---

## 4. Quick Start Configuration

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
      {
        "mode": "push",
        "etp_id": "otlp-http-proto",
        "interval_secs": 15,
        "request_timeout_ms": 5000,
        "service_name": "aurora-edge",
        "temporality": "delta"
      }
    ]
  }
}
```

---

## 5. Documentation Directory

- [RUNBOOK.md](./RUNBOOK.md) — Exact `targets` schema, validation ranges, ETP recipes, exported metric catalog per dialect, backoff rules, and incident triage.
- [ARCHITECTURE.md](./ARCHITECTURE.md) — Cross-process `SharedMetricsArena`, `GatewaySlot` cache geometry, `NodeSingleton` LPT placement, sparse `status_mask`, `delta_since`, and provider wire templates.
- [BENCHMARK.md](./BENCHMARK.md) — 2-KVM `tc netem` evaluation against NGINX/HAProxy/APISIX/Kong/Envoy, isolated/chaotic collector ceilings, scrape storm stability, and `x86-64-v3` ASM verification.
- [providers/prometheus/COMPARE.md](./providers/prometheus/COMPARE.md) — Zero-commentary 3-phase empirical Prometheus comparison dataset (Phase 1 raw baseline, Phase 2 10-route normal prod, Phase 3 500-route cardinality stress & scrape storm) across Aurora, HAProxy, APISIX, Kong, and Envoy.
- [providers/otlp/json/COMPARE.md](./providers/otlp/json/COMPARE.md) — Source-verified OTLP/HTTP JSON native support audit and 3-phase empirical comparison dataset (Phase 1 raw baseline, Phase 2 10-route `1s` push, Phase 3A 500-route stress, Phase 3B collector stall) for Aurora (`http/json`) vs Aurora (`http` protobuf reference).
- [providers/otlp/proto/COMPARE.md](./providers/otlp/proto/COMPARE.md) — Native OTLP Protobuf support audit and 3-phase empirical comparison dataset covering OTLP/HTTP Protobuf (`:4318`, Aurora, Kong, Traefik, Envoy, KrakenD) and OTLP/gRPC Protobuf (`:4317`, Aurora, Traefik, Envoy, KrakenD).
- [providers/statsd/COMPARE.md](./providers/statsd/COMPARE.md) — Native Standard StatsD (`:8126`, Aurora, Kong, Traefik, Envoy) and DogStatsD (`:8125`, Aurora, APISIX, Kong, Traefik, Envoy) 3-phase empirical comparison dataset covering Phase 1 raw baseline, Phase 2 10-route push, Phase 3A 500-route stress, and Phase 3B UDP collector blackhole (`ICMP Port Unreachable`).
- [TEST.md](./TEST.md) — Executed Cargo tests, live NGINX wire & nanosecond histogram checks, and 4-collector KVM integration ledger.
