"""One transfer with its scripted events (profile events and fault steps), and the
profile × payload × route matrix."""

from __future__ import annotations

import json
import random
import re
import shutil
import subprocess
import time
from dataclasses import dataclass, field
from pathlib import Path

from . import cli, docker, metrics
from .payloads import Payload
from .profiles import Profile
from .topology import (
    CARDS, OUT_DIR, RECEIVER, RELAY_URL, ROUTER, RUN_DIR, SENDER, SIDES, STATE_DIR,
    SYNK_USER, Topology, TopologyError,
)

ROUTES = ("direct", "relayed", "relay+direct")
# The server's default per-client relay receive cap (bytes/s), used for time estimates.
RELAY_CAP_BPS = 8 * 1024 * 1024 * 8


@dataclass
class Step:
    """A scripted change during a run. Exactly one trigger: `at_s` (seconds after the
    sender started), `at_fraction` (of the payload bytes the receiver has verified),
    `after_s` (seconds after the previous step), `on_line` ((side, regex) in that side's
    current output), or `on_exit` (that side's process ended)."""

    action: str
    side: str | None = None
    at_s: float | None = None
    at_fraction: float | None = None
    after_s: float | None = None
    on_line: tuple[str, str] | None = None
    on_exit: str | None = None
    timeout_s: float = 120.0
    params: dict = field(default_factory=dict)
    optional: bool = False  # periodic profile events: do not hold the run open
    interruption: bool = False  # counts towards the re-sent bytes bound
    # filled in when executed
    t: float | None = None  # kernel time
    result: dict = field(default_factory=dict)
    status: str = "pending"  # pending | done | timeout | skipped


@dataclass
class RunPlan:
    label: str
    profile: Profile  # already in the run's data direction
    payload: Payload
    route: str
    steps: list[Step] = field(default_factory=list)
    recv_out: str = OUT_DIR
    first_env: dict[str, dict[str, str]] = field(default_factory=dict)  # side -> env, first launch
    cli_env: dict[str, str] = field(default_factory=dict)
    recv_extra: list[str] = field(default_factory=list)
    send_extra: list[str] = field(default_factory=list)
    timeout_s: float = 600.0
    stall_s: float = 150.0
    switch_to: dict[str, Profile] = field(default_factory=dict)


@dataclass
class Proc:
    side: str
    tag: str
    popen: subprocess.Popen
    started: float  # host monotonic


