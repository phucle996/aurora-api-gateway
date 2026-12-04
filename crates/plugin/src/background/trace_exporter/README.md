# Trace Exporter (`trace_exporter`)

Asynchronous OpenTelemetry OTLP trace exporter (`BackgroundScope::NodeSingleton`, `task_weight = 50`) consuming `TelemetryStore` batches on shadow worker threads (`SCHED_IDLE`) without touching frontline traffic workers.

```text
Frontline Workers (SCHED_OTHER, 0 locks / 0 socket IO)
  '-- StatusSampling --> SpscTelemetryRing --> SubPool (512-rec slots)
        |
        v (flush_interval_ms or >= 32 queued batches)
Shadow Worker (SCHED_IDLE, JoinSet per target)
  '-- TraceExporterPlugin::execute --> OtlpTraceProvider (HTTP/JSON, HTTP/Protobuf, gRPC)
```

## 1. Configuration Contract (`TraceExporterConfig`)

Requires a non-empty `targets` array (`Vec<TraceTargetConfig>`). Unknown fields are rejected.

| Field | Default | Bounds / Rules |
| :--- | :---: | :--- |
| `etp_id` | *(required)* | Non-empty `etp.json` identifier pointing to an `Otlp` pool |
| `etp_kind` | `None` | Optional; if set, must be `"otlp"` |
| `service_name` | `"aurora-edge"` | Non-empty OpenTelemetry `service.name` resource attribute |
| `flush_interval_ms` | `1000` | `10..=60_000` |
| `max_batch_size` | `1000` | `1..=10_000`; caps spans serialized per OTLP request |
| `request_timeout_ms` | `5000` | `100..=60_000` |

```json
{
  "id": "trace_exporter",
  "kind": "trace_exporter",
  "config": {
    "targets": [
      {
        "etp_id": "otlp-http-proto",
        "service_name": "aurora-gateway",
        "flush_interval_ms": 100,
        "max_batch_size": 1000,
        "request_timeout_ms": 5000
      }
    ]
  }
}
```

## 2. Design Invariants & Failure Semantics

- **Cache-Line-0 Span Serialization**: Encoders read only Cache Line 0 of `TelemetryRecord` (`trace_id`, `span_id`, `method`, `route_id`, `ingress_time_nanos`, `duration_ns`, `http_status`, `response_source`, `peer_ip`) with L2 prefetching and a single `RouteCatalog` lookup per span.
- **Chunked Batch Flush**: Drained batches are sliced in-place into OTLP payloads of at most `max_batch_size` spans without copying records.
- **Shared Transport Primitives (`background::wire`)**: Reuses shared HTTP/1.1 keep-alive exchange, CRLF header validation, gRPC 5-byte framing over persistent `BytesMut`, reconnect-once retry, and lease recycling on `Connection: close`, `429`, `5xx`, or timeout.
- **Backoff, Cool-Down & Accounting**: Failed pushes increment `failed_spans` by the exact unshipped span count, apply shutdown-aware exponential backoff (`100..=2000 ms`) for up to 10 consecutive failures, then enter a `30 s` cool-down draining queued batches to cap pool RAM.

## 3. Verification

```bash
cargo test -p aurora-plugin --lib trace_exporter
```

- Benchmark report: [COMPARE.md](COMPARE.md)
