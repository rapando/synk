"""Builds the harness image from a git revision (default HEAD) or the working tree."""

from __future__ import annotations

import json
import shutil
import subprocess
import tarfile
import tempfile
from pathlib import Path

from . import docker

HERE = Path(__file__).resolve().parent.parent
REPO = HERE.parent.parent
STATE_FILE = HERE / ".state.json"
WORKSPACE_PATHS = ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "crates", "server"]


def git(*args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(REPO), *args], check=True, capture_output=True, text=True
    ).stdout.strip()


def build(src: str = "head", jobs: str | None = None, quiet: bool = False) -> dict:
    """src: 'head', 'worktree', or any git revision. Returns the state written to
    tests/net/.state.json (image tag, commit, source)."""
    with tempfile.TemporaryDirectory(prefix="synk-net-ctx-") as tmp:
        ctx = Path(tmp)
        (ctx / "src").mkdir()
        commit = git("rev-parse", "HEAD")
        if src == "worktree":
            # Snapshot the working tree as a git tree object (a temporary index; the real
            # index, refs, and files are untouched), so the build is one consistent state
            # and the results name it exactly: `git archive <tree>` rebuilds it.
            tree = worktree_tree()
            rev, label_src = tree, f"worktree tree {tree[:12]} on {commit[:12]} (uncommitted)"
            tag = f"synk-net:{commit[:12]}-wt-{tree[:12]}"
        else:
            rev = "HEAD" if src == "head" else src
            commit = git("rev-parse", rev)
            tree = git("rev-parse", f"{commit}^{{tree}}")
            label_src = f"git {rev}"
            tag = f"synk-net:{commit[:12]}"
        archive = ctx / "src.tar"
        with open(archive, "wb") as f:
            subprocess.run(
                ["git", "-C", str(REPO), "archive", "--format=tar", rev, *WORKSPACE_PATHS],
                check=True, stdout=f,
            )
        with tarfile.open(archive) as t:
            t.extractall(ctx / "src", filter="data")
        archive.unlink()
        shutil.copytree(HERE / "docker" / "bin", ctx / "bin")
        shutil.copy2(HERE / "docker" / "Dockerfile", ctx / "Dockerfile")
        args = [
            "build", "--label", "synk-net=1", "--label", f"synk.commit={commit}",
            "--label", f"synk.src={label_src}", "--label", f"synk.tree={tree}", "-t", tag,
        ]
        if jobs:
            args += ["--build-arg", f"CARGO_JOBS={jobs}"]
        if quiet:
            args.append("--quiet")
        args.append(str(ctx))
        docker.run(args, timeout=7200, capture=quiet)
    state = {"image": tag, "commit": commit, "tree": tree, "src": label_src}
    STATE_FILE.write_text(json.dumps(state, indent=2) + "\n")
    return state


def worktree_tree() -> str:
    """Tree id of the workspace paths as they are on disk (tracked and untracked files,
    ignored ones excluded), on top of HEAD."""
    import os

    with tempfile.TemporaryDirectory(prefix="synk-net-idx-") as tmp:
        env = {**os.environ, "GIT_INDEX_FILE": str(Path(tmp) / "index")}

        def g(*args: str) -> str:
            return subprocess.run(["git", "-C", str(REPO), *args], check=True,
                                  capture_output=True, text=True, env=env).stdout.strip()

        g("read-tree", "HEAD")
        g("add", "-A", "--", *WORKSPACE_PATHS)
        return g("write-tree")


def current() -> dict | None:
    if STATE_FILE.exists():
        return json.loads(STATE_FILE.read_text())
    return None
