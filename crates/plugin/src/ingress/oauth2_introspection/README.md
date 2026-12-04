# OAuth 2.0 Token Introspection (`oauth2_introspection`)

Ingress authentication plugin validating opaque or JWT bearer tokens against an attached `aurora-etp` identity provider using a lock-free per-worker flat cache on hits and non-blocking NGINX `ACCESS_PHASE` suspension (`AURORA_INGRESS_PENDING` + `eventfd` on `aurora-shadow-{worker_id}`) on cache misses.

## Supported Providers (`aurora-etp`)

| `etp_id` kind | Default endpoint | Wire protocol |
|---|---|---|
| `keycloak` | `/realms/master/protocol/openid-connect/token/introspect` | RFC 7662 POST |
| `hydra` | `/admin/oauth2/introspect` | RFC 7662 POST |
| `authelia` | `/api/oidc/introspection` | RFC 7662 POST |
| `okta` | `/oauth2/default/v1/introspect` | RFC 7662 POST |
| `oidc` | `/oauth2/introspect` | RFC 7662 POST |
| `auth0` | `/userinfo` | OIDC UserInfo GET (or RFC 7662 POST when `path` + creds set) |
| `entra_id` | `/oidc/userinfo` | OIDC UserInfo GET (or RFC 7662 POST when `path` + creds set) |
| `cognito` | `/oauth2/userInfo` | OIDC UserInfo GET (or RFC 7662 POST when `path` + creds set) |
| `vault` | `/v1/auth/token/lookup` | Vault lookup POST/GET (`lookup-self`) or `oidc/introspect` POST |

## Configuration

```json
{
  "id": "oauth2-main",
  "kind": "oauth2_introspection",
  "config": {
    "etp_id": "idp-keycloak",
    "path": "/realms/app/protocol/openid-connect/token/introspect",
    "auth_method": "client_secret_basic",
    "token_headers": ["authorization"],
    "token_cookies": [],
    "token_query_params": [],
    "token_type_hint": "access_token",
    "cache_ttl_seconds": 60,
    "negative_cache_ttl_seconds": 5,
    "request_timeout_ms": 2000,
    "required_scopes": ["read"],
    "claims_to_headers": [
      { "claim": "sub", "header": "x-user-id" }
    ],
    "hide_credentials": true,
    "fallback_behavior": "reject"
  }
}
```

## Runtime Guarantees

- **Hot path (Cache HIT)**: 4-way set-associative per-worker flat cache (`4,096` slots, 64-byte seqlock metadata + 256-byte inline claim payload, keyed SipHash-2-4-128 token fingerprint) — zero `Mutex`, zero `lock`-prefixed instructions, zero heap allocations.
- **Cold path (Cache MISS)**: suspends only the requesting NGINX request via `NGX_AGAIN` while `aurora-shadow-{worker_id}` performs single-flight coalesced HTTP/1.1 keep-alive (plain/TLS/mTLS) introspection and wakes NGINX over `eventfd`.
- **Stale-while-revalidate**: refreshes tokens entering the last 10% of TTL asynchronously on `aurora-shadow-{worker_id}`.
- **Security**: strips client-supplied target headers in `claims_to_headers` when absent from IdP responses or on `fallback_behavior: "allow"`, strips matched credentials from headers/cookies/query when `hide_credentials: true`, requires `Bearer <token>` on `Authorization`, and sets `Cache-Control: no-store` on all `401`/`403`/`502` rejections.

- [COMPARE.md](COMPARE.md) — Dual-KVM Linux-native benchmark & capability comparison against Apache APISIX `3.21.0` (and audit of Vanilla NGINX, Envoy, Kong, and HAProxy) backed by real Keycloak `26.0.7`.
