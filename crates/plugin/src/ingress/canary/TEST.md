# Canary Plugin Verification & Test Matrix

## 1. Unit & Static Analysis Tests

| Scope | Location | Verified Invariants | Command |
| :--- | :--- | :--- | :--- |
| **Plugin Behavior & Strict Boundaries (`4` tests)** | `crates/aurora-plugin/src/ingress/canary/plugin.rs` & `ingress/mod.rs` | 1. Exact `name` + `value` header rules (ASCII case-insensitive, OWS-trimmed) force canary even when `hash_headers` are absent while prefix/suffix/substring near-misses stay on baseline; missing/partial/blank `hash_headers` stay 100% deterministically on baseline (`0` PRNG fallback); `AccessLevel::Read` preserves headers verbatim.<br>2. Multi-header (`["x-tenant-id", "x-user-id"]`) 20,000-pair distribution matches `125‰`, and increasing `ratio` `125 -> 350` keeps 100% of prior canary users pinned.<br>3. Rejects `ratio: 0`, `ratio: 1000`, `ratio: 1001`, empty `hash_headers: []`, unknown/legacy fields (`hash_strategy`, `operator`), and whitespace rule values; allows custom instance `id` (`"canary_main"`) paired with `"kind": "canary"`, rejects missing target upstream, and resolves dense `u16` index directly inside `CanaryPlugin::from_config`.<br>4. Verifies packed `u32` target preservation alongside `request_mirror` and cancellation on reject. | `cargo test -p aurora-plugin canary` |
| **Schema Validation & Sync Cross-Domain Checks (`76+24` tests)** | `crates/aurora-plugin/src/ingress/canary/validation.rs`, `aurora-control-worker` | Pre-sync config validation (`CanarySchemaConfig` with `#[serde(deny_unknown_fields)]`, exact `{ "name", "value" }` rules), multi-instance `"kind": "canary"` (`canary-orders` & `canary-payments`), route resolution by instance `id`, `http1 -> http2` canary upstream allowance, and rejection of missing `canary_upstream` ID. | `cargo test -p aurora-control-worker` |
| **Edge Runtime Wiring & Multi-Instance Plan (`3` tests)** | `crates/aurora-gateway/src/runtime/plugin.rs`, `pipeline/http2/downstream.rs` | `test_build_plugin_table_supports_multi_instance_id_and_kind_across_all_phases` (two routes with distinct `canary-orders`/`canary-payments`, `ip-orders`/`ip-payments`, `cors-orders`) and `test_h2_canary_target_missing_resolution`. | `cargo test -p aurora-gateway --lib runtime::plugin` |
| **Hot-Path ASM Invariant** | `target/release/deps/aurora_plugin-435d52d5c98ba3f1.s` | Confirms `388` total instructions (`152 B` stack), `0` `jmpq *%reg` jump tables, `0` `alloc::*` heap calls, `0` `divq`, `0` `ud2`, `0` `lock *`, `0` TLS lookups (`__tls_get_addr`), BMI2 `mulxq $1000`, `movw %ax, (%rcx)` target write, and `0` `contains_ascii_icase`. | `RUSTFLAGS="-C target-cpu=x86-64-v3" cargo rustc -p aurora-plugin --release --lib -- --emit=asm` |

---

## 2. Control Plane Sync & Upstream Wiring Verification

| Test Case | Verified Component | Result |
| :--- | :--- | :--- |
| **Explicit `kind` & Instance ID Routing** | `aurora-control-worker` (`plugins.json` + `routes.json`) | Legacy `plugins.json` without explicit `"kind"` rejected cleanly (`missing field kind`); routes reference custom instance IDs across `ingress`, `ingress`, and `egress`. |
| **Dense `u16` Direct Construction** | `aurora-plugin::instantiate_plugin` + `aurora-gateway/src/runtime/plugin.rs` | Resolved `canary_upstream` -> plain `canary_upstream_id: u16` directly at `CanaryPlugin::from_config` after core `upstreams` load. |
| **Upstream ID Presence Verification** | `aurora-control-worker/src/sync.rs` | Verifies `canary_upstream` exists in `upstreams.json` without blocking protocol evolution (e.g., `http1` baseline + `http2` canary), preserving LKG on missing IDs. |

---

## 3. Isolated Dual-Node KVM End-to-End & Adversarial Matrix (`EC01`–`EC07`)

