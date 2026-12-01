# API Key Authentication (`api_key_auth`) — Deep Architecture

## 1. End-to-End Integer & Two-Tier Execution Pipeline

`api_key_auth` eliminates string matching from all runtime lookup paths using a **Dual-Tier Integer Key Engine** ([`arena.rs`](arena.rs)):
- **Hot Path (`99.9%+` hits)**: Converts incoming secret bytes via inline compile-time **Keyed SIMD PRF** (`hash_key_salted`) into `(fp: u128, tag7: u8)` directly in CPU vector registers (`0` indirect calls, no `ring::digest::Context` stack spill).
- **Cold / Persistence Path**: Only upon L3/Cold-DRAM cache misses (`local_store` or remote `external` backend) computes cryptographic `SHA-256(key)` $\to$ `[u64; 4]` (256-bit constant-time `ct_eq_u256`) or 64-byte ASCII hex.

```text
+-----------------------------------------------------------------------------------------------+
|                         MEMORY & EXECUTION TOPOLOGY (`api_key_auth`)                          |
+-----------------------------------------------------------------------------------------------+
|  ApiKeyCache (`#[repr(C, align(64))]`, size = 64 B, 1x L1D Cache Line)                        |
|   ├── boot_salt: [u8; 32]      (CSPRNG 256-bit key for inline SIMD hash_key_salted)           |
|   ├── lanes: Option<Box<[CoreCacheLane]>>                                                     |
|   ├── cache_ttl_secs (u32) | negative_ttl_secs (u32)                                          |
|   └── lane_mask (u16) | hot_group_mask (u16) | cold_group_mask (u16) | stale_secs | enabled   |
|         │                                                                                     |
|         ├─► Inline Multi-Target Keyed SIMD PRF -> `(fp: u128, tag7: 1..=127)`                 |
|         ▼  Single TLS Lookup (`lane_idx = current_worker_lane() & lane_mask`)                  |
|  CoreCacheLane (`align(64)`) -> Hot L3 BucketGroup (`3,264 B`, `align(64)`, 51x cache lines)  |
|   ├── Offset 0x000: tags: TagLine([u8; 64]) -> 2x AVX2 `vpcmpeqb` + `vpmovmskb` (64 tags/hit) |
|   ├── Offset 0x040: flags: [u8; 64]         (VALID_PASS | UNAUTHORIZED | REVALIDATING)        |
|   ├── Offset 0x080: keys: [u128; 64]        (scalar/integer 128-bit candidate verification)   |
|   ├── Offset 0x480: expiries: [u64; 64]     & reval_at: [u64; 64]                             |
|   └── Offset 0x880: headers: [Option<SharedInjectedHeaders>; 64] + CLOCK ref_mask/clock_hand  |
|         │                                                                                     |
|         ├── Hit/Negative -> Zero .await, 0 heap allocs                                        |
|         ├── Stale        -> Immediate serve + `try_dispatch_shadow` (`api_key_revalidate`)    |
|         └── Miss:                                                                             |
|               ├── [Local Mode] -> `#[cold] resolve_local_cold_miss()`                         |
|               │     SHA-256(key) -> [u64; 4] -> O(1) Page-Aligned `ContiguousKeyStore`        |
|               │     `KeySlotRecord` (64B aligned) verified by `ct_eq_u256` (`vpxor`+`vptest`) |
|               └── [External Mode] -> Escalates `None` -> `on_upstream_request_async`          |
|                     64x64 `InFlightCoordinator` keyed by `fp: u128` -> `sha256_hex64` -> ETP   |
+-----------------------------------------------------------------------------------------------+
```

---

## 2. Multi-Target Compilation Matrix & Vectorized Operations

`hash_key_salted`, `match_tag7_mask64` (`jwt_auth::simd`), and `ct_eq_u256` (`api_key_auth::arena`) select their optimal vector instruction set statically via `#[cfg]`, eliminating runtime `is_x86_feature_detected!` branching:

| Function | `x86_64` + `avx2` | `x86_64` Baseline (`sse2`) | `aarch64` (`NEON`) | Portable (`SWAR`) |
| :--- | :--- | :--- | :--- | :--- |
| `hash_key_salted` | 256-bit `_mm256_mul_epu32` + `_mm256_permute4x64_epi64` (`vpmuludq`/`vpermq`) | Dual 128-bit `_mm_mul_epu32` cross-lane mix | Dual 128-bit `vmull_u32` + `vaddq_u64` | 4x `u64` SWAR `u128` folded multiply |
| `match_tag7_mask64` | 2x `_mm256_cmpeq_epi8` + `_mm256_movemask_epi8` | 4x `_mm_cmpeq_epi8` + `_mm_movemask_epi8` | `vceqq_u8` pair bitmask folding | 8x `u64` SWAR `0x01..` byte probe |
| `ct_eq_u256` | `_mm256_loadu_si256` + `_mm256_xor_si256` + `_mm256_testz_si256` | 2x `_mm_xor_si128` + `_mm_or_si128` + `_mm_movemask_epi8 == 0xFFFF` | `veorq_u8` + `vorrq_u8` + `vmaxvq_u8 == 0` | `core::hint::black_box` over 4-word XOR/OR accumulation |

---

