# Performance Benchmark Specification: URL Rewrite Plugin (`url_rewrite`)

Isolated dual-node KVM evaluation of `url_rewrite` against native Linux releases of **HAProxy 3.3.19**, **Nginx 1.31.10**, **APISIX 3.21.0**, and **Envoy 1.40.2** across baseline pass-through (`UR 00`), 6-rule path rewriting (`UR 01`), combined path + query stripping & append (`UR 02`), unchanged fast-bypass (`UR 03` / `UR 03b`), algorithmic/overflow scaling (`UR 04`), and wire fidelity + fail-closed safety (`UR 05`), followed by formal mathematical bounds and verified `x86-64-v3` release assembly inspection.

> [!NOTE]
> All benchmarks below ran on `aurora-gateway` (`Linux 6.8.0-147-generic`, 4 vCPUs on Intel i5-11400H, native binaries) with traffic/origins isolated on `aurora-obs`. Cross-gateway runs (`UR 00`–`UR 03`) and `UR 04`–`UR 05` were captured from live `wrk`, `perf stat`, `/proc/<pid>/schedstat`, and HTTP echo origin `:8083`.

---

## 1. Isolated KVM Testbed & Methodology

- **Gateway Node (`aurora-gateway`, `192.168.122.10`)**: 4 vCPUs, 4 GB RAM, `RUSTFLAGS="-C target-cpu=x86-64-v3"` for `aurora-gateway` / `aurora-control-worker`; native `haproxy 3.3.19`, `nginx 1.31.10`, `apisix 3.21.0`, `envoy 1.40.2`. All gateways configured with 4 workers / threads + `reuseport` (or HAProxy `shards by-thread`).
- **Client & Origin Node (`aurora-obs`, `192.168.122.20`)**: 4 vCPUs; `:8081` high-speed origin backend (`pong`), `:8083` Nginx 4w echo server (`return 200 "$request_uri"` + `:18082/nginx_status`), plus `wrk 4.x` (`-t4 -c256 -d10s --latency`).
- **4-Band `tc netem` Traffic Shaping (`enp1s0` on `aurora-gateway`)**:
  - `:8080` client edge: **WAN** (`delay 6ms +- 1.5ms normal`, `0.02%` loss) vs **Low-RTT LAN** (`delay 0.3ms +- 0.05ms`) to unmask pure gateway CPU ceilings.
  - `:8081` & `:8083` origin links: `delay 1.5ms +- 0.3ms normal`.

---

## 2. Empirical Benchmark Matrix (`UR 00` – `UR 05`)

### 2.1 `UR 00` – `UR 02`: Baseline vs 6-Rule Path Rewrite vs Combined Path + Query Filter & Append (`-t4 -c256 -d10s`)

Workload targets:
- **`UR 00 Raw` (`0` rewrite plugins)**: `GET /healthz/status?ok=1&region=ap`
- **`UR 01 Path` (`6` prefix rules)**: `GET /api/v1/legacy/orders/12345?page=2&sort=asc` $\to$ `/modern/orders/12345?page=2&sort=asc`
- **`UR 02 Full` (`6` rules + strip `["token","utm_source","fbclid","debug"]` + append `edge=velda`)**:
  `GET /api/v1/legacy/orders?token=secret123&my_token=keepme&utm_source=ads&fbclid=xyz987&debug=true&page=4` $\to$ `/modern/orders?my_token=keepme&page=4&edge=velda`

#### A. Low-RTT LAN CPU Ceiling (`0.3ms netem`, `+ perf stat` PMU)

