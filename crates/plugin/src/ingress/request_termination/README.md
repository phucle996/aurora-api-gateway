# Request Termination (`request_termination`)

Phase 1 ingress (`PreUpstreamPlugin`) static short-circuit responder. Terminates matched HTTP routes immediately with a pre-compiled status, shared body slice (`LocalBody::Shared` / `LocalBody::Static`), and pre-hashed bypass headers without contacting any upstream.

```text
NGX_HTTP_ACCESS_PHASE -> aurora_phase_ingress()
  '-> RequestTerminationPlugin::on_upstream_request()
        |-- push pre-hashed custom headers + Content-Type into bypass lane
        '-> Action::Respond(LocalResponse { status, body })
              '-> FFI emits X-Request-Id + bypass headers; NGINX sets Content-Length (clears on 204/304)
```

## Configuration

Unknown keys are rejected (`#[serde(deny_unknown_fields)]`). Only `status_code` is required; `body`, `content_type`, and `headers` default to empty.

| Field | Type | Default | Constraints |
| :--- | :--- | :--- | :--- |
| `status_code` | `u16` | required | `200..=599`. `204`, `205`, and `304` forbid non-empty `body` and `content_type`. |
| `body` | `string` | `""` | Exact payload bytes (`<= 1,048,576` B). |
| `content_type` | `string` | `""` | Required when `body` is non-empty; must be empty when `body` is empty. Valid RFC 9110 header value (`<= 8,192` B). |
| `headers` | `map<string,string>` | `{}` | At most `48` entries (safely below FFI `AURORA_MAX_HEADERS = 64`). RFC 9110 `tchar` names (`<= 256` B), case-insensitively unique, printable ASCII values (`<= 8,192` B). Forbids hop-by-hop/framing/managed headers (`content-length`, `content-type`, `transfer-encoding`, `connection`, `keep-alive`, `proxy-connection`, `upgrade`, `te`, `trailer`, `x-request-id`). |

```json
{
  "id": "maint_503",
  "kind": "request_termination",
  "config": {
    "status_code": 503,
    "body": "{\"error\":\"maintenance\"}",
    "content_type": "application/json",
    "headers": {
      "Retry-After": "300",
      "Cache-Control": "no-store"
    }
  }
}
```

Minimal bodyless example:

```json
{
  "id": "drop_204",
  "kind": "request_termination",
  "config": {
    "status_code": 204
  }
}
```

## Operational & Memory Invariants

- **Zero heap allocation per request**: Non-empty bodies are stored once in `LocalBody::Shared(Arc<[u8]>)`; empty bodies use `LocalBody::Static(&[])`. Cloning on `on_upstream_request` performs no `malloc`, `free`, or body `memcpy`.
- **Pre-hashed headers & NGINX framing**: Header names are compiled to lowercase FNV-1a `HeaderKey`s sorted lexicographically at load time. `Content-Length` is never emitted from Rust; NGINX writes `content_length_n` from `respond_body_len` and omits it on `204` / `304`.
- **Uniform `X-Request-Id`**: `aurora-ffi` emits `X-Request-Id` on every `Action::Respond` alongside the plugin's bypass headers.
- **Unconditional short-circuit**: `Action::Respond` halts subsequent ingress plugins and cancels upstream/mirror targets on the matched route.

## Verification

```bash
cargo test -p aurora-plugin --lib ingress::request_termination
cargo test -p aurora-ffi
```

- [COMPARE.md](COMPARE.md) — Dual-KVM Linux-native benchmark & capability comparison against APISIX, Kong, and HAProxy.
