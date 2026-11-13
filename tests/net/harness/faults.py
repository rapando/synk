"""Fault-injection cases 1–8 (network-testing skill). Every case must end with a
byte-identical file and no more bytes re-sent than the leaves in flight at each
interruption (PROTOCOL §5: 32 leaves = 8 MiB with the engine's fixed tuning)."""

from __future__ import annotations

import random
from dataclasses import dataclass, field
from pathlib import Path

from . import cli
from .payloads import LEAF, Payload
from .profiles import Profile
from .runner import Run, RunPlan, Step, random_fractions, safe_label
from .topology import SMALL_DISK, Topology

CASES = {
    1: "connection dropped 10 times at random offsets",
    2: "sender killed (SIGKILL) mid-transfer, restarted",
    3: "receiver killed (SIGKILL) mid-transfer, restarted",
    4: "process killed inside a resume-state write (each step, both sides)",
    5: "one leaf corrupted in the partial file before resuming",
    6: "route change direct → relayed → direct",
    7: "receiver offline mid-transfer, remainder through the hold store",
    8: "disk full on the receiver, resumes after space is freed",
}


@dataclass
class FaultOptions:
    profile: Profile
    secs: float = 4.0  # payload sized to this many seconds at the profile's configured rate
    drop_secs: float = 35.0  # case 1: outage length (> iroh's 30 s idle timeout)
    drops: int = 10
    seed: int = 7
    cli_env: dict[str, str] = field(default_factory=dict)
    send_extra: list[str] = field(default_factory=list)
    recv_extra: list[str] = field(default_factory=list)
    with_server: bool = True


def _payload(opts: FaultOptions, secs: float) -> Payload:
    bps = opts.profile.capacity_bps or 400e6
    size = int(bps / 8 * secs) // 65536 * 65536
    return Payload("incompressible", "random", max(size, 32 * LEAF))


def _plan(opts: FaultOptions, label: str, payload: Payload, steps: list[Step], *,
          route: str = "direct", timeout: float, **kw) -> RunPlan:
    return RunPlan(
        label=label, profile=opts.profile, payload=payload, route=route, steps=steps,
        cli_env=dict(opts.cli_env), send_extra=list(opts.send_extra),
        recv_extra=list(opts.recv_extra), timeout_s=timeout, stall_s=200, **kw,
    )


def _summary(case: int, status: str, detail: str, runs: list[dict]) -> dict:
    out = {"case": case, "name": CASES[case], "status": status, "detail": detail, "runs": runs}
    if runs:
        out["resent_bytes"] = sum(r.get("resent_bytes", 0) for r in runs)
        out["resent_bound_bytes"] = sum(r.get("resent_bound_bytes", 0) for r in runs)
        vals = [r["resume_s_max"] for r in runs if r.get("resume_s_max") is not None]
        out["resume_s_max"] = max(vals) if vals else None
    return out


def _execute(topo: Topology, plan: RunPlan, log_root: Path) -> dict:
    files = plan.payload.ensure()
    run = Run(topo, plan, log_root)
    return run.execute(files)


def _status(r: dict, extra_ok: bool = True) -> str:
    return "PASS" if r.get("ok") and extra_ok else "FAIL"


def _why(r: dict) -> str:
    return "; ".join(r.get("fail_reasons", [])) or "ok"


def case1(topo: Topology, opts: FaultOptions, log_root: Path) -> dict:
    rng = random.Random(opts.seed)
    fr = random_fractions(opts.drops, rng)
    steps: list[Step] = []
    for f in fr:
        steps.append(Step("outage", at_fraction=f, interruption=True, timeout_s=600,
                          params={"duration": opts.drop_secs}))
    payload = _payload(opts, opts.secs)
    timeout = opts.drops * (opts.drop_secs + 90) + 12 * opts.secs + 300
    r = _execute(topo, _plan(opts, safe_label("fault1", "drops"), payload, steps, timeout=timeout), log_root)
    resumes = [x["resume_s"] for x in r.get("resumes", [])]
    detail = (
        f"{opts.drops} outages of {opts.drop_secs:g} s at {', '.join(f'{x:.0%}' for x in fr)} on "
        f"{opts.profile.name}; resume after each: {resumes}; {_why(r)}"
    )
    return _summary(1, _status(r), detail, [r])


def _kill_case(case: int, side: str, topo: Topology, opts: FaultOptions, log_root: Path) -> dict:
    rng = random.Random(opts.seed + case)
    f = rng.uniform(0.2, 0.8)
    steps = [
        Step("kill", side=side, at_fraction=f, interruption=True, timeout_s=600),
        Step("restart", side=side, after_s=1.0),
    ]
    payload = _payload(opts, opts.secs)
    r = _execute(topo, _plan(opts, safe_label(f"fault{case}", f"kill-{side}"), payload, steps,
                             timeout=12 * opts.secs + 300), log_root)
    detail = f"{side} killed at {f:.0%} on {opts.profile.name}; resume {[x['resume_s'] for x in r.get('resumes', [])]} s; {_why(r)}"
    return _summary(case, _status(r), detail, [r])


def case2(topo, opts, log_root):
    return _kill_case(2, "sender", topo, opts, log_root)


def case3(topo, opts, log_root):
    return _kill_case(3, "receiver", topo, opts, log_root)