Executed live between `aurora-obs` and `aurora-gateway` (`x86-64-v3` release binaries) against independent 4-worker Nginx backends (`:18081` `base`, `:18091` `canary`, `:18093` `mirror`), H2C backend `:8082` (`pong`), and closed port `:18099`:

| Test ID | Scenario & Setup | Assertion | Measured Result |
| :--- | :--- | :--- | :--- |
| **`EC01`** | **Multi-Instance `id`+`kind` & Sync Rejections**: two `kind: "canary"` instances (`canary-orders -> backend-canary`, `canary-payments -> backend-mirror`) + negative sync tests (`dup-id` duplicate & `ghost-upstream`) | Distinct routes isolate independent targets; duplicate plugin ID & unknown `canary_upstream` fail validation cleanly without writing runtime `.bin` | `/orders` -> `canary` (w/ hdr), `base` (missing); `/payments` -> `mirror` (`gold`), `base` (none); both invalid configs `REJECTED` (`PASS`) |
| **`EC02`** | **Cross-Protocol Canary Upgrade (`http1 -> http2`)**: `orders-rt` baseline `backend-base` (`http1`) + `canary_upstream: backend-h2` (`http2` H2C `:8082`, triggered by `x-proto: h2`) | Sync compiles without rejecting protocol difference; HTTP/1.1 client transparently upgrades to HTTP/2 canary upstream on rule match | Baseline: `200 "base"`; Canary rule hit: `200 "pong"` over H2C (`PASS`) |
| **`EC03`** | **Packed `u32` Target Sharing (`canary` + `request_mirror`)**: route chains `["canary-hdr", "mirror-100"]` (`100%` mirror to `:18093`); 25 baseline + 25 canary requests | Setting upper/lower primary target preserves mirror bits simultaneously on both baseline and canary paths | Origin counters: `base=25`, `canary=25`, `mirror=50` exact (`PASS`) |
| **`EC04`** | **OWS Rules, Omitted `value` (`exists`), Multi-Value & Hash Parity**: OWS-padded `x-mode: "  alpha\t "`, empty `x-debug:`, case-insensitive `contains`, duplicate `x-beta` headers, and 100 `x-user-id` pairs raw vs OWS-padded | All 4 rule edge cases route to `canary`; OWS padding around hash keys produces 0 cohort drift | `4/4` rule cases `canary`; **`0/100`** hash OWS mismatches (`PASS`) |
| **`EC05`** | **Missing / Partial / Blank-Space Hash Safety (`ratio: 999`)**: 60 reqs each with both headers missing, one missing, and whitespace-only (`"\t   "`), plus 50 valid pairs | Missing or whitespace-only `hash_headers` never leak to canary even at `99.9%` ratio | `0/60` both missing, `0/60` one missing, `0/60` blank OWS (`0%` leak); `50/50` valid hit canary (`PASS`) |
| **`EC06`** | **Boundary `1‰` / `200‰` / `999‰` & Monotonic `100 -> 300 -> 800`**: 5,000 distinct keys per boundary ratio; 1,000 keys re-tested across live config reloads `100 -> 300 -> 800` | Empirical counts track target permille; widening rollout preserves 100% of earlier canary keys | `1‰`: `3/5000` (`0.6‰`), `200‰`: `965/5000` (`193.0‰`), `999‰`: `4992/5000` (`998.4‰`); cohort `89 -> 307 -> 796` with **`0`** regressions (`PASS`) |
| **`EC07`** | **Closed Canary Upstream Fail-Closed**: `canary_upstream` points to closed TCP port `:18099` (`RST`); 10 baseline + 10 `x-canary: true` requests | Down canary returns `502` and NEVER silently falls back to `backend-base`, while healthy baseline requests stay `200` | `10/10` baseline `200`, `10/10` canary `502`, `origin_base_hits = 10` (`PASS`) |

---

## 4. Reproducing Checks Locally

```bash
# Formatting & Strict Lints
cargo fmt --all --check
cargo clippy -p aurora-plugin -p aurora-control-worker -p aurora-gateway --all-targets --all-features -- -D warnings

# Unit & Integration Tests
cargo test -p aurora-plugin --lib canary
cargo test -p aurora-control-worker
cargo test -p aurora-gateway --lib runtime::plugin
```
