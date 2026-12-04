# Aurora Social Network Microservices (`backend/`)

Microservice-style social network backend built specifically to validate **Aurora API Gateway** under realistic production traffic: JWT edge auth, WAF, rate limiting, HTTP caching, zstd/gzip compression, weighted load balancing, SSE streaming, and multi-hop distributed tracing (OTLP/Tempo).

## Architecture

| Service | Default Port | Storage & Cache | Key Workflows | Inter-Service Calls |
|---|---|---|---|---|
| `social-web` | `:9100` | Next.js 15 (`backend/web/`) embedded static export | Pulse Social Network UI (Framer Motion, Prefetch Infinite Scroll, Explore, Live Notifications, Bookmarks, Profiles) | Calls `/api/social/*` via Aurora Gateway |
| `social-auth` | `:9101` | PostgreSQL 16 (`auth` schema) + Redis 7 profile/graph cache | Register, Login (bcrypt + HS256 JWT), Profile CTE, Follow toggle | `POST social-notify/internal/events` on follow |
| `social-feed` | `:9102`, `:9103` (replicas) | PostgreSQL 16 (`feed` schema) + Redis 7 Precomputed Ranked ZSET + Card Cache | Pre-ranked timeline, `GET /api/social/feed/prefetch`, Post detail, Create/Delete, Like, Comment | `GET social-auth/internal/following/{user}`, `POST/DELETE social-search/internal/index`, `POST social-notify/internal/events` |
| `social-search` | `:9104` | PostgreSQL 16 (`search` schema, `tsvector` + GIN) + Redis 7 query/trending cache | Ranked full-text search, Trending tags, Fault injection (`q=boom` -> `503`) | Receives index mutations from `social-feed` |
| `social-notify` | `:9105` | PostgreSQL 16 (`notify` schema) + Redis 7 Pub/Sub | Inbox CTE, Mark read, Distributed SSE stream (`/notifications/stream`) | Receives events from `social-feed` & `social-auth` |

## Distributed Tracing

Every microservice reads Aurora Gateway's `X-Request-Id` (32-hex `traceId`) and `X-Parent-Span-Id` (16-hex `parentSpanId`, falling back to `X-Request-Id[16:32]` which matches `aurora-edge`'s root span ID). Outbound inter-service RPCs inject child span headers so Grafana Tempo renders a complete multi-process waterfall (`aurora-edge` -> `social-feed` -> `social-search` + `social-notify`).

## Run Locally

Start all 5 microservice nodes in one command:

```bash
cd backend
go run . --data-dir ./data --tempo-url http://127.0.0.1:4318
```

Or run each microservice as an isolated OS process:

```bash
go run . --service web    --port 9100 --instance web-1    --data-dir ./data
go run . --service notify --port 9105 --instance notify-1 --data-dir ./data
go run . --service search --port 9104 --instance search-1 --data-dir ./data
go run . --service auth   --port 9101 --instance auth-1   --data-dir ./data
go run . --service feed   --port 9102 --instance feed-1   --data-dir ./data
go run . --service feed   --port 9103 --instance feed-2   --data-dir ./data
```

## Run Traffic Simulator

```bash
cd backend
go run ./cmd/simulator --gateway http://127.0.0.1:8081 --rps 20 --duration 30s
```

Seed accounts (`alice`, `bob`, `carol`, ... 20 users) share password `SocialPass2026!`. Default HS256 JWT secret is `aurora-social-prod-jwt-secret-2026` (override via `--jwt-secret` / `SOCIAL_JWT_SECRET`).
