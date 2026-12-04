# Multi-Gateway Production Stack Comparison (`COMPARE.md`)

Empirical dual-KVM comparison of **Aurora API Gateway** (`nginx/1.30.4` + Rust FFI dataplane + `zlib-rs` SIMD gzip + ETP), **Envoy `1.40.2`**, **Apache APISIX `3.21.0`** (`openresty/1.31.9.1`), and **Vanilla NGINX `1.31.10`** under progressive production business plugins, ETP networking, and full 3-signal observability.

Measurements cover **both**:
1. **Production Headroom Operating Points (Primary — Open-Loop Fixed Rate via `oha 1.16.0 --latency-correction`)**: Evaluates gateways with deliberate CPU headroom (never saturating 100% CPU), measuring true non-queued latency (`p50`/`p99`/`p99.9`), CPU utilization, remaining CPU headroom, and exact per-layer CPU cost (`µs/req`).
2. **Closed-Loop Saturation Ceilings (Boundary — `wrk -t4 -c128`)**: Measures maximum throughput limits and 20% attack-storm rejection capacity.

---

## Testbed & Methodology

- **Topology**: 2 isolated KVM guests on `virbr0` (host CPU: Intel Core i5-11400H @ 2.70 GHz):
  - `VM_SUT` (`192.168.122.10`, 4 vCPUs, 3.8 GiB RAM): runs one native Linux gateway at a time on `:8085` (**4 workers/threads**, `nofile = 1048576`, `reuseport`, upstream keepalive `128`).
  - `VM_AUX` (`192.168.122.20`, 4 vCPUs, 5.8 GiB RAM): runs `oha 1.16.0` / `wrk`, a 4-worker NGINX fast origin (`:18080`) returning a static **2,988-byte `application/json`** social feed payload, **Grafana Loki `3.3.2`** (`:3100`), and **Grafana Tempo `2.6.1`** (`:4317` gRPC / `:4318` HTTP).
- **Pre-Measurement Functional Probe**: Before every timed pass, the harness asserts HTTP `200`, `Content-Encoding: gzip`, all four security headers (`HSTS`, `X-Content-Type-Options`, `X-Frame-Options`, `Referrer-Policy`), HTTP `401` on tampered HS256 JWT, and HTTP `403` on SQLi query (`?q=union%20select%201,2,3`).
- **Phases**:
  - **P1 (Raw Pass-Through)**: Minimal HTTP/1.1 reverse proxy, 0 plugins, 0 observability, access log off.
  - **P2 (5 Business Plugins)**: `WAF` (SQLi/XSS/traversal) + `JWT HS256` verification & `x-user` injection + `Rate Limit` (`500,000 req/s` ceiling so 100% traverse the full stack) + `Security Headers` + `Gzip` (level 6 on 2,988 B JSON).
  - **P3 (Full Production Stack)**: `P2` + **Prometheus Metrics** + **Structured Access Logs** (Aurora ETP → Loki `:3100`, APISIX `loki-logger` → Loki `:3100`, Envoy async JSON file log) + **100%-sampled OTLP Traces** (Aurora ETP → Tempo `:4318`, Envoy OTLP/gRPC → Tempo `:4317`, APISIX `opentelemetry` → Tempo `:4318`).
- **Reproduce**:

```bash
# Primary open-loop headroom comparison (6,000 RPS steady & 9,000 RPS peak)
python3 scripts/bench_compare.py --mode headroom --steady-rps 6000 --peak-rps 9000

# Closed-loop saturation ceiling comparison
python3 scripts/bench_compare.py --mode saturation
```

---

## 1. Production Headroom Comparison — Open-Loop Fixed Rate (Primary)

`oha -z 15s -c 128 -q <rate> --latency-correction` (after `4s` warmup). CPU utilization is expressed as `%` of total 4-vCPU capacity (`100% = all 4 cores saturated`); **CPU Headroom = `100% - CPU Util`**.