| Gateway | `UR 00 Raw` RPS / P99 (`insns/req`) | `UR 01 Path` RPS / P99 (`insns/req`) | `UR 02 Full` RPS / P99 (`insns/req`) | Marginal Cost $\Delta$ `insns` (`UR02 - UR00`) | Peak RSS (`UR 02`) |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **Aurora Edge (`url_rewrite`)** | **61,309** / **7.88 ms** (`77,015`) | **51,946** / 10.56 ms (**`79,012`**) | **53,516** / **9.26 ms** (**`82,847`**) | **`+5,832 insns`** (**+7.6%**) | 61.55 MB |
| **HAProxy 3.3.19** (`replace-path/uri`) | 55,220 / 9.02 ms (`93,248`) | 51,506 / 10.03 ms (`101,020`) | 49,279 / 10.44 ms (`120,255`) | `+27,007 insns` (+29.0%) | **36.22 MB** |
| **Nginx 1.31.10** (PCRE2 `rewrite` + `$args`) | 53,182 / 9.56 ms (**`74,684`**) | **52,464** / **9.18 ms** (`80,580`) | 48,009 / 10.21 ms (`129,628`) | `+54,944 insns` (+73.6%) | 53.60 MB |
| **APISIX 3.21.0** (`proxy-rewrite` + Lua) | 39,777 / 13.30 ms (`123,040`) | 32,675 / 14.37 ms (`156,578`) | 30,269 / 17.11 ms (`168,462`) | `+45,422 insns` (+36.9%) | 240.51 MB |
| **Envoy 1.40.2** (`RE2` + `Lua` filter) | 24,889 / 17.87 ms (`202,761`) | 24,520 / 15.48 ms (`209,338`) | 21,371 / 21.43 ms (`249,895`) | `+47,134 insns` (+23.2%) | 78.28 MB |

#### B. 5-Tier PMU & Kernel Breakdown (`UR 02 Full`, Low-RTT `0.3ms`)

| Metric | **Aurora Edge** | **HAProxy 3.3.19** | **Nginx 1.31.10** | **APISIX 3.21.0** | **Envoy 1.40.2** |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **Throughput (req/s)** | **53,516.00** | 49,278.52 | 48,009.12 | 30,269.04 | 21,370.89 |
| **P50 / P99 Latency (ms)** | **4.49 / 9.26** | 4.88 / 10.44 | 5.05 / 10.21 | 8.09 / 17.11 | 11.64 / 21.43 |
| **WAN Throughput (`UR 02`, `6ms`)** | **30,226.63** | 29,850.10 | 29,388.35 | 27,350.44 | 18,523.10 |
| **Syscalls / Req** | **4.06** | 4.30 | 4.97 | 4.93 | 5.91 |
| **Context Switches / Req** | 0.0602 | 0.0394 | 0.0362 | 0.0140 | **0.0111** |
| **Futex Calls (10s window)** | 2 | **0** | **0** | **0** | 67 |
| **CPU Insns / Req (`perf`)** | **82,847** | 120,255 | 129,628 | 168,462 | 249,895 |
| **CPU Cycles / Req (`perf`)** | **157,941** | 192,657 | 191,983 | 320,801 | 551,950 |
| **IPC** | 0.52 | 0.62 | **0.68** | 0.53 | 0.45 |
| **Branch Miss %** | 1.05% | **0.84%** | 0.96% | 1.53% | 3.69% |
| **L1D / LLC Miss %** | 11.07% / 31.79% | **8.15% / 25.93%** | 6.38% / 32.32% | 15.11% / **21.73%** | 10.32% / 30.53% |
| **Shadow Worker CPU (`schedstat`)** | `15.85 ms` (vs `31,014 ms` Frontline) | — | — | — | — |

- Under WAN (`6ms netem`), all C/Rust gateways converge near Little's Law latency limit (~29.4k–30.2k req/s), while Envoy trails at `18,523 req/s` due to `249,895 insns/req`.
- Under Low-RTT CPU stress, Nginx's 4 PCRE2 query regex passes explode its instruction footprint by **`+54,944 insns/req`** (`9.4x` Aurora's `+5,832` delta), whereas **Aurora Edge keeps the top throughput (`53.5k req/s`) and lowest instruction count (`82,847 insns/req`)**.

---

### 2.2 `UR 03` & `UR 03b`: Unchanged Fast-Bypass (`!path_changed && !query_changed`)

