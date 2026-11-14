"""The shaped container topology (tests/net/docker/compose.yml) and the operations the
runner performs on it: shaping, link outages, address switches, UDP blocking, the byte
counter sampler, identities, and per-run clean-up."""

from __future__ import annotations

import base64
import json
import os
import shlex
import secrets
import time
from dataclasses import dataclass
from pathlib import Path

from . import cli, docker
from .profiles import Direction, Profile

HERE = Path(__file__).resolve().parent.parent
COMPOSE_FILE = HERE / "docker" / "compose.yml"
PROJECT = "synknet"

ROUTER = "synknet-router"
SENDER = "synknet-sender"
RECEIVER = "synknet-receiver"
SERVER = "synknet-server"
POSTGRES = "synknet-postgres"

SERVER_URL = "http://10.77.3.10:8080"
RELAY_URL = "http://10.77.3.10:3340"
CORE_NET = "10.77.3"
SYNK_USER = "10001"


@dataclass(frozen=True)
class Side:
    name: str
    container: str
    primary: str  # first three octets of the side's "Wi-Fi" subnet
    standby: str  # the side's "cellular" subnet, down until a switch

    def ip(self, net: str) -> str:
        return f"{net}.10"


SIDES = {
    "sender": Side("sender", SENDER, "10.77.1", "10.77.5"),
    "receiver": Side("receiver", RECEIVER, "10.77.2", "10.77.4"),
}
# Paths inside the client containers (the identity path depends on the CLI: see
# `cli.identity_plan`, Topology.identity).
RUN_DIR = "/work/run"
STATE_DIR = "/work/state"
OUT_DIR = "/work/out"
SMALL_DISK = "/mnt/small"
CARDS = {"sender": "/cards/sender.card", "receiver": "/cards/receiver.card"}
PAYLOAD_ROOT = "/payload"


class TopologyError(RuntimeError):
    pass


