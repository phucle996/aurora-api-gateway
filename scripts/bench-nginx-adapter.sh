#!/usr/bin/env bash
# Tier-2 Pinned-Core Single-Host NGINX Delta Benchmark (no KVM overhead).
# Uses separate physical cores on x86_64/Linux:
#   - Core 0 (000000000001): Gateway NGINX worker under test
#   - Core 1 (000000000010): Vanilla NGINX static JSON upstream server (zero Python GIL)
#   - Cores 2-5 (taskset -c 2-5): `oha` HTTP/1.1 keep-alive load generator
set -euo pipefail

AURORA_ROOT=$(cd -- "$(dirname -- "$0")/.." && pwd)
cd "$AURORA_ROOT"

NGINX_BIN="$AURORA_ROOT/build/nginx-source/nginx-1.30.4/objs/nginx"
MODULE_SO="$AURORA_ROOT/build/modules/ngx_http_gateway_module.so"
WORKER_BIN="$AURORA_ROOT/target/release/aurora-control-worker"

if [[ ! -x "$NGINX_BIN" || ! -f "$MODULE_SO" || ! -x "$WORKER_BIN" ]]; then
  echo "Build artifacts missing. Run 'bash scripts/test-nginx-live.sh' first." >&2
  exit 1
fi

TMP_DIR=$(mktemp -d /tmp/aurora_nginx_bench.XXXXXX)
UP_PID=""
GW_PID=""

