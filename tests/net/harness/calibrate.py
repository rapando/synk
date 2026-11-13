"""Proves the shaper enforces each profile: RTT (ping), rate per direction (iperf3 UDP,
offered above the shaped rate), loss per direction (iperf3 UDP well below the rate),
jitter and reordering (iperf3), Gilbert-Elliott burstiness (ping loss runs), the
flapping outage (ping during a scripted link-down) and the switch (address and RTT
after the change)."""

from __future__ import annotations

import json
import math
import re
import time

from . import docker
from .profiles import Profile
from .topology import RECEIVER, SENDER, SIDES, Topology

UDP_LEN = 1200
# Bytes netem charges per 1200-byte UDP datagram: + UDP 8 + IPv4 20 + Ethernet 14.
FRAME = UDP_LEN + 42
RECV_IP = "10.77.2.10"


def _ping(src: str, dst: str, count: int, interval: float, size: int = 56) -> dict:
    out = docker.dexec(
        src,
        ["ping", "-n", "-D", "-c", str(count), "-i", str(interval), "-s", str(size), "-W", "3", dst],
        check=False,
        timeout=count * interval + 30,
    )
    m = re.search(r"(\d+) packets transmitted, (\d+) received", out)
    rtt = re.search(r"= ([\d.]+)/([\d.]+)/([\d.]+)/([\d.]+) ms", out)
    seqs = [int(x) for x in re.findall(r"icmp_seq=(\d+)", out)]
    times = [float(x) for x in re.findall(r"^\[(\d+\.\d+)\]", out, re.M)]
    res = {"sent": int(m.group(1)) if m else 0, "received": int(m.group(2)) if m else 0, "seqs": seqs,
           "times": times}
    if rtt:
        res.update(min=float(rtt.group(1)), avg=float(rtt.group(2)), max=float(rtt.group(3)),
                   mdev=float(rtt.group(4)))
    return res


def _loss_runs(seqs: list[int], count: int) -> tuple[int, float]:
    """(number of loss runs, mean run length) from the received sequence numbers."""
    got = set(seqs)
    runs, cur = [], 0
    for s in range(1, count + 1):
        if s not in got:
            cur += 1
        elif cur:
            runs.append(cur)
            cur = 0
    if cur:
        runs.append(cur)
    return len(runs), (sum(runs) / len(runs) if runs else 0.0)


def _iperf(reverse: bool, rate_bps: float | None, secs: float, length: int = UDP_LEN, tcp: bool = False) -> dict:
    """One iperf3 test; retried twice, because iperf3's own TCP control connection can
    fail on the lossiest profiles ("Resource temporarily unavailable")."""
    res: dict = {}
    for _ in range(3):
        res = _iperf_once(reverse, rate_bps, secs, length, tcp)
        if "error" not in res:
            return res
        docker.sh(RECEIVER, "pkill -x iperf3; sleep 0.3; iperf3 -s -D; sleep 0.3", check=False)
    return res


def _iperf_once(reverse: bool, rate_bps: float | None, secs: float, length: int, tcp: bool) -> dict:
    # The in-container `timeout` ends a hung iperf3 (it can hang on the lossiest paths).
    args = ["timeout", "-s", "KILL", str(int(secs + 30)), "iperf3", "-c", RECV_IP, "-J",
            "-t", str(secs), "--connect-timeout", "10000"]
    if not tcp:
        # 4 MiB socket buffers: drops must come from the shaper, not the iperf3 socket.
        args += ["-u", "-l", str(length), "-b", str(int(rate_bps)), "-w", "4M"]
    if reverse:
        args.append("-R")
    try:
        out = docker.dexec(SENDER, args, check=False, timeout=secs + 60)
    except docker.DockerError as e:
        return {"error": str(e)[:200]}
    try:
        d = json.loads(out)
    except json.JSONDecodeError:
        return {"error": out[-300:]}
    if "error" in d:
        return {"error": d["error"]}
    end = d.get("end", {})
    rec = end.get("sum_received") or end.get("sum") or {}
    ooo = 0
    for s in end.get("streams", []):
        ooo += (s.get("udp") or {}).get("out_of_order", 0) or 0
    return {
        "bps": rec.get("bits_per_second"),
        "lost_pct": rec.get("lost_percent"),
        "packets": rec.get("packets"),
        "jitter_ms": rec.get("jitter_ms"),
        "out_of_order": ooo,
    }


def _within(measured: float, expected: float, rel: float, abs_: float) -> bool:
    return abs(measured - expected) <= max(abs_, rel * abs(expected))


