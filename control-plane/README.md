# Aurora Control Plane

Go + Gin + SQLite (WAL) configuration authority for Aurora API Gateway. Compiles six object domains into immutable **Spec v5** releases served over HTTP(S) with Brotli compression and ETag/`304 Not Modified` caching.

Dataplanes are strictly stateless: `aurora-control-worker` polls `/api/v1/sync/spec` using a `sync`-scoped token and reports apply outcomes to `/api/v1/sync/spec/report`. The Control Plane stores no per-node inventory or node-local state.

## Architecture

Each domain is an isolated vertical slice under `internal/<branch>/` with a dedicated `route.go` route table, `handler.go` handlers, `service.go` workflow logic, `validate.go` fail-fast validation, and CTE-first SQLite queries in `repo.go`.

```text
Admin / RBAC API (middleware.Set + Audit)    Dataplane Sync API (RequireSync)
  |-- ssl / upstream / etp                     |-- GET  /api/v1/sync/spec (Brotli + ETag/304)
  |-- listener / plugin / route                '-> POST /api/v1/sync/spec/report
  |-- changeops (private commits / PRs / diff)
  |-- obs (metrics / logs / traces proxy)            ^
  |-- auth (users / roles / sessions / tokens)       |
  |-- config (export / apply)                        |
  |-- backup (VACUUM / ATTACH restore)               |
  |-- sync (releases / rollback / validate)          |
  '-> audit (logs)                                   |
          |                                          |
          '--> SQLite WAL --> SyncScheduler (Spec v5 + monotonic generation)
```

## Build & Run

```bash
make controller
./build/bin/aurora-controller
```

### Environment Variables

| Variable | Default | Purpose |
| --- | --- | --- |
| `AURORA_CP_ADDR` | `:8080` | HTTP/HTTPS listen address |
| `AURORA_CP_DB_PATH` | `./data/control-plane.db` | SQLite database path (WAL enabled automatically) |
| `AURORA_CP_SYNC_DEBOUNCE_MS` | `50` | Reconcile debounce window in ms (`0..10000`) |
| `GIN_MODE` | `release` | Gin runtime mode |
| `AURORA_ADMIN_TOKEN_FILE` | *(empty)* | File containing static `admin` Bearer token |
| `AURORA_SYNC_TOKEN_FILE` | *(empty)* | File containing static `sync`-only Bearer token for dataplanes |
| `AURORA_ADMIN_USER` | `admin` | Default seeded admin username (seeded only when `auth_users` is empty) |
| `AURORA_ADMIN_PASSWORD` | `admin` (forces change) | Initial admin password (`>= 12` chars); if omitted, seeds `admin`/`admin` with forced first-login password change |
| `AURORA_CP_SESSION_TTL_HOURS` | `24` | Login session TTL (`1..720`) |
| `AURORA_CP_COOKIE_SECURE` | `true` when TLS enabled | `Secure` flag on `aurora_session` cookie |
| `AURORA_CP_TLS_CERT_FILE` | *(empty)* | Server TLS certificate PEM (must pair with key) |
| `AURORA_CP_TLS_KEY_FILE` | *(empty)* | Server TLS private key PEM (TLS 1.2 minimum) |
| `AURORA_CP_TLS_CLIENT_CA_FILE` | *(empty)* | Client CA bundle PEM; enables mandatory mTLS |

## Authentication & Concurrency

- **Scopes**: `admin` (full control plane access) and `sync` (`/api/v1/sync/spec` and `/api/v1/sync/spec/report` only).
- **Credentials**: `Authorization: Bearer <token>` or `aurora_session` HttpOnly cookie (cookie mutations enforce `Origin`/`Sec-Fetch-Site` CSRF checks). Query-string tokens are rejected.
- **Optimistic Locking**: `GET`, `POST`, `PUT`, and `PATCH .../enabled` on the six core objects return `ETag: "<version>"`. Sending `If-Match: "<version>"` on `PUT` or `PATCH .../enabled` returns `412 Precondition Failed` on version drift.
- **Pagination & Filters**: All six list endpoints and `/api/v1/audit/logs` accept `?limit=1..500&offset=0..N`. Object lists also accept `?enabled=true|false`, plus `?kind=` (`etps`, `plugins`), `?protocol=` (`listeners`), `?phase=` (`plugins`), and `?host=` (`routes`).

## HTTP API Reference

### Health (Public)
- `GET /healthz` — liveness probe
- `GET /readyz` — SQLite readiness probe

### Auth & RBAC
- `POST /api/v1/auth/login` — authenticate with username/password (rate-limited: 5 req/min/IP); default first-boot account `admin`/`admin` requires immediate password change
- `GET /api/v1/auth/me` — current principal (includes `must_change_password` and granted RBAC permissions)
- `POST /api/v1/auth/logout` — revoke active session
- `POST /api/v1/auth/password` — change password (clears `must_change_password` and revokes other sessions)
- `GET/POST/DELETE /api/v1/auth/tokens` — manage revocable `admin`/`sync` API tokens
- `GET/POST/PUT/DELETE /api/v1/auth/users` & `GET/POST/PUT/DELETE /api/v1/auth/roles` *(rbac)* — manage users, custom roles, and fine-grained permissions (`spec:*`, `pr:*`, `obs:*`, `rbac:*`, `backup:*`, `audit:read`)

