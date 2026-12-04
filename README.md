# Aurora API Gateway

High-performance API Gateway combining an **NGINX 1.30.4** event-driven data plane, an in-process **Rust FFI** plugin & telemetry engine, a single-binary **Go Control Plane**, and a **React 19** management console.

---

## Architecture

```text
  Management Console (React 19 / Vite)
                 |  REST + Session/Bearer Auth + RBAC
                 v
  Aurora Controller (Go 1.26 / Gin / SQLite WAL)
    |-- Gateway Mesh: SSL, Upstream, ETP, Listener (L4/L7), Plugin, Route
    |-- GitOps: Private Commits, Pull Requests, Unified/Split Diff, Releases/Rollback
    |-- Observability Proxy: Prometheus/VM (TLS/mTLS), Loki/ClickHouse/ES, Tempo/Jaeger
    '--> Spec v5 Compiler (monotonic generation + SHA-256 + Brotli + ETag/304)
                 |
                 |  GET /api/v1/sync/spec  |  POST /api/v1/sync/spec/report
                 v
  Aurora Control Worker (Rust / Tokio — control-plane or standalone local mode)
    |-- Materializes NGINX upstreams, L7 servers, L4 streams
    |-- Validates syntax (aurora-gateway -t) & reloads master
    '--> Publishes binary bundle to POSIX SHM (/dev/shm/aurora_bundle.shm)
                 |  50 ms lock-free A/B seqlock poll
                 v
  Aurora Gateway (Static NGINX 1.30.4 + C Adapter ABI v9 + libaurora_ffi.a)
    |-- Ingress (ACCESS_PHASE): WAF, JWT/HMAC/API-Key/Basic, Rate Limit, Cache Lookup, Routing
    |-- Egress  (HEADER/BODY):  Security Headers, Cache Store, zstd/gzip/brotli Compression
    |-- Log     (LOG_PHASE):    Lock-free SPSC ring handoff (< 40 ns)
    '--> Shadow Worker (SCHED_IDLE): Prometheus /metrics + async ETP Loki/OTLP/Tempo batchers
```

---

## Key Capabilities

- **Zero-Alloc Rust Dataplane (`crates/ffi`, `crates/engine`, `crates/plugin`)**: 32 validated plugins across `ingress`, `egress`, and `background` phases running inline inside NGINX workers via C ABI v9 (`adapters/nginx`) with zero out-of-process IPC on the request path.
- **External Transport Providers (`crates/etp`)**: 28 typed transport kinds (`plain`, `tls`, `mtls`, `start_tls`) with pooled connections used by background telemetry exporters and external auth/rate-limit plugins.
- **L7 & L4 Gateway Mesh**: HTTP/1.1, HTTP/2, HTTP/3 (QUIC), WebSocket/SSE proxying, TLS/mTLS SNI listeners, and TCP/UDP L4 streams with `proxy_protocol` and CIDR ACLs.
- **Built-in Observability**:
  - Dataplane exports pull-based Prometheus `/metrics` plus async ETP batched logs (Loki / OTLP) and distributed traces (Tempo / OTLP) from a `SCHED_IDLE` shadow thread.
  - Control Plane embeds live Grafana-style **Metrics**, **Logs**, **Tracing**, and **Connections** views supporting TLS/mTLS with write-only client key storage.
- **GitOps Change Requests & RBAC**: Scoped permissions (`spec:read`, `spec:write`, `pr:review`, `pr:apply`, `obs:*`, `rbac:*`), private draft commits, Pull Requests with live Unified/Split spec diffs, push-new-commit updates, and immutable post-merge diff snapshots.
- **Production Testbed (`backend/`)**: Full microservice social network (**Pulse** — Next.js 15 + Framer Motion UI, 5 Go microservices, PostgreSQL 16 + GIN FTS, Redis 7 precomputed ranked feeds + Pub/Sub, traffic simulator) wired end-to-end with distributed tracing.

---

## Performance Summary

Measured on an isolated dual-KVM testbed (`4 vCPU` SUT vs `4 vCPU` load/origin/Loki/Tempo, 2,988 B JSON payload) using **open-loop fixed-rate headroom load (`oha --latency-correction`)** plus closed-loop ceilings (`wrk`). Full methodology, percentiles, CPU/RSS metrics, and variance notes are in **[COMPARE.md](COMPARE.md)**; reproduce via `python3 scripts/bench_compare.py`.

