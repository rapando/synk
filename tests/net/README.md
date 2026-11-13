# Network test harness (`tests/net`)

Measures whether Synk transfers are fast and resumable on bad networks, with real
`synk-cli` processes in Linux containers joined by a shaping router. It implements the
network-testing skill: the 8 profiles, the payloads, fault cases 1–8, and the report
format (profile × payload, medians of ≥ 3 runs, commit, compare that flags every
regression).

Needs Docker (Docker Desktop on macOS, or Docker Engine on Linux) and Python ≥ 3.11.4
(standard library only). Nothing runs on the host network; nothing needs sudo. The
harness's own logic (parsing, metrics, compare) has unit tests that need no Docker:
`python3 -m unittest discover -s tests/net/harness -t tests/net`.

Why Python: the runner orchestrates `docker`, parses text, and writes tables; the
standard library covers all of it, it needs no build step, and it stays out of the Cargo
workspace (whose crates other tasks change all the time).

```sh
just net-build                 # image from committed HEAD (≈ 5 min cold, seconds warm)
just net-calibrate             # prove the shaper enforces every profile (≈ 9 min)
just net-smoke                 # lan + 4g × 8 MiB × direct + relayed (≈ 2 min; CI)
just net-run --scale 1/64 --max-secs 2       # every profile × payload × route, 3 runs
just net-faults                # fault cases 1–8 (≈ 25 min)
just net-compare A B           # A, B = results directories; exit 1 on any regression
just net-down                  # stop the topology;  just net-clean  removes everything
```

`python3 tests/net/synknet.py <command> --help` lists every option. Results go to
`tests/net/results/<time>-<kind>-<commit>/` (`results.json`, `results.md`, and every
run's logs); that directory is git-ignored. Recorded runs worth keeping (baselines for
task 19) live in `tests/net/baselines/`.

## How it works

### Topology (`docker/compose.yml`)

```
 sender 10.77.1.10 ──┐                          ┌── 10.77.2.10 receiver   ("Wi-Fi")
 (standby 10.77.5.10)┤   router: netem + tbf    ├── 10.77.4.10 receiver standby ("cellular")
                     │   on every egress        │
                     └──────────┬───────────────┘
                                └── 10.77.3.0/24: synk-server 10.77.3.10 (API :8080, relay :3340)
                                                  postgres 10.77.3.11 (tmpfs)
```

- One image (`docker/Dockerfile`) for every role: a builder stage compiles `synk-cli` and
  `synk-server` for Linux with the workspace's release profile (cache mounts
  `synk-net-cargo-registry`, `synk-net-target`), the runtime stage is Debian slim with
  iproute2/nftables/iperf3 and the scripts in `docker/bin`.
- By default the image is built from **committed HEAD** (`git archive`), so other people's
  uncommitted work never leaks into a measurement. `just net-build worktree` snapshots the
  working tree as a git *tree* object (through a temporary index: the real index, refs, and
  files are untouched) and builds exactly that; the tree id is in the image labels and in
  every result (`tree`), and `git archive <tree>` rebuilds it. `just net-build <rev>`
  builds any commit — build two revisions and compare them.
- Every packet between the peers crosses the router, direct or through the relay. The
  router shapes each **egress** interface: towards the receiver is **down** (the data
  direction of a send), towards the sender is **up** (requests and acknowledgements). The
  core interface (server) is not shaped, so a relayed path crosses exactly one shaper per
  direction, like the direct one. `--data-direction up` swaps the rates (the slow side
  sends; e.g. a phone uploading on 4g gets 5 Mbit/s).
- Capabilities: the router has `NET_ADMIN` (tc, nft). Sender, receiver, and server have
  `NET_ADMIN` only so `netctl` (run as root) can set their route via the router and do the
  `switch` address change. `synk-cli` and `synk-server` run as the unprivileged user
  `synk` (uid 10001) with no capabilities.
