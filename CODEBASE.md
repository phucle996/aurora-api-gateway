# Codebase Ownership & Boundaries

Before modifying code, identify the owning workflow, authoritative state, durable boundary, and failure semantics.

## Control Plane (`control-plane/`)

Go module `github.com/phucle996/aurora-api-gateway/control-plane`. Every domain lives in a flat vertical slice under `internal/<branch>/` (`ssl`, `upstream`, `etp`, `listener`, `plugin`, `route`, `sync`, `configops`, `changeops`, `backup`, `audit`, `auth`, `obs`) with its own `route.go`, `handler.go`, `service.go`, `validate.go`, and CTE-first SQLite `repo.go`.

- **Authority**: SQLite WAL database (`AURORA_CP_DB_PATH`). No per-node inventory is persisted; dataplanes are stateless.
- **Spec Compilation**: `internal/sync/` compiles enabled objects into immutable **Spec v5** releases with monotonic generations, SHA-256 digests, and cached Brotli payloads.
- **GitOps (`internal/changeops/`)**: Users draft private spec commits, open Pull Requests with server-computed diffs, push updated commits, and admins apply PRs atomically while snapshotting `applied_diff_json`.
- **Observability Proxy (`internal/obs/`)**: Stores encrypted/write-only TLS/mTLS connection profiles and proxies read-only queries to Prometheus/VictoriaMetrics, Loki/ClickHouse/Elasticsearch, and Tempo/Jaeger.

## Dataplane Control Worker (`crates/control-worker/`)

Standalone Rust/Tokio process running in either `control-plane` mode (periodic HTTP(S)/JSON `GET /api/v1/sync/spec` with `ETag` + Brotli) or `local` mode (watching a local Spec v5 JSON file).

- Materializes NGINX upstreams, L7 servers, and L4 stream configs atomically per file.
- Validates syntax via `aurora-gateway -t` before triggering reload.
- Packs the compiled policy/plugin/ETP snapshot into POSIX shared memory (`/dev/shm/aurora_bundle.shm`) using an A/B seqlock protocol.

## Dataplane Core (`adapters/nginx/` & `crates/*`)

- **`adapters/nginx/`**: NGINX C module implementing ABI v9 hooks for `NGX_HTTP_ACCESS_PHASE`, response header/body filters, and `NGX_HTTP_LOG_PHASE`.
- **`crates/ffi/`**: `libaurora_ffi.a` static library exposing C ABI v9 entrypoints (`aurora_phase_ingress`, `aurora_phase_egress`, `aurora_phase_log`, `aurora_policy_sync`) and owning the per-worker `SCHED_IDLE` shadow thread.
- **`crates/engine/`**: Core routing, request/response action types, and phase execution loop.
- **`crates/plugin/`**: 32 validated plugins across `ingress`, `egress`, and `background` phases.
- **`crates/etp/`**: 28 External Transport Provider connectors with TLS/mTLS/STARTTLS and connection pooling.
- **`crates/observability/`**: Cacheline-aligned core-local metrics, lock-free SPSC telemetry rings, Prometheus `/metrics` server, and async Loki/OTLP wire encoders.

## Management Console (`ui/`)

React 19 + TypeScript + Vite SPA built into `control-plane/internal/console/dist/` and embedded into `aurora-controller` via Go `embed`. Rebuild `ui` (`make ui`) before compiling a distributable `aurora-controller` binary.

## Microservice Testbed (`backend/`)

Go microservice social network (**Pulse**: `web`, `auth`, `feed`, `search`, `notify`) backed by PostgreSQL 16 + Redis 7 + Next.js 15 UI (`backend/web/`), plus a traffic generator (`backend/cmd/simulator/`). Isolated in its own Go module (`aurora-backend`) with zero dependency on `control-plane/` or `crates/`.
