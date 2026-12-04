# `api_key_auth`

Ingress API key authentication plugin supporting static local verification and external ETP-backed key resolution (`Redis`, `Valkey`, `Dragonfly`, `AwsElastiCache`, `GcpMemorystore`, `Upstash`, `DynamoDb`, `Postgres`, `MySql`, `Vault`, `AwsSecretsManager`, `S3`).

## Behavior

- **Extraction**: Reads the key from `header_name` (with optional case-insensitive `strip_prefix`), falling back to `query_param` when configured.
- **Hot cache**: Per-worker 4-way set-associative seqlock cache keyed by 128-bit per-worker salted SipHash-2-4. Positive decisions pack up to 232 bytes of prehashed header directives inline (`futex = 0`, zero allocations on hit). Negative decisions cache for `negative_ttl_secs`.
- **Local mode**: Compiles keys into SHA-256 digests (`ring::constant_time`) and strips plaintext keys at load time. Tracks the union of all configured `inject_headers` and strips unwritten managed headers to block client spoofing.
- **External mode**: Cold misses suspend non-blockingly via `IngressEval::Suspend` (`eventfd` + shadow worker) and coalesce concurrent lookups per key via singleflight. Keys are queried by lowercase 64-byte SHA-256 hex digest through `aurora-etp`. Entries refresh asynchronously via stale-while-revalidate at 80% TTL.
- **Credential & error hygiene**: `hide_credentials` strips both the matched header and matched query parameter. Rejections (`401` / `502`) emit `Cache-Control: no-store`, and `401` emits `WWW-Authenticate: ApiKey realm="aurora"` (or `Bearer realm="aurora"` for `Authorization: Bearer ...`). Hop-by-hop headers are rejected from `inject_headers`.

## Configuration

| Field | Type | Default | Notes |
| --- | --- | --- | --- |
| `mode` | `"local"` \| `"external"` | `"local"` | Resolution backend |
| `header_name` | `string` | required | RFC 9110 header name |
| `strip_prefix` | `string?` | `null` | Case-insensitive prefix stripped from header value |
| `query_param` | `string?` | `null` | Fallback query parameter name |
| `hide_credentials` | `bool` | `false` | Strip matched header or query parameter upstream |
| `cache_ttl_secs` | `u64` | `300` | `1..=86400` |
| `negative_ttl_secs` | `u64` | `30` | `0..=3600` (`0` disables negative cache) |
| `cache_slots_per_core` | `usize` | `256` | `256..=65536`, rounded up to power of two |
| `keys` | `array` | `[]` | Required in `local` mode (`key`, `expires_at`, `inject_headers`) |
| `etp_id` | `string?` | `null` | Required in `external` mode |
| `key_prefix` | `string` | `"aurora:api_keys"` | Prefix for KV, DynamoDB, Vault, S3, Secrets Manager |
| `table_name` | `string` | `"aurora_api_keys"` | Validated SQL / DynamoDB table identifier |
| `request_timeout_ms` | `u64` | `2000` | `100..=30000` |
| `fallback_behavior` | `"reject"` \| `"allow"` | `"reject"` | Action when ETP is unreachable on cold miss |

- Benchmark report: [COMPARE.md](COMPARE.md)
