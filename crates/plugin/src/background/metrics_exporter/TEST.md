# Verification Report (`metrics_exporter`)

## 1. Executed Workspace Verification Commands

All commands below were executed on this workspace after unifying all duration histograms to nanoseconds (`*_duration_nanoseconds` / `*_duration_ns`), adding exact `sum_ns` accumulators to `GatewaySlot` / `LatencyHistogramSnapshot`, filling the remaining padding slots in `GatewaySlot` with `compression_bytes_saved_total`, `upstream_retries_total`, and `ffi_errors_total` (`0 B` padding across CL 2–5), standardizing OTLP `aurora.http_requests_total` + `start_time_unix_nano`, and verifying C-first vDSO clock + multi-buffer egress framing:

```bash
cargo clippy -p aurora-engine -p aurora-observability -p aurora-ffi -p aurora-control-worker --no-deps --lib --tests -- -D warnings
cargo test --workspace --lib
bash scripts/test-nginx-live.sh
```

Note on `cargo clippy -p aurora-plugin`: running `clippy --lib --tests -- -D warnings` on the full `aurora-plugin` crate currently reports `14` pre-existing lint errors in unrelated modules (`log_exporter`, `trace_exporter`, `api_key_auth`, `hmac_auth`, and `bundle::from_le`); `metrics_exporter` itself reported zero warnings or errors.

---

## 2. Unit & Coordinator Test Ledger

| Command / Filter | Passed | Failed | Verified Test Cases |
| :--- | :---: | :---: | :--- |
| `cargo test -p aurora-plugin metrics_exporter --lib` | 12 | 0 | `validation::tests::{test_validate_mixed_pull_and_push_targets, test_reject_invalid_targets}`, `providers::prometheus::template::tests::{test_format_snapshot_structure, test_format_snapshot_overflow_guard, test_format_into_vec_matches_string}`, `providers::otlp::proto::template::tests::{test_format_otlp_metrics_proto, test_proto_template_reuse}`, `providers::otlp::json::template::tests::{test_format_otlp_metrics_json, test_otlp_json_template_reuse}`, `providers::statsd::dialect::dogstatsd::tests::test_dogstatsd_format_and_delta`, `providers::statsd::dialect::standard::tests::test_standard_statsd_format_and_delta`, `coordinator::tests::test_live_4_worker_metrics_exporter_pull_single_bind`. |
| `cargo test -p aurora-observability --lib` | 29 | 0 | Per-core `GatewaySlot` sharding, `SharedMetricsArena` across `fork()` (including non-power-of-two worker counts), exact `100..=599` + `other` status bitmask aggregation, 3-layer nanosecond bucket boundaries, `delta_since`, `u128` `sum_ns` widening, zero-padding `upstream_retries`/`ffi_errors`/`compression_bytes_saved`, `TelemetryStore` / `SharedTelemetryArena`, `TelemetrySampling`, and `node` OS sampling. |
| `cargo test --workspace --lib` | All (`538`) | 0 | Full workspace library suites (`aurora-plugin` 396 passed, `aurora-observability` 29 passed, `aurora-ffi` 6 passed, `aurora-engine` 63 passed, `aurora-etp` 19 passed, `aurora-control-worker` 25 passed). |

---

## 3. Standardized 6-Provider Isolated 2-KVM Collector Matrix (`507` Reqs / `21`-Bucket Overflow)

Verified after the final edit against fresh `velda-gw` (`worker_processes 4`) and real collector containers on `velda-obs` (`prom/prometheus:latest`, `otel/opentelemetry-collector-contrib:latest`, 2x `prom/statsd-exporter:latest`) using `/block` (`418`), compressed `/gw-{fast,mid,heavy}/*` (`gzip`/`br` across `16k..512k`), `/api/v1/delay/{3..1200}`, and all `390` real NGINX status routes (`/api/v1/s/{200..599}`):
- **All `6 / 6` Providers Hit `21 / 21` Non-Zero Histogram Buckets** (`<= 100 us..>50 ms` gateway & `<= 1 ms..>1000 ms` request/upstream in native `ns`) with exact byte totals (`42,523 B` rx / `973,490 B` tx), `10` gateway `418` + `497` upstream (`390` distinct codes), `0` HTTP wire anomalies, and empty `error.log`.
- **Exact Nanosecond Sum Conservation (`request_sum_ns == gateway_sum_ns + upstream_sum_ns`)**:
  - Prometheus Pull (`:9090`): `8,154,336,655 = 550,567,182 + 7,603,769,473` (`PromQL` `aurora_request_duration_nanoseconds_sum / _count` and `histogram_quantile(0.95, ...)` evaluated cleanly; `target health: "up"`).
  - OTLP HTTP Proto (`delta`): `8,118,245,155 = 515,752,710 + 7,602,492,445` (`accepted=609, refused=0, start_timestamps_nonzero=True, unit="ns"`).
  - OTLP HTTP JSON (`delta`): `8,240,342,665 = 615,422,576 + 7,624,920,089` (`accepted=620, refused=0, start_timestamps_nonzero=True, unit="ns"`).
  - OTLP gRPC (`cumulative`): `8,177,084,804 = 517,310,726 + 7,659,774,078` (`accepted=2429, refused=0, cumulative_monotonic=True`).
  - DogStatsD (`UDP :8125`): `8,154,575,803 = 521,564,805 + 7,633,010,998` (`0` errors, `idle_soak_diffs={}`).
  - Standard StatsD (`UDP :8126`): `8,207,343,492 = 587,697,594 + 7,619,645,898` (`0` errors, `idle_soak_diffs={}`).

---

## 4. `/block` `wrk` Socket-Error & Wire Framing Verification

- **KVM `wrk -t4 -c128 -d5s /block` (`418`, `"teapot"`, `Content-Length: 6`)**: `104,952` requests (`20,917.78 req/s`) with **`0` socket errors** and `105,005 / 105,075` (`99.93%`) in `<= 100,000 ns`.
- **Full Steady-State & Chaotic KVM Benchmark Details**: See [BENCHMARK.md](./BENCHMARK.md).
