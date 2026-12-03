#!/usr/bin/env python3
"""
run_kvm_ab.py — Reusable Dual-VM KVM A/B Benchmark, Snapshot & `tc netem` Runner.

Automates:
  1. Enforcing realistic `tc netem` shaping on both VM1 (client) and VM2 (proxy DUT)
  2. Pre-flight shaped KVM baseline probes (`tc qdisc show`, `%st` steal, `ping` RTT, `iperf3`, vPMU)
  3. Clean `virsh snapshot-revert` before every proxy candidate + re-applying VM2 `tc` shaping
  4. Warmup -> timed `oha`/`wrk` load -> RSS + `%st` + RPS/P50/P99 collection
  5. Reverting VM2 back to `clean-baseline` and clearing VM1 `tc` qdisc on exit

Use `--dry-run` to verify exact `virsh`, `tc`, SSH, and load commands safely.
"""

import argparse
import json
import os
import re
import shlex
import statistics
import subprocess
import sys
import time


DEFAULT_CONFIG = {
    "vm1_client": {
        "ssh": "root@192.168.122.11",
        "iface": "eth0",
        "load_tool": "oha",
    },
    "vm2_dut": {
        "domain": "aurora-dut",
        "snapshot": "clean-baseline",
        "ssh": "root@192.168.122.12",
        "iface": "eth0",
        "ip": "192.168.122.12",
        "port": 8080,
    },
    "network_profile": {
        "name": "metro-wan-1g",
        "delay_ms": 4.0,
        "jitter_ms": 0.5,
        "loss_pct": 0.02,
        "rate": "1gbit",
    },
    "workload": {
        "path": "/api/v1/allow",
        "connections": 64,
        "threads": 4,
        "warmup_secs": 5,
        "duration_secs": 30,
    },
    "candidates": [
        {
            "id": "vanilla_nginx",
            "name": "Vanilla NGINX (Baseline)",
            "start_cmd": "systemctl start nginx-vanilla",
            "pid_cmd": "pgrep -o nginx",
        },
        {
            "id": "aurora",
            "name": "Aurora Gateway (C Adapter + Rust FFI)",
            "start_cmd": "systemctl start aurora-control-worker && systemctl start nginx-aurora",
            "pid_cmd": "pgrep -o nginx",
        },
        {
            "id": "envoy",
            "name": "Envoy Proxy",
            "start_cmd": "systemctl start envoy",
            "pid_cmd": "pgrep -o envoy",
        },
    ],
}


def run_cmd(cmd, dry_run=False, check=True):
    if dry_run:
        print(f"[DRY-RUN] {cmd}")
        return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
    res = subprocess.run(cmd, shell=True, text=True, capture_output=True)
    if check and res.returncode != 0:
        raise RuntimeError(f"Command failed ({res.returncode}): {cmd}\n{res.stderr.strip()}")
    return res


def ssh_cmd(target, remote_cmd, dry_run=False, check=True):
    quoted = shlex.quote(remote_cmd)
    return run_cmd(
        f"ssh -o BatchMode=yes -o ConnectTimeout=5 {shlex.quote(target)} {quoted}",
        dry_run=dry_run,
        check=check,
    )


def build_tc_replace_cmd(iface, net_cfg):
    delay_ms = float(net_cfg.get("delay_ms", 0.0))
    jitter_ms = float(net_cfg.get("jitter_ms", 0.0))
    loss_pct = float(net_cfg.get("loss_pct", 0.0))
    rate = str(net_cfg.get("rate", "")).strip()

    if delay_ms <= 0.0 and loss_pct <= 0.0 and not rate:
        raise ValueError("network_profile must configure non-zero delay_ms, loss_pct, or rate")

    parts = ["tc", "qdisc", "replace", "dev", shlex.quote(iface), "root", "netem"]
    if delay_ms > 0.0:
        parts.extend(["delay", f"{delay_ms:g}ms"])
        if jitter_ms > 0.0:
            parts.extend([f"{jitter_ms:g}ms", "distribution", "normal"])
    if loss_pct > 0.0:
        parts.extend(["loss", f"{loss_pct:g}%"])
    if rate:
        parts.extend(["rate", shlex.quote(rate)])
    return " ".join(parts)


def apply_tc_on_node(ssh_target, iface, net_cfg, dry_run=False):
    tc_cmd = build_tc_replace_cmd(iface, net_cfg)
    ssh_cmd(ssh_target, f"{tc_cmd} && tc qdisc show dev {shlex.quote(iface)}", dry_run=dry_run)


