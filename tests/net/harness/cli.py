"""Adapter: the only place that knows synk-cli's command line and output format.

Two generations of the CLI's card mode are supported; `detect()` picks one from
`synk-cli --help` once per image:

- ``V1`` (c0233c7): `--identity FILE` is a JSON identity file; `register --server URL
  --keys DIR NAME` keeps a separate key directory, converted here to an identity file so
  the relay admits the card-mode process.
- ``V2`` (task 22 key store): `--identity DIR` is a key-store directory; `register
  --server URL --state-dir DIR NAME` registers `DIR/keys`, which card mode uses directly
  (it carries the server's certificate, so the relay admits it). Adds `--tuning K=V` and
  a `leaves RAW bytes, WIRE on the wire` line (compression).

Both: `id --identity X --card FILE`, `recv --from CARD --out DIR --card-out FILE
--state-dir DIR [--relay URL]`, `send --to CARD --card-out FILE --state-dir DIR
--serve-log FILE [--relay URL] FILES...`. The harness stays on card mode: cards are a
presence stand-in it can rewrite (the `switch` profile), and server mode adds the
server's presence and contact flows as variables. When the CLI changes, update this
module only.

Output lines the harness relies on (transfer_cmds.rs `Printer`):
    listening: {...}                      recv: endpoint up
    saving to DIR                         recv: its card is written (ready for a sender)
    [xxxxxxxx] continuing the unfinished send
    [xxxxxxxx] state Receiving|Sending|Paused(...)|Saved|Delivered|Failed(..)|Cancelled{..}
    [xxxxxxxx] progress DONE/TOTAL bytes (P%)
    [xxxxxxxx] route Direct|Relayed
    [xxxxxxxx] leaves RAW bytes, WIRE on the wire          (V2)
    Error: ...                            fatal error, exit code 1
Serve log (`--serve-log`): one line per leaf handed to the network,
    "<transfer hex> <file index> <leaf index> <bytes>"
"""

from __future__ import annotations

import base64
import json
import re
from dataclasses import dataclass

BIN = "synk-cli"
V1 = "identity-file"
V2 = "key-store"
# Fault case 4: abort inside the n-th state.cbor write at a step (transfer_cmds.rs).
CRASH_ENV = "SYNK_TEST_CRASH_STATE_WRITE"
CRASH_STEPS = ("temp-written", "temp-synced", "renamed", "dir-synced")
READY_MARK = "saving to"
CONTINUING_MARK = "continuing the unfinished send"
OK_RECV = "Saved"
OK_SEND = "Delivered"
# PROTOCOL §5: bytes re-sent after one interruption never exceed the leaves in flight:
# V1 4 lanes × depth 2 × 4 leaves (fixed); V2 `Tuning::max_in_flight_leaves` (default 32,
# `--tuning max_in_flight_leaves=N` changes it).
IN_FLIGHT_LEAVES = 32
LEAF = 256 * 1024
ENGINE_DEFAULTS = {
    V1: {"lanes": 4, "leaves_per_request": 4, "pipeline_depth": 2, "checkpoint_ms": 1000,
         "note": "fixed: no tuning flags in this CLI"},
    V2: {"adaptive": True, "max_in_flight_leaves": 32, "compression": True, "zstd_level": 1,
         "checkpoint_ms": 1000, "note": "Tuning::default() of the build; --tuning overrides in cli args"},
}


def detect(help_text: str) -> str:
    return V2 if ("key store" in help_text or "--tuning" in help_text) else V1


# Server mode of a release-built CLI accepts plain http:// only for loopback (security
# review L4); the harness server is on the lab network (SERVER_URL, http://10.77.3.10),
# so server commands carry this opt-in when the CLI has it (older CLIs had no rule).
ALLOW_PLAIN_HTTP = "--allow-plain-http"


def server_flags(help_text: str) -> list[str]:
    """Extra arguments for every server-mode command of the CLI with this --help."""
    return [ALLOW_PLAIN_HTTP] if ALLOW_PLAIN_HTTP in help_text else []


def in_flight_leaves(extra_args: list[str]) -> int:
    """The re-send bound in leaves, honouring `--tuning max_in_flight_leaves=N`."""
    n = IN_FLIGHT_LEAVES
    for a in extra_args:
        for kv in a.split(","):
            k, _, v = kv.partition("=")
            if k.strip() == "max_in_flight_leaves" and v.strip().isdigit():
                n = int(v)
    return n


def id_args(identity: str, card: str) -> list[str]:
    """Creates (or loads) a software identity and writes its keys-only card."""
    return [BIN, "id", "--identity", identity, "--card", card]


