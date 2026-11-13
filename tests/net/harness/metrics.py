"""Logs of one run → numbers.

Clock: every time stamp comes from the kernel clock shared by all containers (bash
$EPOCHREALTIME in synk-run, the sampler, and each step), so differences are exact to
the sampling interval, independent of the host.

- total_s        sender start → receiver "Saved" (hashing, connecting, transfer, save)
- ttfb_s         sender start → first leaf handed to the network (serve log)
- data_s         first leaf → "Saved"; goodput = payload bits / data_s
- goodput_pct    goodput / configured rate of the data direction
- served / resent  leaf bytes the sender handed to the network, and how many of those
                 were leaves it had already served (sent again after an interruption)
- resume_s       per interruption end (link back, process restarted, address switched,
                 UDP unblocked, disk freed): time until the router has carried another
                 128 KiB towards the receiver (or 0.5 s of the shaped rate, if less)
- wire_ratio     bytes the router sent towards the receiver / payload bytes (protocol
                 overhead, retransmissions, compression once the engine has it)
- compression_ratio  the engine's own wire / raw leaf bytes (CLIs that print them)
- rss / cpu      GNU time per process; max RSS and summed user+system CPU per side
"""

from __future__ import annotations

from pathlib import Path

from . import cli

WINDOW_S = 0.5


def stamped_lines(text: str) -> list[cli.Line]:
    out = []
    for raw in text.splitlines():
        t, _, rest = raw.partition(" ")
        try:
            out.append(cli.Line(float(t), rest))
        except ValueError:
            continue
    return out


def first_line_time(text: str) -> float | None:
    lines = stamped_lines(text)
    return lines[0].t if lines else None


def _num(path: Path) -> int:
    try:
        return int(path.stem.rsplit("-", 1)[1])
    except (IndexError, ValueError):
        return 0


def _files(d: Path, prefix: str, suffix: str) -> list[Path]:
    return sorted(d.glob(f"{prefix}-*{suffix}"), key=_num)


def _time_stats(paths: list[Path]) -> tuple[float | None, float | None]:
    rss = None
    cpu = None
    for p in paths:
        for line in p.read_text(errors="replace").splitlines():
            parts = line.split()
            if len(parts) != 4:
                continue
            try:
                kb, user, sys_, _ = int(parts[0]), float(parts[1]), float(parts[2]), float(parts[3])
            except ValueError:
                continue
            rss = max(rss or 0, kb)
            cpu = (cpu or 0.0) + user + sys_
    return (rss / 1024 if rss is not None else None), cpu


def _sampler(path: Path) -> list[tuple[float, list[int]]]:
    rows = []
    if not path.exists():
        return rows
    for line in path.read_text().splitlines():
        parts = line.split()
        try:
            rows.append((float(parts[0]), [int(x) for x in parts[1:]]))
        except (ValueError, IndexError):
            continue
    return rows


def resume_time(rows: list[tuple[float, int]], t_from: float, need: float) -> float | None:
    """Seconds from t_from until the interface has carried `need` more bytes."""
    base = None
    for t, b in rows:
        if t < t_from:
            continue
        if base is None:
            base = b
            continue
        if b - base >= need:
            return max(0.0, t - t_from)
    return None


