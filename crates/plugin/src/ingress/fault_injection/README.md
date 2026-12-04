# `fault_injection`

Ingress chaos-testing plugin that injects deterministic percentage-based latency delays and HTTP abort responses scoped by peer IP CIDR and optional header matches.

## Behavior

- Evaluates `scope.client_ips` strictly against socket peer IP (`req.state.client_ip`, never spoofable proxy headers) using sorted merged IPv4/IPv6 ranges.
- Uses non-blocking ABI v12 `IngressEval::Suspend` (`tokio::time::sleep` on the shadow hub) so injected delays never block NGINX worker threads.
- Aborts return a pre-baked `LocalBody::Shared` JSON payload with `x-aurora-fault: abort` and `Cache-Control: no-store`.
- When `allow_header_override: true`, honors and strips `x-fault-delay-ms` (clamped to `max_override_delay_ms`) and `x-fault-abort-status` (`400..=599`).

## Configuration

| Field | Type | Default | Notes |
| --- | --- | --- | --- |
| `scope.client_ips` | `string[]` | `[]` | Optional peer IP/CIDR filter |
| `scope.header_match` | `{ name, exact_match? }?` | `null` | Optional header presence/value filter |
| `scope.allow_header_override` | `bool` | `false` | Permit per-request override headers |
| `scope.max_override_delay_ms` | `u64` | `5000` | `1..=60000` |
| `delay` | `{ enabled, fixed_delay_ms, percentage }` | required | `fixed_delay_ms` in `1..=60000`, `percentage` in `0..=100` |
| `abort` | `{ enabled, http_status, percentage }` | required | `http_status` in `400..=599`, `percentage` in `0..=100` |

- Benchmark report: [COMPARE.md](COMPARE.md)