def clear_tc_on_node(ssh_target, iface, dry_run=False):
    ssh_cmd(ssh_target, f"tc qdisc del dev {shlex.quote(iface)} root 2>/dev/null || true", dry_run=dry_run, check=False)


def revert_and_wait_vm(domain, snapshot, ssh_target, dry_run=False, timeout_secs=60):
    run_cmd(f"virsh snapshot-revert {shlex.quote(domain)} {shlex.quote(snapshot)}", dry_run=dry_run)
    if dry_run:
        ssh_cmd(ssh_target, "true", dry_run=True)
        return
    state = run_cmd(f"virsh domstate {shlex.quote(domain)}").stdout.strip().lower()
    if "running" not in state:
        run_cmd(f"virsh start {shlex.quote(domain)}")

    deadline = time.time() + timeout_secs
    while time.time() < deadline:
        res = ssh_cmd(ssh_target, "true", check=False)
        if res.returncode == 0:
            return
        time.sleep(1.0)
    raise TimeoutError(f"Timed out waiting for SSH on {ssh_target} after snapshot revert")


def parse_proc_stat_steal(raw_line):
    parts = raw_line.strip().split()
    if len(parts) < 9 or parts[0] != "cpu":
        return 0, 1
    vals = [int(x) for x in parts[1:]]
    return vals[7], max(sum(vals), 1)


def measure_kvm_baseline(cfg, dry_run=False):
    vm1 = cfg["vm1_client"]["ssh"]
    vm2 = cfg["vm2_dut"]["ssh"]
    vm2_ip = cfg["vm2_dut"]["ip"]
    net_cfg = cfg["network_profile"]

    if dry_run:
        ssh_cmd(
            vm2,
            f"nproc && cat /proc/sys/kernel/perf_event_paranoid && "
            f"tc qdisc show dev {shlex.quote(cfg['vm2_dut']['iface'])} && "
            f"perf stat -e cycles,instructions -- true || true",
            dry_run=True,
        )
        ssh_cmd(vm1, f"ping -c 100 -i 0.01 {shlex.quote(vm2_ip)}", dry_run=True)
        ssh_cmd(vm1, f"iperf3 -c {shlex.quote(vm2_ip)} -P 4 -t 5 --json || true", dry_run=True)
        return {
            "tc_profile": net_cfg,
            "vcpus": "[DRY-RUN]",
            "perf_paranoid": "[DRY-RUN]",
            "vpmu_ok": False,
            "ping_rtt": None,
            "iperf_gbps": None,
        }

    info = ssh_cmd(
        vm2,
        "nproc; cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || echo unknown; "
        "(perf stat -e cycles,instructions -- true >/dev/null 2>&1 && echo VPMU_OK || echo VPMU_BLOCKED)",
        check=False,
    ).stdout.splitlines()
    vcpus = int(info[0]) if len(info) > 0 and info[0].isdigit() else None
    paranoid = info[1] if len(info) > 1 else "unknown"
    vpmu_ok = len(info) > 2 and "VPMU_OK" in info[2]

    tc_verify = ssh_cmd(vm2, f"tc qdisc show dev {shlex.quote(cfg['vm2_dut']['iface'])}").stdout
    if "netem" not in tc_verify:
        raise RuntimeError(f"Expected active netem qdisc on VM2 before baseline, got:\n{tc_verify}")

    ping_out = ssh_cmd(vm1, f"ping -c 100 -i 0.01 {shlex.quote(vm2_ip)}", check=False).stdout
    rtts = [float(m.group(1)) for m in re.finditer(r"time=([0-9.]+)\s*ms", ping_out)]
    rtt_stats = None
    if rtts:
        rtts_sorted = sorted(rtts)
        p99_idx = min(len(rtts_sorted) - 1, int(len(rtts_sorted) * 0.99))
        rtt_stats = {
            "min_ms": min(rtts_sorted),
            "p50_ms": statistics.median(rtts_sorted),
            "p99_ms": rtts_sorted[p99_idx],
        }

    iperf_gbps = None
    iperf_res = ssh_cmd(vm1, f"iperf3 -c {shlex.quote(vm2_ip)} -P 4 -t 5 --json", check=False)
    if iperf_res.returncode == 0 and iperf_res.stdout.strip():
        try:
            data = json.loads(iperf_res.stdout)
            iperf_gbps = round(data["end"]["sum_received"]["bits_per_second"] / 1e9, 3)
        except (KeyError, ValueError, TypeError):
            pass

    return {
        "tc_profile": net_cfg,
        "vcpus": vcpus,
        "perf_paranoid": paranoid,
        "vpmu_ok": vpmu_ok,
        "ping_rtt": rtt_stats,
        "iperf_gbps": iperf_gbps,
    }


