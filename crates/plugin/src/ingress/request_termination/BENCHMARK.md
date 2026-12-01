# Performance Benchmark Report: Request Termination (`request_termination`)

This document presents the isolated native-Linux KVM empirical benchmark evaluation, `perf stat` hardware PMU analysis, payload-scaling verification, and `x86-64-v3` release assembly audit for [`request_termination`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_termination/) in **Aurora Edge**.

All competing gateways were installed and executed **natively on the Linux 6.8.0 VM host** (no Docker/seccomp layers), running their latest upstream releases configured for 4-worker concurrency, kernel `reuseport`/sharding, and disabled access logs:

- **Aurora Edge (`request_termination`)**: `v0.1.0-dev` (Rust 1.98 / Edition 2024, `RUSTFLAGS="-C target-cpu=x86-64-v3"`), 4 frontline workers (`0..3`), pre-compiled `#[repr(C, align(64))]` `L7Response`, `PooledHeaderBlock` slab clone, atomic `Bytes` refcount sharing (`lock incq`), `Action::Respond` edge short-circuit.
- **Nginx `1.31.10`** (`4w reuseport return`, native `nginx.org` mainline deb): `worker_processes 4`, `worker_cpu_affinity auto`, `listen 8080 reuseport fastopen=4096 backlog=65535`, `return 204` / `return 503 '...'`, `access_log off`.
- **HAProxy `3.3.19`** (`4t shards return`, native PPA deb): `nbthread 4`, `cpu-map auto:1/1-4 0-3`, `bind 0.0.0.0:8080 shards by-thread`, `option tcp-smart-accept`, `http-request return`.
- **Envoy `1.40.2`** (`4c direct_response`, native static C++ release binary): `--concurrency 4`, `enable_reuse_port: true`, `direct_response`.
- **Apache APISIX `3.21.0`** (`4w fault-injection`, native `apiseven.com` deb / OpenResty): `worker_processes: 4`, `enable_reuseport: true`, `fault-injection` + `response-rewrite`, `enable_access_log: false`.

---

## 1. Isolated KVM Testbed & Network Topology

- **Gateway VM (`aurora-gateway`, `192.168.122.10`)**: 4 vCPUs (`11th Gen Intel Core i5-11400H @ 2.70GHz`), 3.8 GiB RAM, Ubuntu 24.04 Linux 6.8.0, unattended-upgrades masked.
- **Load & Origin VM (`aurora-obs`, `192.168.122.20`)**: 4 vCPUs running `wrk` + Nginx `:8083` (`127.0.0.1:18082/nginx_status` exact upstream/mirror hit counter).
- **OS Kernel Tuning (Both VMs)**: `net.core.somaxconn=65535`, `net.ipv4.tcp_tw_reuse=1`, `net.ipv4.ip_local_port_range="1024 65535"`, `RLIMIT_NOFILE=1048576`.
- **2 Network Timing Regimes on `aurora-gateway` `enp1s0`**:
  - **WAN Production Fabric (Band `1:2`)**: `delay 6ms 1.5ms distribution normal loss 0.02% 25%` (`RT 01`, `RT 02`, `RT 03`, `RT 05`, `RT 06`).
  - **Low-RTT Datacenter Fabric (`RT 04b`)**: `delay 0.3ms 0.05ms distribution normal` (`-t4 -c256`) so Little's Law does not cap throughput at `256 / 6ms` and all 4 vCPUs hit true CPU saturation.

---

## 2. Empirical Results (`RT 01` – `RT 06`)

### 2.1 `RT 01`, `RT 02` (WAN) & `RT 04b` (CPU Saturation): Cross-Gateway Comparison