### GitOps Change Requests (`changeops`)
- `GET/POST/DELETE /api/v1/changes/commits` *(spec:write)* — private draft spec commits visible only to their author
- `GET/POST /api/v1/changes/prs` — open a Pull Request from a private commit (`merge` or `replace` mode)
- `GET /api/v1/changes/prs/:id` — inspect PR details, live computed diff (or immutable `applied_diff_json` post-merge), and reviews
- `POST /api/v1/changes/prs/:id/commit` — push an updated spec commit directly onto an open PR
- `POST /api/v1/changes/prs/:id/review` *(pr:review)* — approve or request changes
- `POST /api/v1/changes/prs/:id/apply` *(pr:apply)* — atomically apply PR spec, snapshot pre-apply diff, and reconcile Spec v5
- `POST /api/v1/changes/prs/:id/close` — close PR without applying

### Observability Proxy (`obs`)
- `GET/POST/PUT/DELETE /api/v1/obs/connections` & `POST /api/v1/obs/connections/:id/test` *(obs:connections)* — manage Prometheus/VictoriaMetrics, Loki/ClickHouse/Elasticsearch, and Tempo/Jaeger connections with TLS/mTLS (write-only client keys)
- `GET /api/v1/obs/metrics/query` & `/query_range` *(obs:metrics:read)* — PromQL proxy
- `GET /api/v1/obs/logs/query` *(obs:logs:read)* — LogQL / ClickHouse / ES log proxy
- `GET /api/v1/obs/traces/search` & `/api/v1/obs/traces/:traceId` *(obs:traces:read)* — Tempo / Jaeger trace proxy

### Core Objects *(admin)*
Each object supports `GET /`, `POST /`, `GET /:id`, `PUT /:id`, `PATCH /:id/enabled`, `DELETE /:id`:
- `/api/v1/ssls` — TLS certificates, SNIs, client-CA mTLS (private keys never returned in API responses)
- `/api/v1/upstreams` — backend server pools, balancing algorithm, keepalive, origin TLS/mTLS
- `/api/v1/etps` + `GET /api/v1/etps/catalog` — 28 External Transport Provider kinds (`plain`/`tls`/`mtls`/`start_tls`)
- `/api/v1/listeners` — L7 (`http`/`https`, HTTP/2, HTTP/3) and L4 (`tcp`/`udp`, ACLs, upstream or direct endpoint)
- `/api/v1/plugins` + `GET /api/v1/plugins/catalog` — 32 validated plugins across `ingress`, `egress`, and `background` phases
- `/api/v1/routes` — L7 routing rules binding listeners, upstreams, and ordered ingress/egress plugin chains

### Sync & Releases
- `GET /api/v1/sync/spec` *(sync)* — active Spec v5 (`?current_hash=<sha256>` returns `304`; honors `Accept-Encoding: br`)
- `POST /api/v1/sync/spec/report` *(sync)* — persist dataplane apply report
- `GET /api/v1/sync/status` *(admin)* — active release digest/generation and recent reports
- `POST /api/v1/sync/validate` *(admin)* — dry-run Spec v5 compile check
- `POST /api/v1/sync/reconcile` *(admin)* — force immediate compile/publish
- `GET /api/v1/sync/releases` *(admin)* — list release history
- `GET /api/v1/sync/releases/:generation` *(admin)* — inspect release metadata and Spec v5 document
- `POST /api/v1/sync/releases/:generation/rollback` *(admin)* — restore object state from a prior release and publish a new monotonic generation

### Operations *(admin)*
- `GET /api/v1/config/export` — consistent JSON export of all 6 object collections (`?include_secrets=true` includes private keys; default redacts them)
- `POST /api/v1/config/apply` — atomic single-transaction bulk apply (`mode: "merge" | "replace"`) with full schema, cross-reference, and port-conflict verification plus immediate reconcile
- `GET /api/v1/backup/download` — consistent SQLite snapshot created via `VACUUM INTO`
- `POST /api/v1/backup/restore` — verified SQLite restore (`<= 64 MiB`, `PRAGMA integrity_check`, `ATTACH DATABASE` copy inside one transaction without replacing live WAL file descriptors, preserves auth/audit/monotonic generations, reconciles immediately)
- `GET /api/v1/audit/logs` — query recent admin mutations (`?resource=&actor=&limit=&offset=`, retains latest 2000 rows)

## Quickstart (`curl`)

```bash
export CP="http://127.0.0.1:8080"

# 1. Sign in as seeded admin (or set AURORA_ADMIN_PASSWORD on first boot)
TOKEN=$(curl -sS -X POST "$CP/api/v1/auth/login" \
  -H "Content-Type: application/json" \
  -d '{"username":"admin","password":"admin"}' | jq -r .token)

# Rotate initial seeded password (required before calling other admin endpoints)
curl -sS -X POST "$CP/api/v1/auth/password" \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"current_password":"admin","new_password":"ChangeMe-StrongPass123!"}'

# 2. Mint a scoped sync token for aurora-control-worker
SYNC_TOKEN=$(curl -sS -X POST "$CP/api/v1/auth/tokens" \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"name":"edge-gw","scope":"sync"}' | jq -r .token)

# 3. Declaratively apply an upstream, HTTP listener, and route atomically
curl -sS -X POST "$CP/api/v1/config/apply" \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{
    "mode": "replace",
    "upstreams": [{"id":"backend","servers":[{"addr":"127.0.0.1:9000"}]}],
    "listeners": [{"id":"http_8081","bind":"0.0.0.0","port":8081,"protocol":"http"}],
    "routes": [{"id":"api_root","host":"*","path":"/","listener_ids":["http_8081"],"upstream_id":"backend"}]
  }' | jq

# 4. Pull Spec v5 as the dataplane worker
curl -sS "$CP/api/v1/sync/spec" -H "Authorization: Bearer $SYNC_TOKEN" | jq '{version,generation,routes:(.routes|length)}'
```
