# JWT Authentication (`jwt_auth`)

Phase 1 ingress plugin (`NGX_HTTP_ACCESS_PHASE`) validating compact RFC 7519 JWTs locally using either a static key (`mode: "internal"`) or background-rotated keys pulled over an attached `aurora-etp` connection (`mode: "external"`).

## Algorithms & Key Sources

- **Algorithms**: `HS256`, `HS384`, `HS512`, `RS256`, `RS384`, `RS512` (>= 2048-bit), `ES256`, `ES384`, `EdDSA` (Ed25519).
- **Static (`mode: "internal"`)**: Pinned `algorithm` + `secret_key` or `public_key_pem`. Zero background tasks (`task_weight = 0`).
- **External (`mode: "external"`)**: Background key sync via `aurora-etp` into an `ArcSwap<JwksKeyTable>` (up to 32 active/standby key slots):

| `etp_id` kind | Default `path` | Payload format |
|---|---|---|
| `auth0`, `cognito`, `hydra`, `oidc` | `/.well-known/jwks.json` | RFC 7517 JWKS |
| `authelia` | `/jwks.json` | RFC 7517 JWKS |
| `entra_id` | `/common/discovery/v2.0/keys` | RFC 7517 JWKS |
| `keycloak` | `/realms/master/protocol/openid-connect/certs` | RFC 7517 JWKS |
| `okta` | `/oauth2/default/v1/keys` | RFC 7517 JWKS |
| `vault` | `/v1/identity/oidc/.well-known/keys` | JWKS, Transit, KV v2, KV v1 |
| `s3` | *(required object key)* | SigV4 GET (JWKS or `{alg, secret_key\|public_key_pem}`) |
| `aws_secrets_manager` | *(required SecretId)* | SigV4 `GetSecretValue` (JWKS or secret JSON) |

## Configuration

```json
{
  "id": "jwt-main",
  "kind": "jwt_auth",
  "config": {
    "mode": "external",
    "etp_id": "idp-keycloak",
    "path": "/realms/app/protocol/openid-connect/certs",
    "algorithm": "RS256",
    "refresh_interval_secs": 300,
    "request_timeout_secs": 10,
    "preserve_static_key": true,
    "task_weight": 20,
    "token_sources": [
      { "type": "header", "name": "authorization", "prefix": "Bearer " }
    ],
    "validate_exp": true,
    "clock_skew_secs": 60,
    "issuer": "https://idp.example.com/realms/app",
    "audience": "api-gateway",
    "claims_to_headers": { "sub": "x-user-id", "roles": "x-user-roles" },
    "assert_claims": { "roles": "member" },
    "cache_ttl_secs": 300,
    "hide_credentials": true
  }
}
```

## Runtime & Security Invariants

- **Hot path (Cache HIT)**: 4-way set-associative per-worker flat cache (`4,096` slots, 64B `CacheSetMeta` seqlock + 256B `WayPayload` inline claim storage, keyed SipHash-2-4-128 token fingerprint) — zero `Mutex`, zero `lock`-prefixed instructions, zero heap allocations. Positive entries carry the signing slot `key_tag` so standby keys survive rotation while retired keys invalidate immediately; negative entries carry `table_version_tag` and skip `NoActiveKeys` and `TokenNotBefore`.
- **Cold path (Cache MISS)**: Stack-decoded JOSE header and signature, constant-time `ring` verification, single-pass streaming JSON claim evaluation without `serde_json::Value` DOM allocation. Unrecognized `kid` or empty key table triggers a rate-limited (2s cooldown) background refresh in `external` mode.
- **Hardening**:
  - Rejects unsupported RFC 7515 `crit` header extensions, non-object JSON payloads, `now >= exp + skew`, `"nbf": null`, and missing `kid` in multi-key `external` tables.
  - Rejects `kty: "oct"` from remote JWKS unless `algorithm` is explicitly pinned to `HS256`/`HS384`/`HS512`; when `algorithm` is set in `external` mode it acts as a strict allowlist; validates JWK `use == "sig"` and `key_ops` contains `"verify"`.
  - Strips client-supplied headers configured in `claims_to_headers` when absent from the verified JWT on both cache hits and cold verifies.
  - Strips matched credentials from header, cookie, or query string when `hide_credentials: true`.
  - Emits `Cache-Control: no-store` on all `401` (`WWW-Authenticate: Bearer realm="aurora"` / `error="invalid_token"`) and `403` responses.

- Benchmark report: [COMPARE.md](COMPARE.md)