def calibrate_profile(topo: Topology, p: Profile, secs: float = 5.0) -> dict:
    topo.reset_run()
    topo.apply_profile(p)
    docker.sh(RECEIVER, "pkill -x iperf3; iperf3 -s -D; sleep 0.3", check=False)
    row: dict = {"profile": p.name, "summary": p.summary, "checks": []}

    def check(name: str, ok: bool, detail: str) -> None:
        row["checks"].append({"name": name, "ok": ok, "detail": detail})

    # RTT on an idle link: propagation + serialisation of a 98-byte ICMP frame each way.
    ser_ms = sum(98 * 8 / (d.rate_kbit * 1000) * 1000 for d in (p.down, p.up) if d.rate_kbit)
    exp_rtt = p.rtt_ms + ser_ms
    pg = _ping(SENDER, RECV_IP, 100 if p.rtt_ms < 300 else 40, 0.05 if p.rtt_ms < 300 else 0.25)
    row["rtt_expected_ms"] = round(exp_rtt, 2)
    row["rtt_ms"] = pg.get("avg")
    row["rtt_mdev_ms"] = pg.get("mdev")
    if pg.get("avg") is not None:
        ok = _within(pg["avg"], exp_rtt, 0.05, 2.0) if p.rtt_ms else pg["avg"] < 1.0
        check("rtt", ok, f"{pg['avg']:.2f} ms (expected {exp_rtt:.2f})")
    else:
        check("rtt", False, "no ping replies")

    for name, d, reverse in (("down", p.down, False), ("up", p.up, True)):
        if d.rate_kbit:
            rate = d.rate_kbit * 1000
            # Long enough that filling the delay line and buffer is a small part of it.
            sat = _iperf(reverse, rate * 1.3, min(30.0, max(secs, 40 * p.rtt_ms / 1000)))
            exp = rate * UDP_LEN / FRAME
            row[f"{name}_rate_cfg_mbit"] = rate / 1e6
            if sat.get("bps"):
                wire = sat["bps"] * FRAME / UDP_LEN
                row[f"{name}_rate_mbit"] = round(wire / 1e6, 3)
                check(f"{name} rate", _within(sat["bps"], exp, 0.05, 0),
                      f"{wire / 1e6:.3f} Mbit/s on the wire (configured {rate / 1e6:g})")
            else:
                check(f"{name} rate", False, f"iperf3: {sat.get('error')}")
            # Loss well below the rate, small datagrams for enough packets on slow links.
            length = 1200 if rate >= 5e6 else 200
            pps = rate * 0.5 / ((length + 42) * 8)
            lsecs = min(30.0, max(secs, 2000 / pps))
            lo = _iperf(reverse, rate * 0.5, lsecs, length)
        else:
            row[f"{name}_rate_cfg_mbit"] = None
            tcp = _iperf(reverse, None, 3, tcp=True)
            row[f"{name}_rate_mbit"] = round(tcp["bps"] / 1e6, 1) if tcp.get("bps") else None
            check(f"{name} rate", bool(tcp.get("bps")), f"unshaped TCP {row[f'{name}_rate_mbit']} Mbit/s (info)")
            lo = _iperf(reverse, 50e6, secs)
        exp_loss = d.mean_loss_pct()
        row[f"{name}_loss_cfg_pct"] = round(exp_loss, 3)
        if lo.get("lost_pct") is not None:
            n = max(1, lo.get("packets") or 1)
            sigma = 100 * math.sqrt(max(exp_loss / 100 * (1 - exp_loss / 100), 1e-6) / n)
            burst = 3.0 if d.gemodel else 1.0  # correlated losses widen the spread
            tol = max(0.15, 4 * sigma * burst)
            row[f"{name}_loss_pct"] = round(lo["lost_pct"], 3)
            row[f"{name}_jitter_ms"] = round(lo.get("jitter_ms") or 0, 2)
            row[f"{name}_out_of_order"] = lo.get("out_of_order")
            check(f"{name} loss", abs(lo["lost_pct"] - exp_loss) <= tol,
                  f"{lo['lost_pct']:.2f}% of {n} packets (expected {exp_loss:.2f} ± {tol:.2f})")
            if d.shaped:
                ooo = lo.get("out_of_order") or 0
                check(f"{name} order", ooo <= 0.002 * n,
                      f"{ooo} of {n} datagrams out of order")
        else:
            check(f"{name} loss", False, f"iperf3: {lo.get('error')}")

    # Reference: what one standard TCP flow (the kernel's default congestion control)
    # gets on this path in the data direction. Not a target; context for goodput numbers.
    if p.down.rate_kbit:
        cc = docker.sh(SENDER, "cat /proc/sys/net/ipv4/tcp_congestion_control", check=False).strip()
        tcp = _iperf(False, None, min(30.0, max(10.0, 60 * p.rtt_ms / 1000)), tcp=True)
        row["tcp_ref_mbit"] = round(tcp["bps"] / 1e6, 3) if tcp.get("bps") else None
        row["tcp_cc"] = cc
        check("tcp reference", True, f"one {cc} TCP flow: {row['tcp_ref_mbit']} Mbit/s (info)")

    if p.down.gemodel:
        count = 3000
        pg = _ping(SENDER, RECV_IP, count, 0.005, 16)
        nruns, mean_run = _loss_runs(pg["seqs"], pg["sent"] or count)
        rt_loss = 1 - pg["received"] / max(1, pg["sent"])
        # Independent losses at the same round-trip rate would give runs of 1/(1-q).
        iid = 1 / (1 - rt_loss) if rt_loss < 1 else float("inf")
        row["ge_round_trip_loss_pct"] = round(100 * rt_loss, 2)
        row["ge_mean_loss_run"] = round(mean_run, 2)
        check("bursty loss", mean_run > 1.3 * iid,
              f"mean run of lost pings {mean_run:.2f} vs {iid:.2f} for independent loss "
              f"(round-trip loss {100 * rt_loss:.1f}%, {nruns} runs)")

    for ev in p.events:
        if ev.get("kind") == "link-down":
            dur = float(ev["duration_s"])
            interval = 0.05 if p.rtt_ms < 300 else 0.1
            count = int((dur + 4) / interval)
            docker.sh(SENDER, f"ping -n -D -c {count} -i {interval} -W 2 {RECV_IP} > /tmp/flap.ping 2>&1 &")
            time.sleep(1.5)
            t_down, t_up = topo.outage(dur)
            time.sleep(max(0.0, count * interval - dur - 1.5) + 3)
            out = docker.dexec(SENDER, ["cat", "/tmp/flap.ping"], check=False)
            stamps = [float(x) for x in re.findall(r"^\[(\d+\.\d+)\].*icmp_seq", out, re.M)]
            gaps = [b - a for a, b in zip(stamps, stamps[1:])]
            # Longest silence between replies, minus one ping interval: the outage the
            # peers saw (reply times shift by the RTT on both edges, which cancels).
            seen = max(gaps) - interval if gaps else 0.0
            check("link-down", _within(seen, dur, 0.05, 0.25) and bool(stamps) and stamps[-1] > t_up,
                  f"replies stopped for {seen:.2f} s (configured {dur:g} s; commands {t_up - t_down:.2f} s apart); "
                  f"link back afterwards: {bool(stamps) and stamps[-1] > t_up}")
            row["outage_s"] = round(seen, 2)
        if ev.get("kind") == "switch":
            from .profiles import load

            to = load()[ev["to"]]
            side = ev.get("side", "receiver")
            topo.apply_profile(p, {side: to})
            t, old, new = topo.switch(side, to, card_update=False)
            addrs = docker.sh(SIDES[side].container, "ip -o -4 addr show | awk '{print $4}'")
            other_ip = "10.77.1.10" if side == "receiver" else "10.77.2.10"
            pg = _ping(SIDES[side].container, other_ip, 30, 0.1)
            ser = sum(98 * 8 / (d.rate_kbit * 1000) * 1000 for d in (to.down, to.up) if d.rate_kbit)
            ok = new in addrs and old not in addrs and pg.get("avg") is not None and _within(
                pg["avg"], to.rtt_ms + ser, 0.1, 3.0)
            check("switch", ok, f"{side} address {old} → {new} ({' '.join(addrs.split())}); "
                  f"RTT after {pg.get('avg')} ms (expected {to.rtt_ms + ser:.1f} for {to.name})")
            topo.reset_run()
    docker.sh(RECEIVER, "pkill -x iperf3", check=False)
    row["ok"] = all(c["ok"] for c in row["checks"])
    return row


