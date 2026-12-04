# `header_mutation`

Ingress plugin that mutates request headers before upstream dispatch in deterministic `remove -> set -> append` order.

## Behavior

- Precompiles all header names into prehashed lowercase `HeaderKey` entries and packs all values into a single contiguous byte arena.
- Applies `remove_headers` (conditional on presence), `set_headers`, and `append_headers` in one flat loop with zero per-request hashing or heap allocations.

## Configuration

| Field | Type | Default | Notes |
| --- | --- | --- | --- |
| `remove_headers` | `string[]` | `[]` | RFC 9110 header names to remove |
| `set_headers` | `map<string, string>` | `{}` | Overwrite/set header values |
| `append_headers` | `map<string, string>` | `{}` | Append header values |

- Benchmark report: [COMPARE.md](COMPARE.md)