### 1A. Steady Production Load (`6,000 req/s` — P1 → P2 → P3, Uncached HS256 JWT)

| Metric | Vanilla NGINX 1.31.10 | Aurora API Gateway | Envoy 1.40.2 | Apache APISIX 3.21.0 |
| --- | ---: | ---: | ---: | ---: |
| **P1 — Raw Pass-Through @ 6,000 req/s** | | | | |
| Achieved RPS / Non-2xx | 5,998.6 / 0 | 5,999.0 / 0 | 5,997.7 / 0 | 5,998.9 / 0 |
| CPU Util / **Headroom Free** | 9.2% / **90.8%** | 9.9% / **90.1%** | 25.4% / **74.6%** | 15.6% / **84.4%** |
| CPU Cost (µs/req) | 62.00 | 67.12 | 171.89 | 105.68 |
| Latency p50 / p99 / p99.9 (ms) | 0.41 / 1.65 / 4.87 | 0.41 / 1.84 / 5.34 | 0.87 / 4.91 / 13.26 | 0.48 / 2.05 / 10.79 |
| Total RSS (MiB) | 51.2 | 64.8 | 70.1 | 230.5 |
| **P2 — 5 Business Plugins @ 6,000 req/s** | | | | |
| Achieved RPS / Non-2xx | — | 5,998.8 / 0 | 5,998.5 / 0 | 5,998.7 / 0 |
| CPU Util / **Headroom Free** | — | 17.7% / **82.3%** (+7.8 pp) | 38.8% / **61.2%** (+13.4 pp) | 32.8% / **67.2%** (+17.2 pp) |
| CPU Cost (µs/req & Δ vs P1) | — | 119.78 (+52.66) | 263.01 (+91.12) | 221.57 (+115.89) |
| Latency p50 / p99 / p99.9 (ms) | — | 0.48 / 2.30 / 6.38 | 1.23 / 3.98 / 10.22 | 0.78 / 7.62 / 20.02 |
| Total RSS (MiB) | — | 74.2 | 75.8 | 247.8 |
| **P3 — Full Prod (P2 + ETP + 3-Signal Obs) @ 6,000 req/s** | | | | |
| Achieved RPS / Non-2xx | — | 5,998.5 / 0 | 5,999.0 / 0 | 5,999.0 / 0 |
| CPU Util / **Headroom Free** | — | 17.4% / **82.6%** (P2: -0.3 pp) | 56.5% / **43.5%** (P2: +17.7 pp) | 46.6% / **53.4%** (P2: +13.8 pp) |
| CPU Cost (µs/req & Δ vs P2) | — | 117.79 (-1.99) | 381.80 (+118.79) | 315.57 (+94.00) |
| Latency p50 / p99 / p99.9 (ms) | — | 0.47 / 2.76 / 7.97 | 1.68 / 17.03 / 44.74 | 0.98 / 13.56 / 41.66 |
| Total RSS (MiB) | — | 91.1 | 86.0 | 189.3 |

### 1B. Peak Production Load (`9,000 req/s` — P3 Full Prod Stack)

| Metric | Aurora API Gateway | Envoy 1.40.2 | Apache APISIX 3.21.0 |
| --- | ---: | ---: | ---: |
| **P3 Uncached HS256 JWT @ 9,000 req/s** | | | |
| Achieved RPS / Non-2xx | 8,996.0 / 0 | 8,996.3 / 0 | 8,997.5 / 0 |
| CPU Util / **Headroom Free** | 24.8% / **75.2%** | 86.2% / **13.8%** | 73.1% / **26.9%** |
| CPU Cost (µs/req) | 111.86 | 389.12 | 330.33 |
| Latency p50 / p99 / p99.9 (ms) | 0.61 / 3.16 / 7.97 | 6.55 / 124.33 / 133.38 | 1.65 / 11.01 / 19.22 |
| Total RSS (MiB) | 92.7 | 89.6 | 195.6 |
| **P3 + Built-in JWT Cache @ 9,000 req/s** | | | |
| Achieved RPS / Non-2xx | 8,998.1 / 0 | 8,990.5 / 0 | — *(no built-in JWT cache)* |
| CPU Util / **Headroom Free** | 23.7% / **76.3%** | 79.3% / **20.7%** | — |
| CPU Cost (µs/req) | 107.11 | 358.74 | — |
| Latency p50 / p99 / p99.9 (ms) | 0.58 / 2.65 / 5.30 | 4.34 / 73.73 / 86.21 | — |
| Total RSS (MiB) | 96.9 | 89.8 | — |