def markdown(rows: list[dict]) -> str:
    head = ["profile", "RTT ms cfg → meas", "down Mbit/s cfg → meas", "up Mbit/s cfg → meas",
            "down loss % cfg → meas", "up loss % cfg → meas", "jitter ms d/u", "reorder", "TCP ref Mbit/s", "result"]
    lines = ["| " + " | ".join(head) + " |", "|" + "---|" * len(head)]

    def rate(r, d):
        c, m = r.get(f"{d}_rate_cfg_mbit"), r.get(f"{d}_rate_mbit")
        return f"{'∞' if c is None else f'{c:g}'} → {m if m is not None else '–'}"

    for r in rows:
        bad = [c for c in r["checks"] if not c["ok"]]
        extra = []
        if "ge_mean_loss_run" in r:
            extra.append(f"loss runs {r['ge_mean_loss_run']}")
        if "outage_s" in r:
            extra.append(f"outage {r['outage_s']} s")
        if any(c["name"] == "switch" for c in r["checks"]):
            extra.append("switch " + ("ok" if all(c["ok"] for c in r["checks"] if c["name"] == "switch") else "FAIL"))
        res = ("PASS" if r["ok"] else "FAIL: " + "; ".join(f"{c['name']} {c['detail']}" for c in bad))
        if extra:
            res += " (" + ", ".join(extra) + ")"
        lines.append("| " + " | ".join([
            r["profile"],
            f"{r.get('rtt_expected_ms')} → {r.get('rtt_ms')}",
            rate(r, "down"),
            rate(r, "up"),
            f"{r.get('down_loss_cfg_pct')} → {r.get('down_loss_pct')}",
            f"{r.get('up_loss_cfg_pct')} → {r.get('up_loss_pct')}",
            f"{r.get('down_jitter_ms')}/{r.get('up_jitter_ms')}",
            f"{r.get('down_out_of_order')}/{r.get('up_out_of_order')}",
            f"{r.get('tcp_ref_mbit', '–')}",
            res,
        ]) + " |")
    return "\n".join(lines) + "\n"
