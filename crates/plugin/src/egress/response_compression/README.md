# `response_compression`

Egress plugin that negotiates RFC 9110 `Accept-Encoding` (`zstd`, `br`, `gzip`, `deflate`, `x-gzip`, `*`) and compresses eligible HTTP response bodies.

## Behavior

- Implements Stage-HEAD `wants_response_body` gating so NGINX only buffers responses that match configured `algorithms`, `content_types`, `min_length_bytes`, status (`200..=299` excluding `204`/`206`), and lack `Content-Encoding`, `Content-Range`, or `Cache-Control: no-transform`.
- Compresses using a reusable thread-local scratch buffer (and precompiled `zstd::dict::EncoderDictionary` when `zstd_dict` is set), skipping replacement if the compressed payload is not smaller.
- Preserves existing `Vary` values (appending `Accept-Encoding`), weakens strong `ETag` (`"x"` -> `W/"x"`), and strips `Accept-Ranges`.

## Configuration

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `algorithms` | `string[]` | yes | Ordered subset of `zstd`, `br`/`brotli`, `gzip`, `deflate` |
| `min_length_bytes` | `usize` | yes | `64..=10485760` |
| `gzip_level` | `u32` | yes | `1..=9` |
| `brotli_level` | `u32` | yes | `0..=11` |
| `zstd_level` | `i32` | yes | `1..=22` |
| `zstd_dict` | `string?` | yes | `null`, `"common_json_rest"`, or Base64 dictionary |
| `content_types` | `string[]` | yes | Exact MIME types or trailing-`/` prefixes (e.g. `text/`) |

- Benchmark report: [COMPARE.md](COMPARE.md)