cleanup() {
  if [[ -n "$GW_PID" ]] && kill -0 "$GW_PID" 2>/dev/null; then
    kill -QUIT "$GW_PID" 2>/dev/null || true
    wait "$GW_PID" 2>/dev/null || true
  fi
  if [[ -n "$UP_PID" ]] && kill -0 "$UP_PID" 2>/dev/null; then
    kill -QUIT "$UP_PID" 2>/dev/null || true
    wait "$UP_PID" 2>/dev/null || true
  fi
  rm -f /dev/shm/aurora_bundle.shm
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

mkdir -p "$TMP_DIR/up/logs" "$TMP_DIR/gw/logs" "$TMP_DIR/policy" "$TMP_DIR/routing"

UP_PORT=19889
GW_PORT=19888
CONNS=${CONNS:-64}
WARMUP=${WARMUP:-2s}
DUR=${DUR:-5s}

cat >"$TMP_DIR/up/nginx.conf" <<EOF
worker_processes 1;
worker_cpu_affinity 000000000010;
pid $TMP_DIR/up/nginx.pid;
error_log $TMP_DIR/up/logs/error.log error;

events { worker_connections 4096; }
http {
    access_log off;
    keepalive_requests 1000000;
    server {
        listen 127.0.0.1:${UP_PORT} reuseport;
        location / {
            default_type application/json;
            return 200 '{"ok":true,"service":"aurora-bench-upstream","payload":"aurora-dataplane-v5-benchmark-json-padding-0123456789abcdef0123456789abcdef0123456789abcdef"}';
        }
    }
}
EOF

"$NGINX_BIN" -g "daemon off;" -p "$TMP_DIR/up" -c "$TMP_DIR/up/nginx.conf" &
UP_PID=$!

cat >"$TMP_DIR/spec.json" <<EOF
{
  "version": 5,
  "generation": 88,
  "upstreams": [
    { "name": "live_pool", "servers": [{ "addr": "127.0.0.1:${UP_PORT}", "weight": 1 }] }
  ],
  "etps": [],
  "ingress_plugins": [
    { "id": "hm-0", "kind": "header_mutation", "config": { "set_headers": { "x-gateway": "aurora-v5" } } }
  ],
  "egress_plugins": [
    { "id": "rhm-0", "kind": "response_header_mutation", "config": { "remove_headers": [], "set_headers": { "x-served-by": "aurora-v5" }, "append_headers": {}, "set_if_missing": {} } },
    { "id": "comp-1", "kind": "response_compression", "config": { "algorithms": ["gzip"], "min_length_bytes": 64, "gzip_level": 6, "brotli_level": 2, "zstd_level": 1, "zstd_dict": null, "content_types": ["application/json"] } }
  ],
  "background_plugins": [],
  "routes": [
    { "host": "*", "path_prefix": "/allow", "ingress": ["hm-0"], "egress": ["rhm-0"], "upstreams": ["live_pool"], "max_compress_body_bytes": 2097152 },
    { "host": "*", "path_prefix": "/gzip",  "ingress": ["hm-0"], "egress": ["rhm-0", "comp-1"], "upstreams": ["live_pool"], "max_compress_body_bytes": 2097152 },
    { "host": "*", "path_prefix": "/pass",  "ingress": [],       "egress": [],       "upstreams": ["live_pool"], "max_compress_body_bytes": 2097152 }
  ]
}
EOF

"$WORKER_BIN" --mode local --once \
  --spec-file "$TMP_DIR/spec.json" \
  --policy-dir "$TMP_DIR/policy" \
  --routing-dir "$TMP_DIR/routing" \
  --hostname "bench-host" >/dev/null 2>&1

sleep 0.2

run_case() {
  local name="$1"
  local load_mod="$2"
  local gw_flag="$3"
  local path="$4"

  cat >"$TMP_DIR/gw/nginx.conf" <<EOF
worker_processes 1;
worker_cpu_affinity 000000000001;
pid $TMP_DIR/gw/nginx.pid;
error_log $TMP_DIR/gw/logs/error.log error;
${load_mod}

events { worker_connections 4096; }
http {
    access_log off;
    keepalive_requests 1000000;
    upstream bench_up {
        server 127.0.0.1:${UP_PORT};
        keepalive 128;
    }
    server {
        listen 127.0.0.1:${GW_PORT};
        server_name bench.local;
        ${gw_flag}
        location / {
            proxy_http_version 1.1;
            proxy_set_header Connection "";
            proxy_pass http://bench_up;
        }
    }
}
EOF

  "$NGINX_BIN" -g "daemon off;" -p "$TMP_DIR/gw" -c "$TMP_DIR/gw/nginx.conf" &
  GW_PID=$!

  for _ in $(seq 1 30); do
    if curl -s -o /dev/null "http://127.0.0.1:${GW_PORT}${path}" 2>/dev/null; then
      break
    fi
    sleep 0.05
  done

  taskset -c 2-5 oha -c "$CONNS" -z "$WARMUP" --no-tui "http://127.0.0.1:${GW_PORT}${path}" >/dev/null
  local json_out
  json_out=$(taskset -c 2-5 oha -c "$CONNS" -z "$DUR" --no-tui --output-format json "http://127.0.0.1:${GW_PORT}${path}")

  local w_pid rss_kb
  w_pid=$(pgrep -P "$GW_PID" -n nginx || echo "$GW_PID")
  rss_kb=$(awk '/VmRSS/{print $2}' "/proc/${w_pid}/status" 2>/dev/null || echo 0)

  kill -QUIT "$GW_PID" 2>/dev/null || true
  wait "$GW_PID" 2>/dev/null || true
  GW_PID=""

  python3 - "$name" "$rss_kb" "$json_out" <<'PY'
import json, sys
name, rss_kb, raw = sys.argv[1], int(sys.argv[2]), sys.argv[3]
d = json.loads(raw)
s = d["summary"]
p = d["latencyPercentiles"]
rps = float(s.get("requestsPerSec", 0.0))
ok = float(s.get("successRate", 0.0)) * 100.0
p50 = float(p.get("p50", 0.0)) * 1000.0
p90 = float(p.get("p90", 0.0)) * 1000.0
p99 = float(p.get("p99", 0.0)) * 1000.0
rss_mb = rss_kb / 1024.0
print(f"| {name:<40s} | {rps:10.1f} | {p50:6.3f} ms | {p90:6.3f} ms | {p99:6.3f} ms | {ok:5.1f}% | {rss_mb:6.2f} MB |")
PY
}

echo "| Pinned-Core Scenario (Core0=GW, Core1=Up, Core2-5=oha, c=${CONNS}, d=${DUR}) | Throughput (req/s) | P50 | P90 | P99 | Success | Worker RSS |"
echo "|---|---:|---:|---:|---:|---:|---:|"
run_case "1. Vanilla NGINX (no load_module)"      ""                                  ""             "/pass/ping"
run_case "2. Module loaded (gateway off)"         "load_module $MODULE_SO;"           "gateway off;" "/pass/ping"
run_case "3. gateway on (0-plugin route)"         "load_module $MODULE_SO;"           "gateway on;"  "/pass/ping"
run_case "4. gateway on (hm + rhm headers)"       "load_module $MODULE_SO;"           "gateway on;"  "/allow/hello"
run_case "5. gateway on (hm + rhm + gzip)"        "load_module $MODULE_SO;"           "gateway on;"  "/gzip/hello"