| Scenario & Metric | **Aurora Edge** (`request_termination`) | **Nginx `1.31.10`** (`return`) | **HAProxy `3.3.19`** (`return`) | **APISIX `3.21.0`** (`fault-inj`) | **Envoy `1.40.2`** (`direct_resp`) |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **`RT 01`: `204` (`-t4 -c64`, WAN 6ms)** | **10,504.96 req/s** | 10,492.54 req/s | 10,415.36 req/s | 10,481.13 req/s | 10,420.89 req/s |
| **`RT 01`: P50 / P99 (`204`, c=64)** | **6.08 / 9.58 ms** | 6.09 / 9.62 ms | 6.09 / 9.63 ms | 6.09 / 9.59 ms | 6.12 / 9.64 ms |
| **`RT 01`: RFC 9112 `204` Omits `Content-Length`?**| **Yes (`False`)** | **Yes (`False`)** | **No (`CL: 0` emitted)** | **Yes (`False`)** | **Yes (`False`)** |
| **`RT 02`: `503 JSON` (`-t4 -c256`, WAN 6ms)** | **41,712.40 req/s** | 41,570.48 req/s | 41,456.35 req/s | 39,813.81 req/s | 38,873.82 req/s |
| **`RT 02`: Mean / P50 / P99 (WAN)** | **6.12 / 6.11 / 9.66 ms** | 6.13 / 6.14 / 9.64 ms | 6.16 / 6.15 / 9.74 ms | 6.40 / 6.39 / 10.10 ms | 6.56 / 6.54 / 10.35 ms |
| **`RT 02`: `perf stat` `insns / req`** | 41,409 | **36,661** *(best)* | 48,688 | 109,089 | 100,888 |
| **`RT 02`: `perf stat` `cycles / req`** | 76,856 | **71,194** | 85,397 | 195,058 | 211,420 |
| **`RT 02`: IPC / `syscalls / req`** | 0.54 / 2.38 | 0.51 / **2.34** | **0.57** / 3.15 | 0.56 / 4.14 | 0.48 / 3.34 |
| **`RT 02`: `futex` Calls (10s window)** | **0** | **0** | **0** | **0** | 49 |
| **`RT 02`: Upstream `:8083` Hits** | **0** | 0 | 0 | 0 | 0 |
| **`RT 04b`: `503 JSON` Low-RTT Ceiling (`c=256`, 0.3ms)**| **162,077.13 req/s** *(best)*| 156,917.48 req/s | 150,438.71 req/s | 62,416.64 req/s | 72,066.90 req/s |
| **`RT 04b`: Low-RTT P50 / P90 / P99** | **1.34 / 2.49 / 4.32 ms** | 1.38 / 2.58 / 4.41 ms | 1.48 / 2.61 / 4.44 ms | 3.97 / 5.69 / 7.53 ms | 3.41 / 4.64 / 6.05 ms |
| **Peak RSS (`RT 04b`, MB)** | 60.75 MB | 49.64 MB | **34.91 MB** | 236.95 MB | 70.64 MB |

> [!TIP]
> Under CPU saturation (`RT 04b`, `0.3ms` RTT, 4 vCPUs), **Aurora Edge (`request_termination`) leads all 5 native gateways at `162,077 req/s` (`P50 = 1.34 ms`, `P99 = 4.32 ms`)** — ahead of Nginx `1.31.10` (`156,917 req/s`), HAProxy `3.3.19` (`150,439 req/s`), **2.25x faster than Envoy `1.40.2`** (`72,067 req/s`), and **2.60x faster than APISIX `3.21.0`** (`62,417 req/s`). Also verified via live `schedstat`: `aurora-worker-0..3` took `32,901.29 ms` while `aurora-shadow-0..3` remained nearly idle at `13.53 ms` across 1.62M requests.

---

### 2.2 `RT 03`: Payload Scaling (`204 0 B` vs `64 B` JSON vs `16 KiB` JSON, `-t4 -c64`, WAN)

| Metric (`aurora-gateway`, `-t4 -c64 -d10s`) | `204 No Content` (`Body::Empty`) | `200 OK` (`64 B` JSON, `Bytes`) | `200 OK` (`16 KiB` JSON, `Bytes`) |
| :--- | :---: | :---: | :---: |
| **Throughput (`req/s`)** | 10,449.97 req/s | **10,505.87 req/s** | 6,855.17 req/s *(NIC ~900 Mbps)* |
| **P50 / P90 / P99 Latency** | 6.07 / 7.99 / 9.55 ms | 6.08 / 8.00 / 9.59 ms | 7.88 / 15.40 / 31.44 ms |
| **`insns / req` (`perf stat`)** | **38,232** | **38,829** (+597 insns) | 59,966 *(kernel TCP MTU segmentation)* |
| **`syscalls / req` / `futex`** | 2.79 / **0** | 2.78 / **0** | 2.81 / 2 |
| **Peak RSS Memory** | 52.52 MB | 52.66 MB | **53.98 MB** (+1.3 MB) |