class Run:
    def __init__(self, topo: Topology, plan: RunPlan, log_root: Path) -> None:
        self.topo = topo
        self.plan = plan
        self.log_dir = log_root / plan.label
        self.procs: dict[str, Proc] = {}
        self.launches: dict[str, int] = {"sender": 0, "receiver": 0}
        self.errors: list[str] = []
        self.t0: float = 0.0  # host monotonic at sender launch
        self.last_step_t: float = 0.0  # kernel time of the last step executed
        self.relay = RELAY_URL if plan.route in ("relayed", "relay+direct") else None

    # --- processes ---

    def _launch(self, side: str, env: dict[str, str] | None = None) -> Proc:
        self.launches[side] += 1
        n = self.launches[side]
        tag = f"{'send' if side == 'sender' else 'recv'}-{n}"
        p = self.plan
        if side == "receiver":
            argv = cli.recv_args(
                identity=self.topo.identity, peer_card=CARDS["sender"], out=p.recv_out,
                card_out=CARDS["receiver"], state_dir=STATE_DIR, relay=self.relay,
                extra=p.recv_extra,
            )
            wrap = ["synk-run", "--log", f"{RUN_DIR}/{tag}", "--"]
        else:
            _, files, _ = self.files
            argv = cli.send_args(
                identity=self.topo.identity, peer_card=CARDS["receiver"], card_out=CARDS["sender"],
                state_dir=STATE_DIR, files=files, serve_log=f"{RUN_DIR}/{tag}.fifo",
                relay=self.relay, extra=p.send_extra,
            )
            wrap = ["synk-run", "--log", f"{RUN_DIR}/{tag}", "--fifo",
                    f"{RUN_DIR}/{tag}.fifo", f"{RUN_DIR}/{tag}.serve", "--"]
        container = SIDES[side].container
        popen = docker.popen(container, wrap + argv, user=SYNK_USER, env={**p.cli_env, **(env or {})})
        proc = Proc(side, tag, popen, time.monotonic())
        self.procs[side] = proc
        if side == "receiver":
            self._wait_ready(proc)
        return proc

    def _wait_ready(self, proc: Proc) -> None:
        """The receiver printed READY_MARK (its card is written) or exited."""
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            if proc.popen.poll() is not None:
                return
            out = docker.dexec(
                RECEIVER, ["grep", "-c", cli.READY_MARK, f"{RUN_DIR}/{proc.tag}.out"], check=False
            )
            if out.strip() not in ("", "0"):
                return
            time.sleep(0.1)
        raise TopologyError("receiver did not become ready within 30 s")

    def _kill(self, side: str) -> float:
        out = docker.sh(SIDES[side].container, "pkill -KILL -x synk-cli; echo $EPOCHREALTIME")
        proc = self.procs.get(side)
        if proc:
            try:
                proc.popen.wait(timeout=15)
            except subprocess.TimeoutExpired:
                pass
        return float(out.strip().splitlines()[-1])

    # --- progress probes ---

    def served_bytes(self) -> int:
        out = docker.sh(
            SENDER,
            f"cat {RUN_DIR}/send-*.serve 2>/dev/null | awk '{{s += $5}} END {{print s + 0}}'",
            check=False,
        )
        try:
            return int(out.strip() or 0)
        except ValueError:
            return 0

    def received_bytes(self) -> int:
        """Bytes the receiver last reported as durably verified (its progress lines,
        about once per second): where the transfer really is, whatever the sender has
        already queued and whatever compression did."""
        out = docker.sh(
            RECEIVER,
            f"cat {RUN_DIR}/recv-*.out 2>/dev/null | grep -o 'progress [0-9]*' | tail -1",
            check=False,
        )
        try:
            return int(out.split()[-1]) if out.strip() else 0
        except ValueError:
            return 0

    def _activity(self) -> tuple[int, int]:
        """Sizes of the serve logs and the receiver's output (grow while anything moves)."""
        a = docker.sh(SENDER, f"cat {RUN_DIR}/send-*.serve 2>/dev/null | wc -c", check=False)
        b = docker.sh(RECEIVER, f"cat {RUN_DIR}/recv-*.out 2>/dev/null | wc -c", check=False)
        try:
            return int(a.strip() or 0), int(b.strip() or 0)
        except ValueError:
            return 0, 0

    def _line_seen(self, side: str, pattern: str, min_count: int = 1, after_t: float = 0.0) -> bool:
        """`pattern` matched at least `min_count` lines of the side's outputs (all
        launches) stamped after kernel time `after_t`."""
        out = docker.sh(
            SIDES[side].container,
            f"cat {RUN_DIR}/{'send' if side == 'sender' else 'recv'}-*.out 2>/dev/null "
            f"| awk '$1 > {after_t:.6f}' | grep -cE '{pattern}'",
            check=False,
        )
        try:
            return int(out.strip() or 0) >= min_count
        except ValueError:
            return False

    # --- steps ---

    def _triggered(self, step: Step, prev_t: float) -> bool:
        now = time.monotonic()
        if step.at_s is not None:
            return now - self.t0 >= step.at_s
        if step.after_s is not None:
            return now - prev_t >= step.after_s
        if step.at_fraction is not None:
            return self.received_bytes() >= step.at_fraction * self.files[0]
        if step.on_line is not None:
            # `new`: only lines that appeared after the previous step ran.
            after = self.last_step_t if step.params.get("new") else 0.0
            return self._line_seen(*step.on_line, min_count=int(step.params.get("min_count", 1)),
                                   after_t=after)
        if step.on_exit is not None:
            proc = self.procs.get(step.on_exit)
            return proc is None or proc.popen.poll() is not None
        return True

    def _execute(self, step: Step) -> None:
        a = step.action
        topo = self.topo
        if a == "link-down":
            step.t = topo.link(False)
        elif a == "link-up":
            step.t = topo.link(True)
        elif a == "outage":
            t_down, t_up = topo.outage(float(step.params["duration"]))
            step.t = t_down
            step.result = {"t_up": t_up, "duration": round(t_up - t_down, 3)}
        elif a == "switch":
            to = self.plan.switch_to[step.side]
            t, old, new = topo.switch(step.side, to, step.params.get("card_update", True))
            step.t = t
            step.result = {"old_ip": old, "new_ip": new, "to": to.name}
        elif a == "kill":
            step.t = self._kill(step.side)
        elif a == "restart":
            prev = self.procs.get(step.side)
            if step.params.get("if_crashed") and prev and prev.popen.poll() == 0:
                step.status = "skipped"
                step.result = {"reason": "the process ended normally"}
                return
            step.t = topo.now()
            proc = self._launch(step.side, step.params.get("env"))
            step.result = {"tag": proc.tag}
        elif a == "block-udp":
            step.t = topo.block_udp(True)
        elif a == "unblock-udp":
            step.t = topo.block_udp(False)
        elif a == "fill-disk":
            leave = int(step.params.get("leave_bytes", 4 << 20))
            path = step.params.get("path", "/mnt/small")
            out = docker.sh(
                RECEIVER,
                f"avail=$(df -B1 --output=avail {path} | tail -1); n=$((avail - {leave})); "
                f"[ $n -gt 0 ] && head -c $n /dev/zero > {path}/ballast; "
                f"df -B1 --output=avail {path} | tail -1; echo $EPOCHREALTIME",
            )
            lines = out.split()
            step.t = float(lines[-1])
            step.result = {"free_after": int(lines[-2])}
        elif a == "free-disk":
            path = step.params.get("path", "/mnt/small")
            step.t = float(docker.sh(RECEIVER, f"rm -f {path}/ballast; echo $EPOCHREALTIME").split()[-1])
        elif a == "corrupt":
            step.t, step.result = self._corrupt(step.params)
        elif a == "mark":
            step.t = topo.now()
        else:
            raise ValueError(f"unknown step action {a}")
        step.status = "done"

    def _corrupt(self, params: dict) -> tuple[float, dict]:
        """Overwrites 4 KiB inside a verified leaf of the receiver's partial file (after the
        receiver was killed): the leaf at half of the last durable progress."""
        proc = self.procs["receiver"]
        text = docker.dexec(RECEIVER, ["cat", f"{RUN_DIR}/{proc.tag}.out"], check=False)
        done = 0
        for ev in cli.parse_out(metrics.stamped_lines(text)):
            if ev.kind == "progress":
                done = ev.done
        leaf = (done // 2) // cli.LEAF
        partial = docker.sh(
            RECEIVER, f"ls {self.plan.recv_out}/*.synkpart 2>/dev/null | head -1", check=False
        ).strip()
        if not partial or done < 2 * cli.LEAF:
            return self.topo.now(), {"skipped": f"no partial file or too little progress ({done} B)"}
        out = docker.sh(
            RECEIVER,
            f"dd if=/dev/urandom of='{partial}' bs=4096 seek={leaf * (cli.LEAF // 4096) + 7} count=1 "
            f"conv=notrunc status=none && echo $EPOCHREALTIME",
        )
        return float(out.split()[-1]), {"leaf": leaf, "file": 0, "partial": partial, "progress": done}

    # --- the run ---

    def execute(self, files: tuple[int, list[str], str]) -> dict:
        self.files = files
        p = self.plan
        topo = self.topo
        topo.reset_run()
        topo.apply_profile(p.profile, p.switch_to)
        if p.route == "relayed":
            topo.block_udp(True)
        order = topo.sampler_start()
        host0, vm0 = time.monotonic(), topo.now()
        if p.recv_out != OUT_DIR:
            docker.sh(RECEIVER, f"install -d -o synk -g synk {p.recv_out}")
        outcome = "ok"
        try:
            self._launch("receiver", p.first_env.get("receiver"))
            self.t0 = time.monotonic()
            self._launch("sender", p.first_env.get("sender"))
            outcome = self._monitor()
        except (TopologyError, docker.DockerError) as e:
            outcome = "error"
            self.errors.append(f"harness: {e}"[:1000])
        finally:
            if outcome != "ok":
                topo.kill_all()
            # Let the wrappers write their exit files.
            for proc in self.procs.values():
                try:
                    proc.popen.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.popen.kill()
            topo.sampler_stop()
            if topo.udp_blocked:
                topo.block_udp(False)
            # Leave the link up for the next run / clean-up.
            topo.link(True)
        # A host that slept pauses the VM, whose clock then jumps: the run's time stamps
        # are not trustworthy (macOS monotonic time stops during sleep, the VM clock not).
        drift = (topo.now() - vm0) - (time.monotonic() - host0)
        if abs(drift) > 3:
            self.errors.append(f"VM clock and host clock diverged by {drift:.0f} s (host sleep?): run invalid")
        verify = self._verify()
        self._collect()
        return metrics.compute(self, order, verify, outcome)

    def _monitor(self) -> str:
        p = self.plan
        steps = p.steps
        idx = 0
        prev_t = self.t0
        last_activity = (-1, -1)
        last_change = time.monotonic()
        next_activity_check = 0.0
        while True:
            now = time.monotonic()
            # Steps run in order; each waits for its trigger.
            while idx < len(steps):
                st = steps[idx]
                if st.status != "pending":
                    idx += 1
                    continue
                trig_deadline = prev_t + st.timeout_s
                if self._triggered(st, prev_t):
                    self._execute(st)
                    if st.t is not None:
                        self.last_step_t = st.t
                    if st.status == "pending":
                        st.status = "done"
                    prev_t = time.monotonic()
                    idx += 1
                    continue
                if (st.on_line or st.on_exit) and now > trig_deadline:
                    st.status = "timeout"
                    self.errors.append(f"step {st.action}: trigger not seen within {st.timeout_s:.0f} s")
                    prev_t = now
                    idx += 1
                    continue
                break
            pending_required = any(s.status == "pending" and not s.optional for s in steps)
            states = {s: pr.popen.poll() for s, pr in self.procs.items()}
            if all(rc is not None for rc in states.values()):
                for s in steps:
                    if s.status == "pending":
                        s.status = "skipped"
                if pending_required:
                    self.errors.append("transfer ended before every scripted step ran")
                return "ok"
            # A process that died while nothing will restart it: stop now.
            for side, rc in states.items():
                if rc is not None and rc != 0:
                    restart_pending = any(
                        s.status == "pending" and s.action == "restart" and s.side == side
                        for s in steps
                    )
                    if not restart_pending:
                        self.errors.append(f"{side} exited with code {rc}")
                        return "process-exit"
            if now - self.t0 > p.timeout_s:
                self.errors.append(f"timeout after {p.timeout_s:.0f} s")
                return "timeout"
            if now >= next_activity_check:
                next_activity_check = now + 2.0
                act = self._activity()
                if act != last_activity:
                    last_activity = act
                    last_change = now
                elif now - last_change > p.stall_s:
                    self.errors.append(f"stalled: nothing moved for {p.stall_s:.0f} s")
                    return "stalled"
            time.sleep(0.2)

    def _verify(self) -> dict:
        expected = self.files[2]
        out = self.plan.recv_out
        got = docker.sh(
            RECEIVER,
            f"cd {out} 2>/dev/null && find . -type f ! -name '*.synkpart' -print0 | sort -z | "
            f"xargs -0 -r sha256sum",
            check=False,
            timeout=600,
        )
        partials = docker.sh(RECEIVER, f"find {out} -name '*.synkpart' 2>/dev/null | wc -l", check=False)
        left = {}
        for side in SIDES.values():
            n = docker.sh(side.container, f"ls {STATE_DIR}/transfers 2>/dev/null | wc -l", check=False)
            left[side.name] = int(n.strip() or 0)
        exp_lines = sorted(expected.strip().splitlines())
        got_lines = sorted(got.strip().splitlines())
        return {
            "identical": exp_lines == got_lines and len(exp_lines) > 0,
            "files_expected": len(exp_lines),
            "files_received": len(got_lines),
            "mismatched": sorted(set(exp_lines) ^ set(got_lines))[:10],
            "partials_left": int(partials.strip() or 0),
            "state_left": left,
        }

    def _collect(self) -> None:
        if self.log_dir.exists():
            shutil.rmtree(self.log_dir)
        for name, c in (("sender", SENDER), ("receiver", RECEIVER), ("router", ROUTER)):
            try:
                docker.copy_dir_out(c, RUN_DIR, self.log_dir / name)
            except docker.DockerError as e:
                self.errors.append(f"log copy from {name} failed: {e}")
        # FIFOs are not logs.
        for f in self.log_dir.rglob("*.fifo"):
            f.unlink(missing_ok=True)
        steps = [
            {"action": s.action, "side": s.side, "status": s.status, "t": s.t,
             "interruption": s.interruption, **({"result": s.result} if s.result else {})}
            for s in self.plan.steps
        ]
        (self.log_dir / "steps.json").write_text(json.dumps(steps, indent=2) + "\n")


# --- plans ---


def expected_secs(profile: Profile, route: str, nbytes: int) -> float:
    bps = profile.capacity_bps or 400e6
    if route in ("relayed",):
        bps = min(bps, RELAY_CAP_BPS)
    return nbytes * 8 / bps


def profile_steps(profile: Profile, horizon_s: float) -> list[Step]:
    """Steps for a profile's own events (flapping, switch)."""
    steps: list[Step] = []
    for ev in profile.events:
        kind = ev.get("kind")
        if kind == "link-down":
            first, every, dur = float(ev["first_at_s"]), float(ev["every_s"]), float(ev["duration_s"])
            t = first
            while t < horizon_s:
                steps.append(Step("outage", at_s=t, optional=True, interruption=True,
                                  params={"duration": dur}))
                t += every
        elif kind == "switch":
            st = Step(
                "switch",
                side=ev.get("side", "receiver"),
                params={"card_update": bool(ev.get("card_update", True))},
                interruption=True,
            )
            if "at_fraction" in ev:
                st.at_fraction = float(ev["at_fraction"])
            else:
                st.at_s = float(ev.get("at_s", 10))
            steps.append(st)
        else:
            raise ValueError(f"profile {profile.name}: unknown event kind {kind!r}")
    return steps


def switch_targets(profile: Profile, profiles: dict[str, Profile], swap: bool) -> dict[str, Profile]:
    out = {}
    for ev in profile.events:
        if ev.get("kind") == "switch":
            to = profiles[ev["to"]]
            out[ev.get("side", "receiver")] = to.swapped() if swap else to
    return out


def plan_timeout(profile: Profile, route: str, nbytes: int, factor: float, minimum: float) -> float:
    exp = expected_secs(profile, route, nbytes)
    extra = 0.0
    for ev in profile.events:
        if ev.get("kind") == "link-down":
            extra += exp * float(ev["duration_s"]) / float(ev["every_s"]) + 30
        if ev.get("kind") == "switch":
            extra += 60
    return max(minimum, factor * exp + 60 + extra)


def random_fractions(n: int, rng: random.Random, lo: float = 0.05, hi: float = 0.95) -> list[float]:
    """n sorted fractions in [lo, hi], at least (hi-lo)/(2n) apart."""
    gap = (hi - lo) / (2 * n)
    while True:
        xs = sorted(rng.uniform(lo, hi) for _ in range(n))
        if all(b - a >= gap for a, b in zip(xs, xs[1:])):
            return xs


def safe_label(*parts: str) -> str:
    return "_".join(re.sub(r"[^A-Za-z0-9.+-]", "-", p) for p in parts)