### Sources of Measurement Variance / Error (Section 1)

1. **Small transient `oha` keepalive resets**: Across `90,000–135,000` requests per 15 s pass, `oha` recorded `1–21` keepalive EOF resets (`0.001%–0.016%`, and `84` = `0.062%` on Envoy cached 9k) when connections rotated; zero `4xx`/`5xx` HTTP responses occurred.
2. **P2 → P3 CPU overlap on Aurora at 6,000 RPS**: Because `aurora-shadow-{id}` runs at `SCHED_IDLE` while `>82%` of vCPU capacity is idle, `119.78 µs/req` (P2) vs `117.79 µs/req` (P3) lies within `~1.7%` KVM host turbo/frequency variance.
3. **P3 access log transport asymmetry**: Aurora (`log_exporter` ETP) and APISIX (`loki-logger`) ship logs over HTTP to Loki `:3100`; Envoy `1.40.2` uses async JSON file logging (`/tmp/bench-fs/envoy-access.log`) because Envoy's OTLP access logger is gRPC-only whereas Loki exposes OTLP HTTP (`/otlp/v1/logs`).

---

## 2. Closed-Loop Saturation Ceilings & Mixed Attack Storm (Boundary)

`wrk -t4 -c128 -d15s --latency` (after `4s` warmup). Measures maximum single-node throughput limits and 20% attack-storm rejection capacity.

| Metric | Vanilla NGINX 1.31.10 | Aurora API Gateway | Envoy 1.40.2 | Apache APISIX 3.21.0 |
| --- | ---: | ---: | ---: | ---: |
| **P1 — Raw Pass-Through (Ceiling)** | | | | |
| Throughput (req/s) | 45,761.1 | 41,972.2 | 21,083.9 | 30,472.0 |
| Latency p50 / p99 (ms) | 2.43 / 9.66 | 2.65 / 9.95 | 5.80 / 11.35 | 3.73 / 11.03 |
| CPU Util (of 4 vCPU) / µs/req | 60.4% / 53.42 | 63.2% / 60.96 | 96.8% / 186.04 | 91.7% / 122.01 |
| **P2 — 5 Business Plugins (Uncached / JWT Cache)** | | | | |
| Throughput Uncached (req/s & Δ vs P1) | — | 29,271.9 (-30.3%) | 13,206.9 (-37.4%) | 14,206.5 (-53.4%) |
| Throughput w/ JWT Cache (req/s & Δ vs P1) | — | 28,196.2 (-32.8%) | 15,195.0 (-27.9%) | — |
| Latency p50 / p99 Uncached (ms) | — | 4.33 / 9.31 | 9.25 / 15.79 | 8.37 / 20.70 |
| CPU Cost Uncached (µs/req) / RSS (MiB) | — | 134.05 / 75.0 | 302.03 / 88.0 | 281.08 / 252.4 |
| **P3 — Full Prod (Uncached / JWT Cache)** | | | | |
| Throughput Uncached (req/s & Δ vs P2) | — | 25,322.8 (-13.5%) | 10,418.7 (-21.1%) | 11,525.1 (-18.9%) |
| Throughput w/ JWT Cache (req/s & Δ vs P2c) | — | 26,313.3 (-6.7%) | 11,193.0 (-26.3%) | — |
| Latency p50 / p99 Uncached (ms) | — | 4.60 / 13.16 | 12.07 / 18.05 | 10.33 / 28.00 |
| CPU Cost Uncached (µs/req) / RSS (MiB) | — | 134.81 / 108.8 | 381.17 / 89.8 | 345.98 / 187.6 |
| **P4 — Mixed Prod (80% 200 Gzip + 10% 401 + 10% 403 on P3)** | | | | |
| Throughput (req/s) | — | 28,974.0 | 12,082.5 | 12,198.5 |
| Latency p50 / p99 (ms) | — | 3.98 / 12.71 | 10.94 / 18.70 | 10.08 / 24.70 |
| Blocked 401/403 (exact 20%) / Socket errs | — | 87,404 / 0 | 36,343 / 0 | 36,689 / 0 |