- Scaling from `0 B` to `64 B` adds just **597 CPU instructions/req** (zero throughput drop; in-flight `Bytes::clone` executes a single atomic `lock incq`). At `16 KiB`, wire egress saturates `~900 Mbps` across KVM `virtio-net` (~11 TCP MSS packets per HTTP response under `0.02%` loss) with flat `2.81` syscalls/req and `+1.3 MB` RSS.

---

### 2.3 `RT 05` & `RT 06`: `egress` Hook Execution (`301`) & Zero Upstream/Mirror Leak

- **`RT 05` (`301` Redirect alone vs `301` + `response_header_mutation` in `egress`)**:
  - `301` only (`c=64`, WAN): `10,438.77 req/s`, `P99 = 9.60 ms`, `38,871` insns/req, `x-edge-cache` absent.
  - `301` + `response_header_mutation`: **`10,503.54 req/s`, `P99 = 9.55 ms`, `38,700` insns/req**, response carries **`x-edge-cache: HIT-TERM`**, `cache-control: no-store`, `location: https://example.com/v2`, and live **`x-request-id`**. Confirms `Action::Respond` executes `egress` plugins cleanly at negligible cost.
- **`RT 06` (`ingress: ["request_termination", "request_mirror"]`, `-t4 -c64 -d5s`)**:
  - Served **`52,824`** synthetic `503` responses with **`backend+mirror_hits = 0`** measured on `:8083/nginx_status` (`0` leaks to either primary or mirror upstream).

---

## 3. Formal Mathematical Proofs & Bottleneck Models