class Topology:
    def __init__(
        self,
        image: str,
        *,
        with_server: bool = True,
        relay_rx: str | None = None,
        small_disk: str = "160m",
        cpus: int | None = None,
        timer_keeper: str = "auto",
    ) -> None:
        self.image = image
        self.with_server = with_server
        ncpu, desktop = docker_host()
        n = max(1, min(cpus or 4, ncpu))
        self.cpus = list(range(n))
        self.timer_keeper = desktop if timer_keeper == "auto" else timer_keeper == "on"
        self.env = {
            "SYNK_NET_IMAGE": image,
            "SYNK_NET_SMALL_DISK": small_disk,
            "SYNK_NET_CPUSET": f"0-{n - 1}" if n > 1 else "0",
        }
        if relay_rx:
            self.env["SYNK_NET_RELAY_RX"] = relay_rx
        self.ifaces: dict[str, str] = {}  # subnet prefix -> router interface
        self.shaping: dict[str, Direction | None] = {}  # subnet prefix -> current shaping
        self.active: dict[str, str] = {s: SIDES[s].primary for s in SIDES}
        self.udp_blocked = False
        self.keeper_on: bool | None = None
        self.flavor = cli.V1
        self.identity = "/work/id.key"

    # --- lifecycle ---

    def compose(self, *args: str, timeout: float = 600, check: bool = True):
        base = ["compose", "-f", str(COMPOSE_FILE), "-p", PROJECT]
        if self.with_server or args[:1] == ("down",):
            base += ["--profile", "server"]
        return docker.run([*base, *args], env=self.env, timeout=timeout, check=check)

    def up(self) -> None:
        if not docker.info_ok():
            raise TopologyError("Docker is not running (start Docker Desktop: open -a Docker)")
        self.compose("up", "-d", "--wait", "--quiet-pull")
        self.setup()

    def down(self) -> None:
        self.compose("down", "--volumes", "--remove-orphans", "--timeout", "2", check=False)

    def is_up(self) -> bool:
        names = [ROUTER, SENDER, RECEIVER] + ([SERVER] if self.with_server else [])
        cp = docker.run(
            ["inspect", "--format", "{{.State.Running}}", *names], check=False, timeout=30
        )
        return cp.returncode == 0 and all(
            x.strip() == "true" for x in (cp.stdout or b"").decode().splitlines()
        )

    def setup(self) -> None:
        """Routes, offloads, directories, identities. Idempotent."""
        # Every frame must cross netem as one packet: no GSO/GRO super-packets, so loss
        # and the rate apply per wire packet (QUIC uses UDP GSO when it can).
        offloads = (
            "for i in $(ls /sys/class/net | grep -v '^lo$'); do "
            "ethtool -K $i gso off tso off gro off tx-udp-segmentation off >/dev/null 2>&1 || "
            "ethtool -K $i gso off gro off >/dev/null 2>&1 || true; done"
        )
        docker.sh(ROUTER, offloads + "; nft delete table inet synknet 2>/dev/null; true")
        for side in SIDES.values():
            docker.sh(
                side.container,
                f"netctl init {side.primary} {side.standby} && {offloads}"
                f" && install -d -o synk -g synk /cards {RUN_DIR} && chown synk:synk /work",
            )
        if self.with_server:
            docker.sh(SERVER, offloads)
        self.keeper_on = None
        self.keeper(False)
        self.ifaces = self._router_ifaces()
        self.shaping = {net: None for net in self.ifaces}
        self.shape_many([(net, None) for net in self.ifaces])
        self.active = {s: SIDES[s].primary for s in SIDES}
        self.udp_blocked = False
        self.setup_identities()

    def _router_ifaces(self) -> dict[str, str]:
        out = docker.dexec(ROUTER, ["ip", "-o", "-4", "addr", "show"])
        ifaces: dict[str, str] = {}
        for line in out.splitlines():
            parts = line.split()
            if len(parts) >= 4 and parts[3].startswith("10.77."):
                net = ".".join(parts[3].split("/")[0].split(".")[:3])
                ifaces[net] = parts[1].rstrip(":").split("@")[0]
        need = {SIDES["sender"].primary, SIDES["sender"].standby, SIDES["receiver"].primary,
                SIDES["receiver"].standby, CORE_NET}
        if not need <= set(ifaces):
            raise TopologyError(f"router interfaces missing: {sorted(need - set(ifaces))}")
        return ifaces

    # --- identities ---

    def setup_identities(self) -> None:
        """One identity per side. With the server, both are registered (the relay admits
        only registered transport keys); `cli.identity_plan` knows how for each CLI."""
        help_text = docker.dexec(SENDER, [cli.BIN, "--help"], check=False)
        self.flavor = cli.detect(help_text)
        tag = secrets.token_hex(3)
        for name, side in SIDES.items():
            c = side.container
            docker.sh(c, "rm -rf /work/keys /work/srv /work/id.key", user=SYNK_USER)
            ident, cmds, v1_keys = cli.identity_plan(
                self.flavor,
                "/work",
                SERVER_URL if self.with_server else None,
                f"net_{name[0]}_{tag}",
                cli.server_flags(help_text),
            )
            self.identity = ident
            for cmd in cmds:
                docker.dexec(c, cmd, user=SYNK_USER)
            if v1_keys:
                raw = {}
                for f in ("device.p8", "transport.p8", "hold.key"):
                    b64 = docker.dexec(c, ["base64", "-w0", f"{v1_keys}/{f}"], user=SYNK_USER)
                    raw[f] = base64.b64decode(b64)
                ident_json = cli.identity_from_keys(raw["device.p8"], raw["transport.p8"], raw["hold.key"])
                docker.dexec(
                    c,
                    ["bash", "-c", f"umask 077; cat > {ident}"],
                    user=SYNK_USER,
                    input=ident_json.encode(),
                )
            docker.dexec(c, cli.id_args(ident, CARDS[name]), user=SYNK_USER)

    # --- per run ---

    def kill_all(self) -> None:
        for side in SIDES.values():
            docker.sh(
                side.container,
                "pkill -KILL -x synk-cli; pkill -KILL -x iperf3; sleep 0.2; "
                "pkill -KILL -f 'bin/synk-ru[n]'; true",
                check=False,
            )

    def reset_run(self) -> None:
        """Clean slate for a run: no synk process, no logs, state, or received files, fresh
        keys-only cards, both sides on their primary network, UDP unblocked. One command
        per container (each docker exec costs ~50-100 ms on Docker Desktop)."""
        as_synk = "setpriv --reuid=10001 --regid=10001 --clear-groups"
        for name, side in SIDES.items():
            net = f"netctl use {side.primary} && " if self.active[name] != side.primary else ""
            script = (
                "pkill -KILL -x synk-cli; pkill -KILL -x iperf3; pkill -KILL -x ping; sleep 0.2; "
                "pkill -KILL -f 'bin/synk-ru[n]'; "
                f"{net}rm -rf {RUN_DIR} {STATE_DIR} {OUT_DIR} {SMALL_DISK}/* "
                f"&& install -d -o synk -g synk {RUN_DIR} "
                f"&& {as_synk} {shlex.join(cli.id_args(self.identity, CARDS[name]))} >/dev/null"
            )
            docker.sh(side.container, script)
            self.active[name] = side.primary
        docker.sh(
            ROUTER,
            f"sampler stop; nft delete table inet synknet 2>/dev/null; rm -rf {RUN_DIR} && mkdir -p {RUN_DIR}",
        )
        self.udp_blocked = False

    # --- shaping ---

    def shape(self, net: str, d: Direction | None, *, blackhole: bool = False) -> float:
        """Applies `d` to the router's egress towards `net`; returns the kernel time."""
        dev = self.ifaces[net]
        script = (d or Direction(0, 0, 0)).tc_script(dev, blackhole) + " && echo $EPOCHREALTIME"
        out = docker.sh(ROUTER, script)
        if not blackhole:
            self.shaping[net] = d
        return float(out.strip().splitlines()[-1])

    def shape_many(self, items: list[tuple[str, Direction | None]]) -> float:
        """Several interfaces in one command."""
        cmds = [(d or Direction(0, 0, 0)).tc_script(self.ifaces[net]) for net, d in items]
        out = docker.sh(ROUTER, " && ".join(f"{{ {c}; }}" for c in cmds) + " && echo $EPOCHREALTIME")
        for net, d in items:
            self.shaping[net] = d
        return float(out.strip().splitlines()[-1])

    def keeper(self, on: bool) -> None:
        """Timer keeper (docker/bin/timer-keeper) on or off. Only profiles with a netem
        delay need it; it costs unshaped (lan) throughput, so it is off for those."""
        on = on and self.timer_keeper
        if on == self.keeper_on:
            return
        if on:
            docker.dexec(ROUTER, ["timer-keeper", "start", *map(str, self.cpus)])
        else:
            docker.dexec(ROUTER, ["timer-keeper", "stop"], check=False)
        self.keeper_on = on

    def apply_profile(self, profile: Profile, switch_to: dict[str, Profile] | None = None) -> None:
        """Initial shaping of a run: the profile on every peer-facing interface; the
        standby interface of a side that will switch is shaped as the profile it switches
        to (`switch_to`: side -> profile, already in the run's data direction)."""
        delays = [profile.rtt_ms] + [p.rtt_ms for p in (switch_to or {}).values()]
        self.keeper(any(d > 0 for d in delays))
        snd, rcv = SIDES["sender"], SIDES["receiver"]
        items: dict[str, Direction | None] = {
            rcv.primary: profile.down, rcv.standby: profile.down,
            snd.primary: profile.up, snd.standby: profile.up, CORE_NET: None,
        }
        for side, to in (switch_to or {}).items():
            if side == "receiver":
                items[rcv.standby] = to.down
            else:
                items[snd.standby] = to.up
        self.shape_many(list(items.items()))

    def link(self, up: bool) -> float:
        """Black-holes (or restores) every peer-facing interface, both directions, in one
        command so all of them change within a few milliseconds."""
        cmds = [
            (self.shaping.get(net) or Direction(0, 0, 0)).tc_script(self.ifaces[net], blackhole=not up)
            for net in self._peer_nets()
        ]
        out = docker.sh(ROUTER, " && ".join(f"{{ {c}; }}" for c in cmds) + " && echo $EPOCHREALTIME")
        return float(out.strip().splitlines()[-1])

    def outage(self, duration: float) -> tuple[float, float]:
        """Black-holes every peer-facing interface for `duration` seconds, timed inside
        the router (one command), so the outage is exact. Blocks; returns the kernel
        times (down, up)."""
        down = " && ".join(
            f"{{ {(self.shaping.get(n) or Direction(0, 0, 0)).tc_script(self.ifaces[n], blackhole=True)}; }}"
            for n in self._peer_nets()
        )
        up = " && ".join(
            f"{{ {(self.shaping.get(n) or Direction(0, 0, 0)).tc_script(self.ifaces[n])}; }}"
            for n in self._peer_nets()
        )
        out = docker.sh(
            ROUTER,
            f"{down} && echo $EPOCHREALTIME; sleep {duration}; {up} && echo $EPOCHREALTIME",
            timeout=duration + 60,
        )
        t = [float(x) for x in out.split()]
        return t[0], t[-1]

    def _peer_nets(self) -> list[str]:
        return [SIDES["receiver"].primary, SIDES["receiver"].standby,
                SIDES["sender"].primary, SIDES["sender"].standby]

    def block_udp(self, on: bool) -> float:
        """Drops UDP between the peers' subnets (direct paths), leaving TCP to the relay."""
        s = "{ 10.77.1.0/24, 10.77.5.0/24 }"
        r = "{ 10.77.2.0/24, 10.77.4.0/24 }"
        if on:
            script = (
                "nft delete table inet synknet 2>/dev/null; nft -f - <<'EOF'\n"
                "table inet synknet {\n chain peers {\n  type filter hook forward priority 0; policy accept;\n"
                f"  ip saddr {s} ip daddr {r} meta l4proto udp drop\n"
                f"  ip saddr {r} ip daddr {s} meta l4proto udp drop\n }}\n}}\nEOF\n"
                "nft list table inet synknet >/dev/null && echo $EPOCHREALTIME"
            )
        else:
            script = "nft delete table inet synknet 2>/dev/null; echo $EPOCHREALTIME"
        out = docker.sh(ROUTER, script)
        self.udp_blocked = on
        return float(out.strip().splitlines()[-1])

    def use_net(self, side: str, net: str) -> float:
        out = docker.sh(SIDES[side].container, f"netctl use {net} && echo $EPOCHREALTIME")
        self.active[side] = net
        return float(out.strip().splitlines()[-1])

    def switch(self, side: str, to: Profile, card_update: bool) -> tuple[float, str, str]:
        """Moves `side` to its standby subnet (new local address) and the rest of the path
        to profile `to`. Returns (kernel time, old ip, new ip)."""
        sd = SIDES[side]
        old_ip, new_ip = sd.ip(sd.primary), sd.ip(sd.standby)
        t = self.use_net(side, sd.standby)
        other = SIDES["sender" if side == "receiver" else "receiver"]
        # The other side keeps its address; its interface now carries the new path.
        self.shape(other.primary, to.up if other.name == "sender" else to.down)
        if card_update:
            card = docker.dexec(sd.container, ["cat", CARDS[side]], check=False)
            if card.strip():
                new = cli.card_with_addr(card, old_ip, new_ip)
                docker.dexec(
                    sd.container,
                    ["bash", "-c", f"cat > {CARDS[side]}.tmp && mv {CARDS[side]}.tmp {CARDS[side]}"],
                    user=SYNK_USER,
                    input=new.encode(),
                )
        return t, old_ip, new_ip

    # --- measurements ---

    def sampler_start(self, interval: float = 0.1) -> list[str]:
        """Starts the router byte counter; returns the column order (subnet prefixes)."""
        order = [SIDES["receiver"].primary, SIDES["receiver"].standby,
                 SIDES["sender"].primary, SIDES["sender"].standby, CORE_NET]
        devs = [self.ifaces[n] for n in order]
        docker.dexec(ROUTER, ["sampler", "start", f"{RUN_DIR}/sampler.log", str(interval), *devs])
        return order

    def sampler_stop(self) -> None:
        docker.dexec(ROUTER, ["sampler", "stop"], check=False)

    def down_tx_bytes(self) -> int:
        """Bytes the router has sent towards the receiver (both its interfaces)."""
        r = SIDES["receiver"]
        devs = [self.ifaces[r.primary], self.ifaces[r.standby]]
        out = docker.sh(
            ROUTER, " ".join(f"cat /sys/class/net/{d}/statistics/tx_bytes;" for d in devs)
        )
        return sum(int(x) for x in out.split())

    def now(self) -> float:
        return float(docker.sh(ROUTER, "echo $EPOCHREALTIME").strip())


_HOST: tuple[int, bool] | None = None


def docker_host() -> tuple[int, bool]:
    """(CPUs of the Docker VM/host, whether it is Docker Desktop)."""
    global _HOST
    if _HOST is None:
        cp = docker.run(["info", "--format", "{{.NCPU}}|{{.OperatingSystem}}"], check=False, timeout=30)
        parts = (cp.stdout or b"").decode().strip().split("|")
        try:
            _HOST = (int(parts[0]), "Docker Desktop" in parts[1])
        except (ValueError, IndexError):
            _HOST = (2, False)
    return _HOST


def wait_until(pred, timeout: float, interval: float = 0.2, what: str = "condition") -> None:
    deadline = time.monotonic() + timeout
    while not pred():
        if time.monotonic() > deadline:
            raise TopologyError(f"timed out after {timeout:.0f} s waiting for {what}")
        time.sleep(interval)


def env_flag(name: str) -> bool:
    return os.environ.get(name, "") not in ("", "0", "false")


def dump_json(path: Path, obj) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj, indent=2, sort_keys=False) + "\n")
