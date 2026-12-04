# `https_redirect`

Ingress pre-route guard that redirects plaintext HTTP requests to HTTPS.

## Behavior

- Passes TLS requests (`req.state.is_tls`) with a single branch and zero header lookups.
- Plaintext requests validate `Host`, `path`, and `query` strictly as RFC 3986 bytes, rejecting invalid/injected authorities with `400 Bad Request` (`Cache-Control: no-store`).
- Formats `Location: https://<host>[:<port>]<path>[?<query>]` on an uninitialized stack buffer (zero heap allocation up to 2 KiB) and responds with `status_code`.
- Does not trust `X-Forwarded-Proto` unless `trust_x_forwarded_proto: true` is explicitly enabled.

## Configuration

| Field | Type | Default | Notes |
| --- | --- | --- | --- |
| `status_code` | `u16` | `308` | `301`, `302`, `307`, or `308` |
| `https_port` | `u16` | `443` | Omitted from `Location` when `443` |
| `trust_x_forwarded_proto` | `bool` | `false` | Opt-in behind trusted TLS terminators |

- Benchmark report: [COMPARE.md](COMPARE.md)