### 3.1 Compile-Time Slot Sizing & Zero-Copy Payload Scaling ($O(1)$ vs $B$)
At config compile time, [`RequestTerminationPlugin::new`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_termination/plugin.rs#L51-L97) allocates a minimal `HeaderStore::empty(slot_cap)` with exact header slot budget:
$$\text{slot\_cap} = |\text{headers}| + \mathbb{1}[\text{body} \neq \emptyset] + \mathbb{1}[\text{status} \notin \{204, 304\}]$$
On `204`/`304`, both indicators equal $0$, emitting zero framing headers and zero startup `clock_gettime`/`x-request-id` calls. On every hot-path invocation, `on_upstream_request` clones:
1. **Payload (`Body`)**: If $B = 0$ (`Body::Empty`), $0$ memory operations and $0$ atomics. If $B > 0$ (`Body::Bytes`), cost is strictly invariant to $B$:
   $$C_{\text{plugin}}(B) = C_{\text{hdr}} + \mathbb{1}[B > 0] \cdot (1\,\texttt{lock incq} + 16\text{ B pointer copy}) \implies \mathcal{O}(1)\text{ wrt } B$$
   Thus scaling $B$ from $64\text{ B}$ to $16,384\text{ B}$ (`256x`) changes hot-path plugin copy work by **$0\text{ B}$**; the measured `+21,137 insns/req` jump (`38,829 -> 59,966`) and `6,855 req/s` ceiling in `RT 03` arise solely from kernel TCP segmentation across $\lceil 16\text{KiB}/\text{MSS} \rceil \approx 12$ wire segments ($16\text{ KiB} \times 6855 \times 8 \approx 900\text{ Mbps}$) plus `0.02%` loss retransmission:
   $$\text{RPS}_{\max}(B) = \min\!\left(\text{RPS}_{\text{CPU}},\, \frac{\text{NIC\_BW}}{B + H_{\text{wire}}},\, \frac{C}{\text{RTT}_0 + \lceil(B + H)/\text{MSS}\rceil \cdot t_{\text{pkt}}}\right)$$

### 3.2 WAN Latency Masking vs Low-RTT CPU Ceiling (Little's Law)
Under WAN netem (`RTT ≈ 6.1 ms`, $C = 256$ connections), Little's Law imposes a strict network-propagation ceiling:
$$\text{RPS}_{\text{WAN}} = \frac{C}{\text{RTT}} = \frac{256}{0.00612\text{ s}} \approx \mathbf{41,830\text{ req/s}}$$
Explaining why Aurora (`41,712 req/s`), Nginx (`41,570 req/s`), and HAProxy (`41,456 req/s`) cluster within $0.6\%$ on WAN (`RT 02`). Removing WAN delay (`RTT = 0.3 ms` netem in `RT 04b`) eliminates propagation masking and exposes true 4-core CPU saturation (`162,077 req/s` on Aurora Edge vs `156,917` on Nginx and `150,439` on HAProxy).

---

## 4. Verified `x86-64-v3` Release Assembly & Emit Listing

Generated using:
```bash
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo rustc -p aurora-plugin --lib --release -- --emit=asm
python3 .agent/skills/aurora-benchmark/scripts/audit_asm.py target/release/deps/aurora_plugin-*.s \
  --symbol "RequestTerminationPlugin.*on_upstream_request" --markdown
```

| Hardware / Compiler Criterion | Measured in `.s` | Threshold | Verdict |
| :--- | :---: | :---: | :--- |
| **Direct Heap Alloc Escapes (`alloc::*`)** | **0 calls** | Strictly 0 | **PASS** *(uses `PooledHeaderBlock` via `HeaderStore::clone`)* |
| **Register Spills** | 0 indirect spills flagged | Low | **PASS** |
| **Vector Move Instructions** | `vmovups %ymm0/%ymm1`, `vzeroupper` | 256-bit moves | Packs 96B `L7Response` return value via AVX2 stores |
| **Indirect Jump Table Traps (`jmpq *%reg`)** | **0 jumps** | 0 on hot path | **OPTIMAL** |
| **Atomic Instructions** | **1 (`lock incq (%rax)`) on `Body::Bytes` only** | Only for `Bytes` refcount | **0 atomics on `Body::Empty`** |

### 4.1 Emitted `x86-64-v3` Assembly Hot Path (`RequestTerminationPlugin::on_upstream_request`)

```asm
_RNvXs_...RequestTerminationPlugin...19on_upstream_request:
    subq    $192, %rsp
    movq    %rsi, %r14                      # %r14 = &self (offset 0 = base_response: L7Response)
    movq    %rdi, %rbx                      # %rbx = sret pointer (Action::Respond)
    movzwl  88(%rsi), %ebp                  # %ebp = base_response.status (u16)
    movzbl  90(%rsi), %r15d                 # %r15b = base_response.version (u8)
    addq    $40, %rsi
    leaq    144(%rsp), %rdi
    callq   *HeaderStore::clone@GOTPCREL(%rip)  # clones slab from thread-local PooledHeaderBlock
    movq    (%r14), %r12                    # inspect Body enum tag
    testq   %r12, %r12                      # Body::Empty (tag == 0)?
    je      .LBB3625_6                      # skip body clone (0 atomics, 0 copies)
    cmpl    $1, %r12d                       # Body::Bytes (tag == 1)?
    jne     .LBB3625_5
    movq    16(%r14), %rax                  # shared Arc/Bytes counter ptr
    lock    incq (%rax)                     # single atomic refcount bump (0B payload memcpy)
    jle     .LBB3625_4
    vmovups 8(%r14), %xmm0                  # copy 16B Bytes fat pointer via SSE
    vmovups %xmm0, 16(%rsp)
.LBB3625_6:                                 # assemble Action::Respond(L7Response) via 256-bit AVX2
    vmovups 144(%rsp), %ymm0
    vmovups 160(%rsp), %ymm1
    ...
    vmovups %ymm0, (%rbx)                   # write 32B chunk to sret return
    movw    %bp, 88(%rbx)                   # store HTTP status u16
    movb    %r15b, 90(%rbx)                 # store HTTP version u8
    movq    %rbx, %rax
    addq    $192, %rsp
    vzeroupper
    retq
```

---

## 5. SRE Takeaways

1. **Matches/Beats Raw C Proxies Without Upstream Overhead**: Reaches **162k req/s** natively on 4 vCPUs (ahead of Nginx `1.31.10` and HAProxy `3.3.19`) while executing full `egress` security/header pipelines and enforcing strict RFC 9112 §6.2 `204`/`304` framing (avoiding HAProxy `3.3`'s `Content-Length: 0` on `204`).
2. **Safe Combined with `request_mirror`**: `Action::Respond` sets `targets = 0xFFFF_FFFF` (`RT 06 = 0` mirror leaks), so emergency maintenance toggles immediately cut shadow load as well as primary upstream traffic.
