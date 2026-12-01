#!/usr/bin/env bash
# End-to-end live test wiring REAL NGINX + ngx_http_gateway_module.so + aurora-control-worker (--mode local).
set -euo pipefail

AURORA_ROOT=$(cd -- "$(dirname -- "$0")/.." && pwd)
cd "$AURORA_ROOT"

TMP_DIR=$(mktemp -d /tmp/aurora_nginx_live.XXXXXX)
NGINX_PID=""
UPSTREAM_PID=""

cleanup() {
    local rc=$?
    if [[ $rc -ne 0 ]]; then
        echo "--- NGINX error.log ---" >&2
        cat "$TMP_DIR/logs/error.log" 2>/dev/null || true
        echo "--- Upstream log ---" >&2
        cat "$TMP_DIR/upstream.log" 2>/dev/null || true
        echo "--- active-upstreams.conf ---" >&2
        cat "$TMP_DIR/policy/active-upstreams.conf" 2>/dev/null || true
    fi
    if [[ -n "$NGINX_PID" ]] && kill -0 "$NGINX_PID" 2>/dev/null; then
        kill -QUIT "$NGINX_PID" 2>/dev/null || true
        wait "$NGINX_PID" 2>/dev/null || true
    fi
    if [[ -n "$UPSTREAM_PID" ]] && kill -0 "$UPSTREAM_PID" 2>/dev/null; then
        kill "$UPSTREAM_PID" 2>/dev/null || true
        wait "$UPSTREAM_PID" 2>/dev/null || true
    fi
    rm -f /dev/shm/aurora_bundle.shm
    rm -rf "$TMP_DIR"
    return "$rc"
}
trap cleanup EXIT

echo "==> Step 1: Building aurora-control-worker, NGINX module 1.30.4, and NGINX test host binary..."
cargo build --release -p aurora-control-worker
bash scripts/build-nginx-module.sh 1.30.4
make -C build/nginx-source/nginx-1.30.4 -j"$(nproc)" >/dev/null

NGINX_BIN="$AURORA_ROOT/build/nginx-source/nginx-1.30.4/objs/nginx"
MODULE_SO="$AURORA_ROOT/build/modules/ngx_http_gateway_module.so"
WORKER_BIN="$AURORA_ROOT/target/release/aurora-control-worker"

UPSTREAM_PORT=19879
NGINX_PORT=19878

echo "==> Step 2: Starting mock upstream server on 127.0.0.1:${UPSTREAM_PORT}..."
python3 - "$UPSTREAM_PORT" >"$TMP_DIR/upstream.log" 2>&1 <<'PY' &
import http.server, json, sys

port = int(sys.argv[1])
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        payload = {
            "path": self.path,
            "x_gateway": self.headers.get("x-gateway", ""),
            "x_request_id": self.headers.get("x-request-id", ""),
            "padding": "aurora-dataplane-v5-" * 20,
        }
        body = json.dumps(payload).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0") or "0")
        req_body = self.rfile.read(n) if n > 0 else b""
        payload = {
            "path": self.path,
            "x_request_id": self.headers.get("x-request-id", ""),
            "body_len": len(req_body),
            "body_head": req_body[:32].decode("utf-8", errors="replace"),
        }
        resp = json.dumps(payload).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(resp)))
        self.end_headers()
        self.wfile.write(resp)
    def log_message(self, format, *args):
        pass

http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
PY
UPSTREAM_PID=$!

for _ in $(seq 1 30); do
    if python3 -c "import socket; s=socket.create_connection(('127.0.0.1', ${UPSTREAM_PORT}), 0.2); s.close()" 2>/dev/null; then
        break
    fi
    sleep 0.1
done

mkdir -p "$TMP_DIR/policy" "$TMP_DIR/routing" "$TMP_DIR/logs"

