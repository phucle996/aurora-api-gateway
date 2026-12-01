# Dual-VM KVM Benchmark Pattern & Fabric Baseline Guide (`tc`-Shaped)

Repeatable pattern for comparative A/B proxy benchmarking across **two isolated KVM virtual machines** with **mandatory Linux `tc` network emulation**, pre-flight shaped fabric baseline measurement, and deterministic snapshot revert between candidates.

> [!IMPORTANT]
> Never benchmark proxies over unshaped KVM `virtio-net` memory-bus bridges (`~0.08 ms`, uncapped Gbps): unrealistic zero-jitter bridges mask `NGX_AGAIN` write stalls, head-of-line blocking, TCP congestion dynamics (`BBR`/`cubic`), and retransmission jitter. Apply a deterministic `tc netem` profile before baseline capture and re-verify it after every snapshot revert.

---

## 1. Dual-VM Topology & `tc` Shaping Placement

```text
  [Host Hypervisor (Bare Metal)]
     |-- Host cores {0..3}  --vcpupin 1:1--> [VM1: Client (wrk/oha)]
     |                                            |
     |                                      (tc netem on vm1_iface)
     |                                            v
     |-- Isolated virtio-net Bridge <====== shaped RTT / jitter / loss / rate ======>
     |                                            ^
     |                                      (tc netem on vm2_iface)
     |                                            |
     '-- Host cores {4..7}  --vcpupin 1:1--> [VM2: Proxy DUT (Aurora / Envoy / Kong / NGINX)]
                                                  ^
                                      virsh snapshot-revert clean-baseline
```

### Standard Reproducible `tc netem` Profiles
Apply half of the target two-way RTT on `VM1` egress and half on `VM2` egress (symmetric bidirectional shaping), or one-way on `VM1`/`VM2` (`distribution normal` used whenever `jitter > 0`):

| Profile ID | One-Way Delay ± Jitter | Effective RTT | Loss | Link Rate (`netem rate`) | Target Use Case |
|---|---:|---:|---:|---:|---|
| **`dc-lan-10g`** | `0.25ms ± 0.05ms` | `~0.5 ms` | `0.0%` | `10gbit` | Intra-AZ / East-West microservice mesh |
| **`metro-wan-1g`** | `4.0ms ± 0.5ms` | `~8.0 ms` | `0.02%` | `1gbit` | Cross-AZ / regional gateway edge |
| **`lossy-edge-200m`** | `15.0ms ± 3.0ms` | `~30.0 ms` | `0.20%` | `200mbit` | Public internet / mobile ingress stress |

Example command on each interface:
```bash
tc qdisc replace dev eth0 root netem delay 4ms 0.5ms distribution normal loss 0.02% rate 1gbit
```

---

## 2. Clean Snapshot + `tc` Re-Arm State Machine

```text
  [clean-baseline snapshot]
       |
       +--> 1. Apply tc profile (VM1 + VM2) -> verify `tc qdisc show`
       +--> 2. Measure Shaped KVM Baseline (`ping` RTT floor, `iperf3` capped rate, `%st` steal, `vPMU`)
       |
       +--> 3. Candidate A (e.g. Aurora): start -> warmup -> load -> collect RPS/P99/%st/RSS
       |          '-- virsh snapshot-revert <vm2> clean-baseline -> re-apply tc on VM2
       |
       +--> 4. Candidate B (e.g. Envoy / Kong): start -> warmup -> load -> collect
       |          '-- virsh snapshot-revert <vm2> clean-baseline
       |
       '--> 5. Clear VM1 tc qdisc on exit + verify VM2 back at `clean-baseline`
```

Why re-apply `tc` on VM2 right after `virsh snapshot-revert`:
- Because `clean-baseline` holds an untouched base OS image (so you can swap profiles like `dc-lan-10g` vs `metro-wan-1g` cleanly without recreating VM snapshots), `run_kvm_ab.py` reverts VM2 first and pushes the selected `tc qdisc replace` onto VM2 before starting each proxy candidate.

---

## 3. Pre-Flight Shaped KVM Baseline Metrics

| Baseline Metric | Capture Command | Validation Rule |
|---|---|---|
| **Active `tc` Qdisc Proof** | `tc qdisc show dev <iface>` (VM1 & VM2) | Must list `qdisc netem` with non-zero delay/rate |
| **Guest CPU Steal (`%st`)** | `/proc/stat` (`cpu` col 8) before & after load | `< 0.10%` (discard if hypervisor overcommits CPU) |
| **Shaped Fabric RTT ($L_{\text{tc}}$)** | `ping -c 100 -i 0.01 <vm2_ip>` | Must match `tc` configured RTT within jitter bounds |
| **Shaped Link Ceiling ($B_{\text{tc}}$)** | `iperf3 -c <vm2_ip> -P 4 -t 5 --json` | Confirms `tc` rate cap is enforced accurately |
| **vPMU Availability** | `perf stat -e cycles,instructions -- true` | Checks `-cpu host,pmu=on` & `perf_event_paranoid <= 2` |
| **Vanilla NGINX Floor** | `gateway off;` / baseline NGINX over shaped link | Reference $\text{RPS}_0$ & $L_0$ under identical `tc` physics |

---

## 4. Analytical Normalization Over Shaped Channel

1. **Net Proxy Processing + Queue Overhead above Shaped Wire**:
   $$L_{\text{overhead}}(X) = L_{\text{P50}}(X) - L_{\text{tc,P50}}$$
2. **Adapter Tail-Latency Delta vs Vanilla NGINX (under active `tc` queueing)**:
   $$\Delta L_{\text{P99}} = L_{\text{P99}}(\text{Aurora}) - L_{\text{P99}}(\text{Vanilla NGINX})$$
3. **Throughput Delta ($A$ vs $B$)**:
   $$\Delta \text{RPS}_{A/B} = \frac{\text{RPS}_A - \text{RPS}_B}{\text{RPS}_B} \times 100\%$$
