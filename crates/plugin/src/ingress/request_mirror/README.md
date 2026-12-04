# Request Mirror (`request_mirror`)

Phase 1 ingress (`PreUpstreamPlugin`) asynchronous traffic shadowing plugin. Samples matched HTTP requests on the frontline NGINX worker, serializes a single contiguous HTTP/1.1 wire frame, and enqueues it non-blocking into a bounded channel drained by `aurora-shadow-{worker_id}` (`SCHED_IDLE`) over persistent HTTP/1.1 keep-alive connections.

```text
NGX_HTTP_ACCESS_PHASE -> RequestMirrorPlugin::on_upstream_request()
  |-- ignore_methods bitmask / SplitMix64 sampling -> unsampled: Action::Continue (~3 ns, 0 alloc)
  '-- sampled -> serialize wire frame -> try_send(bounded queue) -> Action::Continue immediately
                                                 |
                                                 v  (if full: drop immediately, 0 impact on primary)
  aurora-shadow-{worker_id} (SCHED_IDLE, PerWorker)
    '-> persistent HTTP/1.1 keep-alive pool (TCP / rustls TLS) -> mirror endpoint
```

## Configuration

Unknown keys are rejected (`#[serde(deny_unknown_fields)]`). Only `endpoint` is required.

| Field | Type | Default | Constraints |
| :--- | :--- | :--- | :--- |
| `endpoint` | `string` | required | `http://host[:port][/base_path]` or `https://...` (no query/fragment). |
| `sample_percent` | `f64` | `100.0` | `(0.0, 100.0]`. |
| `ignore_methods` | `string[]` | `[]` | Standard HTTP methods (`GET`, `POST`, `PUT`, `DELETE`, `PATCH`, `HEAD`, `OPTIONS`, `CONNECT`, `TRACE`). |
| `mirror_body` | `bool` | `false` | When `false`, declares header-only read (NGINX skips body capture). When `true`, enables `INGRESS_FLAG_BODY_FULL` so NGINX passes the complete request body (bounded centrally by `resource_limit.max_body_bytes`). |
| `host_override` | `string?` | `null` | Overrides outbound `Host` header (defaults to `endpoint` authority). |
| `add_headers` | `map<string,string>` | `{}` | Up to `32` static headers appended to mirrored requests (forbids hop-by-hop/framing headers and `Host`). |
| `queue_capacity` | `usize` | `1024` | Bounded per-worker queue slots (`64..=16384`). |
| `concurrency` | `usize` | `8` | Persistent keep-alive connections / max in-flight mirror requests per worker (`1..=64`). |
| `connect_timeout_ms` | `u64` | `500` | TCP + TLS handshake timeout (`50..=10000`). |
| `request_timeout_ms` | `u64` | `2000` | End-to-end mirror write + response-drain timeout (`100..=30000`). |
| `tls` | `OutboundTlsConfig` | `{}` | Optional CA PEM, mTLS client cert/key, or `insecure_skip_verify` for `https://` endpoints. |

```json
{
  "id": "shadow_staging",
  "kind": "request_mirror",
  "config": {
    "endpoint": "http://10.0.1.20:8083/shadow",
    "sample_percent": 10.0,
    "ignore_methods": ["DELETE"],
    "mirror_body": true,
    "add_headers": {
      "X-Aurora-Mirror": "1"
    }
  }
}
```

## Operational & Failure-Isolation Invariants

- **Strict primary isolation**: The frontline NGINX worker never performs mirror I/O or waits on mirror sockets. If the mirror endpoint stalls, returns `5xx`, or drops packets, the bounded queue fills and subsequent mirror jobs are dropped in $O(1)$ without adding latency to primary traffic.
- **Pipeline placement**: Place `request_mirror` after auth/WAF/rate-limit/`url_rewrite` plugins so rejected requests are not mirrored and rewritten URIs (`req.rewrite_uri`) are mirrored faithfully.
- **Full-body fidelity**: With `mirror_body: true`, `INGRESS_FLAG_BODY_FULL` forwards the complete request payload without 32 KiB truncation; request size bounds remain centralized in `resource_limit.max_body_bytes`.

## Verification

```bash
cargo test -p aurora-plugin --lib ingress::request_mirror
cargo test -p aurora-ffi
```

- [COMPARE.md](COMPARE.md) — Dual-KVM Linux-native benchmark & capability comparison against Vanilla NGINX, APISIX, and Envoy.
