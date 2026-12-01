# Operations Runbook: NGINX Dataplane C Adapter (`adapters/nginx`)

This runbook covers directives, supported NGINX configurations, worker signals, and incident triage derived directly from [module.c](./src/module.c), [bridge.c](./src/bridge.c), [phase_ingress.c](./src/phase_ingress.c), [phase_egress.c](./src/phase_egress.c), and [phase_log.c](./src/phase_log.c).

---

## 1. Directives & Variable Reference

| Symbol | Scope | Type / Flags | Default | Behavior & Constraints |
|---|---|---|---|---|
| `gateway` | `http`, `server`, `location` | `ngx_flag_t` (`on \| off`) | `off` (`0` after merge from `NGX_CONF_UNSET`) | Gates Phase 1, Phase 2, Phase 3, and `$gateway_upstream`. When `off`, handlers return `NGX_DECLINED` / next filter / `NGX_OK` immediately. |
| `gateway_upstream` | `server`, `location` | `ngx_str_t` (1 arg) | `""` (empty) | Static upstream name returned by `$gateway_upstream` when `ctx->upstream_target` is empty (i.e., route plan does not override upstream). |
| `$gateway_upstream` | runtime NGINX var | `NGX_HTTP_VAR_CHANGEABLE \| NGX_HTTP_VAR_NOCACHEABLE` | `not_found = 1` | Resolves `ctx->upstream_target` first, else `lcf->default_upstream`. Evaluated lazily without caching so internal redirects pick up updated targets. Triggers `ngx_http_gateway_ingress_handler` defensively if `ACCESS_PHASE` has not yet completed. |

> [!NOTE]
> The bundle shared-memory path `/dev/shm/aurora_bundle.shm` (`BUNDLE_SHM_PATH` in `crates/engine`) and policy sync interval (`50 ms` timer in `module.c` / `phase_log.c`) are hardcoded constants, not `nginx.conf` directives.

---

## 2. Canonical NGINX Configuration Recipes

### 2.1 Dynamic Upstream Routing (`proxy_pass http://$gateway_upstream`)

Use when route plans select among multiple upstream pools dynamically:

```nginx
load_module /path/to/ngx_http_gateway_module.so;

http {
    include /etc/aurora/active-upstreams.conf;

    server {
        listen 80;
        server_name api.example.com;

        gateway on;
        gateway_upstream default_pool;

        location / {
            proxy_http_version 1.1;
            proxy_set_header Connection "";
            proxy_pass http://$gateway_upstream;
        }
    }
}
```

### 2.2 Fixed Upstream Proxy with Selective Bypass Locations

Use when health probes or static endpoints must bypass FFI policy checks cleanly (`gateway off`):

```nginx
server {
    listen 80;
    server_name api.example.com;
    gateway on;

    location = /nginx-health {
        gateway off;
        return 200 "ok\n";
    }

    location / {
        proxy_http_version 1.1;
        proxy_pass http://live_pool;
    }
}
```

### 2.3 Dynamic Module Compatibility Rules

- Compile with `--with-compat` or the exact configure flags/version of the target NGINX binary ([scripts/build-nginx-module.sh](../../scripts/build-nginx-module.sh)).
- `ngx_http_gateway_module` uses `ngx_module_type=HTTP_AUX_FILTER`; NGINX loads it via `load_module`. When replacing the `.so` on disk for a running NGINX instance, use atomic install + rename (`install` -> `mv -f`, never truncate in place) followed by binary upgrade / reload so workers do not `SIGBUS` on mapped pages.

---

## 3. Observable Runtime Signals

| Signal / Log Message | Level | Source | Meaning |
|---|---|---|---|
| `"aurora-ffi ABI version mismatch: expected 5, got %u"` | `NGX_LOG_EMERG` | `ngx_http_gateway_init_process` | `.so` header constant `AURORA_ABI_VERSION` (`5`) differs from linked `libaurora_ffi.a`. Worker refuses to start (`NGX_ERROR`). |
| `"aurora_process_init failed"` | `NGX_LOG_EMERG` | `ngx_http_gateway_init_process` | `aurora_process_init(ngx_worker)` returned non-zero (e.g., shadow worker setup or SHM bootstrap error). Worker aborts startup. |
| Empty `aurora_policy_generation()` (`0`) / `plan_id == UINT32_MAX` | Telemetry / Log | `aurora_phase_log` | Either `/dev/shm/aurora_bundle.shm` is absent/unpopulated, no route matched, or NGINX core rejected the request prior to `NGX_HTTP_ACCESS_PHASE` (`ctx == NULL`). |
| Uncompressed response despite `response_compression` plugin enabled | HTTP Wire (`Content-Encoding` absent) | `phase_egress.c` + `crates/ffi/src/egress.rs` | Upstream status is not `2xx`, upstream already sent `Content-Encoding`, response is `101 Switching Protocols`, or body exceeded `max_compress_body_bytes` (default `2 MiB`) triggering fail-open streaming. |

---

## 4. Incident Triage Playbook

| Symptom | Root Cause Diagnosis | Verification & Mitigation |
|---|---|---|
| NGINX worker exits immediately after reload with `EMERG` ABI error | Partial build linked mismatched `adapters/nginx/include/ffi.h` and `target/release/libaurora_ffi.a`. | Rebuild both cleanly via `bash scripts/build-nginx-module.sh 1.30.4` and verify `ffi_smoke_v5` passes `_Static_assert`s. |
| Routes do not apply after `aurora-control-worker` publishes bundle | Check permissions/presence of `/dev/shm/aurora_bundle.shm`; worker waits up to `50 ms` for `ngx_http_gateway_policy_sync_timer_handler`. | Ensure NGINX worker UID has read access (`0644`) to `/dev/shm/aurora_bundle.shm`; verify `aurora-control-worker` logged `Applied ... bundle generation=...`. |
| Upstream `proxy_pass http://$gateway_upstream` returns `502` / `no resolver defined` | `ctx->upstream_target` was unset AND `gateway_upstream` is empty, OR NGINX evaluated `$gateway_upstream` to an upstream hostname missing from `upstream {}` without `resolver`. | Declare `gateway_upstream <valid_upstream_block>;` and include materialized `active-upstreams.conf` inside `http {}`. |
| Large JSON (> `2 MiB`) arrives uncompressed cleanly | Intentional safety bound: `ngx_http_gateway_body_filter` aborted buffering at `ctx->buffered_bytes + blen > max_cap`, flushed delayed headers, and switched to raw pass-through. | Expected fail-open behavior protecting worker RAM. Increase route `max_compress_body_bytes` in control-plane bundle if larger payloads must be compressed. |
| `$gateway_upstream` routes hang or 502 after empty-body or local ingress error | Confirm `ngx_http_gateway_module` binary on disk was rebuilt with `send_ingress_response` calling `ngx_http_finalize_request` + `ngx_http_send_special` ([phase_ingress.c](./src/phase_ingress.c)). | Rebuild and run `bash scripts/test-nginx-live.sh` to verify single-socket HTTP/1.1 keep-alive (`418 -> 204 -> 200`) passes cleanly. |
