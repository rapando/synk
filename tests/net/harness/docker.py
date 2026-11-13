"""Thin wrappers around the docker CLI (no SDK dependency)."""

from __future__ import annotations

import os
import shlex
import subprocess
import sys
from pathlib import Path

DOCKER = os.environ.get("DOCKER", "docker")
VERBOSE = bool(os.environ.get("SYNK_NET_VERBOSE"))


class DockerError(RuntimeError):
    pass


def _log(args: list[str]) -> None:
    if VERBOSE:
        print("+ " + shlex.join(args), file=sys.stderr)


def run(
    args: list[str],
    *,
    check: bool = True,
    timeout: float | None = 120,
    input: bytes | None = None,
    env: dict[str, str] | None = None,
    capture: bool = True,
) -> subprocess.CompletedProcess:
    """Runs `docker ARGS...`; raises DockerError with stderr on failure when `check`."""
    full = [DOCKER, *args]
    _log(full)
    try:
        cp = subprocess.run(
            full,
            input=input,
            capture_output=capture,
            timeout=timeout,
            env={**os.environ, **(env or {})},
        )
    except subprocess.TimeoutExpired as e:
        raise DockerError(f"timed out after {timeout} s: {shlex.join(full)}") from e
    if check and cp.returncode != 0:
        err = (cp.stderr or b"").decode(errors="replace").strip()
        out = (cp.stdout or b"").decode(errors="replace").strip()
        raise DockerError(
            f"exit {cp.returncode}: {shlex.join(full)}\n{err or out}"[:4000]
        )
    return cp


def exec_args(
    container: str,
    cmd: list[str],
    *,
    user: str | None = None,
    env: dict[str, str] | None = None,
    detach: bool = False,
    workdir: str | None = None,
    stdin: bool = False,
) -> list[str]:
    args = ["exec"]
    if detach:
        args.append("-d")
    if stdin:
        args.append("-i")
    if user:
        args += ["-u", user]
    if workdir:
        args += ["-w", workdir]
    for k, v in (env or {}).items():
        args += ["-e", f"{k}={v}"]
    return args + [container, *cmd]


def dexec(
    container: str,
    cmd: list[str],
    *,
    user: str | None = None,
    env: dict[str, str] | None = None,
    check: bool = True,
    timeout: float | None = 120,
    input: bytes | None = None,
) -> str:
    """Runs a command in a container and returns its stdout as text."""
    cp = run(
        exec_args(container, cmd, user=user, env=env, stdin=input is not None),
        check=check,
        timeout=timeout,
        input=input,
    )
    return (cp.stdout or b"").decode(errors="replace")


def sh(container: str, script: str, **kw) -> str:
    """Runs a bash script in a container."""
    return dexec(container, ["bash", "-c", script], **kw)


def popen(
    container: str,
    cmd: list[str],
    *,
    user: str | None = None,
    env: dict[str, str] | None = None,
) -> subprocess.Popen:
    """Starts a command in a container in the foreground of a local `docker exec`.

    Killing the returned process does not stop the command inside the container; the
    harness stops processes with `pkill` inside the container instead."""
    full = [DOCKER, *exec_args(container, cmd, user=user, env=env)]
    _log(full)
    return subprocess.Popen(
        full, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE
    )


def copy_dir_out(container: str, src: str, dest: Path) -> None:
    """Copies a directory's contents out of a container (tar over stdout)."""
    dest.mkdir(parents=True, exist_ok=True)
    full = [DOCKER, "exec", container, "tar", "-C", src, "-cf", "-", "."]
    _log(full)
    with subprocess.Popen(full, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as p:
        tar = subprocess.run(
            ["tar", "-C", str(dest), "-xf", "-"], stdin=p.stdout, capture_output=True
        )
        p.wait(timeout=120)
    if tar.returncode != 0:
        raise DockerError(f"copying {container}:{src} failed: {tar.stderr.decode()[:500]}")


def image_exists(image: str) -> bool:
    return run(["image", "inspect", image], check=False).returncode == 0


def image_labels(image: str) -> dict[str, str]:
    cp = run(["image", "inspect", "--format", "{{json .Config.Labels}}", image])
    import json

    return json.loads(cp.stdout or b"{}") or {}


def info_ok() -> bool:
    return run(["info"], check=False, timeout=30).returncode == 0
