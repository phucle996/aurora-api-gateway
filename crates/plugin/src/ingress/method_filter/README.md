# `method_filter`

Ingress pre-route guard that restricts requests to an allowlist of standard RFC 9110 HTTP methods (`GET`, `POST`, `PUT`, `DELETE`, `HEAD`, `OPTIONS`, `PATCH`, `CONNECT`, `TRACE`).

## Behavior

- Compiles `allowed_methods` into a `u16` bitmask indexed by `HttpMethod as u8` (single bit-test on the hot path, zero allocations).
- Rejects disallowed methods with `405 Method Not Allowed`, emitting RFC 9110 `Allow` and `Cache-Control: no-store`.

## Configuration

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `allowed_methods` | `string[]` | yes | Non-empty list of standard HTTP methods |

- Benchmark report: [COMPARE.md](COMPARE.md)