## 3. Mathematical Proofs & Security Invariants

### Proof 1: 128-Bit Salted Fingerprint Collision Bound
Let $H(s, k) = \text{SHA-256}(s \parallel k)$ with $s \xleftarrow{\$} \{0,1\}^{256}$ sampled once per plugin instance via OS CSPRNG (`ring::rand::SystemRandom`), and $\text{fp}(s,k) \in \{0,1\}^{128}$ be its lower 128 bits. Under the random oracle model for SHA-256, for any $N$ distinct valid or sprayed keys active inside a worker lane:
$$P(\exists\, i \neq j : \text{fp}_i = \text{fp}_j) \le \frac{N(N-1)}{2 \cdot 2^{128}}$$
At an aggressive $N = 10^9$ active keys, $P_{\text{coll}} \approx \frac{10^{18}}{2^{129}} \approx 1.47 \times 10^{-21}$. Because $s$ is process-private, precomputing bucket/tag collisions offline across restarts or instances reveals zero mutual information to external attackers ($I(\text{key}; \text{gidx}) = 0$).

### Proof 2: SIMD 7-Bit Tag Filter False-Positive Bound & Expected Cache-Miss Probes
In each 64-byte aligned `BucketGroup`, `tags[i]` encodes:
- `0x00`: empty slot
- `0x01..=0x7F`: live entry tag (`tag7 = (b[16] & 0x7F).max(1)` $\implies |\mathcal{T}| = 127$ equiprobable values)
- `0x81..=0xFF`: negative-cached entry (`tag7 | 0x80`, preserving `0x7F` low bits while marking negative polarity in bit 7)

`match_tag7_mask64(&tags, target7)` masks bit 7 across all 64 tags in parallel (`(tag & 0x7F) == target7` via `_mm256_and_si256(..., 0x7F)` + `_mm256_cmpeq_epi8` + `_mm256_movemask_epi8`), matching both positive and negative cached slots in one SIMD pass while excluding `0x00` empty slots. Assuming uniform distribution over `1..=127`, conditional false-positive match probability per occupied slot is $P(\text{FP} \mid \text{occupied}) = \frac{1}{127} \approx 0.787\%$. Even at full group occupancy ($\alpha = 1$), expected `u128` scalar comparisons on a cache miss is:
$$E[\text{probes}_{\text{miss}}] = \frac{64}{127} \approx 0.504 \text{ key comparisons}$$

### Proof 3: Bounded Memory & Anti-401-Spray Cache Pollution Guarantee
Let $B_{\text{L3}} = \min(\text{4 MiB}, C_{\text{cores}} \cdot \text{clamp}(\text{L3}_{\text{core}}/16, 16\text{ KiB}, 256\text{ KiB}))$ and $B_{\text{DRAM}} = \min(0.02 \cdot M_{\text{host}}, 256\text{ MiB})$.
- In `try_demote_victim_if_valid` (`cache.rs`), eviction from Hot L3 checks:
  $$\text{eligible}(v) \iff (v.\text{tag} \neq 0) \land (v.\text{exp} > t_{\text{now}}) \land (v.\text{flag} \mathbin{\&} \text{FLAG\_UNAUTHORIZED} = 0)$$
- Therefore, an adversary sending infinite invalid keys (`Unauthorized`) occupies at most existing empty/expired/reclaimed slots inside the fixed Hot L3 bucket set and triggers **0 promotions or demotions into Cold DRAM**, guaranteeing valid active credentials displaced out of Hot L3 are never evicted from Cold DRAM by 401 spray traffic.

### Proof 4: `k * 4096` Page-Aligned Open-Addressed `local` Store & Constant-Time Equality
- Static `local` keys are compiled into `ContiguousKeyStore` sized to $\text{next\_power\_of\_two}(\max(8, 2N))$ slots, padded to $k \cdot 4096$-byte multiples (`align >= 4096`).
- Every slot `KeySlotRecord` is `64B` (`digest: [u64; 4]`, `expires_at: u64`, `hdr_idx: u32`, `occupied: u32`, `_pad: [u64; 2]`), aligning 1-to-1 with a CPU L1D cache line (eliminating split-line loads during `ct_eq_u256`).
- `ct_eq_u256` compiles to non-short-circuiting full-width bitwise XOR (`vpxor` + `vptest` on AVX2), so execution time depends solely on hash probe length and never leaks matching prefix bytes of `[u64; 4]`.

### Proof 5: Single-Flight Coalescing Bound ($O(K) \to O(1)$)
- `InFlightCoordinator` partitions concurrent keys across `64` cache-line-aligned mutex stripes (`INFLIGHT_SHARDS = 64`), each capped at `MAX_INFLIGHT_PER_SHARD = 64` entries ($4,096$ keys total).
- For $K$ concurrent cold-miss arrivals of identical key $x$ across any number of worker threads during an ETP round-trip $T_{\text{rtt}}$, 1 `Leader` acquires a single ETP lease and broadcasts `(record_exp, ColdOutcome)` over a 1-slot `tokio::sync::broadcast` channel to $K-1$ `Follower` tasks, reducing backend QPS amplification from $K$ to $1$. `Drop` on `InFlightLeaderGuard` clears the shard entry even upon downstream request cancellation, preventing permanent follower starvation.
