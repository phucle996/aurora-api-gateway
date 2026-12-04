# `cors`

Egress plugin (`PostResponsePlugin`, NGINX `header_filter` phase) enforcing RFC 6454 / WHATWG Fetch CORS response headers and stripping conflicting upstream `Access-Control-*` headers.

## Behavior

- **Wildcard mode** (`allow_origins` contains `*`, `allow_credentials: false`): emits `Access-Control-Allow-Origin: *` unconditionally (including when `Origin` is absent) without `Vary: Origin`, preventing CDN cache variance bugs. Strips any upstream `Access-Control-Allow-Credentials` and strips `Access-Control-Expose-Headers` unless configured.
- **Explicit / subdomain mode**: ensures `Vary: Origin` on every response (unless `Vary` already contains `Origin` or `*`). When `Origin` matches an allowed exact or `*.domain` pattern, reflects `Origin` and enforces configured credentials/exposed headers while stripping unconfigured upstream `Access-Control-Allow-Credentials` or `Access-Control-Expose-Headers`. When `Origin` is absent or disallowed, strips upstream `Access-Control-Allow-Origin`, `Access-Control-Allow-Credentials`, and `Access-Control-Expose-Headers` (guarded by `contains_key`).
- **Validation**: unifies strict RFC 6454 origin checks across JSON config and Rust constructors (`0x21..=0x7E` visible ASCII only, valid `http://`/`https://` host and optional port, no userinfo/path/query/fragment/spaces/CRLF, forbids wildcard TLDs such as `https://*.com`, forbids `*` or `null` with `allow_credentials: true`, and forbids `*` in `expose_headers` with `allow_credentials: true`).

## Configuration

All fields are required (`#[serde(deny_unknown_fields)]`):

| Field | Type | Notes |
| --- | --- | --- |
| `allow_origins` | `string[]` | Non-empty list of `*`, `null`, exact `http(s)://host[:port]`, or `http(s)://*.domain[:port]` |
| `allow_credentials` | `bool` | Emits `Access-Control-Allow-Credentials: true` when allowed; incompatible with `*`/`null` |
| `expose_headers` | `string[]` | RFC 9110 header tokens (or `*` when `allow_credentials: false`) |

- Benchmark report: [COMPARE.md](COMPARE.md)
