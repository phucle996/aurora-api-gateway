# `response_header_mutation`

Egress plugin (`PostResponsePlugin`, NGINX `header_filter` phase) that mutates outgoing HTTP response headers in deterministic `remove -> set -> append -> set_if_missing` order.

## Behavior

- Prehashes all header names into lowercase `HeaderKey` entries and sorts each phase alphabetically at compile time.
- Guards `remove` directives with `resp.headers.contains_key(key)` so absent headers do not emit redundant FFI `REMOVE` operations.
- Supports dynamic variables `$request_id` (copies incoming `x-request-id`), `$status` (response status code), and `$timestamp_epoch` (request ingress Unix seconds). Literal `$` values such as `"$100"` are preserved; leading `$$` unescapes to a single `$` (`"$$foo"` -> `"$foo"`, `"$$status"` -> `"$status"`).
- Rejects framing and hop-by-hop headers (`keep-alive`, `proxy-connection`, `te`, `trailer`, `transfer-encoding`, `content-length`, `connection`, `upgrade`), pseudo-headers, control/CRLF bytes, case-insensitive duplicates, and empty no-op configs.

## Configuration

All four fields default to empty (`#[serde(default)]`, `#[serde(deny_unknown_fields)]`), and at least one rule must be declared:

| Field | Type | Default | Notes |
| --- | --- | --- | --- |
| `remove_headers` | `string[]` | `[]` | RFC 9110 header names to strip |
| `set_headers` | `map<string, string>` | `{}` | Set or overwrite header values |
| `append_headers` | `map<string, string>` | `{}` | Append multi-value headers |
| `set_if_missing` | `map<string, string>` | `{}` | Set only when absent on response |

- Benchmark report: [COMPARE.md](COMPARE.md)
