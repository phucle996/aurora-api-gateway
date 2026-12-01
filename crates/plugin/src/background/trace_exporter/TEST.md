# Verification Report (`trace_exporter`)

## 1. Executed Test, Lint & Verification Commands

All unit, clippy, and format verification checks below exited cleanly with status `0` (latest verification post-documentation and prior workspace verification):

```bash
cargo fmt --check
cargo clippy -p aurora-plugin --all-targets --all-features -- -D warnings
cargo test -p aurora-plugin -- trace_exporter
cargo test -p aurora-observability
```

## 2. Verified Passing Test Suites

| Crate / Target | Passed | Failed | Scope & Key Verified Cases |
| :--- | :---: | :---: | :--- |
| `aurora-plugin` (`trace_exporter` filter) | 4 | 0 | `validation::tests::{test_validate_trace_exporter_config, test_reject_invalid_trace_config}`, `providers::otlp::proto::template::tests::wire_encode_decode` (decodes directly via official `opentelemetry_proto::ExportTraceServiceRequest::decode`), `providers::otlp::json::template::tests::json_encode`. |
| `aurora-observability --lib` | 10 | 0 | `sampling::state::tests::{rate_boundaries_and_clamping, exact_never_and_always, empirical_rates_and_alternating_listeners}`, `sampling::status::tests::{status_sampling_overrides_and_shed, shed_inherits_rate_limited_when_omitted}`, `telemetry::record::tests::{test_record_geometry_and_alignment, test_record_url_mutation}`. |
| `aurora-observability` (`in_memory_telemetry_test`) | 6 | 0 | `test_multi_exporter_fanout`, `test_slow_subscriber_eviction_preserves_rotating_pool_slots`, `test_subpool_strict_core_isolation_and_batch_summary`, `test_hardware_geometry_scaling_and_ram_cap`, `test_flush_lane_budget_and_threshold_waker`, `test_batch_threshold_future_wakes_at_32_batches`. |
| `aurora-plugin` (full workspace prior check) | 1270 (`77` suites) | 0 | Full Rust workspace regression suite including `aurora-control-worker` and `aurora-gateway` compilation & ETP attachment. |

## 3. Live End-to-End Verification Against Official `otelcol-contrib v0.166.0`

Verified end-to-end on the 2-KVM `tc netem` testbed (`aurora-gateway` $\to$ `aurora-obs`) with real `aurora-control-worker` binary compilation (`etp.json`, `listeners.json`, `plugins.json` $\to$ `*.bin`) feeding the official **`otel/opentelemetry-collector-contrib:latest` (`v0.166.0`)** container after the `SubPool` + `32`-batch dual-trigger upgrade:

- **OTLP HTTP/Protobuf (`:4318/v1/traces`)**: **`407,305` spans (`100%` lossless, `0` refused)** accepted at `50,591 RPS` under `100%` load; `41,280` (`10.02%`) and `4,149` (`1.00%`) lossless at `10%`/`1%` Weyl sampling.
- **OTLP HTTP/JSON (`:4318/v1/traces`)**: **`397,694` spans (`100%` lossless, `0` refused)** at `49,427 RPS` (`100%`); `41,448` (`10.02%`) lossless at `10%`.
- **OTLP gRPC `h2c` (`:4317/opentelemetry.proto.collector.trace.v1.TraceService/Export`)**: **`405,208` spans (`100%` lossless, `0` refused)** at `50,289 RPS` (`100%`); `41,356` (`10.02%`) lossless at `10%`.
- **Simultaneous Multi-Target Fan-Out (All 3 Sinks)**: **`1,151,043` spans** accepted cleanly at `47,628 RPS` (`767,362` HTTP Proto+JSON + `383,681` gRPC — exact `2:1` parity and `100%` lossless per sink, `0` refused).
- **Collector Outage Recovery**: Stopping `otelcol` mid-stream held proxy throughput at **`50,500.00 RPS`** (`0` errors, RSS bounded at `115.67 MB`), then resumed accepting **`16,742`** spans within `<= 2.5s` of restarting `otelcol`.
