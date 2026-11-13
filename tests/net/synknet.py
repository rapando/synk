#!/usr/bin/env python3
"""Synk network test harness: shaped container topology, payloads, fault injection,
results tables, and compare. See tests/net/README.md. Python 3.11+, standard library.

    synknet.py build [--src head|worktree|REV]      image with synk-cli + synk-server
    synknet.py up | down | status                   the topology (docker compose)
    synknet.py calibrate [--profiles ...]           prove the shaper enforces each profile
    synknet.py smoke                                2 profiles × 1 small payload × 2 routes
    synknet.py run [--profiles] [--payloads] [--routes] [--runs 3] [--scale 1/16]
    synknet.py faults [--cases 1,2,...]             fault-injection cases 1–8
    synknet.py compare A B                          flags every regression
    synknet.py report RESULTS                       re-render results.md
    synknet.py clean                                remove everything the harness created
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import platform
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from harness import build as build_mod  # noqa: E402
from harness import calibrate as cal  # noqa: E402
from harness import cli, docker, faults, payloads, profiles, report, runner  # noqa: E402
from harness.topology import Topology, TopologyError, dump_json  # noqa: E402

RESULTS = HERE / "results"


def now_iso() -> str:
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def log(msg: str) -> None:
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", flush=True)


def resolve_image(args) -> tuple[str, dict]:
    if getattr(args, "image", None):
        img = args.image
    else:
        st = build_mod.current()
        if not st:
            if getattr(args, "build", False):
                st = build_mod.build("head")
            else:
                sys.exit("no harness image: run `just net-build` (or pass --image)")
        img = st["image"]
    if not docker.image_exists(img):
        if getattr(args, "build", False):
            img = build_mod.build("head")["image"]
        else:
            sys.exit(f"image {img} is missing: run `just net-build`")
    labels = docker.image_labels(img)
    return img, labels


class Session:
    """Brings the topology up for a command and down afterwards (unless it was already
    up or --keep-up)."""

    def __init__(self, args, with_server: bool) -> None:
        self.image, self.labels = resolve_image(args)
        self.topo = Topology(
            self.image, with_server=with_server, relay_rx=getattr(args, "relay_rx", None),
            cpus=getattr(args, "cpus", None), timer_keeper=getattr(args, "timer_keeper", "auto"),
        )
        self.keep = getattr(args, "keep_up", False)
        self.was_up = False

    def __enter__(self) -> Topology:
        if self.topo.is_up() and self._same_image():
            self.was_up = True
            log("topology already up; reusing it")
            self.topo.setup()
        else:
            log(f"starting topology ({self.image})")
            self.topo.down()
            self.topo.up()
        return self.topo

    def _same_image(self) -> bool:
        cp = docker.run(["inspect", "--format", "{{.Image}}", "synknet-sender"], check=False)
        img = docker.run(["image", "inspect", "--format", "{{.Id}}", self.image], check=False)
        return bool(cp.stdout) and (cp.stdout or b"").strip() == (img.stdout or b"").strip()

    def __exit__(self, *exc) -> None:
        if not (self.keep or self.was_up):
            log("stopping topology")
            self.topo.down()


def host_info() -> dict:
    cp = docker.run(["info", "--format", "{{.ServerVersion}}|{{.KernelVersion}}|{{.NCPU}}|{{.MemTotal}}"], check=False)
    parts = (cp.stdout or b"").decode().strip().split("|")
    info = {"platform": f"{platform.system()} {platform.machine()}"}
    if len(parts) == 4:
        info.update(docker=parts[0], kernel=parts[1], cpus=parts[2],
                    mem_gib=round(int(parts[3]) / 2**30, 1))
    return info


def tuning(args, flavor: str = cli.V1) -> dict:
    return {
        "cli": flavor,
        "engine": cli.ENGINE_DEFAULTS[flavor],
        "cli_env": dict(kv.split("=", 1) for kv in (args.cli_env or [])),
        "send_args": args.send_arg or [],
        "recv_args": args.recv_arg or [],
        "relay_rx_bytes_per_sec": args.relay_rx or "server default (8388608)",
        "note": args.tuning_note or "",
    }


def base_doc(kind: str, args, image: str, labels: dict, profs: dict, topo: Topology | None = None) -> dict:
    env = {}
    if topo is not None:
        env = {"cpuset": topo.env["SYNK_NET_CPUSET"], "timer_keeper": topo.timer_keeper}
    return {
        "environment": env,
        "kind": kind,
        "commit": labels.get("synk.commit"),
        "tree": labels.get("synk.tree"),
        "image": image,
        "image_src": labels.get("synk.src"),
        "started_at": now_iso(),
        "host": host_info(),
        "tuning": tuning(args, topo.flavor if topo is not None else cli.V1),
        "profiles": {
            n: {"digest": p.digest(), "summary": p.summary, "down": p.down.describe(), "up": p.up.describe()}
            for n, p in profs.items()
        },
    }


def out_dir(args, kind: str, commit: str | None) -> Path:
    if getattr(args, "out", None):
        return Path(args.out)
    stamp = dt.datetime.now().strftime("%Y%m%d-%H%M%S")
    return RESULTS / f"{stamp}-{kind}-{(commit or 'unknown')[:12]}"


# --- commands ---


def cmd_build(args) -> None:
    t = time.monotonic()
    st = build_mod.build(args.src, jobs=args.jobs)
    log(f"built {st['image']} from {st['src']} in {time.monotonic() - t:.0f} s")


def cmd_up(args) -> None:
    img, _ = resolve_image(args)
    topo = Topology(img, with_server=not args.no_server, relay_rx=args.relay_rx,
                    cpus=args.cpus, timer_keeper=args.timer_keeper)
    topo.down()
    topo.up()
    log("topology up (stop with `just net-down`)")


def cmd_down(args) -> None:
    Topology("unused", with_server=True).down()
    log("topology down")


def cmd_status(args) -> None:
    st = build_mod.current()
    print(json.dumps(st, indent=2) if st else "no image built")
    docker.run(["ps", "--filter", "label=synk-net=1", "--format", "table {{.Names}}\t{{.Status}}"], capture=False)


def run_matrix(args, kind: str) -> int:
    profs_all = profiles.load()
    names = args.profiles or list(profs_all)
    for n in names:
        if n not in profs_all:
            sys.exit(f"unknown profile {n!r}; known: {', '.join(profs_all)}")
    pay_names = args.payloads or payloads.DEFAULT_PAYLOADS
    for n in pay_names:
        if n not in payloads.KINDS:
            sys.exit(f"unknown payload {n!r}; known: {', '.join(payloads.KINDS)}")
    routes = args.routes or ["direct", "relayed"]
    for r in routes:
        if r not in runner.ROUTES:
            sys.exit(f"unknown route {r!r}; known: {', '.join(runner.ROUTES)}")
    with_server = not args.no_server
    if not with_server:
        routes = [r for r in routes if r == "direct"]
    scale = payloads.parse_scale(args.scale)
    swap = args.data_direction == "up"
    cli_env = dict(kv.split("=", 1) for kv in (args.cli_env or []))
    sess = Session(args, with_server)
    doc = base_doc(kind, args, sess.image, sess.labels, {n: profs_all[n] for n in names}, sess.topo)
    doc["options"] = {
        "profiles": names, "payloads": pay_names, "routes": routes, "runs": args.runs,
        "scale": args.scale, "max_secs": args.max_secs, "data_direction": args.data_direction,
    }
    doc["runs"] = []
    doc["skipped"] = []
    doc["notes"] = []
    od = out_dir(args, kind, doc["commit"])
    logs = od / "logs"
    t_all = time.monotonic()
    with sess as topo:
        doc["tuning"] = tuning(args, topo.flavor)
        for pname in names:
            prof = profs_all[pname].swapped() if swap else profs_all[pname]
            sizes_seen: dict[tuple, str] = {}
            for pay in pay_names:
                pl, note = payloads.sized(pay, prof, scale=scale, max_secs=args.max_secs)
                if pl is None:
                    doc["skipped"].append(f"{pname} / {pay}: {note}")
                    continue
                key = (pl.gen, pl.amount)
                if key in sizes_seen:
                    doc["skipped"].append(
                        f"{pname} / {pay}: same payload as {sizes_seen[key]} after the cap ({pl.label}); not repeated")
                    continue
                sizes_seen[key] = pay
                log(f"payload {pay} {pl.label} for {pname}{' (' + note + ')' if note else ''}")
                files = pl.ensure()
                for route in routes:
                    for i in range(1, args.runs + 1):
                        label = runner.safe_label(pname, pay, route, f"run{i}")
                        horizon = runner.plan_timeout(prof, route, files[0], args.timeout_factor, args.min_timeout)
                        plan = runner.RunPlan(
                            label=label, profile=prof, payload=pl, route=route,
                            steps=runner.profile_steps(prof, horizon),
                            switch_to=runner.switch_targets(prof, profs_all, swap),
                            cli_env=cli_env, send_extra=args.send_arg or [],
                            recv_extra=args.recv_arg or [], timeout_s=horizon,
                            stall_s=args.stall_secs,
                        )
                        t = time.monotonic()
                        try:
                            r = runner.Run(topo, plan, logs).execute(files)
                        except (TopologyError, docker.DockerError) as e:
                            r = {"label": label, "profile": pname, "payload": pay, "route": route,
                                 "bytes": files[0], "ok": False, "fail_reasons": [f"harness error: {e}"]}
                        r["run"] = i
                        r["data_direction"] = args.data_direction
                        r["profile_digest"] = profs_all[pname].digest()
                        r["scale"] = args.scale
                        r["wall_s"] = round(time.monotonic() - t, 1)
                        doc["runs"].append(r)
                        status = "ok" if r.get("ok") else "FAIL " + "; ".join(r.get("fail_reasons", []))[:200]
                        log(f"{label}: {status} | goodput {r.get('goodput_mbit')} Mbit/s "
                            f"({r.get('goodput_pct')}%), ttfb {r.get('ttfb_s')} s, total {r.get('total_s')} s, "
                            f"re-sent {r.get('resent_bytes')} B [{r['wall_s']} s]")
                        doc["finished_at"] = now_iso()
                        report.write(doc, od)
    doc["finished_at"] = now_iso()
    doc["wall_s"] = round(time.monotonic() - t_all, 1)
    j, md = report.write(doc, od)
    print(md.read_text())
    log(f"results: {j} ({doc['wall_s']:.0f} s)")
    failed = sum(1 for r in doc["runs"] if not r.get("ok"))
    return 1 if failed and args.strict else 0


def cmd_run(args) -> None:
    sys.exit(run_matrix(args, "matrix"))


def cmd_smoke(args) -> None:
    args.profiles = args.profiles or ["lan", "4g"]
    args.payloads = args.payloads or ["incompressible"]
    args.routes = args.routes or ["direct", "relayed"]
    args.runs = args.runs or 1
    args.strict = True
    sys.exit(run_matrix(args, "smoke"))


def cmd_faults(args) -> None:
    profs_all = profiles.load()
    cases = [int(x) for x in args.cases.split(",")] if args.cases else sorted(faults.RUNNERS)
    with_server = not args.no_server
    sess = Session(args, with_server)
    prof = profs_all[args.profile]
    doc = base_doc("faults", args, sess.image, sess.labels, {prof.name: prof}, sess.topo)
    doc["options"] = {"cases": cases, "profile": prof.name, "secs": args.secs, "drop_secs": args.drop_secs}
    doc["faults"] = []
    od = out_dir(args, "faults", doc["commit"])
    opts = faults.FaultOptions(
        profile=prof, secs=args.secs, drop_secs=args.drop_secs, drops=args.drops, seed=args.seed,
        cli_env=dict(kv.split("=", 1) for kv in (args.cli_env or [])),
        send_extra=args.send_arg or [], recv_extra=args.recv_arg or [], with_server=with_server,
    )
    t_all = time.monotonic()
    with sess as topo:
        doc["tuning"] = tuning(args, topo.flavor)
        for c in cases:
            t = time.monotonic()
            log(f"fault case {c}: {faults.CASES[c]}")
            try:
                res = faults.RUNNERS[c](topo, opts, od / "logs")
            except (TopologyError, docker.DockerError) as e:
                res = {"case": c, "name": faults.CASES[c], "status": "ERROR", "detail": f"harness error: {e}", "runs": []}
            res["wall_s"] = round(time.monotonic() - t, 1)
            doc["faults"].append(res)
            log(f"case {c}: {res['status']} — {res.get('detail', '')[:300]} [{res['wall_s']} s]")
            doc["finished_at"] = now_iso()
            report.write(doc, od)
    doc["wall_s"] = round(time.monotonic() - t_all, 1)
    j, md = report.write(doc, od)
    print(md.read_text())
    log(f"results: {j}")
    bad = [f for f in doc["faults"] if f["status"] in ("FAIL", "ERROR")]
    sys.exit(1 if bad and args.strict else 0)


def cmd_calibrate(args) -> None:
    profs_all = profiles.load()
    names = args.profiles or list(profs_all)
    sess = Session(args, with_server=False)
    rows = []
    with sess as topo:
        for n in names:
            log(f"calibrating {n}")
            row = cal.calibrate_profile(topo, profs_all[n], secs=args.secs)
            rows.append(row)
            log(f"{n}: {'PASS' if row['ok'] else 'FAIL'} " + "; ".join(
                f"{c['name']}: {c['detail']}" for c in row["checks"]))
    od = out_dir(args, "calibration", sess.labels.get("synk.commit"))
    dump_json(od / "calibration.json", {
        "started_at": now_iso(), "host": host_info(), "image": sess.image,
        "environment": {"cpuset": sess.topo.env["SYNK_NET_CPUSET"], "timer_keeper": sess.topo.timer_keeper},
        "rows": rows,
    })
    md = cal.markdown(rows)
    (od / "calibration.md").write_text(md)
    print(md)
    log(f"calibration: {od}")
    sys.exit(0 if all(r["ok"] for r in rows) else 1)


def cmd_compare(args) -> None:
    a, b = report.load(Path(args.a)), report.load(Path(args.b))
    text, n = report.compare(a, b, args.tolerance)
    print(text)
    sys.exit(1 if n else 0)


def cmd_report(args) -> None:
    doc = report.load(Path(args.results))
    p = Path(args.results)
    _, md = report.write(doc, p if p.is_dir() else p.parent)
    print(md.read_text())


def cmd_clean(args) -> None:
    """Removes the topology, its volumes and networks, the synk-net images, and the
    harness's cargo cache mounts. Base images (rust, debian, postgres) are left alone:
    other projects may use them (`docker rmi` them by hand if not)."""
    Topology("unused", with_server=True).down()
    imgs = docker.run(["images", "--filter", "label=synk-net=1", "-q"], check=False)
    ids = sorted(set((imgs.stdout or b"").decode().split()))
    if ids:
        docker.run(["rmi", "-f", *ids], check=False)
    # Build cache: the two cache mounts (registry + target, the bulk) by description,
    # then build records nothing references any more (only dangling ones are removed).
    docker.run(["buildx", "prune", "-f", "--filter", "type=exec.cachemount",
                "--filter", "description~=synk-net-"], check=False, timeout=600)
    if build_mod.STATE_FILE.exists():
        build_mod.STATE_FILE.unlink()
    log("removed the harness's containers, networks, volumes, images, and cargo cache mounts")


def keep_awake() -> None:
    """macOS: no idle system sleep while the harness runs. A sleeping host pauses the
    Docker VM, and the VM clock then jumps on wake: every time stamp across the sleep is
    wrong (seen once: a laptop on battery slept 2.8 min in the middle of a run)."""
    import os
    import shutil
    import subprocess

    if sys.platform == "darwin" and shutil.which("caffeinate"):
        subprocess.Popen(["caffeinate", "-i", "-w", str(os.getpid())],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        batt = subprocess.run(["pmset", "-g", "batt"], capture_output=True, text=True).stdout
        if "Battery Power" in batt:
            log("warning: running on battery; long runs may not finish (the timer keeper keeps CPUs busy)")


def common(p: argparse.ArgumentParser) -> None:
    p.add_argument("--image", help="harness image (default: the last `build`)")
    p.add_argument("--build", action="store_true", help="build the image first if missing")
    p.add_argument("--keep-up", action="store_true", help="leave the topology running")
    p.add_argument("--no-server", action="store_true", help="no server: direct route only")
    p.add_argument("--relay-rx", help="server SYNK_RELAY_CLIENT_RX_BYTES_PER_SEC (default: server default)")
    p.add_argument("--out", help="results directory")
    p.add_argument("--cli-env", action="append", metavar="K=V", help="environment for every synk-cli process")
    p.add_argument("--send-arg", action="append", help="extra synk-cli send argument")
    p.add_argument("--recv-arg", action="append", help="extra synk-cli recv argument")
    p.add_argument("--tuning-note", help="free text recorded as the tuning used")
    p.add_argument("--strict", action="store_true", help="exit 1 if any run/case fails")
    p.add_argument("--cpus", type=int, help="CPUs for the topology's cpuset (default 4)")
    p.add_argument("--timer-keeper", choices=["auto", "on", "off"], default="auto",
                   help="keep the topology's CPUs awake so netem delays are exact (auto: Docker Desktop)")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("build")
    p.add_argument("--src", default="head", help="head (default), worktree, or a git revision")
    p.add_argument("--jobs", help="cargo build jobs inside the builder")
    p.set_defaults(fn=cmd_build)

    p = sub.add_parser("up")
    common(p)
    p.set_defaults(fn=cmd_up)
    p = sub.add_parser("down")
    p.set_defaults(fn=cmd_down)
    p = sub.add_parser("status")
    p.set_defaults(fn=cmd_status)

    for name, fn in (("run", cmd_run), ("smoke", cmd_smoke)):
        p = sub.add_parser(name)
        common(p)
        p.add_argument("--profiles", nargs="+")
        p.add_argument("--payloads", nargs="+")
        p.add_argument("--routes", nargs="+")
        p.add_argument("--runs", type=int, default=None if name == "smoke" else 3)
        p.add_argument("--scale", default="1/128" if name == "smoke" else "1",
                       help="payload scale, e.g. 1/16 (1 GiB → 64 MiB)")
        p.add_argument("--max-secs", type=float, default=None if name == "run" else 20,
                       help="cap each payload at this many seconds of the profile's configured rate")
        p.add_argument("--data-direction", choices=["down", "up"], default="down",
                       help="up: the data flows over the profile's up rate (slow side sends)")
        p.add_argument("--timeout-factor", type=float, default=5.0)
        p.add_argument("--min-timeout", type=float, default=90.0)
        p.add_argument("--stall-secs", type=float, default=150.0)
        p.set_defaults(fn=fn)

    p = sub.add_parser("faults")
    common(p)
    p.add_argument("--cases", help="comma-separated case numbers (default: 1-8)")
    p.add_argument("--profile", default="4g")
    p.add_argument("--secs", type=float, default=4.0,
                   help="payload size in seconds of the profile's configured rate (4g: 10 MB)")
    p.add_argument("--drop-secs", type=float, default=35.0, help="case 1: outage length")
    p.add_argument("--drops", type=int, default=10)
    p.add_argument("--seed", type=int, default=7)
    p.set_defaults(fn=cmd_faults)

    p = sub.add_parser("calibrate")
    common(p)
    p.add_argument("--profiles", nargs="+")
    p.add_argument("--secs", type=float, default=5.0)
    p.set_defaults(fn=cmd_calibrate)

    p = sub.add_parser("compare")
    p.add_argument("a")
    p.add_argument("b")
    p.add_argument("--tolerance", type=float, default=0.10)
    p.set_defaults(fn=cmd_compare)

    p = sub.add_parser("report")
    p.add_argument("results")
    p.set_defaults(fn=cmd_report)

    p = sub.add_parser("clean")
    p.set_defaults(fn=cmd_clean)

    args = ap.parse_args()
    if args.cmd in ("run", "smoke", "faults", "calibrate", "build", "up"):
        keep_awake()
    if args.cmd == "smoke" and args.max_secs is None:
        args.max_secs = 20
    args.fn(args)


if __name__ == "__main__":
    main()