- GSO/TSO/GRO are off on every interface, so each wire packet crosses netem on its own
  (QUIC uses UDP GSO; a 10-segment super-packet would otherwise be lost or delayed as one).
- All containers share one CPU set (`--cpus`, default 4). On Docker Desktop the router
  keeps those CPUs awake (`docker/bin/timer-keeper`, a busy loop at `SCHED_IDLE`) while a
  profile with a delay runs; see *Known limits*.

### Shaping (`profiles.toml`, `harness/profiles.py`)

Per egress interface, two qdiscs:

1. root **netem**: propagation delay (half the RTT per direction), jitter, loss
   (`random`, or `gemodel` = Gilbert-Elliott for bursty loss). Its packet limit is large,
   like a propagation path. When there is jitter, a token `rate 10gbit` switches on
   netem's in-order scheduling, so jitter never reorders packets (calibration checks it).
2. child **tbf**: the bottleneck rate with a byte-sized buffer of `queue_ms` at that rate
   (4 ms token bucket).

A packet therefore sees delay + queueing + serialisation, and small packets (ACKs) never
overflow a buffer sized for full frames. Loss applies to each direction independently.

Scripted events (`[[profile.X.events]]`):

- `link-down` (flapping): both directions black-holed with `netem loss 100%` — nothing is
  signalled to the hosts, like a radio losing coverage — at `first_at_s`, then every
  `every_s`, for `duration_s`. All interfaces change in one command.
