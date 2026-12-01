# Request Mirroring Plugin (`request_mirror`)

**`request_mirror`** provides fire-and-forget traffic shadowing during the `ingress` phase without adding network I/O latency to primary client responses.

```text
  Inbound Request (aurora-worker-{i})
    │
    ▼  Phase 4 (`RequestMirrorPlugin::on_upstream_request`)
  [1] ignore_methods (u16 bitmask) ──► skip ───────────────────┐
  [2] request_id SplitMix64 entropy < threshold_u64 ──► miss ─┤
    │ match                                                   │
    ▼                                                         ▼
  Set upper u16 of targets: u32 = [mirror_id | primary_id]    Action::Continue
    │
    ▼  Phase 5 (`downstream.rs` -> `pipeline::mirror`)
    ├──► Primary Upstream (low 16 bits, untouched hot-path pipe)
    └──► Non-blocking `try_dispatch_shadow` (`mpsc(1024)`) ──► `aurora-shadow-{i}` (`SCHED_IDLE`)
                                                                    └──► Pooled HTTP/1.1, H2, H3, or gRPC Mirror Delivery
                                                                         (1000 ms op timeout; responses discarded)
```

---

## 1. What This Plugin Does

- **Non-Blocking Shadow Offload**: Copies matching L7 requests asynchronously to a secondary upstream (`mirror_upstream`) while `aurora-worker-{i}` serves the primary response independently.
- **Deterministic Stateless Sampling**: Uses the low 64 bits of the ingress `request_id` (`aurora_engine::request_id::entropy`) directly against a pre-computed `u64` threshold for uniform fractional sampling (`0.0..=100.0%`).
- **Pre-Compiled Method Filtering**: Evaluates HTTP method exclusions (`ignore_methods`) before payload cloning or task allocation using a single `u16` register bitmask (with ASCII fallback for custom methods).
- **Verbatim Header & Body Forwarding**: Preserves the client `Host`, query string, custom headers, and HTTP body chunks without injecting custom mirror marker headers into upstream payloads.

---

## 2. Where It Sits in Aurora Edge

| Property | Specification |
| :--- | :--- |
| **Phase & Hook** | `ingress` (`on_upstream_request(&self, req, targets: &mut u32)`) |
| **Background Weight** | `pbww() == 0` (uses per-request [`try_dispatch_shadow`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/hook.rs#L60) on `aurora-shadow-{i}`) |
| **Capability** | `PluginCapability::header_only(AccessLevel::Read)` — read-only headers; never mutates request headers or short-circuits |
| **Protocol Coverage** | `SupportedProtocols::ALL_L7` (HTTP/1.1, HTTP/2, HTTP/3, gRPC-TCP, gRPC-UDP; `GrpcUpstream::Rdma` is currently a no-op) |
| **Composition with Canary** | Writes only bits `31..16` via `target_set_mirror()`, preserving primary/canary bits `15..0` |

---

## 3. Requirements & Prerequisites

1. **Pre-Declared Upstream Pool**: The `mirror_upstream` ID must already exist in `upstreams.json` at snapshot compilation (`RequestMirrorPlugin::from_config`), mapping to a valid `u16` index `< 0xFFFF` (`TARGET_UNASSIGNED`).
2. **Protocol Parity Awareness**: If `mirror_upstream` equals the primary `upstream_id` on the same route (`mirror_id == primary_id`), Phase 5 suppresses self-mirroring to avoid duplicate traffic storms.
3. **Strict Declarative Schema**: All 3 configuration keys (`mirror_upstream`, `sample_percent`, `ignore_methods`) are mandatory in `plugins.json`.

---

## 4. Quick Start Configuration

```json
{
  "schema_version": 1,
  "plugins": [
    {
      "id": "request_mirror",
      "config": {
        "mirror_upstream": "orders-staging",
        "sample_percent": 10.0,
        "ignore_methods": ["POST", "PUT", "PATCH", "DELETE"]
      }
    }
  ]
}
```

Attach the plugin to any L7 route in `routes.json`:

```json
{
  "id": "orders-api-route",
  "kind": "l7",
  "listener": "http-in",
  "match": { "path_prefix": "/api/v1/orders" },
  "upstream": "orders-production",
  "plugins": {
    "ingress": ["request_mirror"],
    "egress": []
  }
}
```

---

## 5. Documentation Directory

| Document | Audience & Scope |
| :--- | :--- |
| [**RUNBOOK.md**](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_mirror/RUNBOOK.md) | Configuration constraints, operational presets, backpressure limits, and incident triage |
| [**ARCHITECTURE.md**](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_mirror/ARCHITECTURE.md) | `u32` target register layout, `MethodMask`, SplitMix64 sampling, Phase 5 tee streaming, and failure isolation |
| [**BENCHMARK.md**](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_mirror/BENCHMARK.md) | Isolated KVM benchmarks vs Nginx `1.31.10`, Envoy `1.40.2`, and APISIX `3.21.0` + `x86-64-v3` ASM audit |
| [**TEST.md**](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_mirror/TEST.md) | Verified unit & integration test suite (`aurora-plugin` and `aurora-gateway`) |
