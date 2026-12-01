# Performance Benchmark Report: Request Mirroring Plugin (`request_mirror`)

This document presents the isolated native-Linux KVM empirical evaluation, `perf stat` hardware PMU analysis, failure-isolation resilience benchmarks, and `x86-64-v3` release assembly audit for [`request_mirror`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_mirror/) (`crates/aurora-plugin` + `aurora-gateway::pipeline::mirror`).

All competing gateways were installed and executed **natively on the Linux 6.8.0 VM host** (no Docker/seccomp layers), running their latest upstream releases configured for 4-worker concurrency, kernel `reuseport`, large keep-alive upstream pools (`256+`), and disabled access logs:

- **Aurora Edge (`request_mirror`)**: `v0.1.0-dev` (Rust 1.98 / Edition 2024, `RUSTFLAGS="-C target-cpu=x86-64-v3"`), 4 frontline workers (`0..3`) + 4 core-paired `SCHED_IDLE` shadow workers (`aurora-shadow-0..3`), `u16 MethodMask`, stateless SplitMix64 `request_id::entropy` sampling, packed `[mirror: u16 | primary: u16]` register, Phase 5 non-blocking `try_dispatch_shadow` (`mpsc(1024)`).
- **Nginx `1.31.10`** (`4w ngx_http_mirror`, native `nginx.org` mainline deb): `worker_processes 4`, `worker_cpu_affinity auto`, `listen 8080 reuseport`, `mirror /__mirror; mirror_request_body on;`, `split_clients "${request_id}"` for 10%, `keepalive 256` on both upstreams, `proxy_connect_timeout 500ms; proxy_read_timeout 1000ms;`, `access_log off`.
- **Envoy `1.40.2`** (`4c mirror_policies`, native static C++ release binary): `--concurrency 4`, `enable_reuse_port: true`, `request_mirror_policies` (`runtime_fraction` `10/100`), `circuit_breakers` raised to `4096`.
- **Apache APISIX `3.21.0`** (`4w proxy-mirror`, native `apiseven.com` deb / OpenResty): `worker_processes: 4`, `enable_reuseport: true`, `proxy-mirror` plugin (`sample_ratio: 0.1` / `1`), `enable_access_log: false`.

---

## 1. Isolated KVM Testbed & Network Topology

- **Gateway VM (`aurora-gateway`, `192.168.122.10`)**: 4 vCPUs (`11th Gen Intel Core i5-11400H @ 2.70GHz`), 3.8 GiB RAM, Ubuntu 24.04 Linux 6.8.0, unattended-upgrades stopped.
- **Load & Origin VM (`aurora-obs`, `192.168.122.20`)**: 4 vCPUs running `wrk`, primary origin `:8081` (`aurora-bench-backend`), and mirror sink `:8083` (`nginx 4w reuseport` + `127.0.0.1:18082/nginx_status` exact request counter).
- **OS Kernel Tuning (Both VMs)**: `net.core.somaxconn=65535`, `net.ipv4.tcp_tw_reuse=1`, `net.ipv4.ip_local_port_range="1024 65535"`, `RLIMIT_NOFILE=1048576`.
- **4-Band `tc netem` on `aurora-gateway` `enp1s0`**:
  - Band `1:1` (SSH `:22`): unshaped (`pfifo`).
  - Band `1:2` (WAN Frontline `:8080`): `delay 6ms 1.5ms distribution normal loss 0.02% 25%`.
  - Band `1:3` (Primary Origin `:8081`): `delay 1.5ms 0.3ms distribution normal`.
  - Band `1:4` (Mirror Origin `:8083`):
    - **Normal (`RM 01`/`RM 02`)**: `delay 1.5ms 0.3ms distribution normal`.
    - **Slow (`RM 03`)**: `delay 300ms 50ms distribution normal` (or port `:8083` closed for TCP RST).
    - **Blackhole (`RM 04`)**: `loss 100%` (drops every SYN/packet on `:8083`).

---

## 2. Empirical Results (`RM 01` – `RM 05`)

### 2.1 `RM 01`: Baseline vs `10%` vs `100%` Mirroring (`-t4 -c256 -d10s`, `:8080 -> :8081` + `:8083`)