cat >"$TMP_DIR/spec.json" <<EOF
{
  "version": 5,
  "generation": 77,
  "upstreams": [
    {
      "name": "live_pool",
      "servers": [{ "addr": "127.0.0.1:${UPSTREAM_PORT}", "weight": 1 }]
    }
  ],
  "etps": [],
  "ingress_plugins": [
    {
      "id": "hm-0",
      "kind": "header_mutation",
      "config": { "set_headers": { "x-gateway": "aurora-v5" } }
    },
    {
      "id": "term-1",
      "kind": "request_termination",
      "config": { "status_code": 418, "content_type": "text/plain", "body": "teapot-blocked", "headers": {} }
    },
    {
      "id": "cors-2",
      "kind": "cors_preflight",
      "config": {
        "allowed_origins": ["https://app.example.com"],
        "allowed_methods": ["GET", "OPTIONS"],
        "allowed_headers": ["Content-Type"],
        "allow_credentials": false,
        "max_age_secs": 3600
      }
    },
    {
      "id": "waf-3",
      "kind": "waf_lite",
      "config": {
        "patterns": ["union select", "<script"]
      }
    },
    {
      "id": "hmac-4",
      "kind": "hmac_auth",
      "config": {
        "access_key_header": "x-access-key-id",
        "signature_header": "x-signature",
        "signature_algorithm": "hmac-sha256",
        "signature_encoding": "hex",
        "timestamp_header": "x-timestamp",
        "clock_skew_seconds": 300,
        "signed_headers": ["host", "x-timestamp"],
        "max_payload_hash": 4096,
        "content_sha256_header": "x-content-sha256",
        "nonce_header": "x-nonce",
        "enforce_nonce": false,
        "credentials": [
          {
            "access_key_id": "live_key_1",
            "secret_key": "live_secret_key_0123456789abcdef",
            "consumer_id": "live-hmac-client"
          }
        ]
      }
    }
  ],
  "egress_plugins": [
    {
      "id": "rhm-0",
      "kind": "response_header_mutation",
      "config": {
        "remove_headers": [],
        "set_headers": { "x-served-by": "aurora-v5" },
        "append_headers": {},
        "set_if_missing": {}
      }
    },
    {
      "id": "comp-1",
      "kind": "response_compression",
      "config": {
        "algorithms": ["gzip"],
        "min_length_bytes": 64,
        "gzip_level": 6,
        "brotli_level": 2,
        "zstd_level": 1,
        "zstd_dict": null,
        "content_types": ["application/json", "text/"]
      }
    }
  ],
  "background_plugins": [],
  "routes": [
    {
      "host": "*",
      "path_prefix": "/allow",
      "ingress": ["hm-0"],
      "egress": ["rhm-0", "comp-1"],
      "upstreams": ["live_pool"],
      "max_compress_body_bytes": 2097152
    },
    {
      "host": "*",
      "path_prefix": "/block",
      "ingress": ["term-1"],
      "egress": [],
      "upstreams": ["live_pool"],
      "max_compress_body_bytes": 2097152
    },
    {
      "host": "*",
      "path_prefix": "/cors",
      "ingress": ["cors-2"],
      "egress": [],
      "upstreams": ["live_pool"],
      "max_compress_body_bytes": 2097152
    },
    {
      "host": "*",
      "path_prefix": "/pass",
      "ingress": [],
      "egress": [],
      "upstreams": ["live_pool"],
      "max_compress_body_bytes": 2097152
    },
    {
      "host": "*",
      "path_prefix": "/waf",
      "ingress": ["waf-3"],
      "egress": [],
      "upstreams": ["live_pool"],
      "max_compress_body_bytes": 2097152
    },
    {
      "host": "*",
      "path_prefix": "/hmac",
      "ingress": ["hmac-4"],
      "egress": [],
      "upstreams": ["live_pool"],
      "max_compress_body_bytes": 2097152
    }
  ]
}
EOF

echo "==> Step 3: Materializing v5 JSON bundle into hardcoded /dev/shm/aurora_bundle.shm & NGINX confs..."
"$WORKER_BIN" \
    --mode local \
    --once \
    --spec-file "$TMP_DIR/spec.json" \
    --policy-dir "$TMP_DIR/policy" \
    --routing-dir "$TMP_DIR/routing" \
    --hostname "live-test"

