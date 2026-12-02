# Verification Report (`metrics_exporter`)

## 1. Executed Workspace Verification Commands

All commands below were executed on this workspace after fixing Phase 1/2 duplicate wire headers, `STAGE_BODY` egress isolation, and upgrading the NGINX ↔ FFI log pipeline to true nanosecond (`ns`) resolution:

```bash
cargo clippy -p aurora-ffi -p aurora-observability -p aurora-control-worker --no-deps --lib --tests -- -D warnings
cargo test -p aurora-plugin metrics_exporter --lib -- --nocapture
cargo test -p aurora-observability --lib -- --nocapture
cargo test --workspace --lib
bash scripts/build-nginx-module.sh 1.30.4
bash scripts/test-nginx-live.sh
```

Note on `cargo clippy -p aurora-plugin`: running `clippy --lib --tests -- -D warnings` on the full `aurora-plugin` crate currently reports `14` pre-existing lint errors in unrelated modules (`log_exporter`, `trace_exporter`, `api_key_auth`, `hmac_auth`, and `bundle::from_le`); `metrics_exporter` itself reported zero warnings or errors.

---

## 2. Unit & Coordinator Test Ledger

| Command / Filter | Passed | Failed | Verified Test Cases |
| :--- | :---: | :---: | :--- |
| `cargo test -p aurora-plugin metrics_exporter --lib` | 12 | 0 | `validation::tests::{test_validate_mixed_pull_and_push_targets, test_reject_invalid_targets}`, `providers::prometheus::template::tests::{test_format_snapshot_structure, test_format_snapshot_overflow_guard, test_format_into_vec_matches_string}`, `providers::otlp::proto::template::tests::{test_format_otlp_metrics_proto, test_proto_template_reuse}`, `providers::otlp::json::template::tests::{test_format_otlp_metrics_json, test_otlp_json_template_reuse}`, `providers::statsd::dialect::dogstatsd::tests::test_dogstatsd_format_and_delta`, `providers::statsd::dialect::standard::tests::test_standard_statsd_format_and_delta`, `coordinator::tests::test_live_4_worker_metrics_exporter_pull_single_bind`. |
| `cargo test -p aurora-observability --lib` | 27 | 0 | Per-core `GatewaySlot` sharding, `SharedMetricsArena` across `fork()` (including non-power-of-two worker counts), exact `100..=599` + `other` status bitmask aggregation, 3-layer nanosecond bucket boundaries, `delta_since`, `TelemetryStore` / `SharedTelemetryArena`, `TelemetrySampling`, and `node` OS sampling. |
| `cargo test --workspace --lib` | All | 0 | Full workspace library suites (`aurora-plugin` 396 passed, `aurora-observability` 27 passed, `aurora-ffi` 6 passed, `aurora-engine` 64 passed, `aurora-control-worker` 25 passed). |

---

## 3. Live NGINX Multi-Worker, Wire Header & Nanosecond Timing Verification

Verified with `ngx_http_gateway_module-1.30.4.so` (`worker_processes 2`), real upstream origin, Prometheus pull (`/metrics`), and local JSONL `log_exporter` concurrently:
- **Prometheus Scrape Integrity & Exact Status Accounting**: `GET /metrics` accurately converged across both workers (`21` upstream `200`, `6` gateway `418`, `1` gateway `308`, `1` gateway `401`) with `0` port conflicts (`NodeSingleton`).
- **Nanosecond Bucket Resolution Verification**:
  - Pass-through upstream request recorded `duration_ns = 373,532`, `gateway_duration_ns = 848`, `upstream_duration_ns = 372,684` in JSONL logs.
  - Gzip-compressed upstream request recorded `duration_ns = 713,085`, `gateway_duration_ns = 155,412`, `upstream_duration_ns = 557,673`.
  - Gateway short-circuit (`/block` 418) recorded `duration_ns = 49,132`, `gateway_duration_ns = 49,132`, `upstream_duration_ns = 0`.
  - Cumulative Prometheus `aurora_gateway_duration_seconds_bucket` populated sub-millisecond and compression tiers cleanly (`le="0.0001"` = `18`, `le="0.0005"` = `21`, `le="0.001"` = `29`).
- **Response Wire Framing & Keep-Alive Stress**: Raw HTTP/1.1 sockets confirmed `Content-Length = 1`, `Content-Type = 1`, `Location = 1`, `WWW-Authenticate = 1`, constant `bytes_tx = 576 B` across keep-alive bursts, and `wrk -t2 -c8 -d1s` against `/block/wrk` (`418`) completed `316,737` requests (`288,066.07 req/s`) with `0` socket errors.

---

## 4. 2-KVM `tc netem` Collector Integration (`aurora-gw` -> `aurora-obs`)

Verified against 4 real official collector containers on `192.168.122.20` (`prom/prometheus:latest`, `otel/opentelemetry-collector-contrib:latest` `0.166.0`, and 2x `prom/statsd-exporter:latest` for DogStatsD `:8125` and Standard `:8126`):
- **615-Request 4-Worker Convergence**: Origin NGINX (`500` `200`, `50` `500`) + gateway ingress rejections (`25` `418`, `40` `404`) converged identically (`500 / 50 / 25 / 40`) across Prometheus Pull, all 3 OTLP exporters, DogStatsD, and Standard StatsD (`0` refused metrics on OTel Collector).
- **Chaotic 394-Status & Latency Ceiling**: Full `390`-status upstream sweep + `4` gateway statuses (`394` distinct HTTP status series, `25.75 KB` `/metrics`) and multi-band delayed upstream traffic populating all `7` latency buckets (`1,000` upstream + `95` gateway) exported with `394 / 394` distinct HTTP status series across Prometheus, OTLP HTTP/Proto, OTLP gRPC, DogStatsD, and Standard StatsD.
- **Full KVM Details & Steady-State A/B Benchmarks**: See [BENCHMARK.md](./BENCHMARK.md).
