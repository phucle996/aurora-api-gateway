#!/usr/bin/env python3
"""
Reproducible Dual-KVM Full-Stack Multi-Gateway Benchmark Harness (`COMPARE.md`).

Compares Aurora API Gateway, Envoy 1.40.2, Apache APISIX 3.21.0, and Vanilla NGINX
across:
  - P1: Raw HTTP/1.1 pass-through (0 plugins, 0 observability)
  - P2: 5 business plugins (WAF + HS256 JWT + Rate Limit + Security Headers + Gzip L6)
        measured both uncached and with built-in JWT cache
  - P3: Full production stack (P2 + ETP + Prometheus + Loki/Access Logs + 100% OTLP Traces)
  - P4: Mixed production traffic + 20% attack storm (80% 200 gzip, 10% 401 JWT, 10% 403 WAF)

Usage:
  python3 scripts/bench_compare.py --gw 192.168.122.10 --obs 192.168.122.20
  python3 scripts/bench_compare.py --gw 192.168.122.10 --obs 192.168.122.20 --resume --out /tmp/compare.json
"""

import argparse
import base64
import hashlib
import hmac
import json
import os
import re
import subprocess
import tempfile
import time

JWT_SECRET = "aurora-social-prod-jwt-secret-2026"
SSH_OPTS = ["-o", "StrictHostKeyChecking=no", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8"]


def b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def make_hs256_jwt(secret: str, sub: str = "alice", key: str = "alice-key") -> str:
    header = b64url(json.dumps({"alg": "HS256", "typ": "JWT"}, separators=(",", ":")).encode())
    payload = b64url(
        json.dumps(
            {"sub": sub, "key": key, "role": "member", "iat": 1700000000, "exp": 4070908800},
            separators=(",", ":"),
        ).encode()
    )
    sig = b64url(hmac.new(secret.encode(), f"{header}.{payload}".encode(), hashlib.sha256).digest())
    return f"{header}.{payload}.{sig}"


VALID_JWT = make_hs256_jwt(JWT_SECRET)
BAD_JWT = VALID_JWT[:-6] + "AAAAAA"
JWK_K = b64url(JWT_SECRET.encode())


class Runner:
    def __init__(self, args: argparse.Namespace):
        self.gw = args.gw
        self.obs = args.obs
        self.ssh_user = args.ssh_user
        self.bench_port = args.bench_port
        self.origin_port = args.origin_port
        self.workers = args.workers
        self.duration = args.duration
        self.warmup = args.warmup
        self.conns = args.connections
        self.envoy_bin = args.envoy_bin
        self.aurora_gen = 1000

    def ssh(self, host: str, script: str, check: bool = True, timeout: int = 120) -> str:
        cmd = ["ssh", *SSH_OPTS, f"{self.ssh_user}@{host}", "sudo bash -s"]
        res = subprocess.run(cmd, input=script, text=True, capture_output=True, timeout=timeout)
        if check and res.returncode != 0:
            raise RuntimeError(
                f"SSH {host} failed ({res.returncode}):\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}"
            )
        return res.stdout

    def scp_content(self, host: str, remote_path: str, content: str):
        with tempfile.NamedTemporaryFile("w", delete=False) as tf:
            tf.write(content)
            local_path = tf.name
        try:
            subprocess.run(
                ["scp", *SSH_OPTS, local_path, f"{self.ssh_user}@{host}:/tmp/bench_upload.tmp"],
                check=True,
                capture_output=True,
            )
            self.ssh(
                host,
                f"mkdir -p $(dirname {remote_path}) && mv /tmp/bench_upload.tmp {remote_path} && chmod 644 {remote_path}",
            )
        finally:
            os.unlink(local_path)

    @staticmethod
    def build_origin_payload() -> str:
        items = [
            {
                "id": 100 + i,
                "author": f"user{i}",
                "title": f"Morning pour-over ritual and neighborhood walk #{i}",
                "body": "Dialed in a washed Ethiopian heirloom on a flat-bottom dripper today with clean floral notes before heading out for a quiet morning run along the riverfront.",
                "tags": "coffee,mornings,lifestyle,running",
                "like_count": 12 + i,
                "comment_count": 3 + (i % 4),
                "created_at": "2026-12-04T18:00:00Z",
            }
            for i in range(1, 9)
        ]
        return json.dumps({"items": items, "next_cursor": 15, "has_more": True}, separators=(",", ":"))

    def setup_origin(self) -> int:
        payload = self.build_origin_payload()
        self.scp_content(self.obs, "/tmp/bench-origin/feed.json", payload)
        cfg = f"""
worker_processes {self.workers};
worker_rlimit_nofile 1048576;
pid /tmp/bench-origin/nginx.pid;
error_log /tmp/bench-origin/error.log error;

events {{
    worker_connections 16384;
    multi_accept on;
}}

http {{
    access_log off;
    sendfile on;
    tcp_nopush on;
    tcp_nodelay on;
    keepalive_timeout 65s;
    keepalive_requests 1000000;
    client_body_temp_path /tmp/bench-origin/client_temp;
    proxy_temp_path /tmp/bench-origin/proxy_temp;
    fastcgi_temp_path /tmp/bench-origin/fcgi_temp;
    uwsgi_temp_path /tmp/bench-origin/uwsgi_temp;
    scgi_temp_path /tmp/bench-origin/scgi_temp;

    server {{
        listen {self.origin_port} reuseport backlog=8192;
        root /tmp/bench-origin;
        location / {{
            default_type application/json;
            try_files /feed.json =404;
        }}
    }}
}}
"""
        self.scp_content(self.obs, "/tmp/bench-origin/nginx.conf", cfg)
        self.ssh(
            self.obs,
            f"""
set -euo pipefail
mkdir -p /tmp/bench-origin/client_temp /tmp/bench-origin/proxy_temp /tmp/bench-origin/fcgi_temp /tmp/bench-origin/uwsgi_temp /tmp/bench-origin/scgi_temp
if [ -f /tmp/bench-origin/nginx.pid ]; then
  kill $(cat /tmp/bench-origin/nginx.pid) 2>/dev/null || true
  sleep 0.3
fi
/usr/sbin/nginx -c /tmp/bench-origin/nginx.conf
sleep 0.3
curl -sf http://127.0.0.1:{self.origin_port}/api/social/feed >/dev/null
""",
        )
        return len(payload)

    def setup_wrk_scripts(self):
        lua_clean = f"""
wrk.method = "GET"
wrk.headers["Authorization"] = "Bearer {VALID_JWT}"
wrk.headers["Accept-Encoding"] = "gzip"
wrk.headers["X-Client-Id"] = "bench-client"
"""
        lua_mixed = f"""
local counter = 0
local valid_hdrs = {{
  ["Authorization"] = "Bearer {VALID_JWT}",
  ["Accept-Encoding"] = "gzip",
  ["X-Client-Id"] = "bench-client"
}}
local bad_jwt_hdrs = {{
  ["Authorization"] = "Bearer {BAD_JWT}",
  ["Accept-Encoding"] = "gzip",
  ["X-Client-Id"] = "bench-client"
}}
request = function()
  counter = counter + 1
  local m = counter % 20
  if m == 0 or m == 1 then
    return wrk.format("GET", "/api/social/feed?limit=15&offset=0", bad_jwt_hdrs)
  elseif m == 2 or m == 3 then
    return wrk.format("GET", "/api/social/feed?q=union%20select%201,2,3", valid_hdrs)
  else
    return wrk.format("GET", "/api/social/feed?limit=15&offset=0", valid_hdrs)
  end
end
"""
        self.scp_content(self.obs, "/tmp/bench-origin/wrk_clean.lua", lua_clean)
        self.scp_content(self.obs, "/tmp/bench-origin/wrk_mixed.lua", lua_mixed)

    def stop_all_gateways(self):
        self.ssh(
            self.gw,
            """
set +e
systemctl stop bench-envoy 2>/dev/null || true
for pidf in /tmp/bench-fs/*.pid /tmp/bench-fs/apisix/logs/nginx.pid; do
  if [ -f "$pidf" ]; then
    kill $(cat "$pidf") 2>/dev/null || true
  fi
done
pkill -x envoy-1.40 2>/dev/null || true
pkill -x aurora-gateway 2>/dev/null || true
pkill -x nginx 2>/dev/null || true
pkill -x openresty 2>/dev/null || true
sleep 0.6
pkill -9 -x envoy-1.40 2>/dev/null || true
pkill -9 -x aurora-gateway 2>/dev/null || true
pkill -9 -x nginx 2>/dev/null || true
pkill -9 -x openresty 2>/dev/null || true
sleep 0.3
""",
            check=False,
        )

    def sample_proc(self, comms: list[str]) -> tuple[int, int, int, int]:
        comm_list = " ".join(comms)
        out = self.ssh(
            self.gw,
            f"""
python3 - <<'PY'
import glob
targets = set("{comm_list}".split())
ut, st, rss, cnt = 0, 0, 0, 0
for p in glob.glob("/proc/[0-9]*"):
    try:
        if open(f"{{p}}/comm").read().strip() not in targets:
            continue
        stat = open(f"{{p}}/stat").read().rsplit(")", 1)[1].split()
        ut += int(stat[11])
        st += int(stat[12])
        for line in open(f"{{p}}/status"):
            if line.startswith("VmRSS:"):
                rss += int(line.split()[1])
                break
        cnt += 1
    except Exception:
        pass
print(ut, st, rss, cnt)
PY
""",
        ).strip()
        parts = out.splitlines()[-1].split()
        return int(parts[0]), int(parts[1]), int(parts[2]), int(parts[3])

    @staticmethod
    def parse_duration_ms(s: str) -> float:
        m = re.match(r"([0-9.]+)\s*(us|ms|s)", s.strip())
        if not m:
            return 0.0
        val, unit = float(m.group(1)), m.group(2)
        if unit == "us":
            return val / 1000.0
        if unit == "s":
            return val * 1000.0
        return val

    def parse_wrk(self, output: str) -> dict:
        res = {
            "rps": 0.0,
            "avg_ms": 0.0,
            "p50_ms": 0.0,
            "p90_ms": 0.0,
            "p99_ms": 0.0,
            "non_2xx": 0,
            "socket_errs": 0,
            "total_reqs": 0,
        }
        if m := re.search(r"Requests/sec:\s+([0-9.]+)", output):
            res["rps"] = float(m.group(1))
        if m := re.search(r"(\d+)\s+requests in\s+([0-9.]+)s", output):
            res["total_reqs"] = int(m.group(1))
        if m := re.search(r"Latency\s+([0-9.]+\w+)", output):
            res["avg_ms"] = round(self.parse_duration_ms(m.group(1)), 3)
        for pct, key in [("50%", "p50_ms"), ("90%", "p90_ms"), ("99%", "p99_ms")]:
            if m := re.search(rf"\s+{pct}\s+([0-9.]+\w+)", output):
                res[key] = round(self.parse_duration_ms(m.group(1)), 3)
        if m := re.search(r"Non-2xx or 3xx responses:\s+(\d+)", output):
            res["non_2xx"] = int(m.group(1))
        if m := re.search(
            r"Socket errors:\s+connect\s+(\d+),\s+read\s+(\d+),\s+write\s+(\d+),\s+timeout\s+(\d+)",
            output,
        ):
            res["socket_errs"] = sum(int(m.group(i)) for i in range(1, 5))
        return res

    def probe_functional(self, check_p2: bool) -> str:
        script = f"""
set -euo pipefail
URL="http://{self.gw}:{self.bench_port}/api/social/feed?limit=15&offset=0"
HFILE=$(mktemp)
CODE=$(curl -sS -D "$HFILE" -o /dev/null -w "%{{http_code}}" \
  -H "Authorization: Bearer {VALID_JWT}" \
  -H "Accept-Encoding: gzip" \
  -H "X-Client-Id: probe" \
  "$URL")
echo "VALID_CODE=$CODE"
grep -iE 'content-encoding|strict-transport-security|x-frame-options|x-content-type-options|referrer-policy' "$HFILE" || true
rm -f "$HFILE"
[ "$CODE" = "200" ]
"""
        if check_p2:
            script += f"""
BAD_JWT_CODE=$(curl -sS -o /dev/null -w "%{{http_code}}" \
  -H "Authorization: Bearer {BAD_JWT}" \
  -H "Accept-Encoding: gzip" \
  "http://{self.gw}:{self.bench_port}/api/social/feed?limit=15&offset=0")
WAF_CODE=$(curl -sS -o /dev/null -w "%{{http_code}}" \
  -H "Authorization: Bearer {VALID_JWT}" \
  -H "Accept-Encoding: gzip" \
  "http://{self.gw}:{self.bench_port}/api/social/feed?q=union%20select%201,2,3")
echo "BAD_JWT_CODE=$BAD_JWT_CODE WAF_CODE=$WAF_CODE"
[ "$BAD_JWT_CODE" = "401" ]
[ "$WAF_CODE" = "403" ]
"""
        out = self.ssh(self.obs, script)
        if check_p2:
            low = out.lower()
            assert "content-encoding: gzip" in low, f"Missing gzip header:\n{out}"
            assert "x-frame-options: deny" in low, f"Missing X-Frame-Options:\n{out}"
            assert "strict-transport-security" in low, f"Missing HSTS:\n{out}"
        return out.strip()

    def run_oha_paced(self, target_rps: int, comms: list[str]) -> dict:
        target = f"http://{self.gw}:{self.bench_port}/api/social/feed?limit=15&offset=0"
        hdrs = (
            f'-H "Authorization: Bearer {VALID_JWT}" '
            f'-H "Accept-Encoding: gzip" '
            f'-H "X-Client-Id: bench-client"'
        )
        self.ssh(
            self.obs,
            f"oha -z {self.warmup}s -c {self.conns} -q {target_rps} --no-tui {hdrs} '{target}' >/dev/null",
        )
        time.sleep(0.3)
        ut0, st0, _, _ = self.sample_proc(comms)
        t0 = time.monotonic()
        raw = self.ssh(
            self.obs,
            f"oha -z {self.duration}s -c {self.conns} -q {target_rps} --latency-correction --no-tui --output-format json {hdrs} '{target}'",
        )
        wall = time.monotonic() - t0
        ut1, st1, rss_kb, pids = self.sample_proc(comms)

        doc = json.loads(raw)
        summary = doc.get("summary", {})
        pcts = doc.get("latencyPercentiles", {})
        status_dist = doc.get("statusCodeDistribution", {})
        total_reqs = sum(int(v) for v in status_dist.values()) if status_dist else int(
            round(float(summary.get("requestsPerSec", 0.0)) * float(summary.get("total", self.duration)))
        )
        ok_reqs = int(status_dist.get("200", total_reqs))
        non_2xx = max(0, total_reqs - ok_reqs)
        err_dist = doc.get("errorDistribution", {})
        socket_errs = sum(int(v) for v in err_dist.values()) if err_dist else 0

        user_s = max(0.0, (ut1 - ut0) / 100.0)
        sys_s = max(0.0, (st1 - st0) / 100.0)
        cpu_total_s = user_s + sys_s
        cpu_pct_4core = round((cpu_total_s / wall) * 100.0, 1)
        cpu_pct_of_capacity = round((cpu_total_s / (wall * self.workers)) * 100.0, 1)
        headroom_pct = round(max(0.0, 100.0 - cpu_pct_of_capacity), 1)

        return {
            "target_rps": target_rps,
            "rps": round(float(summary.get("requestsPerSec", 0.0)), 1),
            "avg_ms": round(float(summary.get("average", 0.0)) * 1000.0, 3),
            "p50_ms": round(float(pcts.get("p50", 0.0)) * 1000.0, 3),
            "p90_ms": round(float(pcts.get("p90", 0.0)) * 1000.0, 3),
            "p95_ms": round(float(pcts.get("p95", 0.0)) * 1000.0, 3),
            "p99_ms": round(float(pcts.get("p99", 0.0)) * 1000.0, 3),
            "p999_ms": round(float(pcts.get("p99.9", 0.0)) * 1000.0, 3),
            "non_2xx": non_2xx,
            "socket_errs": socket_errs,
            "total_reqs": total_reqs,
            "cpu_pct_4core": cpu_pct_4core,
            "cpu_util_pct": cpu_pct_of_capacity,
            "headroom_pct": headroom_pct,
            "user_pct": round((user_s / wall) * 100.0, 1),
            "sys_pct": round((sys_s / wall) * 100.0, 1),
            "cpu_us_per_req": round((cpu_total_s * 1e6) / max(1, total_reqs), 2),
            "rss_mb": round(rss_kb / 1024.0, 1),
            "pids": pids,
        }

    def run_wrk(self, lua_script: str, comms: list[str]) -> dict:
        target = f"http://{self.gw}:{self.bench_port}/api/social/feed?limit=15&offset=0"
        self.ssh(
            self.obs,
            f"wrk -t{self.workers} -c{self.conns} -d{self.warmup}s -s {lua_script} '{target}' >/dev/null",
        )
        time.sleep(0.3)
        ut0, st0, _, _ = self.sample_proc(comms)
        t0 = time.monotonic()
        out = self.ssh(
            self.obs,
            f"wrk -t{self.workers} -c{self.conns} -d{self.duration}s --latency -s {lua_script} '{target}'",
        )
        wall = time.monotonic() - t0
        ut1, st1, rss_kb, pids = self.sample_proc(comms)

        metrics = self.parse_wrk(out)
        user_s = max(0.0, (ut1 - ut0) / 100.0)
        sys_s = max(0.0, (st1 - st0) / 100.0)
        cpu_total_s = user_s + sys_s
        metrics["cpu_pct_4core"] = round((cpu_total_s / wall) * 100.0, 1)
        metrics["user_pct"] = round((user_s / wall) * 100.0, 1)
        metrics["sys_pct"] = round((sys_s / wall) * 100.0, 1)
        metrics["cpu_us_per_req"] = round((cpu_total_s * 1e6) / max(1, metrics["total_reqs"]), 2)
        metrics["rss_mb"] = round(rss_kb / 1024.0, 1)
        metrics["pids"] = pids
        return metrics

    def start_vanilla_nginx(self):
        self.stop_all_gateways()
        cfg = f"""
worker_processes {self.workers};
worker_rlimit_nofile 1048576;
pid /tmp/bench-fs/nginx.pid;
error_log /tmp/bench-fs/nginx-err.log error;

events {{
    worker_connections 16384;
    multi_accept on;
}}

http {{
    access_log off;
    sendfile on;
    tcp_nopush on;
    tcp_nodelay on;
    keepalive_timeout 65s;
    keepalive_requests 1000000;
    client_body_temp_path /tmp/bench-fs/client_temp;
    proxy_temp_path /tmp/bench-fs/proxy_temp;
    fastcgi_temp_path /tmp/bench-fs/fcgi_temp;
    uwsgi_temp_path /tmp/bench-fs/uwsgi_temp;
    scgi_temp_path /tmp/bench-fs/scgi_temp;

    upstream origin_pool {{
        server {self.obs}:{self.origin_port};
        keepalive 128;
        keepalive_requests 1000000;
    }}

    server {{
        listen {self.bench_port} reuseport backlog=8192;
        location / {{
            proxy_http_version 1.1;
            proxy_set_header Connection "";
            proxy_pass http://origin_pool;
        }}
    }}
}}
"""
        self.scp_content(self.gw, "/tmp/bench-fs/nginx.conf", cfg)
        self.ssh(
            self.gw,
            """
mkdir -p /tmp/bench-fs/client_temp /tmp/bench-fs/proxy_temp /tmp/bench-fs/fcgi_temp /tmp/bench-fs/uwsgi_temp /tmp/bench-fs/scgi_temp
/usr/sbin/nginx -c /tmp/bench-fs/nginx.conf
sleep 0.4
""",
        )

    def start_aurora(self, phase: str, jwt_cache_ttl: int = 0):
        self.aurora_gen += 1
        self.stop_all_gateways()
        ingress_ids, egress_ids = [], []
        ingress_plugins, egress_plugins, bg_plugins, etps = [], [], [], []

        if phase in ("P2", "P3"):
            ingress_ids = ["bench-waf", "bench-jwt", "bench-rl"]
            egress_ids = ["bench-sec-headers", "bench-compress"]
            ingress_plugins = [
                {
                    "id": "bench-waf",
                    "kind": "waf_lite",
                    "config": {
                        "max_body_bytes": 8192,
                        "patterns": ["union select", "union%20select", "or 1=1", "<script>", "../.."],
                    },
                },
                {
                    "id": "bench-jwt",
                    "kind": "jwt_auth",
                    "config": {
                        "algorithm": "HS256",
                        "assert_claims": {},
                        "cache_ttl_secs": jwt_cache_ttl,
                        "claims_to_headers": {"sub": "x-user"},
                        "clock_skew_secs": 30,
                        "mode": "internal",
                        "secret_key": JWT_SECRET,
                        "token_sources": [{"name": "authorization", "prefix": "Bearer ", "type": "header"}],
                        "validate_exp": True,
                    },
                },
                {
                    "id": "bench-rl",
                    "kind": "rate_limit",
                    "config": {
                        "algorithm": "token_bucket",
                        "burst_capacity": 500000,
                        "rate_per_second": 500000,
                    },
                },
            ]
            egress_plugins = [
                {
                    "id": "bench-sec-headers",
                    "kind": "security_headers",
                    "config": {
                        "content_security_policy": None,
                        "content_type_nosniff": True,
                        "cross_domain_policies": None,
                        "cross_origin_embedder_policy": None,
                        "cross_origin_opener_policy": None,
                        "cross_origin_resource_policy": None,
                        "frame_options": "DENY",
                        "hsts": {"enable": True, "include_subdomains": True, "max_age_secs": 31536000, "preload": False},
                        "permissions_policy": None,
                        "referrer_policy": "strict-origin-when-cross-origin",
                        "xss_protection": None,
                    },
                },
                {
                    "id": "bench-compress",
                    "kind": "response_compression",
                    "config": {
                        "algorithms": ["gzip"],
                        "brotli_level": 4,
                        "content_types": ["application/json"],
                        "gzip_level": 6,
                        "min_length_bytes": 256,
                        "zstd_level": 3,
                    },
                },
            ]

        if phase == "P3":
            etps = [
                {
                    "id": "etp-loki",
                    "kind": "loki",
                    "security": "plain",
                    "pool": {"pool_size": 4, "connect_timeout_ms": 2000, "idle_timeout_ms": 60000},
                    "settings": {"host": self.obs, "port": 3100, "protocol": "http"},
                },
                {
                    "id": "etp-tempo-otlp",
                    "kind": "otlp",
                    "security": "plain",
                    "pool": {"pool_size": 4, "connect_timeout_ms": 2000, "idle_timeout_ms": 60000},
                    "settings": {"host": self.obs, "port": 4318, "protocol": "http_protobuf"},
                },
            ]
            bg_plugins = [
                {
                    "id": "metrics-exporter",
                    "kind": "metrics_exporter",
                    "config": {
                        "targets": [
                            {
                                "auth": {"mode": "none", "password": None, "token": None, "username": None},
                                "cors": {"allow_headers": [], "allow_methods": [], "allow_origins": [], "enabled": False},
                                "listen": "0.0.0.0:19091",
                                "mode": "pull",
                                "path": "/metrics",
                                "protocol": "http",
                                "scrape": {"max_buffer_size_kb": 512, "max_concurrency": 32, "timeout_ms": 5000},
                                "tls": {"cert_file": None, "client_ca_file": None, "key_file": None, "mode": "none"},
                            }
                        ]
                    },
                },
                {
                    "id": "log-exporter",
                    "kind": "log_exporter",
                    "config": {
                        "targets": [
                            {
                                "etp_id": "etp-loki",
                                "flush_interval_ms": 500,
                                "max_batch_size": 200,
                                "mode": "etp",
                                "request_timeout_ms": 5000,
                                "service_name": "aurora-bench",
                            }
                        ]
                    },
                },
                {
                    "id": "trace-exporter",
                    "kind": "trace_exporter",
                    "config": {
                        "targets": [
                            {
                                "etp_id": "etp-tempo-otlp",
                                "flush_interval_ms": 500,
                                "max_batch_size": 200,
                                "request_timeout_ms": 5000,
                                "service_name": "aurora-bench",
                            }
                        ]
                    },
                },
            ]

        spec = {
            "version": 5,
            "release_id": self.aurora_gen,
            "generation": self.aurora_gen,
            "listeners": [{"id": "http-bench", "bind": "0.0.0.0", "port": self.bench_port, "protocol": "http", "http1": True, "http2": False, "http3": False}],
            "upstreams": [{"name": "bench-origin", "algorithm": "round_robin", "keepalive": 128, "servers": [{"addr": f"{self.obs}:{self.origin_port}", "weight": 1}]}],
            "routing": {
                "domains": [
                    {
                        "host": "*",
                        "locations": [
                            {
                                "name": "bench-api",
                                "path": "/api/social/feed",
                                "upstream": "bench-origin",
                                "priority": 100,
                                "listener_ids": ["http-bench"],
                                "ingress": ingress_ids,
                                "egress": egress_ids,
                            }
                        ],
                    }
                ]
            },
            "etps": etps,
            "ingress_plugins": ingress_plugins,
            "egress_plugins": egress_plugins,
            "background_plugins": bg_plugins,
            "routes": [
                {
                    "name": "bench-api",
                    "host": "*",
                    "path_prefix": "/api/social/feed",
                    "ingress": ingress_ids,
                    "egress": egress_ids,
                    "upstreams": ["bench-origin"],
                }
            ],
        }

        nginx_cfg = f"""
worker_processes {self.workers};
worker_rlimit_nofile 1048576;
pid /tmp/bench-fs/aurora.pid;
error_log /tmp/bench-fs/aurora-err.log error;

events {{
    worker_connections 16384;
    multi_accept on;
}}

http {{
    client_body_temp_path /var/lib/aurora/client_temp;
    proxy_temp_path /var/lib/aurora/proxy_temp;
    access_log off;
    sendfile on;
    tcp_nopush on;
    tcp_nodelay on;
    keepalive_timeout 65s;
    keepalive_requests 1000000;

    upstream bench-origin {{
        server {self.obs}:{self.origin_port};
        keepalive 128;
        keepalive_requests 1000000;
    }}

    server {{
        listen {self.bench_port} reuseport backlog=8192;
        server_name _;
        gateway on;

        location /api/social/feed {{
            proxy_http_version 1.1;
            proxy_set_header Connection "";
            proxy_pass http://bench-origin;
        }}
    }}
}}
"""
        self.scp_content(self.gw, "/tmp/bench-fs/aurora-spec.json", json.dumps(spec, indent=2))
        self.scp_content(self.gw, "/tmp/bench-fs/aurora.conf", nginx_cfg)
        self.ssh(
            self.gw,
            """
set -euo pipefail
mkdir -p /tmp/bench-fs/aurora-policy /tmp/bench-fs/aurora-routing
rm -f /dev/shm/aurora_bundle.shm
/usr/local/bin/aurora-gateway -c /tmp/bench-fs/aurora.conf
sleep 0.3
/usr/local/bin/aurora-control-worker \
  --mode local \
  --spec-file /tmp/bench-fs/aurora-spec.json \
  --policy-dir /tmp/bench-fs/aurora-policy \
  --routing-dir /tmp/bench-fs/aurora-routing \
  --gateway-bin /usr/local/bin/aurora-gateway \
  --gateway-conf /tmp/bench-fs/aurora.conf \
  --once
sleep 0.5
""",
        )

    def start_envoy(self, phase: str, jwt_cache: bool = False):
        self.stop_all_gateways()
        filters = []
        response_headers = ""
        tracing_block = ""
        access_log_block = ""
        extra_clusters = ""

        if phase in ("P2", "P3"):
            jwt_cache_yaml = (
                "                  jwt_cache_config:\n"
                "                    jwt_cache_size: 1000\n"
                if jwt_cache
                else ""
            )
            filters.append(
                """
          - name: envoy.filters.http.rbac
            typed_config:
              "@type": type.googleapis.com/envoy.extensions.filters.http.rbac.v3.RBAC
              rules:
                action: DENY
                policies:
                  waf_sqli_xss:
                    permissions:
                    - header:
                        name: ":path"
                        string_match:
                          safe_regex:
                            regex: ".*(?i)(union(%20|\\\\+|\\\\s)select|or(%20|\\\\+|\\\\s)1=1|<script>|%3cscript%3e|\\\\.\\\\./\\\\.\\\\.).*"
                    principals:
                    - any: true
"""
            )
            filters.append(
                f"""
          - name: envoy.filters.http.jwt_authn
            typed_config:
              "@type": type.googleapis.com/envoy.extensions.filters.http.jwt_authn.v3.JwtAuthentication
              providers:
                social_jwt:
                  local_jwks:
                    inline_string: '{{"keys":[{{"kty":"oct","alg":"HS256","k":"{JWK_K}"}}]}}'
                  from_headers:
                  - name: Authorization
                    value_prefix: "Bearer "
                  claim_to_headers:
                  - header_name: x-user
                    claim_name: sub
{jwt_cache_yaml}
              rules:
              - match: {{ prefix: "/api/social/feed" }}
                requires: {{ provider_name: social_jwt }}
"""
            )
            filters.append(
                """
          - name: envoy.filters.http.local_ratelimit
            typed_config:
              "@type": type.googleapis.com/envoy.extensions.filters.http.local_ratelimit.v3.LocalRateLimit
              stat_prefix: http_local_rate_limiter
              token_bucket:
                max_tokens: 500000
                tokens_per_fill: 500000
                fill_interval: 1s
              filter_enabled:
                runtime_key: local_rate_limit_enabled
                default_value: { numerator: 100, denominator: HUNDRED }
              filter_enforced:
                runtime_key: local_rate_limit_enforced
                default_value: { numerator: 100, denominator: HUNDRED }
"""
            )
            filters.append(
                """
          - name: envoy.filters.http.compressor
            typed_config:
              "@type": type.googleapis.com/envoy.extensions.filters.http.compressor.v3.Compressor
              response_direction_config:
                common_config:
                  min_content_length: 256
                  content_type: ["application/json"]
              compressor_library:
                name: text_optimized
                typed_config:
                  "@type": type.googleapis.com/envoy.extensions.compression.gzip.compressor.v3.Gzip
                  compression_level: DEFAULT_COMPRESSION
"""
            )
            response_headers = """
            response_headers_to_add:
            - header: { key: "Strict-Transport-Security", value: "max-age=31536000; includeSubDomains" }
            - header: { key: "X-Content-Type-Options", value: "nosniff" }
            - header: { key: "X-Frame-Options", value: "DENY" }
            - header: { key: "Referrer-Policy", value: "strict-origin-when-cross-origin" }
"""

        if phase == "P3":
            tracing_block = """
          generate_request_id: true
          tracing:
            random_sampling: { value: 100.0 }
            provider:
              name: envoy.tracers.opentelemetry
              typed_config:
                "@type": type.googleapis.com/envoy.config.trace.v3.OpenTelemetryConfig
                grpc_service:
                  envoy_grpc:
                    cluster_name: tempo_otlp_grpc
                  timeout: 2s
                service_name: envoy-bench
"""
            access_log_block = """
          access_log:
          - name: envoy.access_loggers.file
            typed_config:
              "@type": type.googleapis.com/envoy.extensions.access_loggers.file.v3.FileAccessLog
              path: /tmp/bench-fs/envoy-access.log
              log_format:
                json_format:
                  ts: "%START_TIME%"
                  method: "%REQ(:METHOD)%"
                  path: "%REQ(X-ENVOY-ORIGINAL-PATH?:PATH)%"
                  status: "%RESPONSE_CODE%"
                  dur_ms: "%DURATION%"
                  req_id: "%REQ(X-REQUEST-ID)%"
"""
            extra_clusters = f"""
  - name: tempo_otlp_grpc
    type: STATIC
    connect_timeout: 2s
    typed_extension_protocol_options:
      envoy.extensions.upstreams.http.v3.HttpProtocolOptions:
        "@type": type.googleapis.com/envoy.extensions.upstreams.http.v3.HttpProtocolOptions
        explicit_http_config:
          http2_protocol_options: {{}}
    load_assignment:
      cluster_name: tempo_otlp_grpc
      endpoints:
      - lb_endpoints:
        - endpoint:
            address:
              socket_address: {{ address: {self.obs}, port_value: 4317 }}
"""

        filters.append(
            """
          - name: envoy.filters.http.router
            typed_config:
              "@type": type.googleapis.com/envoy.extensions.filters.http.router.v3.Router
"""
        )

        admin_block = (
            """
admin:
  address:
    socket_address: { address: 0.0.0.0, port_value: 19091 }
"""
            if phase == "P3"
            else ""
        )

        cfg = f"""
{admin_block}
static_resources:
  listeners:
  - name: listener_http
    enable_reuse_port: true
    address:
      socket_address: {{ address: 0.0.0.0, port_value: {self.bench_port} }}
    filter_chains:
    - filters:
      - name: envoy.filters.network.http_connection_manager
        typed_config:
          "@type": type.googleapis.com/envoy.extensions.filters.network.http_connection_manager.v3.HttpConnectionManager
          stat_prefix: ingress_http
{tracing_block}
{access_log_block}
          route_config:
            name: local_route
{response_headers}
            virtual_hosts:
            - name: all
              domains: ["*"]
              routes:
              - match: {{ prefix: "/" }}
                route: {{ cluster: origin_pool }}
          http_filters:
{"".join(filters)}
  clusters:
  - name: origin_pool
    type: STATIC
    connect_timeout: 5s
    lb_policy: ROUND_ROBIN
    circuit_breakers:
      thresholds:
      - max_connections: 1024
        max_pending_requests: 16384
        max_requests: 16384
    load_assignment:
      cluster_name: origin_pool
      endpoints:
      - lb_endpoints:
        - endpoint:
            address:
              socket_address: {{ address: {self.obs}, port_value: {self.origin_port} }}
{extra_clusters}
"""
        self.scp_content(self.gw, "/tmp/bench-fs/envoy.yaml", cfg)
        self.ssh(
            self.gw,
            f"""
set -euo pipefail
rm -f /tmp/bench-fs/envoy-access.log
{self.envoy_bin} --mode validate -c /tmp/bench-fs/envoy.yaml >/dev/null
systemd-run --unit=bench-envoy --property=LimitNOFILE=1048576 \
  {self.envoy_bin} -c /tmp/bench-fs/envoy.yaml --concurrency {self.workers} --log-level error
for i in $(seq 1 30); do
  if ss -tln | grep -q ":{self.bench_port} "; then
    break
  fi
  sleep 0.2
done
""",
        )

    def start_apisix(self, phase: str):
        self.stop_all_gateways()
        obs_cfg = ""
        if phase == "P3":
            obs_cfg = f"""
plugins:
  - uri-blocker
  - jwt-auth
  - limit-req
  - response-rewrite
  - gzip
  - prometheus
  - loki-logger
  - opentelemetry
plugin_attr:
  prometheus:
    export_addr:
      ip: "0.0.0.0"
      port: 19091
    export_uri: /metrics
  opentelemetry:
    resource:
      service.name: apisix-bench
    collector:
      address: {self.obs}:4318
      request_timeout: 3
    batch_span_processor:
      drop_on_queue_full: true
      max_queue_size: 4096
      batch_timeout: 1
      inactive_timeout: 1
      max_export_batch_size: 200
"""

        config_yaml = f"""
apisix:
  node_listen:
    - {self.bench_port}
  enable_ipv6: false
  enable_control: false
  enable_reuseport: true
deployment:
  role: data_plane
  role_data_plane:
    config_provider: yaml
nginx_config:
  worker_processes: {self.workers}
  worker_rlimit_nofile: 1048576
  event:
    worker_connections: 16384
  http:
    enable_access_log: false
    keepalive_timeout: 65s
{obs_cfg}
"""

        plugins, consumers = {}, []
        if phase in ("P2", "P3"):
            consumers = [
                {
                    "username": "alice",
                    "plugins": {"jwt-auth": {"key": "alice-key", "secret": JWT_SECRET, "algorithm": "HS256"}},
                }
            ]
            plugins = {
                "uri-blocker": {
                    "block_rules": [
                        "(?i)union(%20|\\s|\\+)select",
                        "(?i)or(%20|\\s|\\+)1=1",
                        "(?i)<script>",
                        "\\.\\./\\.\\.",
                    ],
                    "rejected_code": 403,
                },
                "jwt-auth": {},
                "limit-req": {"rate": 500000, "burst": 500000, "key": "remote_addr", "rejected_code": 429},
                "response-rewrite": {
                    "headers": {
                        "set": {
                            "Strict-Transport-Security": "max-age=31536000; includeSubDomains",
                            "X-Content-Type-Options": "nosniff",
                            "X-Frame-Options": "DENY",
                            "Referrer-Policy": "strict-origin-when-cross-origin",
                        }
                    }
                },
                "gzip": {"types": ["application/json"], "min_length": 256, "comp_level": 6},
            }

        if phase == "P3":
            plugins["prometheus"] = {"prefer_name": True}
            plugins["loki-logger"] = {
                "endpoint_addrs": [f"http://{self.obs}:3100"],
                "endpoint_uri": "/loki/api/v1/push",
                "log_labels": {"app": "apisix-bench"},
                "batch_max_size": 200,
                "inactive_timeout": 1,
                "buffer_duration": 1,
                "drop_limit": 4096,
            }
            plugins["opentelemetry"] = {"sampler": {"name": "always_on"}}

        routes_doc = {
            "consumers": consumers,
            "routes": [
                {
                    "id": "bench-api",
                    "name": "bench-api",
                    "uri": "/api/social/feed*",
                    "plugins": plugins,
                    "upstream": {
                        "type": "roundrobin",
                        "nodes": {f"{self.obs}:{self.origin_port}": 1},
                        "keepalive_pool": {"size": 128, "idle_timeout": 60, "requests": 1000000},
                    },
                }
            ],
        }

        self.scp_content(self.gw, "/tmp/bench-fs/apisix/conf/config.yaml", config_yaml)
        self.scp_content(self.gw, "/tmp/bench-fs/apisix/conf/apisix.yaml", json.dumps(routes_doc, indent=2) + "\n#END\n")
        self.ssh(
            self.gw,
            """
set -euo pipefail
mkdir -p /tmp/bench-fs/apisix/logs /tmp/bench-fs/apisix/conf
cp -f /tmp/bench-fs/apisix/conf/config.yaml /usr/local/apisix/conf/config.yaml
cp -f /tmp/bench-fs/apisix/conf/apisix.yaml /usr/local/apisix/conf/apisix.yaml
apisix stop 2>/dev/null || true
sleep 0.3
apisix start
sleep 0.9
""",
        )


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Dual-KVM multi-gateway comparison harness for COMPARE.md")
    p.add_argument("--gw", default="192.168.122.10", help="SUT gateway VM IP")
    p.add_argument("--obs", default="192.168.122.20", help="Auxiliary load/origin/observability VM IP")
    p.add_argument("--ssh-user", default="ubuntu", help="SSH username for both VMs")
    p.add_argument("--bench-port", type=int, default=8085, help="Gateway benchmark listen port")
    p.add_argument("--origin-port", type=int, default=18080, help="Fast NGINX origin port on --obs")
    p.add_argument("--workers", type=int, default=4, help="Worker / thread count per gateway and wrk")
    p.add_argument("--connections", type=int, default=128, help="Concurrent wrk connections")
    p.add_argument("--duration", type=int, default=15, help="Measured wrk duration in seconds")
    p.add_argument("--warmup", type=int, default=4, help="Warmup wrk duration in seconds")
    p.add_argument("--envoy-bin", default="/opt/bench/envoy-1.40", help="Path to Envoy binary on --gw")
    p.add_argument("--mode", choices=["headroom", "saturation"], default="headroom", help="Benchmark mode: open-loop fixed-rate headroom (oha) or closed-loop saturation (wrk)")
    p.add_argument("--steady-rps", type=int, default=6000, help="Steady production target RPS for --mode headroom")
    p.add_argument("--peak-rps", type=int, default=9000, help="Peak headroom target RPS for --mode headroom")
    p.add_argument("--out", default="/tmp/compare_results.json", help="Output JSON checkpoint path")
    p.add_argument("--resume", action="store_true", help="Resume from existing --out JSON checkpoint")
    return p.parse_args()


def main():
    args = parse_args()
    runner = Runner(args)

    if args.resume and os.path.exists(args.out):
        with open(args.out) as f:
            results = json.load(f)
        print(f"Resuming from {args.out} ({len(results.get('runs', {}))} completed passes)")
    else:
        results = {
            "meta": {
                "gw": args.gw,
                "obs": args.obs,
                "workers": args.workers,
                "wrk": f"-t{args.workers} -c{args.connections} -d{args.duration}s",
                "payload_bytes": len(runner.build_origin_payload()),
            },
            "runs": {},
        }

    runner.ssh(args.obs, "systemctl stop aurora-social-sim 2>/dev/null || true", check=False)
    runner.ssh(
        args.gw,
        """
set -euo pipefail
mkdir -p /tmp/bench-fs
if [ -f /dev/shm/aurora_bundle.shm ]; then
  cp -f /dev/shm/aurora_bundle.shm /tmp/bench-fs/aurora_bundle.shm.backup
fi
cp -f /usr/local/apisix/conf/config.yaml /tmp/bench-fs/apisix-config.backup.yaml 2>/dev/null || true
systemctl stop aurora-worker-live aurora-gateway-live 2>/dev/null || true
pkill -x aurora-control-worker 2>/dev/null || true
""",
    )

    try:
        payload_len = runner.setup_origin()
        results["meta"]["payload_bytes"] = payload_len
        runner.setup_wrk_scripts()

        if args.mode == "headroom":
            s_rps = args.steady_rps
            p_rps = args.peak_rps
            headroom_plan = [
                (f"nginx_p1_{s_rps}", f"Vanilla NGINX (P1 Raw @ {s_rps} RPS)", runner.start_vanilla_nginx, ["nginx"], False, s_rps),
                (f"aurora_p1_{s_rps}", f"Aurora (P1 Raw @ {s_rps} RPS)", lambda: runner.start_aurora("P1"), ["aurora-gateway"], False, s_rps),
                (f"aurora_p2_{s_rps}", f"Aurora (P2 5-Plugin Uncached JWT @ {s_rps} RPS)", lambda: runner.start_aurora("P2", 0), ["aurora-gateway"], True, s_rps),
                (f"aurora_p3_{s_rps}", f"Aurora (P3 Full Prod + ETP + Obs @ {s_rps} RPS)", lambda: runner.start_aurora("P3", 0), ["aurora-gateway"], True, s_rps),
                (f"aurora_p3_{p_rps}", f"Aurora (P3 Full Prod + ETP + Obs @ {p_rps} RPS)", lambda: runner.start_aurora("P3", 0), ["aurora-gateway"], True, p_rps),
                (f"aurora_p3_jwtc_{p_rps}", f"Aurora (P3 Full Prod + JWT Cache @ {p_rps} RPS)", lambda: runner.start_aurora("P3", 300), ["aurora-gateway"], True, p_rps),
                (f"envoy_p1_{s_rps}", f"Envoy 1.40.2 (P1 Raw @ {s_rps} RPS)", lambda: runner.start_envoy("P1"), ["envoy-1.40"], False, s_rps),
                (f"envoy_p2_{s_rps}", f"Envoy 1.40.2 (P2 5-Plugin Uncached JWT @ {s_rps} RPS)", lambda: runner.start_envoy("P2", False), ["envoy-1.40"], True, s_rps),
                (f"envoy_p3_{s_rps}", f"Envoy 1.40.2 (P3 Full Prod + Obs @ {s_rps} RPS)", lambda: runner.start_envoy("P3", False), ["envoy-1.40"], True, s_rps),
                (f"envoy_p3_{p_rps}", f"Envoy 1.40.2 (P3 Full Prod + Obs @ {p_rps} RPS)", lambda: runner.start_envoy("P3", False), ["envoy-1.40"], True, p_rps),
                (f"envoy_p3_jwtc_{p_rps}", f"Envoy 1.40.2 (P3 Full Prod + JWT Cache @ {p_rps} RPS)", lambda: runner.start_envoy("P3", True), ["envoy-1.40"], True, p_rps),
                (f"apisix_p1_{s_rps}", f"APISIX 3.21 (P1 Raw @ {s_rps} RPS)", lambda: runner.start_apisix("P1"), ["openresty", "nginx"], False, s_rps),
                (f"apisix_p2_{s_rps}", f"APISIX 3.21 (P2 5-Plugin Uncached JWT @ {s_rps} RPS)", lambda: runner.start_apisix("P2"), ["openresty", "nginx"], True, s_rps),
                (f"apisix_p3_{s_rps}", f"APISIX 3.21 (P3 Full Prod + Obs @ {s_rps} RPS)", lambda: runner.start_apisix("P3"), ["openresty", "nginx"], True, s_rps),
                (f"apisix_p3_{p_rps}", f"APISIX 3.21 (P3 Full Prod + Obs @ {p_rps} RPS)", lambda: runner.start_apisix("P3"), ["openresty", "nginx"], True, p_rps),
            ]
            for key, label, starter, comms, check_p2, target_rps in headroom_plan:
                if args.resume and key in results["runs"]:
                    print(f">>> [{key}] skipped (cached)")
                    continue
                print(f"\n>>> [{key}] {label}")
                starter()
                probe_out = runner.probe_functional(check_p2)
                print("  probe OK:", " | ".join(probe_out.splitlines()[:4]))
                m = runner.run_oha_paced(target_rps, comms)
                results["runs"][key] = {"label": label, **m}
                print(
                    f"  RPS={m['rps']:.1f}/{target_rps}  p50={m['p50_ms']}ms  p99={m['p99_ms']}ms  p99.9={m['p999_ms']}ms  "
                    f"CPU={m['cpu_util_pct']}% (headroom={m['headroom_pct']}%, {m['cpu_us_per_req']} us/req)  RSS={m['rss_mb']}MB  non2xx={m['non_2xx']}  err={m['socket_errs']}"
                )
                with open(args.out, "w") as f:
                    json.dump(results, f, indent=2)
        else:
            plan = [
                ("nginx_p1", "Vanilla NGINX (P1 Raw)", runner.start_vanilla_nginx, ["nginx"], False, "/tmp/bench-origin/wrk_clean.lua"),
                ("aurora_p1", "Aurora (P1 Raw 0-plugin)", lambda: runner.start_aurora("P1"), ["aurora-gateway"], False, "/tmp/bench-origin/wrk_clean.lua"),
                ("aurora_p2", "Aurora (P2 5-Plugin Uncached JWT)", lambda: runner.start_aurora("P2", 0), ["aurora-gateway"], True, "/tmp/bench-origin/wrk_clean.lua"),
                ("aurora_p2_jwtcache", "Aurora (P2 5-Plugin + JWT Cache)", lambda: runner.start_aurora("P2", 300), ["aurora-gateway"], True, "/tmp/bench-origin/wrk_clean.lua"),
                ("aurora_p3", "Aurora (P3 Full Prod + ETP + Obs)", lambda: runner.start_aurora("P3", 0), ["aurora-gateway"], True, "/tmp/bench-origin/wrk_clean.lua"),
                ("aurora_p3_jwtcache", "Aurora (P3 Full Prod + ETP + Obs + JWT Cache)", lambda: runner.start_aurora("P3", 300), ["aurora-gateway"], True, "/tmp/bench-origin/wrk_clean.lua"),
                ("aurora_p4_mixed", "Aurora (P4 Mixed Traffic + Attacks)", lambda: runner.start_aurora("P3", 300), ["aurora-gateway"], True, "/tmp/bench-origin/wrk_mixed.lua"),
                ("envoy_p1", "Envoy (P1 Raw)", lambda: runner.start_envoy("P1"), ["envoy-1.40"], False, "/tmp/bench-origin/wrk_clean.lua"),
                ("envoy_p2", "Envoy (P2 5-Plugin Uncached JWT)", lambda: runner.start_envoy("P2", False), ["envoy-1.40"], True, "/tmp/bench-origin/wrk_clean.lua"),
                ("envoy_p2_jwtcache", "Envoy (P2 5-Plugin + JWT Cache)", lambda: runner.start_envoy("P2", True), ["envoy-1.40"], True, "/tmp/bench-origin/wrk_clean.lua"),
                ("envoy_p3", "Envoy (P3 Full Prod + Obs)", lambda: runner.start_envoy("P3", False), ["envoy-1.40"], True, "/tmp/bench-origin/wrk_clean.lua"),
                ("envoy_p3_jwtcache", "Envoy (P3 Full Prod + Obs + JWT Cache)", lambda: runner.start_envoy("P3", True), ["envoy-1.40"], True, "/tmp/bench-origin/wrk_clean.lua"),
                ("envoy_p4_mixed", "Envoy (P4 Mixed Traffic + Attacks)", lambda: runner.start_envoy("P3", True), ["envoy-1.40"], True, "/tmp/bench-origin/wrk_mixed.lua"),
                ("apisix_p1", "APISIX (P1 Raw)", lambda: runner.start_apisix("P1"), ["openresty", "nginx"], False, "/tmp/bench-origin/wrk_clean.lua"),
                ("apisix_p2", "APISIX (P2 5-Plugin Uncached JWT)", lambda: runner.start_apisix("P2"), ["openresty", "nginx"], True, "/tmp/bench-origin/wrk_clean.lua"),
                ("apisix_p3", "APISIX (P3 Full Prod + Obs)", lambda: runner.start_apisix("P3"), ["openresty", "nginx"], True, "/tmp/bench-origin/wrk_clean.lua"),
                ("apisix_p4_mixed", "APISIX (P4 Mixed Traffic + Attacks)", lambda: runner.start_apisix("P3"), ["openresty", "nginx"], True, "/tmp/bench-origin/wrk_mixed.lua"),
            ]

            for key, label, starter, comms, check_p2, lua_path in plan:
                if args.resume and key in results["runs"]:
                    print(f">>> [{key}] skipped (cached)")
                    continue
                print(f"\n>>> [{key}] {label}")
                starter()
                probe_out = runner.probe_functional(check_p2)
                print("  probe OK:", " | ".join(probe_out.splitlines()[:4]))
                m = runner.run_wrk(lua_path, comms)
                results["runs"][key] = {"label": label, **m}
                print(
                    f"  RPS={m['rps']:.1f}  p50={m['p50_ms']}ms  p99={m['p99_ms']}ms  "
                    f"CPU={m['cpu_pct_4core']}% ({m['cpu_us_per_req']} us/req)  RSS={m['rss_mb']}MB  non2xx={m['non_2xx']}  err={m['socket_errs']}"
                )
                with open(args.out, "w") as f:
                    json.dump(results, f, indent=2)
    finally:
        runner.stop_all_gateways()
        runner.ssh(
            args.gw,
            f"""
set +e
apisix stop 2>/dev/null || true
if [ -f /tmp/bench-fs/aurora_bundle.shm.backup ]; then
  cp -f /tmp/bench-fs/aurora_bundle.shm.backup /dev/shm/aurora_bundle.shm
fi
if [ -f /tmp/bench-fs/apisix-config.backup.yaml ]; then
  cp -f /tmp/bench-fs/apisix-config.backup.yaml /usr/local/apisix/conf/config.yaml
fi
rm -rf /tmp/bench-fs
if [ -f /etc/aurora/nginx.conf ]; then
  systemd-run --unit=aurora-gateway-live --description="Aurora Gateway Dataplane" \
    /usr/local/bin/aurora-gateway -c /etc/aurora/nginx.conf -g "daemon off;"
  sleep 1
  if [ -f /etc/aurora/sync.token ]; then
    TOKEN=$(cat /etc/aurora/sync.token)
    systemd-run --unit=aurora-worker-live --description="Aurora Control Worker" \
      /usr/local/bin/aurora-control-worker \
      --mode control-plane \
      --controller-url http://{args.obs}:8080 \
      --hostname velda-gw \
      --auth-token "$TOKEN" \
      --gateway-bin /usr/local/bin/aurora-gateway \
      --gateway-conf /etc/aurora/nginx.conf \
      --policy-dir /var/lib/aurora-policy \
      --routing-dir /var/lib/aurora-routing
  fi
fi
""",
            check=False,
        )
        runner.ssh(
            args.obs,
            """
set +e
if [ -f /tmp/bench-origin/nginx.pid ]; then
  kill $(cat /tmp/bench-origin/nginx.pid) 2>/dev/null || true
fi
rm -rf /tmp/bench-origin
systemctl start aurora-social-sim 2>/dev/null || true
""",
            check=False,
        )

    print(f"\nBenchmark complete: {args.out}")


if __name__ == "__main__":
    main()
