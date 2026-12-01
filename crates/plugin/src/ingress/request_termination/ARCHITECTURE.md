# Request Termination Plugin (`request_termination`) — Deep Architecture

Architectural and micro-architectural specification for [`crates/aurora-plugin/src/ingress/request_termination/`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_termination/).

---

## 1. Execution Flow & Short-Circuit Boundary

```text
  COMPILE TIME (aurora-control-worker / config reload, zero hot-path overhead)
    RequestTerminationConfig
      ├─► validate_config_fields(): status 200..=599, RFC 9110/9112 bodyless parity, forbidden headers
      ├─► custom_headers.sort_unstable_by(key)     [deterministic slot order across HashMap seeds]
      ├─► HeaderStore::empty(slot_cap)         [exact slot_cap; no startup clock/request_id]
      ├─► Body::Bytes(Bytes::copy_from_slice(..))  [refcounted static buffer] or Body::Empty
      └─► RequestTerminationPlugin { base_response: L7Response, .. }  (#[repr(C, align(64))])

  HOT PATH (aurora-worker-{i}, SupportedProtocols::ALL_HTTP, AccessLevel::None)
    run_ingress_plugins_async(chain, req, targets)
      └─► RequestTerminationPlugin::on_upstream_request(_req, _targets)
            └─► Action::Respond(self.base_response.clone())
                  ├── Body::Empty -> zero body work (testq %r12, %r12)
                  └── Body::Bytes -> atomic refcount bump only (`lock incq`, 0 payload copy)
                  └── HeaderStore::clone -> PooledHeaderBlock::acquire_pooled(...) + slot copies
      └─► Caller cancels targets: *targets = TARGETS_CANCELLED (0xFFFF_FFFF)
            └─► Cancels BOTH primary upstream (bits 15..0) and mirror lane (bits 31..16)
      └─► HTTP Pipeline (`http1/2/3/downstream.rs`)
            ├─ stamps live per-request `x-request-id`
            ├─ runs `egress` plugins (unlike Action::Status which skips them)
            └─ writes wire HTTP response directly to client socket
```

---

## 2. Memory Geometry & Cache Alignment

### 2.1 `#[repr(C, align(64))]` Struct Ordering (`RequestTerminationPlugin`)
Defined in [`plugin.rs`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_termination/plugin.rs#L27-L33):

```rust
#[repr(C, align(64))]
#[derive(Debug, Clone)]
pub struct RequestTerminationPlugin {
    base_response: L7Response,          // Offset 0: read on every hot-path call
    pub id: String,
    pub config: RequestTerminationConfig, // Cold metadata pushed behind base_response
}
```

- Placing `base_response: L7Response` first inside a `64-byte` aligned struct keeps the response descriptor (`Body`, `HeaderStore`, `StatusCode`, `Version`) at offset `0`, separated from cold metadata (`id`, `config`) to avoid sharing cache lines with adjacent plugin descriptors.
- Custom headers from `config.headers: HashMap<String, String>` are sorted lexicographically (`sort_unstable_by`) during `RequestTerminationPlugin::new()` so compiled wire header ordering is deterministic regardless of `RandomState` iteration order.

### 2.2 Zero-Overhead Startup Allocation (`HeaderStore::empty(slot_cap)`)
`slot_cap = config.headers.len() + usize::from(has_body) + usize::from(emit_cl)`:
- Avoids allocating default slots (`x-request-id` or timestamp fields) during config compilation (`test_exact_body_and_no_dummy_request_id`).
- On `204 No Content` and `304 Not Modified`, `forbids_content_length` sets `emit_cl = false`, yielding `slot_cap = config.headers.len()` (`content-length` and `content-type` both omitted per RFC 9112 §6.2 / RFC 9110 §15.4.5).
- On all other empty bodies (including `301`, `302`, `200` with `body: ""`), `itoa::Buffer` writes exact `"0"` into `CONTENT_LENGTH`.

---

## 3. Cloning & Synchronization Mechanics on Hot Path

Examining `HeaderStore::clone` ([`header.rs`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-engine/src/buffer/header.rs#L529-L551)) and `Bytes::clone` clarifies the real per-request cost:
1. **Payload (`Body`)**:
   - `Body::Empty`: branch skipped completely.
   - `Body::Bytes`: increments shared `Bytes` refcount via a single atomic **`lock incq`** and copies the 16-byte `(ptr, vtable)` fat pointer (`vmovups` 128-bit move). No payload bytes are ever copied in memory regardless of body size (`64 B` or `64 KiB`).
2. **Headers (`HeaderStore`)**:
   - Acquires a thread-local buffer slab via `PooledHeaderBlock::acquire_pooled(...)`, copies raw header bytes and `HeaderSlot` metadata so downstream `egress` plugins (`cors_preflight`, `security_headers`, `x-request-id` injection) can safely mutate response headers without altering the shared immutable `base_response` template.

---

## 4. `Action::Respond` vs `Action::Status` Behavioral Contract

Aurora Edge separates edge-authored responses from minimal fast-fail status gates (`aurora-gateway/src/pipeline/http1/downstream.rs`):

| Mechanism | `ingress` Termination | `targets` Cancellation | `egress` Plugins Executed? | Intended Use |
| :--- | :---: | :---: | :---: | :--- |
| **`Action::Respond(L7Response)`** *(used by `request_termination`)* | Immediate | `0xFFFF_FFFF` (Primary + Mirror) | **Yes** (adds CORS / security headers / access logging) | Maintenance pages, mocked endpoints, HTTP redirects |
| **`Action::Status(StatusCode)`** *(e.g. anti-DDoS gates)* | Immediate | `0xFFFF_FFFF` | **No** *(strict bypass against DDoS CPU burn)* | IP block, WAF drop, rate-limit `429` |