- `switch`: at `at_fraction` of the payload (or `at_s`) the switching side's standby
  interface gets its address back, its link comes up and the default route moves to it,
  then the old interface loses its address and goes down (make before break). The other
  side's interface is reshaped to the `to` profile; the switching side's standby
  interface was shaped as `to` from the start. This is a real change of the local IP
  address (10.77.2.10 → 10.77.4.10), not a reshaping. With `card_update = true` the
  runner rewrites that side's card with the new address, standing in for the presence
  update the server sends once task 22 lands (the card file is the CLI's presence today).

### Routes

| route | relay configured | UDP between peers | meaning |
|---|---|---|---|
| `direct` | no | open | plain direct QUIC (cards mode without `--relay`) |
| `relayed` | yes | dropped (nft on the router) | only the relay works: iroh's relay path over TCP/WebSocket to `synk-server` |
| `relay+direct` | yes | open | production-like: relay configured, direct path available (fault case 6 toggles the UDP block) |

The relay is the real `synk-server` (relay inside the server process, access limited to
registered transport keys). The harness registers both identities with
`synk-cli register` and converts the key directory into the cards-mode identity file
(`harness/cli.py`). The server runs with its production default per-client relay cap
(8 MiB/s, burst 16 MiB) unless `--relay-rx` says otherwise; results record it.

### Runs and measurements (`harness/runner.py`, `harness/metrics.py`)

A run: clean both sides (no process, logs, state, partial or received files), apply the
profile, start the router's byte counter, start `recv` (wait until its card is written),
start `send`, execute the scripted steps, wait for both processes, verify, collect logs.

- Every output line is time-stamped by `docker/bin/synk-run` on the kernel clock that all
  containers share (bash `$EPOCHREALTIME`), and `synk-cli send --serve-log` is pointed at a
  FIFO that the wrapper time-stamps too. So each served leaf has a time; no CLI change was
  needed. GNU `time` records peak RSS and CPU per process.
- The router samples `tx_bytes` of every egress interface every 100 ms
  (`docker/bin/sampler`): what was actually put on the wire after shaping.
- Verification: SHA-256 of every received file against the payload's `SHA256SUMS`, the
  exact set of names, no `.synkpart` left. A run is **ok** only if the files are
  byte-identical, the receiver reached `Saved` and the sender `Delivered`, no side
  reported `Failed`/`Cancelled`, both final processes exited 0, every scripted step ran,
  and the bytes re-sent stay within the bound below.
- Timeouts: a run gets `max(--min-timeout, 5 × payload / configured rate + 60 s + event
  time)`; nothing moving (serve log and receiver output both static) for `--stall-secs`
  (150 s) is a stall. Either kills both sides and records a FAIL with the logs; the
  harness never hangs.

| metric | definition |
|---|---|
| `total_s` | sender start → receiver `Saved` (hashing, connecting, transfer, final check, save) |
| `ttfb_s` | sender start → first leaf handed to the network (serve log) |
| `goodput_mbit` | payload bits / (first leaf → `Saved`) |
| `goodput_pct` | goodput / configured rate of the data direction (n/a for lan) |
| `resent_bytes` | serve-log bytes of leaves the sender had already served |
| `resent_bound_bytes` | interruptions × in-flight leaves × 256 KiB (+ 1 leaf per corrupted leaf). In flight: 32 leaves (PROTOCOL §5: 4 lanes × depth 2 × 4 leaves at c0233c7; `max_in_flight_leaves`, default 32, after task 5 — a `--tuning max_in_flight_leaves=N` argument is honoured). Interruptions: the larger of the scripted faults and the receiver's pause episodes (a fault that persists, like a full disk, makes each retry pause again with a new window in flight) |
| `resume_s` | per interruption end (link back, process restarted, address switched, UDP unblocked, disk freed): time until the router has carried another 128 KiB towards the receiver (or 0.5 s of the shaped rate, if that is less: 3g, edge) |
| `rss_*_mib`, `cpu_*_s` | peak RSS (max over restarts) and user+system CPU (sum) per side |
| `wire_ratio` | bytes the router sent towards the receiver / payload bytes: protocol overhead, retransmissions, and compression |
| `compression_ratio` | the engine's own wire / raw leaf bytes (`leaves R bytes, W on the wire`, printed by CLIs with task 5); empty for older CLIs |

### Payloads (`harness/payloads.py`, `docker/bin/gen-payload`)

| name | nominal | generated as |
|---|---|---|
| `incompressible` | 1 GiB | `/dev/urandom` |
| `compressible` | 1 GiB | log-like text (~110-byte lines, small vocabularies) |
| `small-files` | 5,000 files | 1–200 KB each (uniform), random content, one send |
| `large` | 5 GiB | `/dev/urandom` (resume and memory) |
| `edge-sizes` | 5 files | 0 B, 1 B, 256 KiB − 1, 256 KiB, 256 KiB + 1, one send |

`--scale 1/16` multiplies sizes (and the file count); `--max-secs N` caps each payload at
N seconds of the profile's configured rate (at least 2 leaves), so slow profiles stay
short. A payload that a cap makes identical to one already run on that profile (`large`
capped to the `incompressible` size) is not repeated. Payloads are generated once inside
the sender's volume and reused.

### Fault cases (`harness/faults.py`, `just net-faults`)

Default profile `4g` (`--profile`), payload sized to `--secs 4` of its configured rate
(10 MB; case 6 six times that, case 8 24 MiB on the small disk). Each case passes only
with byte-identical files, no Failed state, every scripted step seen, and re-sent bytes
within the bound.

| # | scripted as |
|---|---|
| 1 | 10 outages at random offsets (seeded), each `--drop-secs 35` (longer than iroh's 30 s idle timeout, so the QUIC connection really dies and the engine reconnects and resumes) |
| 2 | `SIGKILL` the sender at a random 20–80%, restart the same command 1 s later |
| 3 | the same for the receiver |
| 4 | `SYNK_TEST_CRASH_STATE_WRITE=<step>:<n>`: the receiver aborts inside its 4th `state.cbor` write, the sender inside its 3rd, at each of the 4 steps of the atomic write (8 runs); restarted when it crashed |
| 5 | kill the receiver at 50%, overwrite 4 KiB inside a leaf it had verified (half its last durable progress), restart; the corrupted leaf must be sent again |
| 6 | `relay+direct`: wait for `route Direct`, block UDP between the peers at 15%, wait for `route Relayed`, unblock 10 s later, wait for `route Direct` again |
| 7 | PENDING: needs the engine's held route (task 10) |
| 8 | receiver saves to a 160 MiB tmpfs; at 30% a ballast file leaves 4 MiB free; wait for `Paused(Error(StorageFull))`; free the space 5 s later; the receiver must have shown that state |

### The CLI adapter (`harness/cli.py`)

The only module that knows `synk-cli`'s command line and output lines. It drives the
CLI's card mode (`id`, `recv --from`, `send --to`, `--state-dir`, `--serve-log`,
`--relay`) and `register` for relay access, and detects which CLI generation an image has
from `synk-cli --help`:

- c0233c7: `--identity FILE` (JSON); `register --keys DIR` keeps a separate key directory,
  which the adapter converts to the identity file;
- task 22 and later: `--identity DIR` is a key store; `register --server URL --state-dir
  D NAME` registers `D/keys`, which card mode uses as is (it carries the server's
  certificate, so the relay admits it). Task 5's `--tuning K=V` and the compression line
  are picked up.

Card mode stays the driver because the card file is a presence stand-in the harness can
rewrite (the `switch` profile) and it keeps the server's presence and contact flows out
of transfer measurements; the server is used for registration and the relay.
`--cli-env K=V`, `--send-arg`, `--recv-arg` pass knobs through (e.g. `--send-arg=--tuning
--send-arg=adaptive=off`); they are recorded under `tuning` in the results. When the CLI
changes again, update `harness/cli.py` only.

## Reading results

`results.md` has one table per route; rows are profile × payload, values are medians over
the successful runs of the cell, `ok` is successful/total. Failures are listed under the
table with their reasons; `results.json` has every run (`runs`), the medians (`cells`), the
commit, the image, the host, the topology environment, the tuning, and a digest of every
profile definition.

`just net-compare A B` matches cells by profile, payload, route, and data direction, and
only compares cells with the same payload size and profile digest. A metric is a
**regression** when it is worse by more than 10% (`--tolerance`) and more than its noise
floor (e.g. 0.25 s TTFB, one leaf re-sent); fewer successful runs is always a regression.
Every regression is listed — the mean goodput change is printed too, so "faster on
average" can never hide one. Exit code 1 when there is any.

## Adding a profile

Add a `[profile.<name>]` table to `profiles.toml` (fields documented at the top of the
file; `base = "<other>"` inherits), run `just net-calibrate --profiles <name>` and keep
the calibration table with the change. `just net-run --profiles <name>` runs it. Changing
an existing profile changes its digest, and old results stop comparing with new ones on
purpose.

## Calibration

CALIBRATION_PLACEHOLDER

## Baseline at c0233c7

BASELINE_PLACEHOLDER

## macOS without containers (`dnctl` + `pfctl`) — documented, not automated

For a quick manual check of two `synk-cli` processes on one Mac. Needs sudo, changes the
system firewall, and is not used by the harness or CI. Ask before running it on a shared
machine. Example: 4g down, receiver listening on UDP port 7001 on loopback.

```sh
# 1. Pipes (rates in bit/s units, delay in ms per direction, plr = loss probability).
sudo dnctl pipe 1 config bw 20Mbit/s delay 30 plr 0.01 queue 100   # towards the receiver
sudo dnctl pipe 2 config bw 5Mbit/s  delay 30 plr 0.01 queue 100   # towards the sender

# 2. pf rules in an anchor. The main ruleset must reference it; insert the two anchor
#    lines next to Apple's own (order matters: dummynet-anchor before anchor).
sed -e '/^dummynet-anchor "com.apple/a\
dummynet-anchor "synknet"' -e '/^anchor "com.apple/a\
anchor "synknet"' /etc/pf.conf > /tmp/pf.synknet.conf
sudo pfctl -f /tmp/pf.synknet.conf
printf '%s\n' \
  'dummynet in quick on lo0 proto udp from any to any port 7001 pipe 1' \
  'dummynet in quick on lo0 proto udp from any port 7001 to any pipe 2' \
  | sudo pfctl -a synknet -f -
sudo pfctl -E          # prints a token; keep it

# 3. Run recv/send as in docs/PROTOCOL.md §10 (fix the receiver's port with your own
#    process or read it from its card), measure, then undo everything:
sudo pfctl -a synknet -F all
sudo pfctl -f /etc/pf.conf
sudo dnctl -q flush
sudo pfctl -X <token>
```

Flapping: `sudo dnctl pipe 1 config plr 1` (and pipe 2) for the outage, then the original
config. Network Link Conditioner (Xcode additional tools) does the same from a GUI for
the whole machine. Limits: loopback skips the NIC, so CPU and timer behaviour differ
from two devices; `dummynet` delays and rates are less precise than netem and there is
no bursty-loss model; an address change cannot be simulated this way.

## Known limits of container shaping

- **Not a radio.** Real Wi-Fi and cellular links vary their rate continuously, add
  link-layer retransmission (loss mostly appears as delay spikes), schedule in bursts
  (LTE TTIs, Wi-Fi aggregation), and have deep, variable buffers. netem gives a fixed
  rate, i.i.d. or two-state loss, and uniform jitter. Treat absolute numbers as
  comparable *between builds*, not as a prediction for a phone.
- **Loss model.** `random` loss is independent per packet and per direction. Cellular
  loss is usually much lower at the IP layer than these profiles say; the profiles are
  deliberately harsh. `gemodel` adds bursts but no correlation with load.
- **Single path.** Both peers are on one routed path; NAT traversal, hole punching
  against real NATs, CGNAT, captive portals, and IPv6 are not exercised (direct =
  routable addresses). Relayed is forced by dropping UDP, not by NAT behaviour.
- **QUIC address discovery (QAD) is off**: the test relay runs plain HTTP without a
  certificate (`SYNK_RELAY_CERT=none`) and `synk-cli` cannot skip certificate checks. An
  endpoint with a relay configured waits about 3 s for its first net report before it is
  online, which shows up in relayed TTFB.
- **Docker Desktop timers.** On macOS the Linux VM's idle vCPUs are woken late by the
  host: without the timer keeper every netem delay overshoots by 0–10 ms per hop
  (measured 67 ± 4 ms RTT for a 60 ms setting; with the keeper 60.02 ± 0.03 ms). The
  keeper spins `SCHED_IDLE` loops on the topology's CPUs while a delayed profile runs,
  which burns host CPU and halves the unshaped (lan) TCP rate in the VM, so it is off
  for lan. Linux hosts and CI do not need it (`--timer-keeper off|on|auto`).
- **Shared CPU.** Sender, receiver, router, and server share one VM and CPU set; CPU and
  RSS are per process and comparable, but a lan transfer is bounded by this machine, not
  by a network.
- **Address switch** keeps the same UDP socket (bound to 0.0.0.0) and moves only the
  address, as on a phone; the sender's card is not changed. Without `card_update` the
  other side learns the new address only if the switching side dials it.
- **Clock.** All time stamps come from the VM's kernel clock; the host's clock is never
  mixed in.

## CI

`.github/workflows/net-smoke.yml` runs `just net-smoke` on `ubuntu-latest` (loads
`sch_netem`, installing `linux-modules-extra` if needed), uploads `tests/net/results/`,
and fails if any smoke run fails. The image build dominates the job time.

## Disk and clean-up

The image is ~220 MB; the build cache (cargo registry + target) about 1.5 GB; payloads
for `--scale 1/64` a few hundred MB in a Docker volume. `just net-down` removes the
containers, networks, and volumes (payloads included); `just net-clean` also removes the
`synk-net:*` images and the harness's build cache. Nothing is left on the host except
`tests/net/results/`.