def compute(run, order: list[str], verify: dict, outcome: str) -> dict:
    plan = run.plan
    d = run.log_dir
    send_dir, recv_dir, router_dir = d / "sender", d / "receiver", d / "router"
    send_evs = [cli.parse_out(stamped_lines(p.read_text(errors="replace")))
                for p in _files(send_dir, "send", ".out")]
    recv_evs = [cli.parse_out(stamped_lines(p.read_text(errors="replace")))
                for p in _files(recv_dir, "recv", ".out")]
    all_send = [e for evs in send_evs for e in evs]
    all_recv = [e for evs in recv_evs for e in evs]

    t_start = next((e.t for e in all_send if e.kind == "start"), None)
    t_saved = next((e.t for e in all_recv if e.kind == "state" and e.value == cli.OK_RECV), None)
    t_delivered = next((e.t for e in all_send if e.kind == "state" and e.value == cli.OK_SEND), None)

    served = 0
    unique = 0
    seen: dict[tuple[int, int], int] = {}
    first_leaf = None
    serve_times: list[float] = []
    for p in _files(send_dir, "send", ".serve"):
        for ln in stamped_lines(p.read_text(errors="replace")):
            rec = cli.parse_serve(ln.text)
            if rec is None:
                continue
            f, leaf, n = rec
            served += n
            serve_times.append(ln.t)
            if (f, leaf) not in seen:
                unique += n
            seen[(f, leaf)] = seen.get((f, leaf), 0) + 1
            first_leaf = ln.t if first_leaf is None else min(first_leaf, ln.t)
    resent = served - unique

    nbytes, _, _ = run.files
    cap = plan.profile.capacity_bps
    m: dict = {
        "label": plan.label,
        "profile": plan.profile.name,
        "payload": plan.payload.name,
        "payload_label": plan.payload.label,
        "route": plan.route,
        "bytes": nbytes,
        "files": verify["files_expected"],
        "outcome": outcome,
        "errors": list(run.errors),
        "identical": verify["identical"],
        "verify": verify,
        "capacity_mbit": cap / 1e6 if cap else None,
    }
    if t_start and t_saved:
        m["total_s"] = round(t_saved - t_start, 3)
    if t_start and first_leaf:
        m["ttfb_s"] = round(first_leaf - t_start, 3)
    if first_leaf and t_saved and t_saved > first_leaf:
        data_s = t_saved - first_leaf
        m["data_s"] = round(data_s, 3)
        m["goodput_mbit"] = round(nbytes * 8 / data_s / 1e6, 3)
        if cap:
            m["goodput_pct"] = round(100 * nbytes * 8 / data_s / cap, 1)
    m["served_bytes"] = served
    m["unique_bytes"] = unique
    m["resent_bytes"] = resent

    # Interruptions and the re-send bound (PROTOCOL §5: in-flight leaves per interruption).
    t_end = t_saved or (max(serve_times) if serve_times else None)
    done_steps = [s for s in plan.steps if s.status == "done" and s.t is not None]
    interruptions = [
        s for s in done_steps if s.interruption and (t_end is None or s.t <= t_end)
    ]
    corrupted = [s for s in done_steps if s.action == "corrupt" and "leaf" in s.result]
    in_flight = cli.in_flight_leaves(list(plan.send_extra) + list(plan.recv_extra))
    # Pauses the receiver went through (Receiving → Paused). A fault that persists (a
    # full disk) makes every retry pause again, and each retry may have a window of
    # requests in flight; so the bound counts the larger of the scripted faults and the
    # receiver's pause episodes.
    pauses = 0
    prev = None
    for e in all_recv:
        if e.kind == "state":
            if e.value == "Paused" and prev != "Paused":
                pauses += 1
            prev = e.value
    n_int = max(len(interruptions), pauses)
    m["scripted_interruptions"] = len(interruptions)
    m["receiver_pauses"] = pauses
    m["interruptions"] = n_int
    m["resent_bound_bytes"] = (n_int * in_flight + len(corrupted)) * cli.LEAF
    if corrupted:
        key = (corrupted[0].result["file"], corrupted[0].result["leaf"])
        m["corrupted_leaf_resent"] = seen.get(key, 0) >= 2

    # Router byte counters: down = towards the receiver, up = towards the sender.
    rows = _sampler(router_dir / "sampler.log")
    idx = {net: i for i, net in enumerate(order)}
    rcv = [idx[n] for n in order[:2]]
    snd = [idx[n] for n in order[2:4]]
    down = [(t, sum(v[i] for i in rcv)) for t, v in rows if len(v) >= len(order)]
    up = [(t, sum(v[i] for i in snd)) for t, v in rows if len(v) >= len(order)]
    if len(down) >= 2:
        m["wire_down_bytes"] = down[-1][1] - down[0][1]
        m["wire_up_bytes"] = up[-1][1] - up[0][1]
        if nbytes:
            m["wire_ratio"] = round(m["wire_down_bytes"] / nbytes, 3)
    def need(rate_bps: float | None) -> float:
        # Data flowing again: 128 KiB (half a leaf), or 0.5 s of the path's rate if that is
        # less (edge, 3g). Keep-alives and probes are a few hundred bytes.
        return min(128 * 1024, rate_bps / 8 * WINDOW_S) if rate_bps else 128 * 1024

    resume_points = [
        (s, s.result["t_up"] if s.action == "outage" else s.t)
        for s in done_steps
        if s.action in ("outage", "link-up", "restart", "switch", "unblock-udp", "free-disk")
    ]
    resumes = []
    for s, t_back in resume_points:
        if t_end is not None and t_back > t_end:
            continue
        rate = cap
        if s.action == "switch" and s.side in plan.switch_to:
            rate = plan.switch_to[s.side].capacity_bps
        r = resume_time(down, t_back, need(rate))
        resumes.append({"action": s.action, "side": s.side, "resume_s": None if r is None else round(r, 2)})
    m["resumes"] = resumes
    vals = [r["resume_s"] for r in resumes if r["resume_s"] is not None]
    if vals:
        m["resume_s_max"] = max(vals)
        m["resume_s_median"] = sorted(vals)[len(vals) // 2]

    m["rss_send_mib"], m["cpu_send_s"] = _time_stats(_files(send_dir, "send", ".time"))
    m["rss_recv_mib"], m["cpu_recv_s"] = _time_stats(_files(recv_dir, "recv", ".time"))
    for k in ("rss_send_mib", "rss_recv_mib", "cpu_send_s", "cpu_recv_s"):
        if m[k] is not None:
            m[k] = round(m[k], 2)

    # The engine's own count (V2 CLI): raw leaf bytes and their wire size, per side.
    comp = [e for e in all_recv if e.kind == "compression"] or [e for e in all_send if e.kind == "compression"]
    if comp:
        raw = sum(e.done for e in comp)
        wire = sum(e.total for e in comp)
        m["engine_raw_bytes"] = raw
        m["engine_wire_bytes"] = wire
        m["compression_ratio"] = round(wire / raw, 3) if raw else None

    m["routes"] = _dedup([f"{e.value}" for e in all_send + all_recv if e.kind == "route"])
    m["routes_recv"] = _dedup([e.value for e in all_recv if e.kind == "route"])
    m["states_send"] = _dedup([cli.state_text(e) for e in all_send if e.kind == "state"])
    m["states_recv"] = _dedup([cli.state_text(e) for e in all_recv if e.kind == "state"])
    m["process_errors"] = [e.value for e in all_send + all_recv if e.kind == "error"][:5]
    final_exit = {}
    for side, evs in (("sender", send_evs), ("receiver", recv_evs)):
        ex = [e.value for e in (evs[-1] if evs else []) if e.kind == "exit"]
        final_exit[side] = int(ex[-1]) if ex and ex[-1].lstrip("-").isdigit() else None
    m["final_exit"] = final_exit
    m["launches"] = dict(run.launches)
    m["timer_keeper"] = run.topo.keeper_on
    m["cli"] = run.topo.flavor

    reasons = []
    if outcome != "ok":
        reasons.append(outcome)
    if not verify["identical"]:
        reasons.append("not byte-identical")
    if verify["partials_left"]:
        reasons.append(".synkpart left")
    if t_saved is None:
        reasons.append("receiver never Saved")
    if t_delivered is None:
        reasons.append("sender never Delivered")
    if any(cli.is_failure_state(e) for e in all_send + all_recv):
        reasons.append("a side reported Failed/Cancelled")
    if any(v not in (0, None) for v in final_exit.values()):
        reasons.append(f"exit codes {final_exit}")
    if resent > m["resent_bound_bytes"]:
        reasons.append(
            f"re-sent {resent} B > bound {m['resent_bound_bytes']} B "
            f"({n_int} interruption(s))"
        )
    if run.errors:
        reasons.extend(e for e in run.errors if e not in reasons)
    m["ok"] = not reasons
    m["fail_reasons"] = reasons
    m["steps"] = [
        {"action": s.action, "side": s.side, "status": s.status,
         **({"result": s.result} if s.result else {})}
        for s in plan.steps if not (s.optional and s.status == "skipped")
    ]
    m["log_dir"] = str(d)
    return m


def _dedup(xs: list[str]) -> list[str]:
    out: list[str] = []
    for x in xs:
        if not out or out[-1] != x:
            out.append(x)
    return out
