# Deep Architecture (`aurora-observability`)

## 1. Metrics Subsystem (`src/metrics/`)

### 1.1 `SharedMetricsArena` (`metrics/shm.rs`)

Allocated once in the NGINX master via `mmap(PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANON)` (with 64-byte aligned heap fallback on non-Unix targets). Compile-time `const assert!` guards lock every boundary:

```text
  Byte Offset        Size (Bytes)   Alignment   Struct / Contents
  -----------------------------------------------------------------------------------------------
  0x0000 .. 0x0040   64 B (1 CL)    64 B        MetricsShmHeader { magic="AURORAM5", version=1, worker_count, _pad[48] }
  0x0040 .. 0x00C0   128 B (2 CL)   64 B        GlobalMetrics (control-plane + fallback global atomics)
  0x00C0 .. end      W * 8,576 B    64 B        [GatewaySlot; worker_count] (134 cache lines per worker)
```

Total arena size is exact: $192 + W \times 8,576\text{ B}$ (`1..=MAX_METRIC_WORKERS`, `MAX_METRIC_WORKERS = 128`).

### 1.2 `GatewaySlot` Cache Geometry (`metrics/slot.rs`)

Each worker slot spans `0x2180 = 8,576` bytes (`134` CPU cache lines) so adjacent workers never trigger MESI false sharing:

```text
  0x0000 .. 0x0040   64 B  (1 CL)    gateway_status_mask    [AtomicU64; 8]   (bits 0..500: Gateway statuses)
  0x0040 .. 0x0080   64 B  (1 CL)    upstream_status_mask   [AtomicU64; 8]   (bits 0..500: Upstream statuses)
  0x0080 .. 0x0140   192 B (3 CL)    counters               [AtomicU64; 24]:
                                       [ 0.. 2]: bytes_in, bytes_out
                                       [ 2.. 9]: request_duration_ns  (7 buckets: <=1ms..>1000ms)
                                       [ 9..16]: gateway_duration_ns  (7 buckets: <=100us..>50ms)
                                       [16..23]: upstream_duration_ns (7 buckets: <=1ms..>1000ms; Upstream only)
                                       [    23]: compression_bytes_saved_total
  0x0140 .. 0x0180   64 B  (1 CL)    lifecycle & sums (0 B padding):
                                       requests_in_flight, ingress_rejected_total, cache_hits_total,
                                       request_duration_sum_ns, gateway_duration_sum_ns, upstream_duration_sum_ns,
                                       upstream_retries_total, ffi_errors_total
  0x0180 .. 0x1180   4 KiB (64 CL)   gateway_status_counts  [AtomicU64; 512] (codes 100..=599 + "other"@500)
  0x1180 .. 0x2180   4 KiB (64 CL)   upstream_status_counts [AtomicU64; 512]
```

**SWMR Lock-Free Write Path (`single_writer = true`)**:
- When constructed via `MetricsStore::single_worker()` or `MetricsStore::from_shared_arena(...)`, `record_request_single_writer` uses `AtomicU64::load(Relaxed)` -> integer add -> `AtomicU64::store(..., Relaxed)` (zero `lock xadd` instructions on x86-64).
- Bitmask publication happens **last** via load-before-store: if `(mask_word & bit) == 0`, publishes with `Ordering::Release` so concurrent exporter `snapshot()` scans (`Ordering::Acquire`) observe the incremented counters.
- **Branchless 3-Layer Latency Buckets**:
  - `ms_latency_bucket_offset(ns)` (`request` & `upstream`): sums 6 boolean predicates `(ns > 1_000_000) + (ns > 5_000_000) + (ns > 10_000_000) + (ns > 50_000_000) + (ns > 250_000_000) + (ns > 1_000_000_000)`.
  - `gw_latency_bucket_offset(ns)` (`gateway`): sums `(ns > 100_000) + (ns > 500_000) + (ns > 1_000_000) + (ns > 5_000_000) + (ns > 10_000_000) + (ns > 50_000_000)`.

### 1.3 Snapshot Aggregation & `delta_since` (`metrics/snapshot.rs`)