| Scenario & Metric | **Aurora Edge** (`request_mirror`) | **Nginx `1.31.10`** (`ngx_http_mirror`) | **Envoy `1.40.2`** (`mirror_policies`) | **APISIX `3.21.0`** (`proxy-mirror`) |
| :--- | :---: | :---: | :---: | :---: |
| **`0%` Baseline RPS (`:8080`)** | **31,449.08 req/s** | 31,175.00 req/s | 23,727.80 req/s | 30,231.56 req/s |
| **`0%` P50 / P99 Latency** | **8.07 / 12.25 ms** | 8.14 / 12.35 ms | 10.65 / 16.30 ms | 8.36 / 13.03 ms |
| **`0%` `perf` Insns / Syscalls per Req** | 78,114 / **4.42** | **75,442** / 5.29 | 202,593 / 6.14 | 125,650 / 5.31 |
| **`10%` Sampled Mirror RPS** | **30,287.11 req/s** (-3.7%) | 28,792.64 req/s (-7.6%) | 21,753.54 req/s (-8.3%) | 25,277.69 req/s (-16.4%) |
| **`10%` P50 / P99 Latency** | **8.35 / 13.18 ms** | 8.76 / 13.97 ms | 11.62 / 17.54 ms | 9.86 / 17.22 ms |
| **`10%` Actual Mirror Delivery Ratio** | **9.89%** (30,021 hits) | 10.10% (29,139 hits) | 9.99% (21,813 hits) | 9.93% (25,158 hits) |
| **`10%` `perf` Insns / Cycles per Req** | **88,019 / 189,574** | 95,852 / 210,174 | 217,378 / 523,163 | 180,824 / 407,103 |
| **`100%` Mirror RPS (`GET /ping`)** | **27,001.63 req/s** (-14.1%) | 18,169.41 req/s (-41.7%) | 15,333.45 req/s (-35.4%) | 11,914.64 req/s (-60.6%) |
| **`100%` P50 / P99 Latency** | **9.27 / 15.59 ms** | 13.62 / 24.83 ms | 16.56 / 24.75 ms | 20.80 / 36.94 ms |
| **`100%` Actual Mirror Delivery Ratio** | **100.09%** (270,791 hits) | 100.13% (182,446 hits) | 100.16% (153,875 hits) | 100.21% (119,708 hits) |
| **`100%` `perf` Insns / Syscalls per Req** | **130,318 / 7.27** | 232,416 / 12.87 | 342,785 / 8.92 | 398,558 / 13.72 |
| **`100%` `POST 1KB` Mirror RPS** | **23,304.18 req/s** | 16,814.98 req/s | 13,978.59 req/s | 11,047.94 req/s |
| **`100%` `POST 1KB` P50 / P99** | **10.68 / 18.43 ms** | 14.59 / 28.66 ms | 18.02 / 27.90 ms | 22.97 / 39.15 ms |
| **RSS Footprint (`0%` -> `100% GET` -> `POST 1KB`)**| 55.66 -> 60.33 -> 213.36 MB | **51.48 -> 52.89 -> 55.32 MB** | 70.64 -> 74.64 -> 85.55 MB | 211.06 -> 233.89 -> 243.93 MB |

> [!TIP]
> Under **100% shadowing (`GET` and `POST 1KB`)**, Aurora Edge leads **Nginx `1.31.10` by +48.6% (`27.0k` vs `18.2k req/s`)**, **Envoy `1.40.2` by +76.1%**, and **APISIX `3.21.0` by +126.6%**, while executing **43.9% fewer CPU instructions/req than Nginx** (`130,318` vs `232,416`) and **62.0% fewer than Envoy** (`342,785`). Under `100% POST 1KB` (`23.3k req/s`), `aurora-shadow-{i}` + active pooled body buffers raise RSS temporarily to `213 MB`. All 4 gateways completed `RM 01` with `0` socket/HTTP errors.

#### Aurora Edge `schedstat` Core Breakdown (`RM 01`)
- **`0%` Baseline**: `aurora-worker-0..3` = `16,787.48 ms`, `aurora-shadow-0..3` = `14.43 ms`.
- **`10%` Mirroring (`30k` req/s primary)**: `aurora-worker-0..3` = `19,002.29 ms`, `aurora-shadow-0..3` = `1,388.83 ms`.
- **`100%` Mirroring (`27k` req/s primary)**: `aurora-worker-0..3` = `21,032.48 ms`, `aurora-shadow-0..3` = `8,050.60 ms`.