def identity_plan(
    flavor: str,
    home: str,
    server: str | None,
    username: str,
    server_extra: list[str] | tuple[str, ...] = (),
) -> tuple[str, list[list[str]], str | None]:
    """How to give one side an identity the relay admits.

    `server_extra`: `server_flags(help)` of the CLI, added to server commands.
    Returns (identity path for --identity, commands to run as the synk user, and for V1
    with a server the key directory to convert with `identity_from_keys`)."""
    extra = list(server_extra)
    if flavor == V2:
        if server:
            state = f"{home}/srv"
            return f"{state}/keys", [[BIN, "register", "--server", server, *extra, "--state-dir", state, username]], None
        return f"{home}/keys", [], None
    if server:
        keys = f"{home}/keys"
        return f"{home}/id.key", [[BIN, "register", "--server", server, *extra, "--keys", keys, username]], keys
    return f"{home}/id.key", [], None


def identity_from_keys(device_p8: bytes, transport_p8: bytes, hold: bytes) -> str:
    """V1: the cards-mode identity file for keys registered with `register --keys`
    (device.p8, transport.p8 = ring's Ed25519 PKCS#8 v2 with the 32-byte seed at offset
    16, hold.key = 32 bytes)."""
    if len(transport_p8) < 48 or len(hold) != 32:
        raise ValueError("unexpected key directory layout")

    def b64(b: bytes) -> str:
        return base64.urlsafe_b64encode(b).decode().rstrip("=")

    return json.dumps(
        {"device_pkcs8": b64(device_p8), "transport": b64(transport_p8[16:48]), "hold": b64(hold)}
    )


def recv_args(
    *,
    identity: str,
    peer_card: str,
    out: str,
    card_out: str,
    state_dir: str,
    relay: str | None = None,
    extra: list[str] | tuple[str, ...] = (),
) -> list[str]:
    args = [
        BIN, "recv", "--identity", identity, "--from", peer_card, "--out", out,
        "--card-out", card_out, "--state-dir", state_dir,
    ]
    if relay:
        args += ["--relay", relay]
    return args + list(extra)


def send_args(
    *,
    identity: str,
    peer_card: str,
    card_out: str,
    state_dir: str,
    files: list[str],
    serve_log: str,
    relay: str | None = None,
    extra: list[str] | tuple[str, ...] = (),
) -> list[str]:
    args = [
        BIN, "send", "--identity", identity, "--to", peer_card, "--card-out", card_out,
        "--state-dir", state_dir, "--serve-log", serve_log,
    ]
    if relay:
        args += ["--relay", relay]
    return args + list(extra) + list(files)


def card_with_addr(card_json: str, old_ip: str, new_ip: str) -> str:
    """A card whose direct addresses on `old_ip` now use `new_ip` (same ports)."""
    card = json.loads(card_json)
    addrs = card.get("addr", {}).get("direct_addrs", [])
    card["addr"]["direct_addrs"] = [a.replace(f"{old_ip}:", f"{new_ip}:") for a in addrs]
    return json.dumps(card, indent=2)


def card_direct_addrs(card_json: str) -> list[str]:
    return list(json.loads(card_json).get("addr", {}).get("direct_addrs", []))


# --- output parsing ---

_STATE = re.compile(r"\[([0-9a-f]{8})\] state (\w+)(.*)$")
_PROGRESS = re.compile(r"\[([0-9a-f]{8})\] progress (\d+)/(\d+) bytes")
_ROUTE = re.compile(r"\[([0-9a-f]{8})\] route (\w+)")
_COMPRESSION = re.compile(r"\[([0-9a-f]{8})\] leaves (\d+) bytes, (\d+) on the wire")


@dataclass
class Line:
    t: float  # unix time (container kernel clock)
    text: str


@dataclass
class Event:
    t: float
    kind: str  # state | progress | route | error | start | exit
    value: str = ""
    detail: str = ""
    done: int = 0
    total: int = 0


def parse_out(lines: list[Line]) -> list[Event]:
    """Events from a time-stamped synk-run .out file."""
    evs: list[Event] = []
    for ln in lines:
        s = ln.text
        if s.startswith("start "):
            evs.append(Event(ln.t, "start", s[6:]))
        elif s.startswith("exit "):
            evs.append(Event(ln.t, "exit", s[5:].strip()))
        elif s.startswith("Error:"):
            evs.append(Event(ln.t, "error", s))
        elif m := _STATE.search(s):
            evs.append(Event(ln.t, "state", m.group(2), m.group(3).strip()))
        elif m := _PROGRESS.search(s):
            evs.append(Event(ln.t, "progress", done=int(m.group(2)), total=int(m.group(3))))
        elif m := _ROUTE.search(s):
            evs.append(Event(ln.t, "route", m.group(2)))
        elif m := _COMPRESSION.search(s):
            evs.append(Event(ln.t, "compression", done=int(m.group(2)), total=int(m.group(3))))
    return evs


def state_text(ev: Event) -> str:
    return ev.value + ev.detail


def parse_serve(line: str) -> tuple[int, int, int] | None:
    """(file index, leaf index, bytes) of one serve-log line (after the time stamp)."""
    parts = line.split()
    if len(parts) < 4:
        return None
    try:
        return int(parts[1]), int(parts[2]), int(parts[3])
    except ValueError:
        return None


def is_failure_state(ev: Event) -> bool:
    return ev.kind == "state" and ev.value in ("Failed", "Cancelled")
