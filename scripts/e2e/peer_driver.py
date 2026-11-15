#!/usr/bin/env python3
"""Host-side helper for the app's end-to-end tests (app/integration_test).

The integration test runs inside the app (on the Mac or the Android emulator)
and cannot start processes on the host. This small HTTP server does that for
it: it drives `synk-cli` in server mode as the second device ("peer") and
saves screenshots. Python standard library only.

    python3 scripts/e2e/peer_driver.py --cli target/debug/synk-cli \
        --server http://127.0.0.1:8080 --relay http://127.0.0.1:3340 \
        --work /tmp/e2e --shots /tmp/e2e/shots --port 8099

Every endpoint takes and returns JSON (POST). Invite links and keys are never
printed to the log.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ARGS = None
LOCK = threading.Lock()
# peer name -> {"recv": Popen | None, "send": Popen | None}
PROCS = {}


def log(msg):
    line = f"{time.strftime('%H:%M:%S')} {msg}"
    print(line, flush=True)


def safe_name(name):
    """A plain file name (it ends up in paths and in `adb shell` commands)."""
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,120}", name or ""):
        raise ValueError("bad file name")
    return name


def peer_dir(peer):
    if not re.fullmatch(r"[a-z][a-z0-9_]{0,30}", peer or ""):
        raise ValueError("bad peer name")
    return Path(ARGS.work) / "peers" / peer


def cli_base(peer):
    return [
        ARGS.cli,
        "--server",
        ARGS.server,
        "--relay",
        ARGS.relay,
        "--allow-plain-http",
        "--state-dir",
        str(peer_dir(peer) / "state"),
    ]


def run_cli(peer, args, timeout=60):
    cmd = [ARGS.cli] + args + cli_base(peer)[1:]
    out = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if out.returncode != 0:
        raise RuntimeError(
            f"synk-cli {args[0]} failed ({out.returncode}): {out.stderr.strip()[-400:]}"
        )
    return out.stdout


def sha256_of(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            b = f.read(1 << 20)
            if not b:
                break
            h.update(b)
    return h.hexdigest()


def procs(peer):
    return PROCS.setdefault(peer, {"recv": None, "send": None})


def stop_proc(p, kill=False):
    if p is None or p.poll() is not None:
        return None
    p.send_signal(signal.SIGKILL if kill else signal.SIGTERM)
    try:
        p.wait(timeout=15)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
    return p.returncode


def partial_bytes(peer):
    """Bytes written so far to unfinished received files (`*.synkpart`).

    The receiver creates each partial file at its full (sparse) length, so this
    counts allocated blocks, not the apparent size.
    """
    total = 0
    for root, _, files in os.walk(peer_dir(peer)):
        for name in files:
            if name.endswith(".synkpart"):
                try:
                    total += os.stat(os.path.join(root, name)).st_blocks * 512
                except OSError:
                    pass
    return total


# --- endpoints -------------------------------------------------------------


def ep_ping(_):
    return {"ok": True}


def ep_log(body):
    log(f"[test] {body.get('msg', '')}")
    return {}


def ep_register(body):
    """A new device for `peer` (its directory from an earlier run is replaced)."""
    peer = body["peer"]
    with LOCK:
        for proc in procs(peer).values():
            stop_proc(proc, kill=True)
        PROCS[peer] = {"recv": None, "send": None}
    d = peer_dir(peer)
    shutil.rmtree(d, ignore_errors=True)
    d.mkdir(parents=True, exist_ok=True)
    run_cli(peer, ["register", body["username"]])
    log(f"{peer}: registered @{body['username']}")
    return {}


def ep_invite_create(body):
    peer = body["peer"]
    out = run_cli(peer, ["invite", "create"])
    link = next((w for w in out.split() if w.startswith("synk://")), None)
    if link is None:
        raise RuntimeError("no invite link in the output")
    log(f"{peer}: invite created")
    return {"link": link}


def ep_invite_accept(body):
    peer = body["peer"]
    out = run_cli(peer, ["invite", "accept", body["link"]])
    log(f"{peer}: invite accepted")
    return {"output": out}


def ep_contacts(body):
    peer = body["peer"]
    return {"output": run_cli(peer, ["contacts", "list"])}


def ep_recv_start(body):
    peer = body["peer"]
    with LOCK:
        p = procs(peer)
        if p["recv"] is not None and p["recv"].poll() is None:
            return {"already": True}
        out = peer_dir(peer) / "out"
        out.mkdir(parents=True, exist_ok=True)
        cmd = cli_base(peer)[:1] + ["recv"] + cli_base(peer)[1:] + ["--out", str(out)]
        if body.get("relay_only"):
            cmd.append("--relay-only")
        logf = open(peer_dir(peer) / "recv.log", "ab")
        p["recv"] = subprocess.Popen(cmd, stdout=logf, stderr=subprocess.STDOUT)
    log(f"{peer}: recv started (relay_only={bool(body.get('relay_only'))})")
    return {}


def ep_recv_stop(body):
    peer = body["peer"]
    with LOCK:
        code = stop_proc(procs(peer)["recv"], kill=bool(body.get("kill")))
        procs(peer)["recv"] = None
    log(f"{peer}: recv stopped (kill={bool(body.get('kill'))}, code={code})")
    return {"code": code}


def ep_recv_kill_at(body):
    """Waits until the peer has `bytes` of partial files, then SIGKILLs recv."""
    peer = body["peer"]
    want = int(body["bytes"])
    deadline = time.time() + float(body.get("timeout", 120))
    while time.time() < deadline:
        p = procs(peer)["recv"]
        if p is None or p.poll() is not None:
            return {"killed": False, "reason": "recv is not running"}
        got = partial_bytes(peer)
        if got >= want:
            stop_proc(p, kill=True)
            procs(peer)["recv"] = None
            log(f"{peer}: recv killed with {got} partial bytes")
            return {"killed": True, "partial": got}
        time.sleep(0.02)
    return {"killed": False, "reason": "timeout", "partial": partial_bytes(peer)}


def ep_recv_summary(body):
    """Route, state and `leaves …` lines of the peer's latest `recv` run, with its
    first progress line. `leaves N bytes` counts what this run received, so after
    a resume it stays below the file's size."""
    peer = body["peer"]
    text = (peer_dir(peer) / "recv.log").read_text(errors="replace")
    last_run = text.rsplit("receiving as @", 1)[-1]
    lines = []
    seen_progress = False
    for line in last_run.splitlines():
        # The first progress line shows where this run started.
        if "] progress " in line and not seen_progress:
            seen_progress = True
            lines.append(line)
        elif "] leaves " in line or "] route " in line or "] state " in line:
            lines.append(line)
    return {"lines": lines}


