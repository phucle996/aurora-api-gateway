# Architecture & Memory Layout (`aurora-observability`)

## 1. Metrics Subsystem (`src/metrics/`)

### 1.1 `SharedMetricsArena` (`metrics/shm.rs`, `METRICS_SHM_VERSION = 2`)

Allocated once in the NGINX master via `mmap(PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANON)` (64B-aligned heap fallback on non-Unix). Compile-time `const assert!` guards lock every offset:

```text
  Offset            Size           Align   Contents
  -----------------------------------------------------------------------------------
  0x0000 .. 0x0040  64 B  (1 CL)   64 B    MetricsShmHeader { magic="AURORAM5", ver=2, worker_count }
  0x0040 .. 0x0080  64 B  (1 CL)   64 B    GlobalMetrics { config_reloads_total, config_reload_errors, active_generation }
  0x0080 .. end     W * 8,576 B    64 B    [GatewaySlot; worker_count] (1..=128)
```

Total size: `128 + W * 8,576` bytes (`34.4 KiB` for `W = 4`; `1.05 MiB` for `W = 128`).

### 1.2 `GatewaySlot` (`metrics/slot.rs`, `0x2180 = 8,576 B` = 134 CLs)

```text
  0x0000 .. 0x0040  64 B  (1 CL)   gateway_status_mask    [AtomicU64; 8]   (bits 0..=500)
  0x0040 .. 0x0080  64 B  (1 CL)   upstream_status_mask   [AtomicU64; 8]   (bits 0..=500)
  0x0080 .. 0x0140  192 B (3 CL)   counters               [AtomicU64; 24]:
                                     [0..2]   bytes_in, bytes_out
                                     [2..9]   request_duration_ns  (<=1,5,10,50,250,1000ms, >1000ms)
                                     [9..16]  gateway_duration_ns  (<=100us,500us,1,5,10,50ms, >50ms)
                                     [16..23] upstream_duration_ns (same ms bounds; Upstream only)
                                     [23]     compression_bytes_saved_total
  0x0140 .. 0x0180  64 B  (1 CL)   requests_in_flight, ingress_rejected_total, cache_hits_total,
                                   request_duration_sum_ns, gateway_duration_sum_ns, upstream_duration_sum_ns,
                                   upstream_retries_total, ffi_errors_total
  0x0180 .. 0x1180  4 KiB (64 CL)  gateway_status_counts  [AtomicU64; 512] (codes 100..=599 + other@500)
  0x1180 .. 0x2180  4 KiB (64 CL)  upstream_status_counts [AtomicU64; 512]
```

**SWMR Write Invariants (`metrics/store.rs`):**
- When `single_writer == true` (`from_shared_arena` / `single_worker`), hot methods (`record_request`, `request_enter`, `request_leave`, `ingress_reject`, `cache_hit`, `ffi_error`, `compression_bytes_saved`) mutate `own_slot` with `load(Relaxed)` + integer arithmetic + `store(Relaxed)` (**zero `lock` prefixes**).
- Multi-writer fallbacks (`*_multi`) are marked `#[cold] #[inline(never)]` so LLVM never inlines `lock` RMW instructions or TLS lane lookup into the worker hot path.
- Status bitmasks are published **last** (`Ordering::Release` only on `0 -> 1` bit transition) so concurrent `snapshot()` readers (`Ordering::Acquire`) observe the incremented status counters.
- `MetricsStore::snapshot()` pre-accumulates lifecycle counters (`requests_in_flight`, `ingress_rejected_total`, `cache_hits_total`, `upstream_retries`, `ffi_errors_total`) and `compression_bytes_saved` before the empty-status-mask fast skip, and widens cross-worker `sum_ns` totals to `u128`.

---

## 2. Telemetry Subsystem (`src/telemetry/`)

### 2.1 `TelemetryRecord` (`telemetry/record.rs`, `256 B` = 4 CLs, `align(64)`)

