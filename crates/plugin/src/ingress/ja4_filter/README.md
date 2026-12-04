# `ja4_filter`

Ingress request guard that blocks connections matching a deny list of JA4 TLS client fingerprints.

## Behavior

- Parses canonical 36-byte JA4 strings (`<a10>_<b12>_<c12>`, case-insensitive) or `0x`-prefixed non-zero 64-bit fingerprint IDs into `u64` digests.
- Up to 8 entries are scanned branchlessly inside a single 64-byte inline cache line; larger lists use a power-of-two open-addressed Fibonacci hash table (`<= 50%` load factor, `O(1)` lookup).
- Rejects matched clients with `403 Forbidden` and `Cache-Control: no-store`.

## Configuration

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `deny` | `string[]` | yes | Non-empty list of JA4 strings or `0x<hex>` IDs |

- Benchmark report: [COMPARE.md](COMPARE.md)