def ep_make_file(body):
    """A random file on the host for the peer to send."""
    peer = body["peer"]
    src = peer_dir(peer) / "src"
    src.mkdir(parents=True, exist_ok=True)
    path = src / safe_name(body["name"])
    size = int(body["size"])
    with open(path, "wb") as f:
        left = size
        while left > 0:
            n = min(left, 1 << 20)
            f.write(os.urandom(n))
            left -= n
    return {"path": str(path), "sha256": sha256_of(path), "size": size}


def ep_send(body):
    """`send @to FILE` in the background (`send/wait` collects it)."""
    peer = body["peer"]
    with LOCK:
        p = procs(peer)
        if p["send"] is not None and p["send"].poll() is None:
            raise RuntimeError("a send is already running")
        files = body.get("paths", [])
        cmd = cli_base(peer)[:1] + ["send"] + cli_base(peer)[1:] + [f"@{body['to']}"] + files
        if body.get("note"):
            cmd += ["--note", body["note"]]
        if body.get("wait"):
            cmd.append("--wait")
        if body.get("serve_delay_us"):
            cmd += ["--serve-delay-us", str(body["serve_delay_us"])]
        logf = open(peer_dir(peer) / "send.log", "ab")
        p["send"] = subprocess.Popen(cmd, stdout=logf, stderr=subprocess.STDOUT)
    log(f"{peer}: send to @{body['to']} started ({len(files)} files)")
    return {}


def ep_send_wait(body):
    peer = body["peer"]
    p = procs(peer)["send"]
    if p is None:
        return {"code": None}
    try:
        code = p.wait(timeout=float(body.get("timeout", 120)))
    except subprocess.TimeoutExpired:
        return {"code": None, "running": True}
    tail = (peer_dir(peer) / "send.log").read_text(errors="replace")[-600:]
    return {"code": code, "tail": tail}


def ep_received(body):
    """Waits for `out/<name>` to exist (saved, no partial) and returns its hash."""
    peer = body["peer"]
    path = peer_dir(peer) / "out" / safe_name(body["name"])
    deadline = time.time() + float(body.get("timeout", 60))
    while time.time() < deadline:
        if path.exists():
            return {"exists": True, "size": path.stat().st_size, "sha256": sha256_of(path)}
        time.sleep(0.2)
    return {"exists": False}


def adb_file(path):
    """SHA-256 and size of a file on the Android device, or None."""
    out = subprocess.run(
        ["adb", "-s", ARGS.android_serial, "shell", "sha256sum", path],
        capture_output=True, text=True,
    )
    if out.returncode != 0 or not out.stdout.strip():
        return None
    size = subprocess.run(
        ["adb", "-s", ARGS.android_serial, "shell", "stat", "-c", "%s", path],
        capture_output=True, text=True,
    ).stdout.strip()
    return out.stdout.split()[0], int(size or 0)


