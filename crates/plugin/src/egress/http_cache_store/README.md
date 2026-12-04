# `http_cache_store`

Egress plugin that stores cacheable upstream HTTP responses into an in-memory sharded zone shared with `http_cache_lookup`.

## Behavior

- Implements Stage-HEAD `wants_response_body` gating so NGINX buffers only cacheable responses matching `cacheable_methods`, `cacheable_status`, and `max_payload_bytes`.
- Enforces RFC 9111 caching rules: skips responses containing `Set-Cookie`, `Vary: *`, unkeyed `Vary` headers, `Cache-Control: no-store | private | no-cache` (including parameterized forms), or authenticated requests (`Authorization`/`Cookie`) when `bypass_authenticated_requests: true`. Subtracts upstream `Age` from effective TTL.
- Preserves upstream `Content-Encoding` (`gzip`, `br`, `zstd`) into the matching variant slot and optionally dispatches background precompression (`async_precompression`) onto the shadow worker without blocking NGINX worker threads.

## Configuration

| Field | Type | Default | Notes |
| --- | --- | --- | --- |
| `zone` | `string` | required | Shared cache zone name |
| `cacheable_methods` | `string[]` | `["GET", "HEAD"]` | Subset of `GET`, `HEAD` |
| `cacheable_status` | `u16[]` | required | Status codes in `200..=599` |
| `max_payload_bytes` | `usize` | required | `1..=2097152` |
| `default_ttl_secs` | `u64` | required | `1..=31536000` |
| `respect_cache_control` | `bool` | required | Honor `s-maxage`, `max-age`, `private`, `no-store`, `no-cache` |
| `bypass_authenticated_requests` | `bool` | required | Skip when `Authorization` or `Cookie` is present |
| `key_headers` | `string[]` | required | Must match `http_cache_lookup` in the same zone |
| `async_precompression` | `bool` | required | Background `gzip`/`br`/`zstd` encoding on shadow thread |
| `max_memory_mb` | `usize` | required | `1..=50%` RAM |

- Benchmark report: [COMPARE.md](../../ingress/http_cache_lookup/COMPARE.md)