---

### 2.2 `RM 03` & `RM 04`: Degraded / Slow / Blackholed Mirror Fault Isolation (`100%` Mirror)

Tests whether a degraded shadow cluster (`300ms` latency, closed port `RST`, or `100%` packet drop blackhole on `:8083`) leaks latency or stalls primary `:8080 -> :8081` customer traffic:

| Failure Mode on Mirror `:8083` | Metric (Primary `:8080`) | **Aurora Edge** (`request_mirror`) | **Envoy `1.40.2`** (`mirror_policies`) | **Nginx `1.31.10`** (`ngx_http_mirror`) | **APISIX `3.21.0`** (`proxy-mirror`) |
| :--- | :--- | :---: | :---: | :---: | :---: |
| **`RM 03a`: `300 ms` Slow Mirror** (`-t4 -c128 -d10s`) | **Primary RPS** | **15,806.05 req/s** *(max)* | 11,475.29 req/s | **219.72 req/s** *(collapsed)* | **219.07 req/s** *(collapsed)* |
| | **Primary P50 / P99** | **8.03 / 12.43 ms** *(0 bleed)* | 10.83 / 19.00 ms | 593.81 / 761.87 ms | 593.30 / 763.46 ms |
| | **Mirror Delivery %** | 86.00% *(bounded 1024 cap)* | 100.11% | 98.05% | 98.50% |
| **`RM 03b`: Closed Mirror Port (`RST`)** (`-t4 -c128 -d8s`) | **Primary RPS** | **15,793.28 req/s** | 12,518.99 req/s | 15,764.56 req/s | 14,422.23 req/s |
| | **Primary P50 / P99** | **8.06 / 11.83 ms** | 10.08 / 15.60 ms | 8.01 / 11.97 ms | 8.77 / 13.55 ms |
| **`RM 04`: `100%` Blackhole (`loss 100%`)** (`-t4 -c256 -d10s`) | **Primary RPS** | **30,785.03 req/s** *(isolated)* | 17,629.99 req/s | **518.56 req/s** *(collapsed)* | **25.48 req/s** *(stalled)* |
| | **Primary P50 / P99** | **8.24 / 12.57 ms** | 14.34 / 27.95 ms | 499.68 / 514.08 ms | 10.53 / 17.89 ms *(256 reqs total)* |
| | **RSS (`before -> after 1.5s`)**| 63.97 -> 120.69 MB *(bounded)* | 205.61 -> 205.86 MB | 55.31 -> 55.97 MB | 239.86 -> 238.56 MB |

> [!IMPORTANT]
> **Critical Architectural Separation (`RM 03a` & `RM 04`)**:
> 1. **Nginx `1.31.10` & APISIX `3.21.0` Hold Client Connections Open**: Because `ngx_http_mirror` runs subrequests coupled to `ngx_http_finalize_request`, a `300 ms` slow mirror drags primary traffic down **72x** (**`219.7 req/s`, `P99 = 762 ms`**), and a blackholed mirror drags Nginx down **59.4x** (**`518.6 req/s`** at 500ms connect timeout) while stalling APISIX (**`25.5 req/s`**).
> 2. **Aurora Edge Remains 100% Isolated**: Because `aurora-worker-{i}` fires tasks non-blockingly via `try_dispatch_shadow` (`mpsc(1024)`) onto `aurora-shadow-{i}` (`SCHED_IDLE`) and caps mirror socket I/O at `MIRROR_TIMEOUT = 1000 ms`, primary traffic retains **`15,806 req/s` (`P99 12.43 ms`)** under 300ms slow mirror and **`30,785 req/s` (`P99 12.57 ms`, +74.6% ahead of Envoy `17.6k`)** under 100% packet loss (`shadow_ms` drops to `223.48 ms` as tasks hit `MIRROR_TIMEOUT` cleanly).

---

### 2.3 `RM 02`: Write Method Bitmask Bypass (`ignore_methods: ["POST", "DELETE"]`, `c=256`, `100%` Sample)

Verifies that excluding `POST` via `u16 MethodMask` avoids body tee attachment and shadow dispatch cleanly:

| Traffic Profile (`-t4 -c256 -d10s`) | `:8080` RPS | P50 / P99 Latency | Mirror `:8083` Hits | `perf` Insns / Syscalls | `schedstat` (`worker` / `shadow`) |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **`POST 1KB` (`ignore_methods` matched)** | **31,169.43 req/s** | **8.15 / 12.28 ms** | **0 (0.00%)** | **82,329 / 4.41** | `18,102.2 ms` / **16.74 ms** |
| **`GET /ping` (not ignored, `100%` mirrored)**| 27,144.32 req/s | 9.18 / 16.57 ms | **272,274 (100.09%)** | N/A | `20,558.6 ms` / 7,899.74 ms |

*(Operational note: open FDs during `RM 02` grew from `182` to `1,381` because `backend-mirror` warms its idle Keep-Alive pool up to `pool.max_idle_per_key (256) × 4 workers = 1,024` sockets on `:8083` plus active client/primary sockets; `0` requests failed).*

---

### 2.4 `RM 05`: Verbatim Header & Wire Framing Check (`aurora-gateway`)

Sent `GET /orders?limit=5` (`Host: api.prod.internal`, `X-Trace: fid-1`) and `POST /orders` (`X-Trace: fid-2`, body `{"order_id":99,"qty":3}`) with `100%` mirror on `:8083`:
- **Captured Mirror Requests on `:8083`**:
  - `GET /orders?limit=5`: `host = "api.prod.internal"`, `x_trace = "fid-1"`, `has_mirror_hdr = false`.
  - `POST /orders`: `method = "POST"`, `host = "api.prod.internal"`, `x_trace = "fid-2"`, `has_mirror_hdr = false`.
