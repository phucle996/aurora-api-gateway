# `cors_preflight`

Ingress pre-route guard that terminates RFC 9110 / Fetch CORS preflight `OPTIONS` requests locally at the edge with `204 No Content`.

## Behavior

- Non-`OPTIONS` requests exit in a single branch with zero header lookups.
- Validates `Origin` against exact or hardened subdomain wildcard patterns (`https://*.domain.tld`), checks `Access-Control-Request-Method` using a `u16` standard method bitmask plus exact custom-method matching, and validates reflected `Access-Control-Request-Headers` against RFC 9110 token syntax.
- Emits prehashed CORS response headers (omitting invalid `Content-Length` on `204`). Rejects invalid or disallowed preflights with `403 Forbidden`, `Vary: Origin`, and `Cache-Control: no-store`.

## Configuration

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `allowed_origins` | `string[]` | yes | Exact, `https://*.domain.tld`, `*`, or `null` (`*`/`null` forbidden with credentials) |
| `allowed_methods` | `string[]` | yes | Non-empty RFC 9110 method tokens |
| `allowed_headers` | `string[]` | yes | Header names or `["*"]` |
| `allow_credentials` | `bool` | yes | Emits `Access-Control-Allow-Credentials: true` |
| `max_age_secs` | `u64` | yes | `0..=86400` |

- Benchmark report: [COMPARE.md](COMPARE.md)
