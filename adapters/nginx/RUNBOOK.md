# Operations Runbook (`adapters/nginx`)

## 1. Configuration Recipes

### Dynamic Upstream Selection (`$gateway_upstream`)

```nginx
load_module modules/ngx_http_gateway_module.so;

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

### Selective Bypass Locations

Disable gateway hooks on local health probes or static locations with `gateway off;`:

```nginx
server {
    listen 80;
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

### Safe `.so` Deployment

- Compile `ngx_http_gateway_module.so` against the exact NGINX version (`1.30.4`) and `--with-compat` flags of the target binary via [scripts/build-nginx-module.sh](../../scripts/build-nginx-module.sh).
- Never overwrite a loaded `.so` in place (causes `SIGBUS` on active workers). Stage to a temp path and replace atomically (`install` + `mv -f`) before triggering NGINX reload/upgrade.

---

## 2. Runtime Signals

| Signal / Log Message | Level | Meaning |
|---|---|---|
| `aurora-ffi ABI version mismatch: expected 6, got <N>` | `EMERG` | Header `AURORA_ABI_VERSION` differs from linked `libaurora_ffi.a`. Master or worker refuses to start. |
| `aurora_master_init failed` | `EMERG` | Master failed to allocate `MAP_SHARED` metrics/telemetry arenas prior to `fork()`. |
| `aurora_process_init failed` | `EMERG` | Worker failed to initialize SHM reader or shadow supervisor thread; worker aborts startup. |
| `generation == 0` / `plan_id == UINT32_MAX` in telemetry | Info | `/dev/shm/aurora_bundle.shm` is empty/unreadable, no route matched, or NGINX rejected the request before `NGX_HTTP_ACCESS_PHASE`. |

---

## 3. Incident Triage

| Symptom | Likely Cause | Action |
|---|---|---|
| NGINX fails to start or reload with `EMERG` ABI mismatch | Stale `.so` compiled against an older `ffi.h` / `libaurora_ffi.a`. | Rebuild cleanly with `bash scripts/build-nginx-module.sh 1.30.4` and verify `ffi_smoke` passes. |
| Bundle updates from `aurora-control-worker` do not take effect | Worker lacks read permission on `/dev/shm/aurora_bundle.shm`, or bundle SHM was not updated. | Verify `/dev/shm/aurora_bundle.shm` exists and is readable by the NGINX worker UID (sync polls every `50 ms`); check `aurora-control-worker` logs for publish errors. |
| `proxy_pass http://$gateway_upstream` returns `502` or `no resolver defined` | Route returned no upstream and `gateway_upstream` is unset, or resolved name is missing from `upstream {}`. | Set a valid `gateway_upstream <pool>;` and ensure `active-upstreams.conf` defines every referenced upstream block. |
| Response arrives uncompressed even with `response_compression` enabled | Upstream status is non-`2xx`, `HEAD` request, `101 Switching Protocols`, upstream already set `Content-Encoding`, non-in-memory buffer, or body exceeded `max_compress_body_bytes` (default `2 MiB`). | Expected fail-open bound protecting worker memory; raise route `max_compress_body_bytes` only if larger payloads must be compressed in worker RAM. |
| Short-circuit responses stall HTTP/1.1 keep-alive or omit access logs | Outdated `.so` binary on disk predating explicit `ACCESS_PHASE` finalization. | Rebuild module, swap atomically, and verify `ffi_smoke` and live `401`/`403` probes. |