def case4(topo: Topology, opts: FaultOptions, log_root: Path) -> dict:
    """Both sides, every step of the atomic write (as crates/synk-cli/tests/resume.rs, but
    over the shaped network): the receiver aborts in its 4th state write (a mid-transfer
    checkpoint), the sender in its 3rd (the first `Progress`)."""
    runs = []
    bad = []
    payload = _payload(opts, opts.secs)
    for side, nth in (("receiver", 4), ("sender", 3)):
        for step in cli.CRASH_STEPS:
            steps = [Step("restart", side=side, on_exit=side, timeout_s=300,
                          params={"if_crashed": True}, interruption=True)]
            plan = _plan(opts, safe_label("fault4", side, step), payload, steps,
                         timeout=8 * 10 + 240,
                         first_env={side: {cli.CRASH_ENV: f"{step}:{nth}"}})
            r = _execute(topo, plan, log_root)
            crashed = any(s.get("action") == "restart" and s.get("status") == "done" for s in r["steps"])
            r["crashed"] = crashed
            runs.append(r)
            if not (r["ok"] and crashed):
                bad.append(f"{side}/{step}: " + ("did not abort; " if not crashed else "") + _why(r))
    detail = f"8 runs on {opts.profile.name} ({payload.label})" + ("; " + " | ".join(bad) if bad else "; all byte-identical")
    return _summary(4, "FAIL" if bad else "PASS", detail, runs)


def case5(topo: Topology, opts: FaultOptions, log_root: Path) -> dict:
    steps = [
        Step("kill", side="receiver", at_fraction=0.5, interruption=True, timeout_s=600),
        Step("corrupt", side="receiver", after_s=0.5),
        Step("restart", side="receiver", after_s=0.5),
    ]
    payload = _payload(opts, opts.secs)
    r = _execute(topo, _plan(opts, safe_label("fault5", "corrupt"), payload, steps,
                             timeout=8 * opts.secs + 240), log_root)
    corrupt = next((s for s in r["steps"] if s["action"] == "corrupt"), {})
    resent_leaf = r.get("corrupted_leaf_resent")
    detail = (
        f"corrupted {corrupt.get('result', {})}; corrupted leaf sent again: {resent_leaf}; {_why(r)}"
    )
    return _summary(5, _status(r, bool(resent_leaf)), detail, [r])


def case6(topo: Topology, opts: FaultOptions, log_root: Path) -> dict:
    if not opts.with_server:
        return _summary(6, "NOT RUN", "needs the server (relay); run without --no-server", [])
    # Each "route" wait only counts lines printed after the previous step: the first
    # route event is often Relayed (the relay answers first), then Direct.
    steps = [
        Step("mark", on_line=("receiver", r"route Direct"), timeout_s=60),
        Step("block-udp", at_fraction=0.15, interruption=True, timeout_s=600),
        Step("mark", on_line=("receiver", r"route Relayed"), timeout_s=120, params={"new": True}),
        Step("unblock-udp", after_s=10, interruption=True),
        Step("mark", on_line=("receiver", r"route Direct"), timeout_s=180, params={"new": True}),
    ]
    # Long enough for the direct path to be given up, a relayed phase, and the way back.
    secs6 = max(opts.secs * 6, 24.0)
    payload = _payload(opts, secs6)
    r = _execute(topo, _plan(opts, safe_label("fault6", "route"), payload, steps,
                             route="relay+direct", timeout=12 * secs6 + 300), log_root)
    seq = r.get("routes_recv", [])
    wanted = ["Direct", "Relayed", "Direct"]
    it = iter(seq)
    order_ok = all(any(x == w for x in it) for w in wanted)
    detail = f"receiver route events {seq}; {_why(r)}"
    return _summary(6, _status(r, order_ok), detail, [r])


def case7(topo: Topology, opts: FaultOptions, log_root: Path) -> dict:
    return _summary(
        7, "PENDING",
        "needs the engine's held route (PLAN task 10, todo): the server hold store exists "
        "(task 9) but the engine never uploads to it, so there is nothing to drive yet",
        [],
    )


def case8(topo: Topology, opts: FaultOptions, log_root: Path) -> dict:
    out = f"{SMALL_DISK}/out"
    payload = Payload("incompressible", "random", 24 << 20)
    steps = [
        Step("fill-disk", at_fraction=0.3, interruption=True, timeout_s=600,
             params={"leave_bytes": 4 << 20, "path": SMALL_DISK}),
        Step("mark", on_line=("receiver", r"state Paused\(Error\(StorageFull"), timeout_s=120),
        Step("free-disk", after_s=5, params={"path": SMALL_DISK}),
    ]
    plan = _plan(opts, safe_label("fault8", "disk-full"), payload, steps,
                 timeout=8 * opts.secs + 300, recv_out=out)
    r = _execute(topo, plan, log_root)
    paused = any("StorageFull" in s for s in r.get("states_recv", []))
    detail = f"receiver states {r.get('states_recv')}; sender states {r.get('states_send')}; {_why(r)}"
    return _summary(8, _status(r, paused), detail, [r])


RUNNERS = {1: case1, 2: case2, 3: case3, 4: case4, 5: case5, 6: case6, 7: case7, 8: case8}
