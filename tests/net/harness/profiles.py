"""tests/net/profiles.toml → resolved profiles and `tc netem` arguments."""

from __future__ import annotations

import hashlib
import json
import math
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

PROFILES_FILE = Path(__file__).resolve().parent.parent / "profiles.toml"
# netem counts the whole frame (Ethernet header included) against its rate.
MTU_FRAME = 1514

FIELDS = (
    "summary",
    "down_kbit",
    "up_kbit",
    "rtt_ms",
    "jitter_ms",
    "loss_pct",
    "loss",
    "ge_p_pct",
    "ge_r_pct",
    "ge_bad_loss_pct",
    "ge_good_loss_pct",
    "queue_ms",
)


@dataclass(frozen=True)
class Direction:
    """Shaping of one direction (one router egress interface)."""

    rate_kbit: int  # 0 = unlimited
    delay_ms: float  # one way
    jitter_ms: float
    loss_pct: float = 0.0
    gemodel: tuple[float, float, float, float] | None = None  # p, r, 1-h, 1-k (percent)
    queue_ms: float = 0.0

    @property
    def shaped(self) -> bool:
        return bool(
            self.rate_kbit or self.delay_ms or self.jitter_ms or self.loss_pct or self.gemodel
        )

    def mean_loss_pct(self) -> float:
        if self.gemodel:
            p, r, bad, good = self.gemodel
            pi_bad = p / (p + r)
            return pi_bad * bad + (1 - pi_bad) * good
        return self.loss_pct

    # Shaping = two qdiscs per egress interface:
    #   root  netem (handle 1:)  propagation delay, jitter, loss. Its packet limit is
    #         large: a propagation pipe holds any number of packets. A token `rate` of
    #         10 Gbit/s switches on netem's in-order scheduling, so jitter never reorders.
    #   child tbf (handle 2:)    the bottleneck: rate and a byte-sized buffer of queue_ms.
    # Packets are delayed first, then queue for the bottleneck, so a packet sees
    # delay + queueing + serialisation, and small packets (ACKs) never overflow a buffer
    # sized for full frames.

    def tbf_args(self) -> list[str] | None:
        if not self.rate_kbit:
            return None
        bps = self.rate_kbit * 1000 / 8
        # 4 ms of tokens (at least two frames): with a smaller bucket, a late timer in a
        # VM loses tokens and the measured rate falls a few percent below the setting.
        burst = max(2 * MTU_FRAME, math.ceil(bps * 0.004))
        limit = max(burst + MTU_FRAME, math.ceil(bps * self.queue_ms / 1000))
        return ["tbf", "rate", f"{self.rate_kbit}kbit", "burst", str(burst), "limit", str(limit)]

    def netem_args(self, blackhole: bool = False) -> list[str] | None:
        """Root netem arguments; None = no qdisc at all."""
        if not self.shaped and not blackhole:
            return None
        args = ["netem", "limit", "100000"]
        if self.delay_ms or self.jitter_ms:
            args += ["delay", f"{self.delay_ms}ms"]
            if self.jitter_ms:
                args += [f"{self.jitter_ms}ms"]
        if blackhole:
            args += ["loss", "100%"]
        elif self.gemodel:
            p, r, bad, good = self.gemodel
            args += ["loss", "gemodel", f"{p}%", f"{r}%", f"{bad}%", f"{good}%"]
        elif self.loss_pct:
            args += ["loss", "random", f"{self.loss_pct}%"]
        if self.jitter_ms:
            args += ["rate", "10gbit"]
        return args

    def tc_script(self, dev: str, blackhole: bool = False) -> str:
        """Shell commands that put this shaping on `dev` (replacing what is there)."""
        root = self.netem_args(blackhole)
        if root is None:
            return f"tc qdisc del dev {dev} root 2>/dev/null; true"
        cmds = [f"tc qdisc replace dev {dev} root handle 1: {' '.join(root)}"]
        if blackhole:
            return cmds[0]  # keep the bottleneck and its queue as they are
        tbf = self.tbf_args()
        if tbf:
            cmds.append(f"tc qdisc replace dev {dev} parent 1: handle 2: {' '.join(tbf)}")
        else:
            cmds.append(f"{{ tc qdisc del dev {dev} parent 1: handle 2: 2>/dev/null; true; }}")
        return " && ".join(cmds)

    def describe(self) -> str:
        parts = []
        parts.append(f"{self.rate_kbit / 1000:g} Mbit/s" if self.rate_kbit else "unlimited")
        if self.delay_ms:
            parts.append(f"+{self.delay_ms:g} ms")
        if self.jitter_ms:
            parts.append(f"±{self.jitter_ms:g} ms")
        if self.gemodel:
            parts.append(f"GE loss {self.mean_loss_pct():.1f}%")
        elif self.loss_pct:
            parts.append(f"loss {self.loss_pct:g}%")
        return ", ".join(parts)