- **Lifecycle & Pre-Phase-3 Pre-Accumulation**: `MetricsStore::snapshot()` aggregates `requests_in_flight`, `ingress_rejected_total`, `cache_hits_total`, `upstream_retries_total`, and `ffi_errors_total` across every slot **before** the mask-gated shortcut (`if !has_gw && !has_up { ... continue; }`), and also collects `compression_bytes_saved` before `continue;` so active connections, Phase 1/2 actions, and FFI errors remain visible prior to Phase 3 log completion.
- **Mask-Driven Bit-Scan**: `GatewaySlot::accumulate_status_counts` and `GatewaySnapshot::for_each_status` scan active bits using `word.trailing_zeros()` (`tzcnt`) and `word &= word - 1` (`blsr`).
- **Widened Snapshot Sums (`u128`)**: While each worker's `GatewaySlot` retains compact `AtomicU64` accumulators inside CL 5 (`8,576 B` total slot), `MetricsStore::snapshot()` widens cross-worker `sum_ns` totals to `u128` (`LatencyHistogramSnapshot.sum_ns`) so aggregating many busy workers cannot clamp at `u64::MAX`.

---

## 2. Telemetry Subsystem (`src/telemetry/`)

### 2.1 `TelemetryRecord` 256-Byte Layout (`telemetry/record.rs`)

`TelemetryRecord` (`#[repr(C, align(64))]`, `256 B` = 4 cache lines) carries zero heap pointers:

```text
  Cache Line 0 (0x00..0x40, 64 B — all fields read by trace exporters):
    0x00..0x08 : request_id (u64)           | 0x08..0x10 : duration_ns (u64)
    0x10..0x20 : peer_ip (u128, IPv4-mapped)| 0x20..0x28 : ingress_time_nanos (u64)
    0x28..0x2C : bytes_rx (u32)             | 0x2C..0x30 : bytes_tx (u32)
    0x30..0x38 : upstream_duration_ns (u64) | 0x38..0x3A : route_id (u16)
    0x3A..0x3C : http_status (u16)          | 0x3C..0x3D : method (HttpMethod: u8)
    0x3D..0x3E : response_source (u8)       | 0x3E..0x40 : _cl0_pad ([u8; 2])

  Cache Lines 1..3 (0x40..0x100, 192 B — access-log fields):
    0x40..0x48 : gateway_duration_ns (u64)  | 0x48..0x4A : url_len (u16: 0..=182)
    0x4A..0x100: url_bytes ([u8; 182])
```

`encode_url` truncates cleanly on UTF-8 char boundaries (`char::is_char_boundary` invariant) never exceeding `MAX_URL_BYTES = 182`.

### 2.2 Non-Temporal SPSC Ring & `ContiguousArena` (`telemetry/{arena,ring}.rs`)

- **3-Tier `ContiguousArena::new(bytes)`** (`#[cfg(target_os = "linux")]`):
  1. `mmap(MAP_PRIVATE | MAP_ANONYMOUS | MAP_HUGETLB | MAP_HUGE_2MB)` rounded up to `2 MiB`
  2. Fallback `mmap(MAP_PRIVATE | MAP_ANONYMOUS)`
  3. 4 KiB page-aligned heap fallback (`std::alloc::alloc_zeroed`)
  Every 4,096 B page is eagerly faulted via `ptr::write_volatile` at init (`ArenaBackingKind::{HugePages, ContiguousMmap, Heap}`).
- **Strictly Segregated `SpscTelemetryRing` (`256 B` = 4 CLs)**:
  - CL0 (`RingGeometry`): `capacity`, `mask`, `base` (read-only on hot path).
  - CL1 (`ProducerLine`): `head`, `cached_tail`, `dropped`, `active` spin guard (for shard aliasing when threads > cores).
  - CL2 (`ConsumerLine`): `tail`, `cached_head`, `active`.
  - CL3 (`ArenaSlot`): cold `ContiguousArena` owner.
- **L1d-Bypass Streaming I/O (`x86_64` AVX2 / SSE2 + portable scalar fallback)**:
  - `stream_write_record`: executes `8 x (_mm256_load_si256 + _mm256_stream_si256)` (`vmovntdq`) + `_mm_sfence()` on x86-64-v3, writing `256 B` records directly via write-combining buffers without evicting hot ingress L1d state.
  - `SpscTelemetryRing::drain_batch_into_with_summary`: issues `_MM_HINT_T1` lookahead prefetches, `_mm256_stream_load_si256` (`vmovntdqa`) from the ring, and `_mm256_stream_si256` (`vmovntdq`) + `_mm_sfence()` into the target pool vector while accumulating `TelemetryBatchSummary` in registers.

### 2.3 Cross-Process `SharedTelemetryArena` Seqlock Broadcast Rings (`telemetry/shm.rs`)

