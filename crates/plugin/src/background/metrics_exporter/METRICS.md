# Exported Metrics Catalog (`metrics_exporter`)

## 1. Prometheus (`GET /metrics`, OpenMetrics)

- `aurora_http_requests_total{source="gateway|upstream",code="100..599|other"}` (`counter`): Active HTTP status counts emitted from the sparse bitmask.
- `aurora_bytes_in_total`, `aurora_bytes_out_total`, `aurora_compression_bytes_saved_total`, `aurora_upstream_retries_total` (`counter`).
- `aurora_request_duration_nanoseconds_{bucket,sum,count}` (`histogram`): Cumulative `le` bounds `[1000000, 5000000, 10000000, 50000000, 250000000, 1000000000, +Inf]` (`1 ms..1000 ms` in `ns`).
- `aurora_gateway_duration_nanoseconds_{bucket,sum,count}` (`histogram`): Cumulative `le` bounds `[100000, 500000, 1000000, 5000000, 10000000, 50000000, +Inf]` (`100 us..50 ms` in `ns`).
- `aurora_upstream_duration_nanoseconds_{bucket,sum,count}` (`histogram`): Same `1 ms..1000 ms` bounds; recorded only for `upstream` responses.
- Globals: `aurora_requests_in_flight` (`gauge`), `aurora_ingress_rejected_total` (`counter`), `aurora_cache_hits_total` (`counter`), `aurora_ffi_errors_total` (`counter`), `aurora_config_reloads_total` (`counter`), `aurora_config_reload_errors_total` (`counter`), `aurora_active_generation` (`gauge`).

## 2. OTLP (`application/x-protobuf`, `application/json`, `application/grpc`)

- Sparse Sum (`unit: "1"`): `aurora.http_requests_total` with `source` and `http.response.status_code` attributes.
- Scalars (`unit: "By"` / `"1"`): `aurora.bytes_in_total`, `aurora.bytes_out_total`, `aurora.compression_bytes_saved_total`, `aurora.upstream_retries_total`, `aurora.requests_in_flight` (Gauge), `aurora.ingress_rejected_total`, `aurora.cache_hits_total`, `aurora.ffi_errors_total`, `aurora.config_reloads_total`, `aurora.config_reload_errors_total`, `aurora.active_generation` (Gauge).
- Disjoint Histograms (`unit: "ns"`): `aurora.request_duration_nanoseconds`, `aurora.upstream_duration_nanoseconds` (`explicitBounds: [1000000, 5000000, 10000000, 50000000, 250000000, 1000000000]`), and `aurora.gateway_duration_nanoseconds` (`explicitBounds: [100000, 500000, 1000000, 5000000, 10000000, 50000000]`).

## 3. StatsD / DogStatsD (`prefix` defaults to `"aurora"`)

| Family | DogStatsD | Standard StatsD |
| :--- | :--- | :--- |
| HTTP Requests | `{pfx}.http.requests:{n}\|c\|#source:{s},code:{c}` | `{pfx}.http.requests.{s}.{c}:{n}\|c` |
| Traffic & Retries | `{pfx}.bytes.in`, `.bytes.out`, `.compression.bytes_saved`, `.upstream.retries` (`\|c`) | Same dot names (`\|c`) |
| Duration Buckets (`ns`) | `{pfx}.*_duration_ns.bucket:{n}\|c\|#le:{b}` + `.sum:{sum_ns}\|c` | `{pfx}.*_duration_ns.{b}:{n}\|c` + `.sum:{sum_ns}\|c` |
| Globals | `{pfx}.requests.in_flight\|g`, `.ingress.rejected\|c`, `.cache.hits\|c`, `.ffi.errors\|c`, `.config.reloads.total\|c`, `.config.reloads.errors\|c`, `.config.active_generation\|g` | Same dot names |

Bucket suffix `{b}` matches the Prometheus nanosecond bounds above with `inf` for the final bucket.
