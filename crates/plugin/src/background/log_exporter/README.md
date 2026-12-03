# Access Log Exporter (`log_exporter`)

Asynchronous multi-sink access log exporter consuming `TelemetryStore` batches on shadow worker threads (`SCHED_IDLE`, `BackgroundScope::NodeSingleton`, `task_weight = 80`) without blocking frontline workers.

```text
Frontline Workers (SCHED_OTHER, 0 locks / 0 socket IO)
  '-- StatusSampling --> SpscTelemetryRing --> SubPool (512-rec slots)
        |
        v (flush_interval_ms or batch threshold)
Shadow Worker (SCHED_IDLE, JoinSet per target)
  '-- LogExporterPlugin::execute --> Local (stdout|stderr|file) | ETP (ClickHouse, ES, Loki, S3, Kafka, OTLP)
```

## 1. Configuration Contract (`LogExporterConfig`)

Requires a non-empty `targets` array discriminated by `"mode": "local" | "etp"`.

### Local Targets (`mode: "local"`)
- `target`: `"stdout"`, `"stderr"`, or an `/abs/path` file opened append-only once in `prepare()`.
- `format`: `"text"`, `"json"`, or `"clf"`.
- `flush_interval_ms`: `50..=60_000` | `max_batch_size`: `1..=10_000`.

### ETP Targets (`mode: "etp"`)
Requires non-empty `etp_id` (validated against `EtpKind` at `attach_etp()`). Optional `etp_kind` checks expected backend kind.

| Parameter | Backends | Default | Allowed / Bounds |
| :--- | :--- | :---: | :--- |
| `flush_interval_ms` | All `etp` | `1000` *(S3: `10_000`)* | CH/Loki/Kafka/OTLP: `100..=60_000`; ES: `10..=60_000`; S3: `100..=600_000` |
| `request_timeout_ms` | All `etp` | `5000` *(S3: `10_000`)* | CH/Kafka/Loki/OTLP: `100..=60_000`; ES/S3: `100..=120_000` |
| `max_batch_size` | CH, Loki, Kafka, OTLP | CH/Kafka: `8000`; Loki/OTLP: `1000` | CH/Kafka: `1..=50_000`; Loki/OTLP: `1..=10_000` |
| `max_drain_batches` | ES, S3 | ES: `64`; S3: `256` | `1..=4096` |
| `database` | ClickHouse | ETP `database` | ASCII alphanumeric or `_`; writes to `aurora_access_logs` |
| `format` | ClickHouse, Kafka | CH: `"row_binary"`; Kafka: `"json"` | CH: `"row_binary"` \| `"json"`; Kafka: `"json"` \| `"text"` \| `"binary"` |
| `compression` | ES, Kafka, S3 | ES: `"gzip"`; Kafka/S3: `"zstd"` | ES: `"gzip"` \| `"none"`; Kafka/S3: `"zstd"` \| `"gzip"` \| `"none"` |
| `index` / `op_type` / `pipeline` | Elasticsearch | ETP `index` or `"velda-logs"` / `"create"` | `op_type`: `"create"` \| `"index"` (`"create"` required for Data Streams) |
| `service_name` / `labels` | Loki, OTLP *(svc)* | `"aurora-edge"` / `{}` | Non-empty `service_name`; Prometheus `[a-zA-Z_][a-zA-Z0-9_]*` label keys |
| `prefix` | S3 | `"velda-logs"` | Object prefix (`..` rejected) |
| `topic` / `acks` / `partitioner` / `metadata_refresh_ms` | Kafka | `acks="leader"`, `partitioner="round_robin"`, `300_000` | Topic `<=249` `[A-Za-z0-9._-]`; `acks`: `none\|0\|leader\|1\|all\|-1`; `partitioner`: `round_robin\|route\|peer_ip`; refresh `1_000..=3_600_000` |

