# `security_headers`

Egress plugin (`PostResponsePlugin`, NGINX `header_filter` phase) that sets precompiled OWASP and W3C isolation response headers.

## Behavior

- Validates all 11 directives at load/sync time (`#[serde(deny_unknown_fields)]`, RFC 9110 field-vchar checks on `content_security_policy` and `permissions_policy`, no control/CRLF bytes).
- Precompiles enabled headers into a flat `Box<[(HeaderKey, Box<[u8]>)]>` slice with prehashed lowercase keys; `on_response` emits each entry in-place with zero per-request hashing or heap allocation.
- Setting any optional directive (except `cross_domain_policies`) to `null` or `"none"` (case-insensitive) omits that header. `cross_domain_policies: "none"` emits `X-Permitted-Cross-Domain-Policies: none`; `null` omits it.

## Configuration

All 11 keys must be declared explicitly:

| Field | Type | Allowed values |
| --- | --- | --- |
| `hsts` | `object` | `{ enable, max_age_secs, include_subdomains, preload }` (`max_age_secs > 0` when enabled) |
| `frame_options` | `string` | `"DENY"`, `"SAMEORIGIN"`, `"none"` |
| `content_type_nosniff` | `bool` | Emits `X-Content-Type-Options: nosniff` when `true` |
| `referrer_policy` | `string` | Standard Referrer-Policy token or `"none"` |
| `content_security_policy` | `string \| null` | Valid RFC 9110 header value, `"none"`, or `null` |
| `permissions_policy` | `string \| null` | Valid RFC 9110 header value, `"none"`, or `null` |
| `cross_origin_opener_policy` | `string \| null` | `"same-origin"`, `"same-origin-allow-popups"`, `"unsafe-none"`, `"none"`, or `null` |
| `cross_origin_embedder_policy` | `string \| null` | `"require-corp"`, `"credentialless"`, `"unsafe-none"`, `"none"`, or `null` |
| `cross_origin_resource_policy` | `string \| null` | `"same-origin"`, `"same-site"`, `"cross-origin"`, `"none"`, or `null` |
| `cross_domain_policies` | `string \| null` | `"none"`, `"master-only"`, `"by-content-type"`, `"by-ftp-filename"`, `"all"`, or `null` |
| `xss_protection` | `string \| null` | `"0"`, `"1"`, `"1; mode=block"`, `"none"` (case-insensitive), or `null` |

- Benchmark report: [COMPARE.md](COMPARE.md)
