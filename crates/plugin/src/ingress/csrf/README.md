# `csrf`

Ingress Cross-Site Request Forgery (CSRF) defense plugin for state-changing HTTP methods.

## Behavior

- Safe methods (`safe_methods`) exit on a single bit-test (`bt`) with zero header lookups.
- Unsafe methods evaluate `Sec-Fetch-Site` (via SWAR byte matching), `Origin` / `Referer` against `trusted_origins` and scheme-matched `Host` (`https://` iff `req.state.is_tls`), and optional double-submit cookie vs prehashed header token using constant-time equality.
- Duplicate `Sec-Fetch-Site` or `Origin` headers are rejected; all `403` rejections emit `Cache-Control: no-store`.

## Configuration

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `safe_methods` | `string[]` | yes | Subset of `GET`, `HEAD`, `OPTIONS`, `TRACE` |
| `trusted_origins` | `string[]` | yes | Exact or `https://*.domain.tld` |
| `allow_same_site` | `bool` | yes | Permit `Sec-Fetch-Site: same-site` |
| `enforce_origin` | `bool` | yes | Require `Origin`/`Referer` when `Sec-Fetch-Site` is absent |
| `double_submit` | `{ cookie_name, header_name }?` | yes | Optional double-submit cookie/header verification |

- Benchmark report: [COMPARE.md](COMPARE.md)
