# Operations & Configuration Runbook: `request_mirror`

Operational manual for configuring, tuning, and troubleshooting [`RequestMirrorPlugin`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_mirror/plugin.rs) and the Phase 5 shadow dispatcher ([`pipeline::mirror`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-gateway/src/pipeline/mirror.rs)).

---

## 1. Configuration Parameter Reference (100% Explicit)

Validated strictly at config load / sync compilation by [`validate_request_mirror_config`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_mirror/validation.rs#L27-L59) and [`RequestMirrorPlugin::from_config`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_mirror/plugin.rs#L97-L121). All 3 fields are **required** with no implicit defaults:

| Field | Type | Constraints / Validation Rules | Example |
| :--- | :---: | :--- | :--- |
| `mirror_upstream` | `String` | Trimmed non-empty string matching an existing upstream `id` in `upstreams.json` (`dense_id < 0xFFFF`). | `"orders-staging"` |
| `sample_percent` | `f64` | Finite float in `0.0..=100.0` (NaN rejected). `<= 0.0` disables mirroring cleanly (`threshold = 0`); `>= 100.0` mirrors `100%`. | `10.0` |
| `ignore_methods` | `Vec<String>` | Each entry trimmed non-empty ASCII token (`alphanumeric` or `'-'`), case-insensitive. Use `[]` if mirroring all methods. | `["POST", "DELETE"]` |

---

## 2. Engine Runtime Constants & Operational Bounds

The following hard bounds protect frontline workers when the shadow destination slows down or blackholes connections:

| Constant | Value | Owner | Operational Effect |
| :--- | :---: | :--- | :--- |
| Core-local shadow queue | `1,024` tasks/core | [`worker.rs`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-gateway/src/lifecycle/worker.rs) | `try_dispatch_shadow` uses non-blocking `try_send`; excess mirror tasks drop immediately instead of stalling `aurora-worker-{i}`. |
| Shadow task JoinSet cap | `1,024` active/core | `worker.rs` | Bounds max concurrent in-flight mirror requests on `aurora-shadow-{i}`. |
| `MIRROR_TIMEOUT` | `1,000 ms` | `pipeline/mirror.rs` | Upper bound for pooled `acquire()`, request write, chunk write, and response drain on H1/H2/H3/gRPC mirrors. |
| `MIRROR_STREAM_QUEUE_CAP` | `65` messages | `pipeline/mirror.rs` | `64` payload chunks + `1` terminal `End`/`Trailers` slot per streaming H1/H2/gRPC tee channel. |
| `MIRROR_STREAM_IDLE_TIMEOUT` | `30 s` | `pipeline/mirror.rs` | Aborts a streaming tee mirror if no new body chunk arrives from primary within 30s. |

---

## 3. Scenario-Based Configuration Recipes

### 3.1 Production Dark Launch / Shadow Validation (`10%` Read-Only Traffic)
Safely validates a new v2 microservice using real production `GET`/`HEAD` traffic while avoiding duplicate database mutations:

```json
{
  "id": "request_mirror",
  "config": {
    "mirror_upstream": "catalog-v2-shadow",
    "sample_percent": 10.0,
    "ignore_methods": ["POST", "PUT", "PATCH", "DELETE"]
  }
}
```

### 3.2 Full Canary Parity Replay (`100%` GET + POST)
Replays `100%` of requests (`GET` and idempotent `POST` queries) with fast-path `threshold_u64 = u64::MAX` (skips entropy comparison):

```json
{
  "id": "request_mirror",
  "config": {
    "mirror_upstream": "search-shadow",
    "sample_percent": 100.0,
    "ignore_methods": []
  }
}
```

### 3.3 Instant Kill-Switch (`0%` Shadow Pause Without Detaching Routes)
Keep routes intact in `routes.json` and hot-reload `sample_percent` to `0.0`; `on_upstream_request` returns in ~3 instructions without reading method or `request_id`:

```json
{
  "id": "request_mirror",
  "config": {
    "mirror_upstream": "catalog-v2-shadow",
    "sample_percent": 0.0,
    "ignore_methods": []
  }
}
```

---

## 4. Incident Triage Playbook

| Symptom | Likely Cause | Diagnostic / Resolution |
| :--- | :--- | :--- |
| Config reload fails with `targets mirror_upstream '...', which does not exist in upstreams` | `mirror_upstream` missing from `upstreams.json` or typo in ID. | Ensure mirror target ID is declared under `upstreams[]` before referencing it in `plugins.json`. |
| Primary traffic healthy, but `mirror_delivery_pct` < configured `sample_percent` under spike | `aurora-shadow-{i}` `mpsc(1024)` / `shadow_tasks` saturated because mirror upstream exceeds `1000 ms` timeout or `mirror_upstream` pool (`max_idle_per_key`) is smaller than mirror RPS. | Check mirror backend latency/pool size; raise mirror pool `max_idle_per_key` / reduce `timeouts.connect_ms` on mirror upstream so failed shadow attempts abort before draining queue capacity. |
| Large POST payloads (`> 64 chunks`) partially delivered on H1/H2 streams | Primary worker streams faster than shadow upstream drains `TeeRx mpsc(65)`, triggering intentional non-blocking chunk drop (`try_send`) so primary latency stays unaffected. | Expected backpressure invariant when mirror lags primary streaming; increase mirror backend throughput or filter heavy write methods via `ignore_methods`. |
| RSS rises under `100%` blackhole mirroring | In-flight cloned `HeaderStore` / `Bytes` held for up to `1000 ms` (`MIRROR_TIMEOUT`) inside up to `4 * 1024` bounded shadow tasks before expiring and freeing cleanly. | Lower `mirror_upstream` `timeouts.connect_ms` (e.g. `250-500 ms`) or reduce `sample_percent` while shadow backend is offline. |
| Mirror never fires despite `100%` sample | Route `mirror_id == primary_id` (self-mirroring suppressed at Phase 5), or request `method` listed in `ignore_methods`, or route is `kind: "l4"`. | Verify `mirror_upstream != route.upstream` and method is not in `ignore_methods`. |