def run_candidate(cfg, cand, dry_run=False):
    vm1_cfg = cfg["vm1_client"]
    vm1 = vm1_cfg["ssh"]
    tool = vm1_cfg.get("load_tool", "oha")
    vm2_cfg = cfg["vm2_dut"]
    vm2 = vm2_cfg["ssh"]
    net_cfg = cfg["network_profile"]

    url = f"http://{vm2_cfg['ip']}:{vm2_cfg['port']}{cfg['workload']['path']}"
    conns = int(cfg["workload"]["connections"])
    threads = int(cfg["workload"]["threads"])
    warmup = int(cfg["workload"]["warmup_secs"])
    dur = int(cfg["workload"]["duration_secs"])

    revert_and_wait_vm(vm2_cfg["domain"], vm2_cfg["snapshot"], vm2, dry_run=dry_run)
    apply_tc_on_node(vm2, vm2_cfg["iface"], net_cfg, dry_run=dry_run)
    ssh_cmd(vm2, cand["start_cmd"], dry_run=dry_run)
    if not dry_run:
        time.sleep(1.0)

    if tool == "oha":
        ssh_cmd(vm1, f"oha -c {conns} -z {warmup}s --no-tui {shlex.quote(url)} >/dev/null", dry_run=dry_run)
    else:
        ssh_cmd(vm1, f"wrk -t{threads} -c{conns} -d{warmup}s {shlex.quote(url)} >/dev/null", dry_run=dry_run)

    stat_before = ssh_cmd(vm2, "head -n 1 /proc/stat", dry_run=dry_run).stdout
    rss_before_raw = ssh_cmd(vm2, f"pid=$({cand['pid_cmd']}); awk '/VmRSS/{{print $2}}' /proc/$pid/status", dry_run=dry_run).stdout

    if tool == "oha":
        load_out = ssh_cmd(vm1, f"oha -c {conns} -z {dur}s --no-tui --output-format json {shlex.quote(url)}", dry_run=dry_run).stdout
    else:
        load_out = ssh_cmd(vm1, f"wrk -t{threads} -c{conns} -d{dur}s --latency {shlex.quote(url)}", dry_run=dry_run).stdout

    stat_after = ssh_cmd(vm2, "head -n 1 /proc/stat", dry_run=dry_run).stdout
    rss_after_raw = ssh_cmd(vm2, f"pid=$({cand['pid_cmd']}); awk '/VmRSS/{{print $2}}' /proc/$pid/status", dry_run=dry_run).stdout

    if dry_run:
        return {"id": cand["id"], "name": cand["name"], "status": "dry-run"}

    s0, t0 = parse_proc_stat_steal(stat_before)
    s1, t1 = parse_proc_stat_steal(stat_after)
    steal_pct = round(100.0 * max(0, s1 - s0) / max(1, t1 - t0), 3)

    rss_start_kb = int(rss_before_raw.strip()) if rss_before_raw.strip().isdigit() else None
    rss_end_kb = int(rss_after_raw.strip()) if rss_after_raw.strip().isdigit() else None

    result = {
        "id": cand["id"],
        "name": cand["name"],
        "steal_pct": steal_pct,
        "rss_start_kb": rss_start_kb,
        "rss_end_kb": rss_end_kb,
        "rps": None,
        "p50_ms": None,
        "p99_ms": None,
    }

    if tool == "oha" and load_out.strip():
        parsed = json.loads(load_out)
        summary = parsed.get("summary", {})
        pcts = parsed.get("latencyPercentiles", {})
        result["rps"] = round(float(summary.get("requestsPerSec", 0.0)), 1)
        result["p50_ms"] = round(float(pcts.get("p50", 0.0)) * 1000.0, 3) if "p50" in pcts else None
        result["p99_ms"] = round(float(pcts.get("p99", 0.0)) * 1000.0, 3) if "p99" in pcts else None
    elif tool == "wrk":
        m_rps = re.search(r"Requests/sec:\s*([0-9.]+)", load_out)
        m_p50 = re.search(r"50%\s+([0-9.]+)(us|ms|s)", load_out)
        m_p99 = re.search(r"99%\s+([0-9.]+)(us|ms|s)", load_out)
        if m_rps:
            result["rps"] = float(m_rps.group(1))
        for key, match in [("p50_ms", m_p50), ("p99_ms", m_p99)]:
            if match:
                val, unit = float(match.group(1)), match.group(2)
                mult = 0.001 if unit == "us" else (1.0 if unit == "ms" else 1000.0)
                result[key] = round(val * mult, 3)

    return result


