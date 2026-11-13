"""Payload kinds (network-testing skill), scaling, and generation in the sender."""

from __future__ import annotations

from dataclasses import dataclass

from . import docker
from .profiles import Profile
from .topology import PAYLOAD_ROOT, SENDER

GIB = 1 << 30
MIB = 1 << 20
LEAF = 256 * 1024
SMALL_MEAN = (1024 + 204_800) / 2  # 1–200 KB, uniform

# name: (generator kind, nominal size or count, description)
KINDS: dict[str, tuple[str, int, str]] = {
    "incompressible": ("random", 1 * GIB, "1 GiB random"),
    "compressible": ("logs", 1 * GIB, "1 GiB log-like text"),
    "small-files": ("small", 5000, "5,000 random files of 1–200 KB"),
    "large": ("random", 5 * GIB, "5 GiB random (resume and memory)"),
    "edge-sizes": ("edge", 5, "0 B, 1 B, leaf − 1, leaf, leaf + 1 (leaf = 256 KiB)"),
}
DEFAULT_PAYLOADS = ["incompressible", "compressible", "small-files", "large", "edge-sizes"]


@dataclass(frozen=True)
class Payload:
    name: str  # kind name from KINDS
    gen: str  # generator kind
    amount: int  # bytes, or file count for small-files
    seed: int = 1

    @property
    def dir(self) -> str:
        if self.gen == "edge":
            return f"{PAYLOAD_ROOT}/edge"
        return f"{PAYLOAD_ROOT}/{self.gen}-{self.amount}-s{self.seed}"

    @property
    def files_dir(self) -> str:
        return f"{self.dir}/files"

    @property
    def label(self) -> str:
        if self.gen == "small":
            return f"{self.amount} files"
        if self.gen == "edge":
            return "5 files"
        return human_bytes(self.amount)

    def ensure(self) -> tuple[int, list[str], str]:
        """Generates the payload in the sender if needed. Returns (total bytes, file paths,
        SHA256SUMS text)."""
        args = ["gen-payload", self.dir, self.gen]
        if self.gen in ("random",):
            args.append(str(self.amount))
        elif self.gen in ("logs", "small"):
            args += [str(self.amount), str(self.seed)]
        docker.dexec(SENDER, args, timeout=3600)
        sums = docker.dexec(SENDER, ["cat", f"{self.dir}/SHA256SUMS"])
        listing = docker.dexec(
            SENDER, ["bash", "-c", f"cd {self.files_dir} && find . -type f -printf '%s %P\\n' | sort -k2"]
        )
        total = 0
        files = []
        for line in listing.splitlines():
            size, name = line.split(" ", 1)
            total += int(size)
            files.append(f"{self.files_dir}/{name}")
        return total, files, sums


def human_bytes(n: float) -> str:
    for unit, div in (("GiB", GIB), ("MiB", MIB), ("KiB", 1024)):
        if n >= div:
            v = n / div
            return f"{v:.0f} {unit}" if v == int(v) else f"{v:.1f} {unit}"
    return f"{int(n)} B"


def parse_scale(s: str) -> float:
    if "/" in s:
        a, b = s.split("/", 1)
        return float(a) / float(b)
    return float(s)


def sized(
    name: str,
    profile: Profile,
    *,
    scale: float,
    max_secs: float | None,
) -> tuple[Payload | None, str]:
    """The payload of kind `name` for a run on `profile`: nominal × scale, capped so a
    transfer at the profile's configured rate takes at most `max_secs`. Returns
    (payload, note); payload None = skip this cell (note says why)."""
    gen, nominal, _ = KINDS[name]
    cap_bytes = None
    if max_secs and profile.capacity_bps:
        cap_bytes = profile.capacity_bps / 8 * max_secs
    note = ""
    if gen == "edge":
        return Payload(name, gen, 5), note
    if gen == "small":
        count = max(20, int(round(nominal * scale)))
        if cap_bytes is not None and count * SMALL_MEAN > cap_bytes:
            count = max(3, int(cap_bytes / SMALL_MEAN))
            note = f"capped to {count} files ({max_secs:g} s at {profile.capacity_bps / 1e6:g} Mbit/s)"
        return Payload(name, gen, count), note
    size = int(nominal * scale)
    if cap_bytes is not None and size > cap_bytes:
        size = int(cap_bytes)
        note = f"capped ({max_secs:g} s at {profile.capacity_bps / 1e6:g} Mbit/s)"
    # Whole 64 KiB units, so nearby caps share generated files; at least one leaf plus
    # one 64 KiB unit (two leaves, so a manifest is exchanged).
    size = max(LEAF + 65536, size // 65536 * 65536)
    return Payload(name, gen, size), note