cat >"$TMP_DIR/nginx.conf" <<EOF
worker_processes 1;
pid $TMP_DIR/nginx.pid;
error_log $TMP_DIR/logs/error.log notice;
load_module $MODULE_SO;

events {
    worker_connections 128;
}

http {
    include $TMP_DIR/policy/active-upstreams.conf;
    access_log off;

    server {
        listen 127.0.0.1:${NGINX_PORT};
        server_name localhost;
        gateway on;

        location / {
            proxy_http_version 1.1;
            proxy_pass http://live_pool;
        }
    }
}
EOF

echo "==> Step 4: Validating & starting real NGINX on 127.0.0.1:${NGINX_PORT}..."
"$NGINX_BIN" -t -p "$TMP_DIR" -c "$TMP_DIR/nginx.conf"
"$NGINX_BIN" -g "daemon off;" -p "$TMP_DIR" -c "$TMP_DIR/nginx.conf" &
NGINX_PID=$!

for _ in $(seq 1 30); do
    if curl -s -o /dev/null "http://127.0.0.1:${NGINX_PORT}/allow/ping" 2>/dev/null; then
        break
    fi
    sleep 0.1
done

echo "==> Step 5: Running live HTTP Dataplane v5 assertions..."

# Test A: Phase 1 Ingress header_mutation + x-request-id + proxy + Phase 2 Egress response_header_mutation
RESP_A=$(curl -fsS -D "$TMP_DIR/headers_a.txt" "http://127.0.0.1:${NGINX_PORT}/allow/hello")
grep -qi "^x-served-by: aurora-v5" "$TMP_DIR/headers_a.txt"
! grep -qi "^x-request-id:" "$TMP_DIR/headers_a.txt"
python3 - "$RESP_A" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert d["path"] == "/allow/hello", d
assert d["x_gateway"] == "aurora-v5", d
rid = d["x_request_id"]
assert len(rid) == 32 and int(rid, 16) != 0, d
PY
echo "  [PASS] /allow/hello ingress x-request-id + header_mutation + egress response_header_mutation"

# Test B: Phase 2 Egress gzip response_compression
RESP_B=$(curl -fsS --compressed -D "$TMP_DIR/headers_b.txt" -H "Accept-Encoding: gzip" "http://127.0.0.1:${NGINX_PORT}/allow/gzip")
grep -qi "^content-encoding: gzip" "$TMP_DIR/headers_b.txt"
grep -qi "^x-served-by: aurora-v5" "$TMP_DIR/headers_b.txt"
python3 - "$RESP_B" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert d["path"] == "/allow/gzip", d
PY
echo "  [PASS] /allow/gzip egress gzip response_compression"

# Test C: Phase 1 Ingress request_termination (418)
CODE_C=$(curl -s -o "$TMP_DIR/body_c.txt" -w "%{http_code}" "http://127.0.0.1:${NGINX_PORT}/block/secret")
test "$CODE_C" -eq 418
test "$(cat "$TMP_DIR/body_c.txt")" = "teapot-blocked"
echo "  [PASS] /block/secret ingress request_termination (418)"

# Test D: Phase 1 Ingress cors_preflight (204)
CODE_D=$(curl -s -X OPTIONS -H "Origin: https://app.example.com" -H "Access-Control-Request-Method: GET" \
    -D "$TMP_DIR/headers_d.txt" -o /dev/null -w "%{http_code}" "http://127.0.0.1:${NGINX_PORT}/cors/check")
test "$CODE_D" -eq 204
grep -qi "^access-control-allow-origin: https://app.example.com" "$TMP_DIR/headers_d.txt"
echo "  [PASS] /cors/check ingress cors_preflight (204)"

# Test E: Zero-plugin route (ingress_len=0, egress_len=0) still calls all phases & injects x-request-id
RESP_E=$(curl -fsS -D "$TMP_DIR/headers_e.txt" "http://127.0.0.1:${NGINX_PORT}/pass/ping")
! grep -qi "^x-served-by:" "$TMP_DIR/headers_e.txt"
! grep -qi "^x-request-id:" "$TMP_DIR/headers_e.txt"
python3 - "$RESP_E" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert d["path"] == "/pass/ping", d
assert d["x_gateway"] == "", d
rid = d["x_request_id"]
assert len(rid) == 32 and int(rid, 16) != 0, d
PY
echo "  [PASS] /pass/ping zero-plugin ingress/egress x-request-id injection"