def render_markdown_report(baseline, results):
    net = baseline.get("tc_profile", {})
    lines = ["## KVM Dual-VM A/B Benchmark Summary (`tc netem`-Shaped)\n"]
    lines.append("### 1. KVM Pre-Flight Shaped Fabric & Host Baseline\n")
    lines.append(
        f"- **Active `tc netem` Profile**: `{net.get('name', 'custom')}` "
        f"(one-way delay `{net.get('delay_ms')}ms ± {net.get('jitter_ms')}ms`, "
        f"loss `{net.get('loss_pct')}%`, rate `{net.get('rate')}`)"
    )
    lines.append(
        f"- **VM2 vCPUs**: `{baseline.get('vcpus')}` | **vPMU Accessible**: `{baseline.get('vpmu_ok')}` "
        f"(`perf_event_paranoid={baseline.get('perf_paranoid')}`)"
    )
    if baseline.get("ping_rtt"):
        rtt = baseline["ping_rtt"]
        lines.append(
            f"- **Shaped Inter-VM Fabric RTT**: min `{rtt['min_ms']:.3f} ms`, "
            f"P50 `{rtt['p50_ms']:.3f} ms`, P99 `{rtt['p99_ms']:.3f} ms`"
        )
    if baseline.get("iperf_gbps") is not None:
        lines.append(f"- **Shaped Virtio Bandwidth Ceiling**: `{baseline['iperf_gbps']} Gbps`")

    lines.append("\n### 2. Candidate Comparison (Clean Snapshot + Identical `tc` Shaping)\n")
    lines.append("| Candidate | Throughput (req/s) | P50 (ms) | P99 (ms) | Guest Steal (`%st`) | RSS Delta (KiB) |")
    lines.append("|---|---:|---:|---:|---:|---:|")
    for r in results:
        if r.get("status") == "dry-run":
            lines.append(f"| {r['name']} | *[dry-run]* | *[dry-run]* | *[dry-run]* | *[dry-run]* | *[dry-run]* |")
        else:
            rss_delta = (r["rss_end_kb"] - r["rss_start_kb"]) if (r["rss_start_kb"] and r["rss_end_kb"]) else "N/A"
            lines.append(
                f"| {r['name']} | {r['rps']} | {r['p50_ms']} | {r['p99_ms']} | {r['steal_pct']}% | {rss_delta} |"
            )
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description="Dual-VM KVM A/B snapshot & tc-shaped benchmark runner for Aurora.")
    parser.add_argument("--config", help="JSON configuration file (optional; defaults to metro-wan-1g template)")
    parser.add_argument("--print-default-config", action="store_true", help="Print sample KVM suite config JSON and exit")
    parser.add_argument("--dry-run", action="store_true", help="Print exact virsh/tc/SSH/load commands without executing")
    parser.add_argument("--json", action="store_true", help="Output JSON instead of Markdown")
    args = parser.parse_args()

    if args.print_default_config:
        print(json.dumps(DEFAULT_CONFIG, indent=2))
        return

    cfg = DEFAULT_CONFIG
    if args.config:
        if not os.path.exists(args.config):
            print(f"Error: config '{args.config}' not found.", file=sys.stderr)
            sys.exit(1)
        with open(args.config, "r", encoding="utf-8") as f:
            cfg = json.load(f)

    if "network_profile" not in cfg:
        print("Error: config requires a non-empty 'network_profile' for tc netem shaping.", file=sys.stderr)
        sys.exit(1)

    vm1 = cfg["vm1_client"]
    vm2 = cfg["vm2_dut"]
    net_cfg = cfg["network_profile"]

    try:
        revert_and_wait_vm(vm2["domain"], vm2["snapshot"], vm2["ssh"], dry_run=args.dry_run)
        apply_tc_on_node(vm1["ssh"], vm1["iface"], net_cfg, dry_run=args.dry_run)
        apply_tc_on_node(vm2["ssh"], vm2["iface"], net_cfg, dry_run=args.dry_run)

        baseline = measure_kvm_baseline(cfg, dry_run=args.dry_run)
        results = [run_candidate(cfg, cand, dry_run=args.dry_run) for cand in cfg["candidates"]]
    finally:
        clear_tc_on_node(vm1["ssh"], vm1["iface"], dry_run=args.dry_run)
        revert_and_wait_vm(vm2["domain"], vm2["snapshot"], vm2["ssh"], dry_run=args.dry_run)

    if args.json:
        print(json.dumps({"baseline": baseline, "candidates": results}, indent=2))
    else:
        print("\n" + render_markdown_report(baseline, results))


if __name__ == "__main__":
    main()
