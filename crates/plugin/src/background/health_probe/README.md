# Health & Readiness Probe (`health_probe`)

Out-of-band HTTP/1.1 health and readiness management server (`BackgroundPlane::Management`, `BackgroundScope::NodeSingleton`, `task_weight = 1`) serving container liveness and readiness probes on an isolated port without touching frontline traffic workers.

```text
Orchestrator (Kubelet / ALB / Envoy) --> Management Socket (`listen`, e.g. 0.0.0.0:9091)
  '-- HealthProbePlugin::execute (supervisor runtime)
        |-- ProbeInflightTracker (cap 32 global, 16/IP via RAII IpSlotGuard, non-blocking shed)
        |-- WorkerHeartbeats watchdog (64B-aligned slot/worker) --> HealthState (AtomicU8)
        '-- SWAR/fallback GET|HEAD (+ ?query) --> Contiguous L1D wire responses (200/503/404)
```

## 1. Configuration Contract (`HealthProbeConfig`)

Unknown fields are rejected (`#[serde(deny_unknown_fields)]`).

| Field | Type | Bounds / Rules |
| :--- | :--- | :--- |
| `listen` | `SocketAddr` | Valid `IP:PORT` strictly disjoint from traffic listeners |
| `liveness_path` | `String` | Starts with `/`, no whitespace or `?`, distinct from `readiness_path` |
| `readiness_path` | `String` | Starts with `/`, no whitespace or `?`, distinct from `liveness_path` |
| `check_interval_ms` | `u64` | `100..=60_000` |
| `timeout_ms` | `u64` | `100..=30_000` and `<= check_interval_ms` |

```json
{
  "id": "health_probe",
  "kind": "health_probe",
  "config": {
    "listen": "0.0.0.0:9091",
    "liveness_path": "/livez",
    "readiness_path": "/readyz",
    "check_interval_ms": 1000,
    "timeout_ms": 500
  }
}
```

## 2. Operational Behavior & Invariants

- **HTTP Semantics**: Accepts `GET` and `HEAD` (with optional query strings such as `/livez?verbose`). Drains request headers through `\r\n\r\n` within a bounded stack buffer and `timeout_ms`, writes a static zero-body response with `Cache-Control: no-store` and `Connection: close`, and calls `shutdown()` for a clean TCP `FIN` without `RST`.
- **Slowloris Isolation**: Reaps completed tasks non-blockingly (`try_join_next`) on accept, sheds immediately when global in-flight hits `32` before reserving a per-IP slot (`16`/IP), and releases per-IP slots via RAII `Drop` on completion, timeout, abort, or panic.
- **Worker Watchdog**: Each traffic worker writes to its own `#[repr(C, align(64))]` slot in `WorkerHeartbeats` to avoid cache-line false sharing. Stalled workers beyond `max(check_interval_ms * 2, 1000) ms` flip `liveness` to `503`.
- **Graceful Drain**: Shutdown sets `is_draining = true` immediately so `readiness_path` returns `503` while the listener stays open for `min(check_interval_ms, 500) ms`.

## 3. Verification

```bash
cargo test -p aurora-plugin --lib health_probe
```

- Benchmark report: [COMPARE.md](COMPARE.md)