# Test F: Single-socket HTTP/1.1 keep-alive after Phase 1 short-circuit (418 body + 204 empty + 200 proxy)
python3 - "${NGINX_PORT}" <<'PY'
import http.client, json, sys

port = int(sys.argv[1])
conn = http.client.HTTPConnection("127.0.0.1", port, timeout=3)

conn.request("GET", "/block/secret", headers={"Connection": "keep-alive"})
r1 = conn.getresponse()
b1 = r1.read()
assert r1.status == 418 and b1 == b"teapot-blocked", (r1.status, b1)
fd1 = conn.sock.fileno()

conn.request("OPTIONS", "/cors/check", headers={
    "Origin": "https://app.example.com",
    "Access-Control-Request-Method": "GET",
    "Connection": "keep-alive",
})
r2 = conn.getresponse()
b2 = r2.read()
assert r2.status == 204 and b2 == b"", (r2.status, b2)
assert conn.sock.fileno() == fd1, "socket closed instead of keep-alive"

conn.request("GET", "/allow/hello", headers={"Connection": "keep-alive"})
r3 = conn.getresponse()
b3 = json.loads(r3.read().decode("utf-8"))
assert r3.status == 200 and b3["x_gateway"] == "aurora-v5", (r3.status, b3)
assert conn.sock.fileno() == fd1, "socket closed instead of keep-alive"
conn.close()
PY
echo "  [PASS] single-socket HTTP/1.1 keep-alive (418 -> 204 -> 200)"

# Test G: Phase 1 Ingress waf_lite 32 KB body prefix inspection + preserve_body forwarding
python3 - "${NGINX_PORT}" <<'PY'
import http.client, json, socket, sys, time

port = int(sys.argv[1])

# 1. Clean 40 KB POST (> client_body_buffer_size and > 32 KB prefix cap) must pass WAF & arrive intact at upstream
clean_40k = b"A" * 40960
conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
conn.request("POST", "/waf/submit", body=clean_40k, headers={"Content-Type": "text/plain"})
r1 = conn.getresponse()
b1 = json.loads(r1.read().decode("utf-8"))
assert r1.status == 200 and b1["body_len"] == 40960 and b1["body_head"] == "A" * 32, (r1.status, b1)
conn.close()

# 2. Split-packet malicious body arriving in a second TCP segment (forces NGINX async NGX_AGAIN body wait!)
s = socket.create_connection(("127.0.0.1", port), timeout=5)
payload = b'{"query":"1 UNION SELECT secret FROM users"}'
hdr = (
    f"POST /waf/submit HTTP/1.1\r\n"
    f"Host: localhost\r\n"
    f"Content-Type: application/json\r\n"
    f"Content-Length: {len(payload)}\r\n"
    f"Connection: close\r\n\r\n"
).encode("ascii")
s.sendall(hdr)
time.sleep(0.05)
s.sendall(payload)
resp_raw = b""
while True:
    chunk = s.recv(4096)
    if not chunk:
        break
    resp_raw += chunk
s.close()
assert b"HTTP/1.1 403 Forbidden" in resp_raw and b"waf_blocked" in resp_raw, resp_raw
PY
echo "  [PASS] /waf/submit ingress 32KB body prefix (40KB passthrough + async split-packet SQLi 403 block)"

# Test H: Phase 1 Ingress hmac_auth max_payload_hash=4096 (<=4KB hashed & verified, >4KB skipped & signature verified)
python3 - "${NGINX_PORT}" <<'PY'
import hashlib, hmac, http.client, json, sys, time

port = int(sys.argv[1])
secret = b"live_secret_key_0123456789abcdef"
ts = str(int(time.time()))