```text
  0x0000 .. 0x0040   64 B         TelemetryShmHeader { magic="AURORAT5", version=1, worker_count, ring_capacity }
  0x0040 .. 0x0080   64 B         SharedSubscriberGate { active_subscribers_total: AtomicU32 }
  0x0080 .. 0x0280   512 B        WorkerSubscriberTable { counts: [AtomicU32; 128] }
  0x0280 .. end      W * stride   Contiguous 64B-aligned Worker Rings:
                                    |-- SharedRingMeta (64 B): tail (AtomicU64), emitted (AtomicU64)
                                    |-- slot_seq: [AtomicU64; ring_capacity] (cap >= 64, power of 2)
                                    '-- slots:    [TelemetryRecord; ring_capacity]
```

**Seqlock Correctness Protocol (`push_worker` -> `drain_lane_into`)**:
1. Producer reads `seq = meta.tail` (`idx = seq & mask`).
2. Writes **odd** sentinel `slot_seq[idx] = seq * 2 + 1` -> `fence(Release)` + `_mm_sfence()`.
3. Streams 256 B `TelemetryRecord` via `stream_write_record(dst, record)` (`vmovntdq` + `_mm_sfence()`).
4. Publishes **even** commit `slot_seq[idx].store(seq * 2 + 2, Release)`, then advances `meta.tail` (`Release`).
5. Consumer initializes `cursor = arena.tail(w)` at `subscribe()`. If `cur_tail - cursor > ring_capacity`, jumps `cursor` forward to `cur_tail - ring_capacity` and counts `lag_drops`. For each visited `seq`, verifies `s1 = slot_seq[idx].load(Acquire) == seq * 2 + 2`, atomically copies `32 x AtomicU64` words (`RECORD_WORDS`) to avoid mixed-thread enum UB, executes `fence(Acquire)`, and re-checks `s2 == s1`. Torn or overwritten slots are discarded cleanly as `lag_drops`.

### 2.4 Sharded `TelemetryBatchPool` & Subscriber Fan-Out (`telemetry/{pool,store}.rs`)

- **Core-Local `SubPool`s**: `1..=64` subpools (`64` slots per subpool -> up to `4,096` reusable batch buffers), auto-sized within `max(16 MiB, ram_bytes / 16)` (`MIN_BATCH_CAPACITY = 256`, `DEFAULT_BATCH_CAPACITY = 512`, `SINGLE_CORE_FLOOR_BATCH_CAPACITY = 1024`). Each `TelemetryBatchSlot` fits in `64 B` (`leases: AtomicU32` + `TelemetryBatchSummary` fields) behind a `64 B` `AlignedBitmap(AtomicU64)`. Last `TelemetryBatch::drop` clears `records` and returns the slot bit via `fetch_and(!(1 << slot_bit), Release)` with zero heap deallocation.
- **Bounded Slow-Subscriber Eviction**: Each `TelemetrySubscriber` queue cap is clamped to `[4, clamp(pool.total_slots() / 2, 32, 512)]`. When full, `flush_lane` evicts the oldest queued batch (`pop_front()`), increments `subscriber.dropped_batches`, and keeps sibling exporters isolated. Subscribers wake when `queued >= trigger_batches` (`min(32, max_batches)`) via `BatchThresholdFuture`.

---

## 3. Weyl Head-Based Sampling & Node Probes (`src/sampling/`, `src/node.rs`)

- **`TelemetrySampling` (`sampling/{state,telemetry}.rs`)**:
  - `threshold == 0` (`off()`) and `threshold == THRESHOLD_ALWAYS = 1 << 63` (`always()`) short-circuit without touching TLS.
  - Fractional rates pre-compute `round(rate * 2^63)`; `keep_threshold` adds `GOLDEN = 0x9E37_79B9_7F4A_7C15` (odd -> full period $2^{64}$ on Weyl sequence) to per-thread `WORKER_TLS.weyl` and checks `(c >> 1) < threshold`. `seed_worker(lane)` phases parallel workers by `lane * GOLDEN`.
- **Node OS Probes (`node.rs`)**:
  - `CpuStatSampler` retains one open `/proc/stat` `RawFd` (`O_RDONLY | O_CLOEXEC`) across ticks and reads 128 B via `libc::pread(..., 0)` into a stack buffer (0 heap allocations, 0 open/close VFS walks).
  - `sample_memory_optimal()` reads cgroup v2 `/sys/fs/cgroup/memory.current` + `memory.max` first, falling back to `libc::sysinfo()`.