@dataclass
class Profile:
    name: str
    summary: str
    down: Direction
    up: Direction
    events: list[dict] = field(default_factory=list)
    raw: dict = field(default_factory=dict)

    @property
    def capacity_bps(self) -> float | None:
        """Configured rate of the data direction in bit/s (None = unlimited)."""
        return self.down.rate_kbit * 1000 if self.down.rate_kbit else None

    @property
    def rtt_ms(self) -> float:
        return self.down.delay_ms + self.up.delay_ms

    def swapped(self) -> "Profile":
        """The same path with the data direction reversed (`--data-direction up`)."""
        return Profile(self.name, self.summary, self.up, self.down, self.events, self.raw)

    def digest(self) -> str:
        """Hash of the resolved definition, stored with results so old and new numbers
        are only compared when the profile did not change."""
        blob = json.dumps(self.raw, sort_keys=True).encode()
        return hashlib.sha256(blob).hexdigest()[:12]


def _direction(d: dict, rate_key: str) -> Direction:
    ge = None
    if d.get("loss") == "gemodel":
        ge = (
            float(d["ge_p_pct"]),
            float(d["ge_r_pct"]),
            float(d["ge_bad_loss_pct"]),
            float(d["ge_good_loss_pct"]),
        )
    return Direction(
        rate_kbit=int(d.get(rate_key, 0)),
        delay_ms=float(d.get("rtt_ms", 0)) / 2,
        jitter_ms=float(d.get("jitter_ms", 0)),
        loss_pct=0.0 if ge else float(d.get("loss_pct", 0)),
        gemodel=ge,
        queue_ms=float(d.get("queue_ms", 0)),
    )


def load(path: Path = PROFILES_FILE) -> dict[str, Profile]:
    data = tomllib.loads(path.read_text())
    raw: dict[str, dict] = data.get("profile", {})

    def resolve(name: str, seen: tuple[str, ...] = ()) -> dict:
        if name in seen:
            raise ValueError(f"profile base cycle: {' -> '.join(seen + (name,))}")
        if name not in raw:
            raise ValueError(f"unknown profile {name!r}")
        p = dict(raw[name])
        if "base" in p:
            merged = resolve(p["base"], seen + (name,))
            merged = {k: v for k, v in merged.items() if k != "events"}
            merged.update({k: v for k, v in p.items() if k != "base"})
            p = merged
        return p

    out: dict[str, Profile] = {}
    for name in raw:
        d = resolve(name)
        unknown = set(d) - set(FIELDS) - {"events", "base"}
        if unknown:
            raise ValueError(f"profile {name}: unknown fields {sorted(unknown)}")
        out[name] = Profile(
            name=name,
            summary=d.get("summary", ""),
            down=_direction(d, "down_kbit"),
            up=_direction(d, "up_kbit"),
            events=list(d.get("events", [])),
            raw=d,
        )
    for p in out.values():
        for ev in p.events:
            if ev.get("kind") == "switch" and ev.get("to") not in out:
                raise ValueError(f"profile {p.name}: switch to unknown profile {ev.get('to')!r}")
    return out