| Production Operating Point (4 workers, identical pipeline) | Aurora API Gateway | Envoy 1.40.2 | Apache APISIX 3.21.0 |
| --- | ---: | ---: | ---: |
| **Steady `6,000 RPS` — Full Prod P3** *(CPU Util / Headroom)* | **17.4%** *(82.6% free)* | 56.5% *(43.5% free)* | 46.6% *(53.4% free)* |
| **Steady `6,000 RPS` — Full Prod P3** *(Latency p50 / p99)* | **0.47 / 2.76 ms** | 1.68 / 17.03 ms | 0.98 / 13.56 ms |
| **Peak `9,000 RPS` — Full Prod P3** *(CPU / p99, uncached JWT)* | **24.8% CPU / 3.16 ms** | 86.2% CPU / 124.33 ms | 73.1% CPU / 11.01 ms |
| **Closed-Loop Ceiling — Full Prod P3** *(Max RPS)* | **25,323–26,313 RPS** | 10,419–11,193 RPS | 11,525 RPS |
| **Mixed Prod + 20% Attack Storm (`401`/`403`) on P3** | **28,974 RPS** | 12,082 RPS | 12,198 RPS |

---

## Quick Start

### Option 1: Docker Compose

```bash
docker compose up -d --build
curl -fsS http://127.0.0.1:8080/readyz
```

- **Control Plane & Web Console**: `http://127.0.0.1:8080` (initial login `admin` / `admin` prompts for password rotation unless `AURORA_ADMIN_PASSWORD` is set).
- **Gateway Data Plane**: ports `80`, `443` (TCP/UDP), `8081`, health probe `19081`, metrics `19090`.

### Option 2: Bare-Metal / Systemd Build

**Prerequisites**: Rust `1.98.1` ([`rust-toolchain.toml`](rust-toolchain.toml)), Go `1.26+` ([`control-plane/go.mod`](control-plane/go.mod)), Node.js `24+` ([`ui/package.json`](ui/package.json)), GCC/Clang, GNU Make.

```bash
# Build UI, Go Controller, Rust Control Worker, and static aurora-gateway binary
make ui
make build

# Install systemd units and binaries to /usr/local/bin
sudo make install
```

Run tests:

```bash
cargo test --workspace
(cd control-plane && go test -race ./...)
(cd backend && go test -race ./...)
```

---

## Repository Structure

```text
aurora-api-gateway/
├── adapters/nginx/         # NGINX C adapter module (ABI v9)
├── crates/
│   ├── control-worker/     # Spec v5 sync, NGINX materializer, SHM bundle publisher
│   ├── engine/             # Core gateway execution engine & action types
│   ├── etp/                # 28 External Transport Providers & connection pools
│   ├── ffi/                # C ABI v9 bridge, SHM seqlock sync, shadow worker lifecycle
│   ├── observability/      # Lock-free telemetry rings, Prometheus/Loki/OTLP wire encoders
│   └── plugin/             # 32 validated ingress, egress, and background plugins
├── control-plane/          # Go + Gin + SQLite WAL authority, RBAC, GitOps, Obs proxy
├── ui/                     # React 19 + TypeScript + Vite management console
├── backend/                # Pulse microservice social network testbed (Go + Postgres + Redis + Next.js)
├── deploy/
│   ├── docker/             # Production Dockerfiles and container entrypoints
│   ├── examples/           # Sample Spec v5 declarative configs
│   └── systemd/            # Bare-metal systemd units & network tuning script
├── scripts/                # Static/dynamic NGINX build scripts, patches, bench_compare.py
├── COMPARE.md              # Multi-gateway empirical benchmark comparison
├── CODEBASE.md             # Module ownership and architectural boundaries
├── docker-compose.yml      # Local two-service Controller + Gateway Compose stack
└── Makefile                # Build and bare-metal systemd install targets
```

---

## Documentation

| Document | Scope |
| --- | --- |
| [COMPARE.md](COMPARE.md) | Dual-KVM benchmark comparison (Aurora vs Envoy vs APISIX vs NGINX) |
| [CODEBASE.md](CODEBASE.md) | Module ownership, layering, and verification boundaries |
| [control-plane/README.md](control-plane/README.md) | Control Plane REST API, Spec v5 sync, env vars, RBAC, GitOps, and backups |
| [adapters/nginx/README.md](adapters/nginx/README.md) | NGINX C module build, ABI v9 invariants, architecture, and operational runbook |
| [crates/ffi/README.md](crates/ffi/README.md) | Rust FFI bridge, SHM seqlock sync, and memory ownership contracts |
| [crates/observability/README.md](crates/observability/README.md) | Lock-free metrics, log, and trace pipeline internals |
| [backend/README.md](backend/README.md) | Pulse social network microservice testbed & simulator |
| [deploy/systemd/RELEASE_README.md](deploy/systemd/RELEASE_README.md) | Production systemd installation and upgrade guide |

---

## License

Licensed under the [Apache License 2.0](LICENSE).