```json
{
  "id": "log_exporter",
  "config": {
    "targets": [
      { "mode": "local", "target": "/var/log/aurora/access.log", "format": "json", "flush_interval_ms": 100, "max_batch_size": 2000 },
      { "mode": "etp", "etp_id": "ch-main", "format": "row_binary", "flush_interval_ms": 200, "max_batch_size": 8000 }
    ]
  }
}
```

## 2. Design Invariants & Failure Semantics

- **Full-Record Wire Encoding**: Unlike trace export (Cache Line 0 only), log formatters read all 4 cache lines (`256 B` `TelemetryRecord`) with L2 prefetching and direct buffer serialization.
- **Shared Transport Primitives (`background::wire`)**: HTTP/1.1 (`ClickHouse`, `Elasticsearch`, `Loki HTTP`, `S3`, `OTLP HTTP`) and HTTP/2 gRPC (`Loki gRPC`, `OTLP gRPC`) share CRLF header validation, keep-alive response draining (`httparse`), reconnect-once retry, and explicit H2 flow-control window release; gRPC payloads reuse per-provider `BytesMut` framing buffers.
- **Backend Specifics**:
  - `ClickHouse`: Ensures `aurora_access_logs` once via on-demand DDL inside `prepare()` without retaining permanent request buffers.
  - `Elasticsearch`: JSON-escapes `_index` at startup and scans streamed response bodies for `"errors":true` without building a response DOM.
  - `S3`: Percent-encodes canonical URI identically in `CanonicalRequest` and wire `PUT`, caches daily SigV4 signing keys, and reuses `zstd::bulk::Compressor` + compression buffer.
  - `Kafka`: Frames RecordBatch v2 with CRC32C and routes per broker partition leader with metadata refresh.
- **Target Isolation & Cool-Down**: Multi-target configs fan out over independent `JoinSet` tasks with private subscriber queues. Consecutive failures trigger up to 10 attempts (`OTLP` uses exponential backoff `100..2000 ms`), then enter a `30 s` cool-down that drains and drops queued batches to cap pool RAM without stalling sibling targets.

## 3. Triage & Verification

| Symptom | Likely Cause | Action |
| :--- | :--- | :--- |
| `has no attached ETP for etp_id '...'` | Missing ETP in `etp.json` or wrong `EtpKind` | Verify `etp_id` and `kind` match (`clickhouse\|elasticsearch\|loki\|s3\|kafka\|otlp`). |
| ClickHouse HTTP 500 schema error | Existing `{db}.aurora_access_logs` column mismatch | Inspect `DESCRIBE TABLE {db}.aurora_access_logs` or drop stale table before startup DDL. |
| S3 `403` / signature mismatch | Missing `force_path_style: true` on IP/MinIO/SeaweedFS | Set `force_path_style: true` in S3 ETP settings. |
| Loki HTTP 429 drops | Collector `ingestion_rate_mb` exceeded | Raise Loki ingestion limits or enable frontline Weyl sampling. |
| Elasticsearch `_bulk` item errors | Using `"create"` on non-datastream existing index | Switch `op_type` to `"index"` (keep `"create"` for Data Streams). |

```bash
cargo test -p aurora-plugin --lib log_exporter
```

## 4. Benchmarks & Comparisons

- [BENCHMARK.md](./BENCHMARK.md) — 2-KVM multi-sink suite and `x86-64-v3` ASM audit.
- [ClickHouse COMPARE.md](./providers/clickhouse/COMPARE.md) | [Elasticsearch COMPARE.md](./providers/elasticsearch/COMPARE.md) | [Kafka COMPARE.md](./providers/kafka/COMPARE.md) | [OTLP-JSON COMPARE.md](./providers/otlp/json/COMPARE.md) | [OTLP-Proto COMPARE.md](./providers/otlp/proto/COMPARE.md) | [Loki-JSON COMPARE.md](./providers/loki/json/COMPARE.md) | [Loki-Proto COMPARE.md](./providers/loki/proto/COMPARE.md) | [Stdout COMPARE.md](./providers/stdout/COMPARE.md)
