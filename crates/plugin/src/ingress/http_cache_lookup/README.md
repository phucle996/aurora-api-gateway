# `http_cache_lookup`

Ingress plugin that serves cached HTTP responses directly from an in-memory sharded zone populated by `http_cache_store`.

## Behavior

- Keys requests with 128-bit per-worker salted SipHash-2-4 over `(route_id, method, host, path, query, key_headers)`.
- Bypasses requests with `Cache-Control: no-store | no-cache | max-age=0` or `Pragma: no-cache`, and (when `bypass_authenticated_requests: true`) requests carrying `Authorization` or `Cookie`.
- Negotiates `Accept-Encoding` against `preferred_encodings` (`zstd`, `br`, `gzip`) and serves hits zero-copy via `LocalResponse::from_shared` with `X-Cache: HIT`, `Age`, `Vary: Accept-Encoding`, and preserved `Content-Type`, `ETag`, `Location`, `Last-Modified`, and `Cache-Control`.

## Configuration

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `zone` | `string` | yes | Shared cache zone name (`[A-Za-z0-9_-]+`) |
| `cacheable_methods` | `string[]` | yes | Subset of `GET`, `HEAD` |
| `bypass_authenticated_requests` | `bool` | yes | Bypass when `Authorization` or `Cookie` is present |
| `key_headers` | `string[]` | yes | Must match `http_cache_store` in the same zone |
| `preferred_encodings` | `string[]` | yes | Ordered unique subset of `zstd`, `br`, `gzip` |
| `max_memory_mb` | `usize` | yes | `1..=50%` RAM |
| `default_ttl_secs` | `u64` | yes | `1..=31536000` |

- Benchmark report: [COMPARE.md](COMPARE.md)
