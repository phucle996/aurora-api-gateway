# Verification Report (`log_exporter`)

## 1. Executed Test, Lint & Verification Commands

All unit, clippy, and formatting checks below exited cleanly with status `0`:

```bash
cargo fmt --check
cargo clippy -p aurora-plugin --all-targets --all-features -- -D warnings
cargo test -p aurora-plugin -- log_exporter
cargo test -p aurora-observability
```

## 2. Verified Passing Test Suites (`29` `log_exporter` tests + `28` `aurora-observability` tests)

| Crate / Module | Passed | Failed | Scope & Key Verified Cases |
| :--- | :---: | :---: | :--- |
| `validation` (`log_exporter`) | 2 | 0 | `test_validate_mixed_local_and_etp_targets`, `test_reject_empty_targets_and_missing_etp_id`. |
| `providers::stdout` | 3 | 0 | `test_format_std_log_payload_all_modes` (`text`, `json`, `clf`), `test_file_sink_persistent_append`, `test_stdout_stderr_sink_init`. |
| `providers::clickhouse` | 4 | 0 | `test_row_binary_serialization`, `test_row_binary_full_serialization`, `test_json_each_row_serialization`, `test_json_url_escape_and_max_row`. |
| `providers::elasticsearch` | 1 | 0 | `test_bulk_ndjson_formatting`. |
| `providers::loki` | 4 | 0 | `test_loki_json_empty_batch`, `test_loki_json_formatter_hex32_and_ipv6`, `test_loki_proto_decode`, `test_push_request_prost_roundtrip`. |
| `providers::s3` | 2 | 0 | `test_sigv4_signing_determinism_and_cache`, `test_unix_secs_to_utc_ymdhms`. |
| `providers::kafka` | 9 | 0 | `test_format_single_record_binary`, `test_format_single_record_json`, `test_format_single_record_text_{http,grpc}`, `test_crc32c_standard_vectors`, `test_zigzag_varint`, `test_produce_request_framing`, `test_sasl_plain_payload`, `test_compress_records_all_codecs` (`none`, `gzip`, `zstd`). |
| `providers::otlp` | 4 | 0 | `test_otlp_json_schema`, `test_max_log_record_fits_reserve`, `test_otlp_proto_severity`, `test_otlp_proto_wire_template`. |
| `aurora-observability` | 32 | 0 | Sampling Weyl gates, `TelemetryRecord` 256B CL0 alignment, `test_multi_exporter_fanout`, `test_slow_subscriber_eviction_preserves_rotating_pool_slots`, `test_subpool_strict_core_isolation_and_batch_summary`, `test_hardware_geometry_scaling_and_ram_cap`, `test_flush_lane_budget_and_threshold_waker`, `test_batch_threshold_future_wakes_at_32_batches`. |

## 3. End-to-End Real Backend Integration Verification (2-KVM `tc netem`)

Verified live via `aurora-control-worker` + `aurora-gateway` against real containerized storage servers on `192.168.122.20` (`SC01`–`SC03`, post-`SubPool` release binary):

- **ClickHouse `24.8-alpine` (`:8123`, `RowBinary`)**: Auto-creates `default.velda_access_logs` (`15` columns) via `ensure_table` (note: resolved stale `peer_port` DDL column mismatch in `clickhouse/wire.rs`), inserts **`399,811`** rows (`100%` lossless at `49,658 RPS`), **`40,128 / 400,381`** (`10.022%` at `10%` sampling), and **`283,680`** rows (`100%`) under simultaneous All-7 saturation.
- **Elasticsearch `8.17.0` (`:9200`, `_bulk` + `gzip`)**: Indexes **`38,166 / 380,620`** (`10.027%`) documents (`10%`) and `137,472` docs in All-7 `100%` (bounded safely via subscriber queue cap without stalling faster sinks).
- **Grafana Loki `3.3.2` (`:3100`, JSON Push)**: Verified **`40,862 / 407,828`** (`10.019%`) lines (`10%`) and `136,759` lines in All-7 `100%` via LogQL `count_over_time`.
- **SeaweedFS S3 (`:9002`, SigV4 `force_path_style`)**: Uploads **`16` Zstd `.jsonl.zst` objects (`985,051 B`)** at `10%` and **`25` objects (`7,048,676 B`)** in All-7 `100%` verified via `list-type=2`.
- **Redpanda `v24.3.1` (`:9092`, Kafka RecordBatch v2 + Zstd)**: Produces **`401,023`** (`100%` lossless at `49,870 RPS`), **`40,431 / 403,330`** (`10.024%` at `10%`), and **`283,680`** (`100%`) offsets across 4 partitions via `rpk topic describe -p`.
- **OTel Collector Contrib `v0.166.0` (`:4318`, OTLP HTTP/Proto)**: Accepts **`387,305`** (`100%` lossless at `48,136 RPS`), **`40,524 / 404,307`** (`10.023%` at `10%`), and **`283,680`** (`100%`) logs in All-7 `100%` (`0` refused).
- **Partial Outage Isolation (`SC03`)**: Stopping ClickHouse (`docker stop clickhouse`) left surviving sinks conserving identical **`38,689`** records across ES, Kafka, OTLP, and Loki + **`16`** S3 `.zst` objects (`936,045 B`) while holding Frontline proxy throughput at **`48,082.21 RPS`** (`0` errors).