def ep_app_file(body):
    """A file the app saved, where the person finds it: macOS ~/Downloads/Synk;
    Android the public Download/Synk (published through MediaStore after the
    engine saved it in the app's own Download/Synk). `dir` says where it was."""
    name = safe_name(body["name"])
    deadline = time.time() + float(body.get("timeout", 30))
    public = "/sdcard/Download/Synk"
    private = f"/sdcard/Android/data/{ARGS.android_package}/files/Download/Synk"
    while time.time() < deadline:
        if body["platform"] == "android":
            found = adb_file(f"{public}/{name}")
            if found:
                return {"exists": True, "sha256": found[0], "size": found[1], "dir": public}
        else:
            path = Path.home() / "Downloads" / "Synk" / name
            if path.exists():
                return {"exists": True, "sha256": sha256_of(path), "size": path.stat().st_size, "dir": str(path.parent)}
        time.sleep(0.5)
    if body["platform"] == "android":
        # Saved by the engine but never published.
        found = adb_file(f"{private}/{name}")
        if found:
            log(f"app file {name} only in {private}")
            return {"exists": True, "sha256": found[0], "size": found[1], "dir": private}
    return {"exists": False}


def ep_shot_host(body):
    """The device screen (adb) or the Mac's app window (screencapture)."""
    shots = Path(ARGS.shots)
    shots.mkdir(parents=True, exist_ok=True)
    path = shots / safe_name(f"{body['platform']}-{body['name']}.png")
    if body["platform"] == "android":
        with open(path, "wb") as f:
            r = subprocess.run(["adb", "-s", ARGS.android_serial, "exec-out", "screencap", "-p"], stdout=f)
        ok = r.returncode == 0
    else:
        wid = mac_window_id()
        cmd = ["screencapture", "-x", "-o"] + ([f"-l{wid}"] if wid else []) + [str(path)]
        ok = subprocess.run(cmd, capture_output=True).returncode == 0
    return {"path": str(path), "ok": ok}


def mac_window_id():
    """The on-screen window number of the app (swift helper, if compiled)."""
    helper = ARGS.window_id_helper
    if not helper or not os.path.exists(helper):
        return None
    out = subprocess.run([helper, "synk"], capture_output=True, text=True)
    wid = out.stdout.strip()
    return wid or None


ROUTES = {
    "/ping": ep_ping,
    "/log": ep_log,
    "/peer/register": ep_register,
    "/peer/invite/create": ep_invite_create,
    "/peer/invite/accept": ep_invite_accept,
    "/peer/contacts": ep_contacts,
    "/peer/recv/start": ep_recv_start,
    "/peer/recv/stop": ep_recv_stop,
    "/peer/recv/kill_at": ep_recv_kill_at,
    "/peer/recv/summary": ep_recv_summary,
    "/peer/make_file": ep_make_file,
    "/peer/send": ep_send,
    "/peer/send/wait": ep_send_wait,
    "/peer/received": ep_received,
    "/app/file": ep_app_file,
    "/shot/host": ep_shot_host,
}


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        fn = ROUTES.get(self.path)
        if fn is None:
            self.send_error(404)
            return
        try:
            n = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(n) or b"{}")
            res = {"ok": True, **fn(body)}
            code = 200
        except Exception as e:  # reported to the test, which fails with it
            res = {"ok": False, "error": f"{type(e).__name__}: {e}"}
            code = 500
            log(f"{self.path} failed: {res['error']}")
        data = json.dumps(res).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    do_GET = do_POST

    def log_message(self, *_):
        pass


def shutdown(*_):
    for p in PROCS.values():
        for proc in p.values():
            stop_proc(proc)
    sys.exit(0)


def main():
    global ARGS
    ap = argparse.ArgumentParser()
    ap.add_argument("--cli", required=True)
    ap.add_argument("--server", required=True)
    ap.add_argument("--relay", required=True)
    ap.add_argument("--work", required=True)
    ap.add_argument("--shots", required=True)
    ap.add_argument("--port", type=int, default=8099)
    # Loopback only: the driver runs commands. The Android emulator reaches it
    # through `adb reverse tcp:PORT tcp:PORT`.
    ap.add_argument("--bind", default="127.0.0.1")
    ap.add_argument("--android-serial", default="emulator-5554")
    ap.add_argument("--android-package", default="dev.synk.synk")
    ap.add_argument("--window-id-helper", default="")
    ARGS = ap.parse_args()
    Path(ARGS.work).mkdir(parents=True, exist_ok=True)
    signal.signal(signal.SIGTERM, shutdown)
    signal.signal(signal.SIGINT, shutdown)
    srv = ThreadingHTTPServer((ARGS.bind, ARGS.port), Handler)
    log(f"peer driver on {ARGS.bind}:{ARGS.port} (server {ARGS.server})")
    srv.serve_forever()


if __name__ == "__main__":
    main()
