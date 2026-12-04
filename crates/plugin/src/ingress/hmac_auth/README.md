# `hmac_auth`

Ingress RFC 2104 HMAC-SHA256 / HMAC-SHA512 request authentication plugin executing inline during `NGX_HTTP_ACCESS_PHASE` (`aurora_phase_ingress`) on `SupportedProtocols::ALL_HTTP`.

## Behavior

- **Canonical signing**: Computes `METHOD\nPATH\nSORTED_QUERY\n<signed_headers>\n<joined_signed_headers>\n<payload_sha256>` directly from raw request bytes (`HttpMethod`, `path`, `query`, prehashed `HeaderKey` lookups with HTTP/2 `:authority` fallback for `host`) staged on stack into `ring::hmac::Context`.
- **Payload hashing**:
  - `max_payload_hash == 0`: skips body reads and signs literal `UNSIGNED-PAYLOAD` (`AccessLevel::None` body capability).
  - `max_payload_hash > 0`: uses streaming pre-hashed `req.body_sha256` (populated via FFI `StreamingSha256Storage`) or inline SHA-256 up to `max_payload_hash`. Truncated, chunked, or oversized payloads require a valid 64-hex `content_sha256_header`. If `content_sha256_header` is present on any request, it must be a valid 64-character ASCII hex digest matching the computed payload hash.
- **Credential storage**: Flat contiguous `CredentialTable` (`Box<[CredentialEntry]>` + open-addressed `u16` index table seeded with `SystemRandom`). Plaintext `secret_key` values are compiled into `ring::hmac::Key` at construction and dropped rather than retained.
- **Anti-replay**: When `enforce_nonce` is `true`, validates nonces post-HMAC against a per-worker 4-way set-associative `NonceCache` (`1,024` sets × `4` ways, keyed SipHash-2-4-128 over `(access_key_id, 0x00, nonce)`). Expired slots are reclaimed lazily on insert; full sets clock-evict. Boundary replays at `now == req_timestamp + clock_skew_seconds` are rejected.
- **Security & header hygiene**:
  - Duplicate `access_key_header`, `signature_header`, `timestamp_header`, `nonce_header`, or `content_sha256_header` headers are rejected.
  - Digest comparison is branchless constant-time (`canonical::constant_time_eq`).
  - Rejections return `401 Unauthorized` (`{"error":"unauthorized"}`) with `WWW-Authenticate: HMAC realm="aurora"` and `Cache-Control: no-store`.
  - On success, sets `x-consumer-id` from the matched credential or strips client-supplied `x-consumer-id` when `consumer_id` is `null`. When `hide_credentials` is `true`, strips `access_key_header`, `signature_header`, `timestamp_header`, and `nonce_header` before forwarding upstream.

## Configuration

| Field | Type | Default | Notes |
| --- | --- | --- | --- |
| `access_key_header` | `string` | required | RFC 9110 header name for caller access key ID |
| `signature_header` | `string` | required | RFC 9110 header name for signature; forbidden inside `signed_headers` |
| `signature_algorithm` | `"hmac-sha256"` \| `"hmac-sha512"` | required | Normalized to lowercase |
| `signature_encoding` | `"hex"` \| `"base64"` | required | Normalized to lowercase; hex decode is case-insensitive |
| `timestamp_header` | `string` | required | Unix epoch seconds header; must appear in `signed_headers` |
| `clock_skew_seconds` | `u64` | required | `1..=86400` |
| `signed_headers` | `string[]` | required | Non-empty, unique RFC 9110 names; normalized to lowercase |
| `max_payload_hash` | `u64` | required | `0..=134217728` (128 MiB); `0` uses `UNSIGNED-PAYLOAD` |
| `content_sha256_header` | `string` | required | Header carrying pre-computed 64-hex SHA-256 payload digest |
| `nonce_header` | `string` | required | Must appear in `signed_headers` when `enforce_nonce` is `true` |
| `enforce_nonce` | `bool` | required | Allocates per-worker `NonceCache` only when `true` |
| `hide_credentials` | `bool` | `false` | Strip auth headers upstream after verification |
| `credentials` | `object[]` | required | `1..=65535` entries (`access_key_id`, `secret_key` >= 16 bytes, optional `consumer_id`) |

## FFI Surface

`canonical::StreamingSha256Storage` (`#[repr(C, align(8))]`, 256 bytes) and `streaming_sha256_{init,update,finish}` back `AuroraSha256Ctx` in `crates/ffi` for zero-heap streaming body hashing in NGINX.

## Verification

```bash
cargo test -p aurora-plugin -- ingress::hmac_auth
```

- Benchmark report: [COMPARE.md](COMPARE.md)