```text
  CL 0 (0x00..0x40 — fields read by trace exporters):
    0x00..0x08 request_id (u64)           | 0x08..0x10 duration_ns (u64)
    0x10..0x20 peer_ip (u128)             | 0x20..0x28 ingress_time_nanos (u64)
    0x28..0x2C bytes_rx (u32)             | 0x2C..0x30 bytes_tx (u32)
    0x30..0x38 upstream_duration_ns (u64) | 0x38..0x3A route_id (u16)
    0x3A..0x3C http_status (u16)          | 0x3C..0x3D method (HttpMethod: u8)
    0x3D..0x3E response_source (u8)       | 0x3E..0x40 _cl0_pad ([u8; 2])

  CL 1..3 (0x40..0x100 — access-log fields):
    0x40..0x48 gateway_duration_ns (u64)  | 0x48..0x4A url_len (u16: 0..=182)
    0x4A..0x100 url_bytes ([u8; 182])     (UTF-8 char-boundary truncated)
```

### 2.2 `SharedTelemetryArena` (`telemetry/shm.rs`, `TELEMETRY_SHM_VERSION = 1`)

Unified backing for both multi-process NGINX workers and standalone `TelemetryStore` instances:

```text
  0x0000 .. 0x0040  64 B         TelemetryShmHeader { magic="AURORAT5", ver=1, worker_count, ring_capacity }
  0x0040 .. 0x0080  64 B         SharedSubscriberGate { active_subscribers_total: AtomicU32 }
  0x0080 .. 0x0280  512 B        WorkerSubscriberTable { counts: [AtomicU32; 128] }
  0x0280 .. end     W * stride   Worker rings (stride = 64 + C * 8 + C * 256):
                                   |-- SharedRingMeta (64 B): tail (AtomicU64), emitted (AtomicU64)
                                   |-- slot_seq: [AtomicU64; C] (C >= 64, power of two; default 4096)
                                   '-- slots:    [TelemetryRecord; C]
```

Total SHM size: `640 + W * (64 + C * 264)` bytes (`4.13 MiB` for `W = 4, C = 4096`).

**Cached Direct Push & Seqlock Protocol (`push_ring_direct` -> `drain_lane_into`):**
- `TelemetryStore` caches `gate_ptr`, `own_meta`, `own_seq_ptr`, `own_slots_ptr`, and `ring_mask` at init so `has_subscribers()` compiles to one `Acquire` load and `emit()` performs zero stride multiplications or enum dispatches.
- Producer writes odd sentinel `seq * 2 + 1` -> `fence(Release)` + `_mm_sfence()` -> `stream_write_record` (`8x vmovntdq` + `_mm_sfence()` on x86-64 AVX2, `16x movntdq` on SSE2, `copy_nonoverlapping` elsewhere) -> publishes even commit `seq * 2 + 2` (`Release`) -> advances `tail` (`Release`).
- Consumer initializes `cursor = arena.tail(w)` on first subscribe. If `cur_tail - cursor > C`, advances `cursor` to `cur_tail - C` and records `lag_drops`. Each slot reads `s1 = slot_seq.load(Acquire) == seq * 2 + 2`, copies `32 x AtomicU64` words (avoiding mixed-thread enum UB), runs `fence(Acquire)`, and re-verifies `s2 == s1`; torn/overwritten slots count as `lag_drops`.

### 2.3 `TelemetryBatchPool` & Fan-Out (`telemetry/{pool,store}.rs`)

- **Core-local `SubPool`s**: `1..=64` subpools x `64` slots (`AlignedBitmap(AtomicU64)` + `64 B` `TelemetryBatchSlot`), sized within `max(16 MiB, RAM / 16)`. Last `TelemetryBatch::drop` clears the slot `Vec` in place and releases its bitmap bit without freeing heap memory.
- **Zero-alloc `flush_lane`**: `TelemetryStore.subscribers` uses copy-on-write `Mutex<Arc<[Arc<SubscriberInner>]>>` and a stack-allocated `[Option<Waker>; 8]` inline waker array (heap fallback only for `> 8` concurrent exporters).
- **Bounded slow-subscriber isolation**: Each subscriber queue caps at `clamp(max_batches, 4, clamp(pool_slots / 2, 32, 512))`. Overflow evicts the oldest batch (`pop_front`) and increments `subscriber.dropped_batches()` without stalling workers or sibling exporters.