### Sources of Measurement Variance / Error (Section 2)

1. **Aurora SIMD codecs (`zlib-rs` + TLS `Compress` / `zstd::bulk::Compressor` reuse)**: Aurora's `response_compression` uses `flate2` with `zlib-rs` (runtime AVX2/SSE4.2/PCLMULQDQ SIMD) and thread-local reusable `Compress` / `ZSTD_CCtx` state, strictly capped at 256-bit AVX2 (`target-cpu=x86-64-v3`, zero AVX-512 `zmm` instructions in Aurora crates to avoid CPU frequency throttling).
2. **Auxiliary VM load bound on high-RPS passes**: In P1 (NGINX `60.4%` SUT CPU, Aurora `63.2%` SUT CPU), Aurora P3/P4 (`67%–84%` SUT CPU), and Aurora HTTP Cache (`71%–75%` SUT CPU at `90k–100k RPS`), `VM_AUX` (`wrk` + origin + Loki + Tempo on 4 vCPUs) becomes a partial ceiling alongside SUT CPU.
3. **Tempo service label check**: Tempo (`:3200/api/search`) confirmed ingested traces for `aurora-bench` (`:4318`) and `envoy-bench` (`:4317`); APISIX standalone `opentelemetry` exported spans to `:4318` under its default service name rather than `apisix-bench`.

---

## 3. Zstd Level 3 Saturation (`wrk -t4 -c128 -d15s`, On-the-Fly, No Cache)

Same 2,988 B JSON payload (`2,988 B -> 401–407 B` Zstd Level 3, `Accept-Encoding: zstd`), 4 vCPU SUT, full P2/P3 business and observability pipelines. *(APISIX 3.21.0 and stock Debian NGINX do not ship a native Zstd response compression module.)*

| Scenario | Gateway | RPS | p50 | p99 | CPU (400% max) | CPU / req | RSS | Ratio vs Envoy |
|---|---|---:|---:|---:|---:|---:|---:|---|
| **P2** (5 plugins, Uncached HS256) | **Aurora (`zstd::bulk::Compressor` TLS)** | **34,419.6** | **3.13 ms** | **9.73 ms** | 352.3% | **103.58 µs** | 77 MB | **3.00×** |
| **P2** (5 plugins, Uncached HS256) | Envoy 1.40.2 (native C++ libzstd) | 11,486.6 | 11.01 ms | 16.97 ms | 392.0% | 345.91 µs | 141 MB | 1.00× |
| **P3** (Full Prod + Obs, Uncached HS256) | **Aurora (`zstd::bulk::Compressor` TLS)** | **26,294.8** | **4.41 ms** | **13.97 ms** | 266.0% | **102.49 µs** | 108 MB | **3.00×** |
| **P3** (Full Prod + Obs, Uncached HS256) | Envoy 1.40.2 | 8,770.5 | 13.98 ms | 24.16 ms | 392.7% | 453.43 µs | 154 MB | 1.00× |
| **P3 + JWT Cache** | **Aurora (`zstd::bulk::Compressor` TLS)** | **29,250.6** | **3.94 ms** | **12.42 ms** | 254.3% | **88.01 µs** | 113 MB | **3.17×** |
| **P3 + JWT Cache** | Envoy 1.40.2 | 9,230.4 | 13.11 ms | 24.36 ms | 391.7% | 430.14 µs | 138 MB | 1.00× |