def sign_hdrs(path, body_bytes, host_hdr="localhost"):
    body_hex = hashlib.sha256(body_bytes).hexdigest()
    canonical = f"POST\n{path}\n\nhost:{host_hdr}\nx-timestamp:{ts}\nhost;x-timestamp\n{body_hex}".encode("utf-8")
    sig = hmac.new(secret, canonical, hashlib.sha256).hexdigest()
    return {
        "Host": host_hdr,
        "Content-Type": "application/octet-stream",
        "x-access-key-id": "live_key_1",
        "x-timestamp": ts,
        "x-content-sha256": body_hex,
        "x-signature": sig,
    }

conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)

# 1. Valid 2 KB (<= max_payload_hash=4096) passes
ok_2k = b"B" * 2048
conn.request("POST", "/hmac/verify", body=ok_2k, headers=sign_hdrs("/hmac/verify", ok_2k))
r1 = conn.getresponse()
d1 = json.loads(r1.read().decode("utf-8"))
assert r1.status == 200 and d1["body_len"] == 2048, (r1.status, d1)

# 2. Tampered 2 KB (different payload byte with original signed header) must be rejected 401
tampered_2k = b"C" * 2048
conn.request("POST", "/hmac/verify", body=tampered_2k, headers=sign_hdrs("/hmac/verify", ok_2k))
r2 = conn.getresponse()
_ = r2.read()
assert r2.status == 401, r2.status

# 3. Valid 8 KB (> max_payload_hash=4096) skips body hashing without 401 and forwards all 8192 bytes
ok_8k = b"D" * 8192
conn.request("POST", "/hmac/verify", body=ok_8k, headers=sign_hdrs("/hmac/verify", ok_8k))
r3 = conn.getresponse()
d3 = json.loads(r3.read().decode("utf-8"))
assert r3.status == 200 and d3["body_len"] == 8192, (r3.status, d3)

# 4. 70 headers (> AURORA_MAX_HEADERS=64) with HMAC auth headers at #65..#69 must not be dropped (200 OK)
hdrs_70 = {}
for i in range(64):
    hdrs_70[f"x-pad-{i:02d}"] = "pad"
hdrs_70.update(sign_hdrs("/hmac/verify", ok_2k))
conn.request("POST", "/hmac/verify", body=ok_2k, headers=hdrs_70)
r4 = conn.getresponse()
d4 = json.loads(r4.read().decode("utf-8"))
assert r4.status == 200 and d4["body_len"] == 2048, (r4.status, d4)
conn.close()
PY
echo "  [PASS] /hmac/verify max_payload_hash=4096 (2KB valid 200 + 2KB tampered 401 + 8KB skip-hash 200 + 70 headers 200)"

# Test I: Chunked Transfer-Encoding (>32KB passthrough + SQLi >32KB vs within 32KB) on /waf/submit
python3 - "${NGINX_PORT}" <<'PY'
import http.client, json, socket, sys

port = int(sys.argv[1])

def send_chunked(path, chunks):
    s = socket.create_connection(("127.0.0.1", port), timeout=5)
    hdr = f"POST {path} HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n".encode("ascii")
    s.sendall(hdr)
    for c in chunks:
        s.sendall(f"{len(c):x}\r\n".encode("ascii") + c + b"\r\n")
    s.sendall(b"0\r\n\r\n")
    resp = b""
    while True:
        buf = s.recv(4096)
        if not buf:
            break
        resp += buf
    s.close()
    return resp

raw_ok = send_chunked("/waf/submit", [b"A" * 20000, b"B" * 20000])
assert b"HTTP/1.1 200 OK" in raw_ok and b'"body_len": 40000' in raw_ok, raw_ok

raw_sqli = send_chunked("/waf/submit", [b"hello ", b"1 UNION SELECT password"])
assert b"HTTP/1.1 403 Forbidden" in raw_sqli and b"waf_blocked" in raw_sqli, raw_sqli
PY
echo "  [PASS] /waf/submit chunked Transfer-Encoding (40KB passthrough + multi-chunk SQLi 403)"

echo "==> ALL LIVE NGINX + DATAPLANE V5 CHECKS PASSED!"
