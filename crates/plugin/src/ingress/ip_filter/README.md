# `ip_filter`

Phase 1 ingress `PreRoutePlugin` enforcing IPv4/IPv6 CIDR allow/deny access control before routing and body streaming.

## Behavior

- **Client IP resolution**:
  - `peer_ip`: evaluates `req.state.client_ip` directly without reading headers.
  - `x_forwarded_for` / `x_real_ip` with `trusted_proxies`: honors the configured header only when `req.state.client_ip` matches `trusted_proxies` (walking `X-Forwarded-For` right-to-left to the first untrusted hop); otherwise evaluates `req.state.client_ip`.
  - `x_forwarded_for` / `x_real_ip` without `trusted_proxies`: reads only the configured header (no cross-header fallback), falling back to `req.state.client_ip` if the header is absent and a peer IP is present.
- **Anti-evasion**: single-pass IP parsing rejects leading-zero octal IPv4, malformed ports, control characters, duplicate `X-Real-IP`, `> 4` `X-Forwarded-For` headers, and `> 16` hops. IPv4-mapped, SIIT-translated, NAT64, and IPv4-compatible IPv6 addresses canonicalize to IPv4.
- **Engine**: 64-byte aligned `IpFilterEngine` partitions exact `/32`/`/128` IPs from `O(N log N)` merged disjoint intervals, using SIMD/branchless scan for small sets and `binary_search` / `partition_point` (`O(log N)`) for large lists.
- **Rejection**: returns `403 Forbidden` with `{"error":"ip_blocked"}` and `Cache-Control: no-store`.

## Configuration

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `mode` | `"allow" \| "deny"` | yes | `allow` requires non-empty `allow_cidrs`; rejects contradictory or shadowed cross-list rules |
| `allow_cidrs` | `string[]` | yes | Allowed CIDRs (`allow` mode) or exceptions (`deny` mode) |
| `deny_cidrs` | `string[]` | yes | Blocked CIDRs (`deny` mode) or exceptions (`allow` mode) |
| `client_ip_source` | `"peer_ip" \| "x_forwarded_for" \| "x_real_ip"` | yes | Client IP extraction source |
| `trusted_proxies` | `string[]` | no | Trusted proxy CIDRs authorized to supply forwarded client IP headers (default `[]`) |

- Benchmark report: [COMPARE.md](COMPARE.md)