---

## 4. Full Production P3 + In-RAM HTTP Cache (`wrk -t4 -c128 -d15s`)

Origin serves the 2,988 B JSON feed with `Cache-Control: public, max-age=300`. Every gateway was verified via functional probe to return **100% Cache HIT** (`X-Cache: HIT` / `Age` / `Apisix-Cache-Status: HIT` / `X-Cache-Status: HIT`), valid `Content-Encoding` (`gzip` or `zstd`), and active WAF (`403`) + JWT (`401`) on all P3 gateways.

| Gateway & Cache Mode | Encoding (Wire) | RPS | p50 | p99 | CPU (400% max) | CPU / req | RSS | Ratio |
|---|---|---:|---:|---:|---:|---:|---:|---|
| **Aurora P3 + `http_cache` (`async_precompression`) + JWT Cache** | **Gzip (427 B)** | **100,399.7** | **0.88 ms** | **5.71 ms** | 289.6% | **29.26 µs** | 143 MB | **7.20× Envoy Gzip** |
| **Aurora P3 + `http_cache` (`async_precompression`) + JWT Cache** | **Zstd (407 B)** | **99,026.2** | **0.93 ms** | **5.89 ms** | 284.7% | **29.16 µs** | 157 MB | **8.02× Envoy Zstd** |
| **Aurora P3 + `http_cache` (`async_precompression`, Uncached JWT)** | **Gzip (427 B)** | **89,766.4** | **1.02 ms** | **6.11 ms** | 286.7% | **32.38 µs** | 151 MB | **6.59× Envoy · 7.51× APISIX** |
| Vanilla NGINX (`proxy_cache` `/dev/shm` + Gzip L6, 0 plugins) | Gzip (413 B) | 54,499.8 | 2.10 ms | 3.88 ms | 393.7% | 73.27 µs | 61 MB | *(no WAF/JWT/RL/Obs)* |
| Envoy 1.40.2 P3 + `SimpleHttpCache` (+ JWT Cache) | Gzip (417 B) | 13,949.7 | 8.60 ms | 14.90 ms | 392.6% | 285.46 µs | 101 MB | 1.00× |
| Envoy 1.40.2 P3 + `SimpleHttpCache` (Uncached JWT) | Gzip (417 B) | 13,613.9 | 9.08 ms | 12.94 ms | 393.6% | 293.17 µs | 95 MB | 1.00× |
| Envoy 1.40.2 P3 + `SimpleHttpCache` (+ JWT Cache) | Zstd (401 B) | 12,347.4 | 10.40 ms | 14.83 ms | 392.5% | 322.57 µs | 257 MB | 1.00× |
| APISIX 3.21.0 P3 + `proxy-cache` memory (Uncached JWT) | Gzip (413 B) | 11,954.0 | 9.80 ms | 27.74 ms | 391.8% | 332.76 µs | 204 MB | 1.00× |

- **Why Aurora P3 + HTTP Cache surpasses even 0-plugin Vanilla NGINX (`100.4k` vs `54.5k RPS`)**: On the initial cache MISS, Aurora's `http_cache_store` dispatches `async_precompression` onto its `SCHED_IDLE` shadow worker to pre-encode `gzip`, `br`, and `zstd` variants once and pin them behind a single `Arc<CachedMeta>` + `Arc<[u8]>`. Every subsequent HIT serves pre-compressed bytes directly from RAM with **zero compression CPU and zero upstream RTT** (while still executing WAF, JWT, Rate Limit, and ETP observability), whereas NGINX, Envoy, and APISIX re-compress on every HIT.