- **Wire Framing Note**: For non-empty H1 bodies (`Http1BodyFraming::ContentLength` or `Chunked`), [`stream_h1_mirror`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-gateway/src/pipeline/mirror.rs#L500-L510) encodes the outbound H1 mirror stream with `Transfer-Encoding: chunked` (`encode_request_head_chunked`). Compliant H1 servers (like Nginx `:8083` in `RM 01 POST 1KB` or `velda_http1`) receive the full chunked payload verbatim (`test_attach_h1_mirror_streams_verbatim_chunked_delivery`), whereas naive servers reading only `Content-Length` (such as Python's `http.server.BaseHTTPRequestHandler`) see `Content-Length = 0`.

---

## 3. Formal Mathematical Proofs & Queuing Bounds

### 3.1 Quantization Precision & Binomial Sampling Accuracy
Let $p \in [0, 100]$ be `sample_percent`. [`compute_threshold_u64`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_mirror/config.rs#L133-L146) maps $p$ linearly onto the unsigned 64-bit integer space $[0, 2^{64}-1]$:
$$\tau(p) = \begin{cases} 0 & p \le 0 \\ 2^{64} - 1 & p \ge 100 \\ \operatorname{round}\!\left(\dfrac{p}{100} \cdot (2^{64} - 1)\right) & 0 < p < 100 \end{cases}$$

Assuming `aurora_engine::request_id::entropy` produces uniform 64-bit SplitMix64 outputs $U \sim \text{Uniform}\{0, \dots, 2^{64}-1\}$, the mismatch between exact probability $p/100$ and $\mathbb{P}[U < \tau(p)]$ is bounded by single-ULP quantization:
$$\left|\mathbb{P}[U < \tau(p)] - \frac{p}{100}\right| \le \frac{1}{2^{64}} \approx 5.42 \times 10^{-20}$$
Across $N = 303,445$ requests in `RM 01 (10%)`, the theoretical standard deviation of the empirical fraction $\hat{p} = K / N$ is:
$$\sigma_{\hat{p}} = \sqrt{\frac{0.10 \cdot 0.90}{303,445}} \approx 0.0545\%$$
Measured delivery (`9.89%`) lies accurately at $-2.0\sigma_{\hat{p}}$ with zero PRNG state mutation (`0` locks, `0` syscalls).

### 3.2 Orthogonal `u32` Register Packing
The routing word `targets: u32` packs two disjoint 16-bit target IDs (`targets.rs`):
$$\texttt{targets} = (\text{mirror\_id} \ll 16) \mid \text{primary\_id}, \qquad \text{sentinel } \texttt{UNASSIGNED} = \texttt{0xFFFF}$$
Setting the mirror half performs pure bitwise mask-and-OR:
$$\texttt{target\_set\_mirror}(t, m) \triangleq (t \land \texttt{0x0000\_FFFF}) \mid (m \ll 16)$$
guaranteeing $\text{target\_primary}(t') = \text{target\_primary}(t)$ without touching Canary routing state.

### 3.3 Queuing & Fault-Isolation Bound (Little's Law Under Degraded Mirror)
Let $C = 128$ concurrent clients (`RM 03a`), primary RTT $T_p \approx 8.03\text{ ms}$, and degraded mirror latency $T_m = 300\text{ ms}$ (plus worker queueing):
- **Coupled Subrequest Model (Nginx `ngx_http_mirror`, APISIX `proxy-mirror`)**: Primary connection finalization blocks until both upstreams complete, forcing service time $T_{\text{srv}} = \max(T_p, T_m)$:
  $$\text{RPS}_{\text{coupled}} = \frac{C}{\max(T_p, T_m)} \implies \text{Measured } P_{50} = 593.8\text{ ms} \implies \frac{128}{0.5938} \approx 215.6\text{ req/s} \quad (\text{observed: } 219.7\text{ req/s})$$
- **Decoupled Shadow Model (`Aurora Edge`)**: `aurora-worker-{i}` pushes a task via non-blocking `mpsc::try_send` (`cap = 1024`) to `aurora-shadow-{i}` (`shadow_tasks <= 1024`). Thus primary service time stays strictly $T_{\text{srv}} = T_p$:
  $$\text{RPS}_{\text{velda}} = \frac{C}{T_p} = \frac{128}{0.00807\text{ s}} \approx 15,861\text{ req/s} \quad (\text{observed: } 15,806\text{ req/s, } P_{50} = 8.03\text{ ms})$$
  Across 4 cores, maximum active mirror concurrency is $M_{\max} = 4 \times 1024 = 4,096$ tasks. Under $T_m = 300\text{ ms}$, Little's Law bounds sustainable mirror throughput at:
  $$\lambda_{\text{mirror}}^{\max} = \frac{M_{\max}}{T_m} = \frac{4,096}{0.300\text{ s}} \approx 13,653\text{ req/s} \implies \frac{\lambda_{\text{mirror}}^{\max}}{\text{RPS}_{\text{velda}}} \approx \frac{13,653}{15,806} \approx \mathbf{86.4\%}$$
  matching the observed KVM mirror delivery ratio of **`86.00%`** (`136,267 / 158,445`) while preserving `0%` primary latency degradation.

---

## 4. Verified `x86-64-v3` Release Assembly & Emit Listing

Audited via `RUSTFLAGS="-C target-cpu=x86-64-v3" cargo rustc -p aurora-plugin --lib --release -- --emit=asm` (`target/release/deps/aurora_plugin-435d52d5c98ba3f1.s`) + [`audit_asm.py`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/.agent/skills/aurora-benchmark/scripts/audit_asm.py):

| Micro-Architectural Criterion | Observed Result in `.s` | Explanation |
| :--- | :---: | :--- |
| **Heap Allocations (`alloc::*`)** | **0 calls (`PASS`)** | Pure register check + writes only `mirror_upstream_id: u16` to `targets + 2` (`movw %dx, 2(%rcx)`). |
| **Atomic Locks (`lock *`)** | **0 instructions** | No atomics or mutexes; `entropy` is read from `req.state.request_id` (`movq (%rdx), %rdx`). |
| **Vector Stores** | **0 Aligned / 0 Unaligned** | Scalar GPR path (`testq`, `cmpq`, `testl`, `movw`). |
| **`threshold == 0` / `u64::MAX` Paths** | **Inline Early Exit / `movw` Store** | `sample_percent <= 0` exits via `testq %r14, %r14; je`; `100%` writes `mirror_upstream_id` via `cmpq $-1, %r14` without reading `entropy`. |
| **Compiler Method Dispatch Observation** | `.LJTI3614_0` + `Inner::eq` calls for `MethodMask` | When `ignore_methods` is empty, `testb %r8b, %dil` skips method matching completely. When populated, LLVM emits jump table `.LJTI3614_0` (`jmpq *%rdi`) for `GET/POST/PUT/DELETE` and `PartialEq::eq` calls for `PATCH..TRACE`. |

### 4.1 Emitted `x86-64-v3` Assembly Hot Path (`RequestMirrorPlugin::on_upstream_request`)

```asm
_RNvXs_...RequestMirrorPlugin...19on_upstream_request:
    movq    %rdi, %rax                      # sret return pointer (Action)
    movq    104(%rsi), %r14                 # %r14 = self.threshold_u64
    testq   %r14, %r14                      # threshold == 0? (sample_percent <= 0.0)
    je      .LBB3614_18                     # -> return Action::Continue immediately
    movzwl  96(%rsi), %ebp                  # %ebp = self.ignore_mask.bits (u16)
    testw   %bp, %bp
    sete    %dil
    movq    88(%rsi), %r15                  # custom fallback len
    testq   %r15, %r15
    sete    %r8b
    testb   %r8b, %dil                      # skip MethodMask if empty
    jne     .LBB3614_14
    ...                                     # MethodMask match -> testl %ebp, %edi; jne .LBB3614_18
.LBB3614_14:
    cmpq    $-1, %r14                       # threshold == u64::MAX? (100% fast path)
    je      .LBB3614_17                     # -> skip entropy load & compare
    movq    (%rdx), %rdx                    # %rdx = req.state.request_id low 64 bits (entropy)
    testq   %rdx, %rdx                      # 0 only in synthetic tests without ingress ID
    je      .LBB3614_34                     # -> cold fallback_entropy_u64()
    cmpq    %r14, %rdx                      # entropy < threshold_u64?
    jae     .LBB3614_18                     # miss -> leave upper 16 bits 0xFFFF
.LBB3614_17:
    movzwl  112(%rsi), %edx                 # %edx = self.mirror_upstream_id (u16)
    movw    %dx, 2(%rcx)                    # write upper 16 bits of targets (*targets + 2)
.LBB3614_18:
    movq    $3, (%rax)                      # tag = Action::Continue
    addq    $40, %rsp
    popq    %rbx ; popq %r12 ; popq %r13 ; popq %r14 ; popq %r15 ; popq %rbp
    retq
```

---

## 5. Architecture & Operational Takeaways

| Dimension | **Aurora Edge (`request_mirror`)** | **Envoy `1.40.2`** | **Nginx `1.31.10`** | **APISIX `3.21.0`** |
| :--- | :--- | :--- | :--- | :--- |
| **Execution Threading** | Offloaded to `SCHED_IDLE` `aurora-shadow-{i}` | Shared EventLoop async client | Same-worker `ngx_http_mirror` subrequest | Same-worker Lua/subrequest |
| **Frontline Slow-Mirror Isolation (`300 ms`)** | **15,806 req/s (`P99 12.4 ms`)** | 11,475 req/s (`P99 19.0 ms`) | 220 req/s (`P99 762 ms`) | 219 req/s (`P99 763 ms`) |
| **Blackhole Mirror Isolation (`100% loss`)** | **30,785 req/s (`P99 12.6 ms`)** | 17,630 req/s (`P99 28.0 ms`) | 519 req/s (`P99 514 ms`) | 25.5 req/s (stalled) |
| **100% Mirror Throughput (`GET`)** | **27,002 req/s** (`130k` insns/req) | 15,333 req/s (`343k` insns/req) | 18,169 req/s (`232k` insns/req) | 11,915 req/s (`399k` insns/req) |

1. **Zero Primary Stall Risk Under Staging Outages**: Unlike Nginx and APISIX where a slow staging/shadow cluster collapses production latency (`~600 ms P50`), Aurora's `try_dispatch_shadow` (`mpsc(1024)`) + `aurora-shadow-{i}` (`MIRROR_TIMEOUT = 1000 ms`) isolates frontline latency at **zero degradation**.
2. **Use `ignore_methods` for Mutating Endpoints**: Excluding `POST`/`PUT`/`PATCH`/`DELETE` saves body-tee cloning and restores throughput to baseline (`31.2k` vs `23.3k req/s`).
3. **Tune Mirror Pool `timeouts.connect_ms` Strictly**: Keep `timeouts.connect_ms` low (`250–500 ms`) on mirror-only upstreams so blackholed targets free `shadow_tasks` slots rapidly and prevent prolonged RSS buffering (`64 -> 121 MB` under 100% packet loss).