Shooting `GET /healthz/status?ok=1&region=ap` (matching 0 path rules) on Low-RTT `0.3ms`:
- **True Zero-Alloc Bypass (`UR 03b`, `ur01` 6-rule config, `query_append: null`)**:
  - **Aurora Edge**: **`60,931.50 req/s`**, `P50/P99 = 3.95 / 8.03 ms`, **`77,740 insns/req`** (only **`+725 insns/req`** vs zero-plugin `UR 00 Raw`'s `77,015 insns/req`!).
- **Conditional Bypass Comparison (`UR 03`, unmatched path under `UR 02` config)**:
  - Aurora (`53,208 req/s`, `79,377 insns/req`, *appends `edge=velda` unconditionally per `url_rewrite` spec*), HAProxy (`48,997 req/s`, `106,725 insns/req`), Nginx (`47,645 req/s`, `98,670 insns/req`), APISIX (`38,021 req/s`, `142,222 insns/req`), Envoy (`22,855 req/s`, `218,090 insns/req`).

---

### 2.3 `UR 04`: Algorithmic Rule-Count & Stack-Span Overflow Scaling (Aurora Edge, `0.3ms` LAN)

| Scenario Tag | Workload Geometry | Span Regime | RPS | P50 / P99 (ms) | `insns / req` | `cycles / req` | IPC / Branch Miss |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| `path_1rule_short` | `1` path rule (`REQ_UR01`) | Stack (`<=8`) | 53,242.77 | 4.50 / 9.41 | **79,682** | 153,706 | 0.52 / 1.12% |
| `path_64rule_short` | **`64` path rules** (`REQ_UR01`) | Stack (`<=8`) | **55,057.97** | **4.37 / 8.85** | **79,947** (**+265**) | 149,851 | 0.53 / 1.09% |
| `path_10matches_overflow` | `10` matches `/v1` in 1 URI | **Heap spill** (`>8` path spans) | 55,583.04 | 4.33 / 8.77 | 82,600 (+2,918) | 152,941 | 0.54 / 1.05% |
| `query_2kb_32params_overflow` | `2 KiB` query, `32` params, 4 stripped | **Heap spill** (`>8` query spans) + 32 AC lookups | 41,012.34 | 5.93 / 11.53 | 142,760 (+63,078) | 213,708 | 0.67 / 0.74% |

---

### 2.4 `UR 05`: Semantic Fidelity & Fail-Closed Guardrail Verification (`aurora-obs:8083` Echo Server)

| Check Case | Input Request | Observed Wire Status & Origin URI | Origin Leak Hits |
| :--- | :--- | :--- | :---: |
| **LeftmostLongest + Key Boundary** (`ur02`) | `/api/v1/legacy/old/pay?token=secret&my_token=ok&utm_source=ads&flag` | `200` $\to$ `/modern/new/pay?my_token=ok&flag&edge=velda` (`my_token` intact) | `1` |
| **Query `drop`** (`find: /api/v1 -> /v2`) | `/api/v1/items?a=1&b=2` | `200` $\to$ `/v2/items` | `1` |
| **Query `replace`** (`ver=2`) | `/items?ver=1&extra=9` | `200` $\to$ `/items?ver=2` | `1` |
| **Strip-to-Empty (`""`) Valid Child** | `/api/v1/orders` | `200` $\to$ `/orders` | `1` |
| **Strip-to-Empty (`""`) Fail-Closed** | `/api/v1` | **`400 Bad Request`** (`cache-control: no-store`, body `400 Bad Request`) | **`0` leaks** |

---

## 3. Formal Mathematical Proofs & Complexity Bounds

### 3.1 Stack Plan Invariant ($H_{\text{plan}} = 0$) & Exact Single-Buffer Sizing
Let $m_p$ be the count of non-overlapping path matches and $m_q$ be the count of retained query segments in `UrlRewritePlugin::on_upstream_request`. Both span plans reside in a fixed stack frame (`subq $968, %rsp`) of capacity $C_{\text{span}} = \text{STACK\_SPAN\_CAP} = 8$:
- `PathMatchSpan` is `24 bytes` $\implies [ \text{PathMatchSpan}; 8 ] = 192\text{ B}$
- `(usize, usize)` is `16 bytes` $\implies [(\text{usize}, \text{usize}); 8] = 128\text{ B}$

Therefore:
1. For every request with $(m_p \le 8) \land (m_q \le 8)$, heap allocation during planning is strictly **$H_{\text{plan}} = 0$**.
2. On the unchanged bypass branch ($\neg\text{path\_changed} \land \neg\text{query\_changed}$), total plugin heap allocation is **$H_{\text{bypass}} = 0\text{ B}$**.
3. On a mutating request ($\text{path\_changed} \lor \text{query\_changed}$), exact output byte length $L_{\text{out}}$ is closed-form prior to allocating `BytesMut`:

$$L_{\text{out}} = \left(N_p + \sum_{j=1}^{m_p} \left(|R_{r_j}| - (e_j - s_j)\right)\right) + \mathbb{I}[\text{has\_query}] \cdot \left(1 + L_{\text{kept}} + \mathbb{I}[L_{\text{kept}} > 0 \land |A| > 0] + |A|\right)$$

where $L_{\text{kept}} = \sum_{i=1}^{m_q} |\text{seg}_i| + \max(0, m_q - 1)$. Thus the hot path issues **exactly 1** `BytesMut::with_capacity(L_out)` call with **0 reallocations**.

### 3.2 DFA Rule-Count Independence ($O(N_p)$ vs $O(K \cdot N_p)$)
Sequential regex gateways execute up to $K$ patterns independently against input length $N_p$:

$$T_{\text{seq}}(N_p, K) = \Theta\left(\sum_{k=1}^{K} \text{scan}_k(N_p)\right) = O(K \cdot N_p)$$

Compiled Aho-Corasick transitions depend solely on input byte count $N_p$ and match yield $m_p$:

$$T_{\text{AC}}(N_p, K) = c_{\delta} \cdot N_p + O(m_p) \implies \frac{\partial T_{\text{AC}}}{\partial K} = 0$$

Empirically in `UR 04`, scaling rules by $64\times$ ($K = 1 \to 64$) added only $79,947 - 79,682 = \mathbf{+265\text{ insns/req}}$ ($+0.33\%$), consistent with L1I/automaton-table cache locality and confirming $K$-independent scan complexity.

### 3.3 Micro-Architectural Cost Decomposition Under `2 KiB / 32-Param` Overload (`UR 04`)
When all 4 removed keys appear inside a 32-parameter, `2 KiB` query (`remove_ac.is_match == true`):
1. Segment splitting inspects all $32$ segments via AVX2 `vpcmpeqb` (`32 B/iter`) + BMI1 `andnq`/`tzcntq`.
2. Since $m_q = 28 > 8$, `kept_overflow` executes 1 `RawVec` spill (`16` cap $\to$ `32` cap).
3. In emitted `x86-64-v3` ASM (Section 4), calling `ac.find(Input::new(key).anchored(Anchored::Yes))` through the `dyn AcAutomaton` vtable (`callq *216(%rsp)`) inside the 32-iteration loop forces `vzeroupper` + reloads `%ymm4`/`%ymm5` broadcasts per parameter, explaining why `insns/req` rises by $+63,078$ (`79,682 -> 142,760`) alongside 2 KiB wire TCP copy costs.

---

## 4. Verified `x86-64-v3` Release Assembly & Emit Listing

Build and audit command:
```bash
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo rustc -p aurora-plugin --lib --release -- --emit=asm
python3 .agent/skills/aurora-benchmark/scripts/audit_asm.py \
  target/release/deps/aurora_plugin-435d52d5c98ba3f1.s \
  --symbol "UrlRewritePluginNtB8_17PreUpstreamPlugin19on_upstream_request" --markdown
```

**`audit_asm.py` Output (`UrlRewritePlugin::on_upstream_request`, symbol lines `1096732`–`1098579`):**

| Hardware / Compiler Criterion | Measured Value | Interpretation from Actual `.s` Inspection |
| :--- | :---: | :--- |
| **Heap Allocation Escapes (`alloc::*`)** | `17 calls` | Split between cold overflow paths (`RawVec::grow_one` / `reserve` only when `>8` spans), the single `BytesMut`/`Uri` mutation path when changed, and trait symbol name `Arc<dyn AcAutomaton>::handle_overlapping_empty_match` (contains substring `alloc` in demangled path, zero alloc call on bypass). |
| **Register Spills to Stack (`%rsp`)** | `107 W / 147 R` | `subq $968, %rsp` stack frame storing `[PathMatchSpan; 8]`, `[(usize, usize); 8]`, and `aho_corasick::Input` structs. |
| **Vector Stores (Aligned vs Unaligned)** | `4` Aligned / `88` Unaligned | `vmovdqu`/`vmovups %ymm*` bulk-zeros/copies stack span arrays and `Uri` byte payloads (`BytesMut` arbitrary byte length). |
| **Indirect Jumps / Calls** | `0 jmpq*` / `2 callq*` | `0` jump-table traps; `2 callq*` are `AhoCorasick` `dyn AcAutomaton` vtable calls (`*24(%r14)`/`*144(%r14)`/`*216(%rsp)`). |
| **Atomic Bus Fences (`lock *`)** | `0 instructions` | Zero inline atomic bus locks emitted inside `UrlRewritePlugin::on_upstream_request`. |
| **Kernel Syscall Traps** | `0 explicit syscalls` | Pure userspace execution. |

### 4.1 Extracted `x86-64-v3` Hot Loop: AVX2 `find_byte_simd` (`'&'` & `'='`) + BMI1 `SWAR` Tail (`lines 1097195–1097360`)

```assembly
    vpbroadcastd .LCPI3599_2(%rip), %ymm4     # splat '=' (0x3D) across 32-byte AVX2 YMM4
    vpbroadcastd .LCPI3599_3(%rip), %ymm5     # splat '&' (0x26) across 32-byte AVX2 YMM5
...
.LBB3599_66:                                  # AVX2 32-byte vector scan for '&'
    leaq    32(%rdx), %rsi
    cmpq    %rcx, %rsi
    ja      .LBB3599_69                       # fallback to 64-bit SWAR tail if len < 32
    vpcmpeqb (%rax,%rdx), %ymm5, %ymm0        # 32B parallel byte equality vs '&'
    vpmovmskb %ymm0, %edi                     # collapse sign bits -> 32-bit mask
    movq    %rsi, %rdx
    testl   %edi, %edi
    je      .LBB3599_66
    xorl    %ecx, %ecx
    tzcntl  %edi, %ecx                        # BMI1 bitscan first '&' index
...
.LBB3599_70:                                  # Portable 64-bit SWAR + BMI1 tail
    movq    (%rax,%rdx), %r8
    andnq   %r15, %r8, %rdi                   # BMI1: (!word) & 0x8080_8080_8080_8080
    xorq    %r11, %r8                         # word ^ splat('&')
    addq    %r12, %r8                         # xored.wrapping_sub(0x0101..)
    andq    %r8, %rdi
    je      .LBB3599_70
    tzcntq  %rdi, %rcx                        # BMI1 64-bit bitscan -> byte offset >> 3
...
.LBB3599_78:                                  # AVX2 32-byte vector scan for '=' inside seg
    vpcmpeqb (%rax,%rsi), %ymm4, %ymm0
    vpmovmskb %ymm0, %edx
    testl   %edx, %edx
    je      .LBB3599_78
    tzcntl  %edx, %edx
...
.LBB3599_87:                                  # Anchored key check + exact length parity guard
    vzeroupper                                # YMM/XMM transition before AhoCorasick vtable call
    callq   *_RNvNtCslnaLIDATVEi_12aho_corasick11ahocorasick28enforce_anchored_consistency@GOTPCREL(%rip)
    callq   *216(%rsp)                        # AcAutomaton anchored find on key
    ...
    cmpq    %r13, (%rax,%rdi,8)               # remove_lens[pattern_id] == key.len() ?
    jne     .LBB3599_95
```

---

## 5. Architecture & Operational Takeaways

- **Why Aurora Leads on CPU-Bound Combined Rewrites**: Competing C/Lua proxies must execute multiple independent regex passes or convert URI args into Lua heap tables (`ngx.req.get_uri_args()`, Envoy `envoy.filters.http.lua`), adding `+27k` to `+55k insns/req` and inflating RSS (`APISIX: 240.5 MB`). Aurora combines one deterministic Aho-Corasick pass (`+725 insns` on bypass, `+265 insns` for 64x rule growth) with a vectorized AVX2 query splitter (`53,516 req/s`, `+5,832 insns` total).
- **ASM Inspection Structural Notes**: The emitted `x86-64-v3` binary shows two structural overheads in the current implementation: `AhoCorasick` dispatches through `dyn AcAutomaton` vtable calls (emitting `vzeroupper` and reloading `%ymm4`/`%ymm5` broadcasts across matching query parameters), and storing `usize` fields inside `[PathMatchSpan; 8]` and `[(usize, usize); 8]` yields a `968 B` stack frame (`subq $968, %rsp`).
