# Resource Limit (`resource_limit`)

Phase 1 ingress (`PreRoutePlugin`) request-bounds enforcer. Centralizes per-route URI, query-parameter, header, and request-body limits in a single 64-byte (`align(64)`) struct with zero heap allocations on the normal path.

```text
NGX_HTTP_ACCESS_PHASE
  |-- body present -> aurora_ingress_body_policy()
  |     |-- require_content_length && chunked ------> skip body read -> Rust 411
  |     |-- Content-Length > max_body_bytes --------> skip body read -> Rust 413
  |     '-- max_body_bytes > 0 ---------------------> arm request_body_filter byte cap (413)
  '-> aurora_phase_ingress() -> ResourceLimitPlugin::on_request()
        |-- 411 Length Required        (chunked && require_content_length)
        |-- 413 Payload Too Large      (body_bytes > max_body_bytes)
        |-- 414 URI Too Long           (path + ?query > max_uri_length || params > max_query_params)
        '-- 431 Header Fields Too Large(count / total / single + interleaved duplicate headers)
```

NGINX's built-in `client_max_body_size` default (`1m`) is disabled (`0`) in `adapters/nginx/src/module.c` whenever `gateway on;` is active so request-body sizing is controlled solely through `resource_limit.max_body_bytes`.

## Configuration

All fields are optional and reject unknown keys (`#[serde(deny_unknown_fields)]`). Setting a numeric bound to `0` disables that check; at least one bound (or `require_content_length: true`) must be active.

| Field | Type | Default | Max | Behavior |
| :--- | :--- | ---: | ---: | :--- |
| `max_uri_length` | `usize` | `8192` | `65536` | Caps `path` + optional `?query` bytes (excludes `Host`). Exceeding returns `414`. |
| `max_query_params` | `usize` | `0` | `4096` | Caps `&`-delimited query parameters. Exceeding returns `414`. |
| `max_headers_count` | `usize` | `64` | `1024` | Caps inbound client header lines (`HeaderView::raw_base()`, excluding synthetic `x-request-id`). Exceeding returns `431`. |
| `max_header_bytes` | `usize` | `16384` | `1048576` | Caps cumulative client header wire bytes (`sum(name + value + 4)`). Exceeding returns `431`. |
| `max_single_header_bytes` | `usize` | `8192` | `1048576` | Caps any single header line (`name + value + 4`) and aggregated size of repeated header names (`name + val1 + 4 + sum(val_k + 2)`), including interleaved duplicates. Must be `<= max_header_bytes` when both are non-zero. Exceeding returns `431`. |
| `max_body_bytes` | `u64` | `0` | `1073741824` | Per-route request body cap (`413`). Rejects oversized `Content-Length` before reading the body, and counts actual bytes in `ngx_http_gateway_request_body_filter` for `Transfer-Encoding: chunked` and HTTP/2–3 streams (as well as declared `Content-Length`). |
| `require_content_length` | `bool` | `false` | — | When `true`, rejects streaming/chunked requests without `Content-Length` (`r->headers_in.chunked == 1`) with `411 Length Required` before reading any body bytes. |

```json
{
  "id": "rl_api",
  "kind": "resource_limit",
  "config": {
    "max_uri_length": 4096,
    "max_query_params": 64,
    "max_headers_count": 64,
    "max_header_bytes": 16384,
    "max_single_header_bytes": 8192,
    "max_body_bytes": 1048576,
    "require_content_length": false
  }
}
```

## Operational & Security Invariants

- **Anti-CPDoS**: Every `411`, `413`, `414`, and `431` response emits `Cache-Control: no-store`.
- **Client-header isolation**: Header counts and byte totals read `HeaderView::raw_base()`, so Aurora's own `x-request-id` directive never causes false `431` rejections or extra `ops` traversal.
- **Fast-path header aggregation**: When `total_header_bytes <= max_single_header_bytes`, duplicate-name aggregation is mathematically unreachable and skipped (`0` name comparisons, `0` hashing). When `total_header_bytes > max_single_header_bytes`, a cold stack hash table (`<= 128` headers, `0` heap allocs) detects both consecutive and interleaved header fragmentation.
- **Sentinel bounds & query pigeonhole short-circuit**: Disabled limits (`0`) are compiled to `u32::MAX` / `u64::MAX` sentinels so hot comparisons execute without `limit > 0` guard branches. Because `p > max_query_params` requires at least `max_query_params` bytes of `'&'` delimiters (`|query| >= max_query_params`), queries shorter than `max_query_params` skip the cold `memchr_iter(b'&', ...)` scan completely.
- **Multiple plugins on one route**: Bundle compilation selects the strictest (`min`) non-zero `max_body_bytes` and bitwise-ORs `require_content_length` for NGINX pre-read enforcement.

## Verification

```bash
cargo test -p aurora-plugin --lib ingress::resource_limit
cargo test -p aurora-ffi
```

- [COMPARE.md](COMPARE.md) — Dual-KVM Linux-native benchmark & capability comparison against APISIX, Kong, and HAProxy.
