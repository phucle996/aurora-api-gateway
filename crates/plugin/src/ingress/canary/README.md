# `canary`

Ingress traffic-splitting plugin that routes matching requests to a configured `canary_upstream`.

## Behavior

- Evaluates explicit case-insensitive header `rules` first using prehashed `HeaderKey` lookups and a contiguous value arena.
- Falls back to deterministic SWAR hashing over `hash_headers`, comparing the 64-bit hash against a precomputed `ratio_threshold` (`ratio / 1000`) in a single integer compare.

## Configuration

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `canary_upstream` | `string` | yes | Upstream ID present in route upstreams |
| `ratio` | `u32` | yes | Permille traffic ratio (`1..=999`) |
| `rules` | `{ name, value }[]` | no | Exact case-insensitive header overrides |
| `hash_headers` | `string[]` | yes | 1–16 headers hashed for sticky splitting |

- Benchmark report: [COMPARE.md](COMPARE.md)
