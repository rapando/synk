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
just net-calibrate             # prove the shaper enforces every profile (≈ 9.5 min)
just net-smoke                 # lan + 4g × 8 MiB × direct + relayed (≈ 1.5 min; CI)
just net-run --scale 1/64 --max-secs 1       # every profile × payload × route, 3 runs (≈ 85 min)
just net-faults                # fault cases 1–8 (≈ 20 min)
just net-compare A B           # A, B = results dirs or JSON files; exit 1 on any regression
just net-down                  # stop the topology;  just net-clean  removes everything
```

Long runs keep a Mac awake (`caffeinate`) and warn when it is on battery; a run during
which the host clock and the VM clock drift apart (the host slept) is marked invalid.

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
- `switch`: at `at_fraction` of the payload (as the receiver's durable progress reports
  it, about once a second; or `at_s`) the switching side's standby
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
  harness never hangs. The timeout is generous for the engine's speed on most profiles
  but not for the relayed route under bursty loss (see the baseline); raise
  `--min-timeout` / `--timeout-factor` to let such runs finish instead.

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
N seconds of the profile's configured rate (at least one leaf + 64 KiB, so a manifest
is exchanged), so slow profiles stay short. A payload that a cap makes identical to one already run on that profile (`large`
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
| 6 | `relay+direct`: wait for `route Direct`, block UDP between the peers at 15%, wait for a new `route Relayed`, unblock 10 s later, wait for a new `route Direct`; the receiver's route events must go Direct → Relayed → Direct |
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

```sh
just net-calibrate                    # all profiles, ≈ 9.5 min; or --profiles 4g edge
```

For each profile: ping (RTT on an idle path: propagation + serialisation of the ping
frame), iperf3 UDP offered at 1.3 × the rate in each direction (rate on the wire: payload
rate × 1242/1200 for the 42 header bytes per 1200-byte datagram), iperf3 UDP at 0.5 × the
rate (loss per direction, jitter, out-of-order datagrams; 200-byte datagrams on slow
links for enough packets), one TCP flow for reference (the kernel's congestion control,
`cubic`), and per event type a functional check: ping during a scripted outage, address
and RTT after a switch. Tolerances: rate ±5%, RTT ±5% or 2 ms, loss within 4 binomial σ
(×3 for bursty loss), reordering ≤ 0.2% of datagrams.

Measured on the development Mac (Docker Desktop 29.8, LinuxKit 7.0.14, arm64, cpuset
0-3, timer keeper on for delayed profiles), final shaping code. lan, 3g, edge, and
switch rows from the full run `20261113-210831` (for lan, 3g, and edge the shaping
commands are identical to the final ones; switch's rates there were measured with an
earlier 1 ms token bucket, its base shaping is the good-wifi row); good-wifi, 4g,
lossy-wifi, and flapping from the re-run `20261114-003338` after the last shaper change.

| profile | RTT ms cfg → meas | down Mbit/s cfg → meas | up Mbit/s cfg → meas | down loss % cfg → meas | up loss % cfg → meas | jitter ms d/u | reorder d/u | TCP ref Mbit/s | result |
|---|---|---|---|---|---|---|---|---|---|
| lan | <1 → 0.20 | ∞ → 5078 (TCP) | ∞ → 5388 (TCP) | 0 → 0 | 0 → 0 | 0.00/0.01 | 0/0 | – | PASS |
| good-wifi | 20.02 → 20.56 | 100 → 98.90 | 100 → 99.44 | 0.1 → 0.14 | 0.1 → 0.12 | 0.22/0.30 | 0/5 of 26k | 23.8 | PASS |
| 4g | 60.20 → 59.74 | 20 → 19.12 | 5 → 4.99 | 1.0 → 1.08 | 1.0 → 0.76 | 1.05/2.96 | 0/0 | 4.27 | PASS |
| 3g | 201.05 → 203.49 | 1.5 → 1.46 | 1.5 → 1.50 | 2.0 → 2.13 | 2.0 → 1.80 | 2.3/2.3 | 0/0 | 0.52 | PASS |
| edge | 507.84 → 501.23 | 0.2 → 0.196 | 0.2 → 0.201 | 5.0 → 4.80 | 5.0 → 4.14 | 14.0/11.4 | 0/0 | 0.17 | PASS |
| lossy-wifi | 30.03 → 30.33 | 50 → 49.57 | 50 → 49.81 | 8.0 → 7.02 | 8.0 → 8.70 | 0.53/0.46 | 0/1 of 13k | n/a ¹ | PASS; lost pings come in runs of 2.73 vs 1.20 for independent loss |
| flapping | 60.20 → 60.47 | 20 → 19.65 | 5 → 4.95 | 1.0 → 1.09 | 1.0 → 1.20 | 1.15/2.41 | 0/1 | 2.81 | PASS; replies stopped for 5.04 s of a 5 s outage, link back after |
| switch | 20.02 → 20.79 | 100 → 95.40 | 100 → 95.36 | 0.1 → 0.13 | 0.1 → 0.10 | 0.29/0.28 | 0/0 | 28.4 | PASS; receiver 10.77.2.10 → 10.77.4.10 (old address gone), RTT after 61.7 ms (4g: 60.2) |

¹ iperf3's own TCP control connection did not survive 8% bursty loss in three tries.

The expected RTT includes serialisation of the 98-byte ping frame at the shaped rate
(+7.8 ms on edge). The TCP column is context, not a target: one standard TCP flow under
these i.i.d. losses gets 5–25% of the rate (the Mathis limit), and so does a QUIC flow
with a loss-based congestion controller.

Before the timer keeper existed, the same 60 ms profile measured 67 ± 4 ms on this Mac
(see *Known limits*); before the bottleneck moved into a byte-sized tbf, 3g lost 3.8%
instead of 2% on its up direction (netem's packet-count limit overflowed with small
datagrams). The calibration is what caught both.

## Baseline at c0233c7

Baseline numbers for task 19, not claims of quality. Committed HEAD c0233c7 (tree
`807c5b3f`), image `synk-net:c0233c75432f`, on the development Mac (Docker Desktop 29.8,
8 vCPU / 3.8 GiB VM, cpuset 0-3). Full files: `tests/net/baselines/2026-11-14-c0233c7/`
(`matrix.*`, `faults.*`, `smoke.*`, `calibration.*`; JSON + markdown).

```sh
just net-run --scale 1/64 --max-secs 1          # 3 runs per cell, direct + relayed
just net-faults --timer-keeper off             # see note on the faults run below
```

Payloads at this scale: lan 16 MiB (large 80 MiB, small-files 78 files); other profiles
capped at 1 s of their configured rate (good-wifi 11.9 MiB, 4g 2.4 MiB / 24 files, 3g and
edge 320 KiB / 3 files, lossy-wifi 5.9 MiB / 60 files); edge-sizes always the 5 files.
`large` equals `incompressible` after the cap everywhere except lan, so it ran on lan
only. 183 of the planned 228 runs ran (the laptop was on battery; the matrix was stopped
before switch / compressible / relayed, switch / small-files, switch / edge-sizes), one
run is invalid (the host slept during it). Medians of 3 runs:

| profile | payload | size | direct: ok · Mbit/s (% of rate) · TTFB / total s | relayed: ok · Mbit/s (% of rate) · TTFB / total s | RSS send/recv MiB | resume s (direct / relayed) |
|---|---|---|---|---|---|---|
| lan | incompressible | 16 MiB | 3/3 · 455 · 0.20 / 0.5 | 3/3 · 281 · 3.26 / 3.8 | 22/19 | – / – |
| lan | compressible | 16 MiB | 3/3 · 670 · 0.13 / 0.4 | 3/3 · 368 · 3.18 / 3.6 | 23/18 | – / – |
| lan | small-files | 78 files | 3/3 · 166 · 0.18 / 0.6 | 3/3 · 232 · 3.17 / 3.5 | 19/20 | – / – |
| lan | large | 80 MiB | 3/3 · 566 · 0.39 / 1.6 | 3/3 · 79.05 · 3.29 / 11.8 | 28/21 | – / – |
| lan | edge-sizes | 5 files | 3/3 · 98.08 · 0.10 / 0.2 | 3/3 · 108 · 3.17 / 3.2 | 16/18 | – / – |
| good-wifi | incompressible | 11.9 MiB | 3/3 · 34.50 (34%) · 1.06 / 3.5 | 3/3 · 33.93 (34%) · 3.63 / 6.6 | 24/18 | – / – |
| good-wifi | compressible | 11.9 MiB | 3/3 · 37.13 (37%) · 0.49 / 3.2 | 3/3 · 44.51 (44%) · 3.62 / 5.9 | 25/18 | – / – |
| good-wifi | small-files | 78 files | 3/3 · 33.15 (33%) · 0.82 / 3.0 | 3/3 · 31.16 (31%) · 3.72 / 6.0 | 22/18 | – / – |
| good-wifi | edge-sizes | 5 files | 3/3 · 23.02 (23%) · 0.31 / 0.6 | 3/3 · 21.99 (22%) · 3.58 / 3.9 | 16/16 | – / – |
| 4g | incompressible | 2.4 MiB | 3/3 · 2.53 (13%) · 0.59 / 10.2 | 3/3 · 3.88 (19%) · 3.73 / 8.8 | 18/16 | – / – |
| 4g | compressible | 2.4 MiB | 3/3 · 2.25 (11%) · 0.71 / 9.6 | 3/3 · 4.51 (22%) · 3.72 / 8.4 | 18/16 | – / – |
| 4g | small-files | 24 files | 3/3 · 2.74 (14%) · 0.66 / 8.8 | 3/3 · 3.51 (18%) · 3.79 / 9.7 | 19/17 | – / – |
| 4g | edge-sizes | 5 files | 3/3 · 8.09 (40%) · 0.61 / 1.6 | 3/3 · 4.51 (23%) · 3.74 / 5.3 | 17/16 | – / – |
| 3g | incompressible | 320 KiB | 3/3 · 0.71 (48%) · 1.49 / 5.2 | 3/3 · 0.56 (38%) · 4.87 / 10.0 | 16/16 | – / – |
| 3g | compressible | 320 KiB | 3/3 · 0.84 (56%) · 1.19 / 4.5 | 3/3 · 0.84 (56%) · 4.64 / 7.8 | 16/15 | – / – |
| 3g | small-files | 3 files | 3/3 · 0.44 (29%) · 1.10 / 9.2 | 3/3 · 0.87 (58%) · 4.52 / 8.4 | 16/16 | – / – |
| 3g | edge-sizes | 5 files | 3/3 · 0.90 (60%) · 1.24 / 8.1 | 3/3 · 0.66 (44%) · 4.84 / 14.5 | 17/16 | – / – |
| edge | incompressible | 320 KiB | 3/3 · 0.18 (88%) · 2.47 / 17.3 | 3/3 · 0.17 (83%) · 7.87 / 23.6 | 16/16 | – / – |
| edge | compressible | 320 KiB | 3/3 · 0.15 (75%) · 2.49 / 19.9 | 3/3 · 0.16 (82%) · 7.78 / 23.8 | 16/16 | – / – |
| edge | small-files | 3 files | 3/3 · 0.14 (69%) · 1.77 / 25.7 | 3/3 · 0.16 (82%) · 7.07 / 27.4 | 16/15 | – / – |
| edge | edge-sizes | 5 files | 3/3 · 0.16 (79%) · 4.83 / 44.0 | 3/3 · 0.16 (79%) · 7.82 / 47.8 | 18/16 | – / – |
| lossy-wifi | incompressible | 5.9 MiB | 3/3 · 2.56 (5%) · 0.24 / 19.7 | 0/3 · – | 21/17 | – / – |
| lossy-wifi | compressible | 5.9 MiB | 3/3 · 2.61 (5%) · 0.30 / 21.1 | 2/3 · 1.46 (3%) · 5.05 / 40.9 | 23/18 | – / – |
| lossy-wifi | small-files | 60 files | 3/3 · 3.63 (7%) · 0.34 / 14.4 | 1/3 · 0.96 (2%) · 3.45 / 55.4 | 22/17 | – / – |
| lossy-wifi | edge-sizes | 5 files | 3/3 · 4.98 (10%) · 0.24 / 1.5 | 3/3 · 1.06 (2%) · 3.32 / 9.2 | 16/18 | – / – |
| flapping | incompressible | 2.4 MiB | 3/3 · 4.35 (22%) · 0.38 / 5.0 | 3/3 · 1.20 (6%) · 3.52 / 20.2 | 18/16 | 1.4 / 8.0 |
| flapping | compressible | 2.4 MiB | 3/3 · 1.51 (8%) · 0.40 / 13.6 | 3/3 · 1.37 (7%) · 3.54 / 18.1 | 17/16 | 1.2 / 6.5 |
| flapping | small-files | 24 files | 3/3 · 1.46 (7%) · 0.51 / 15.0 | 3/3 · 1.50 (8%) · 3.76 / 17.9 | 19/16 | 1.3 / 3.0 |
| flapping | edge-sizes | 5 files | 3/3 · 7.48 (37%) · 0.46 / 1.5 | 3/3 · 5.31 (27%) · 3.55 / 4.7 | 17/16 | – / – |
| switch | incompressible | 11.9 MiB | 3/3 · 3.35 (3%) · 0.23 / 30.0 | 3/3 · 5.62 (6%) · 3.45 / 21.2 | 24/18 | 1.1 / 0.8 |
| switch | compressible | 11.9 MiB | 1/3 · 3.03 (3%) · 0.32 / 33.2 | not run | 25/19 | 2.1 / – |

Fault cases (profile 4g, 10 MB payload; timer keeper off to save battery, so the 4g
RTT was about 67 ms instead of 60):

| # | case | result | re-sent / bound | resume after the fault, s |
|---|---|---|---|---|
| 1 | connection dropped 10 times at random offsets | PASS | 31.0 MiB / 80 MiB | 1.41, 1.95, 36.44, 1.3, 37.02, 1.63, 0.52, 1.74, 2.09, 1.97 |
| 2 | sender killed (SIGKILL) mid-transfer, restarted | PASS | 4.0 MiB / 8 MiB | 0.68 |
| 3 | receiver killed (SIGKILL) mid-transfer, restarted | PASS | 3.2 MiB / 8 MiB | 0.57 |
| 4 | process killed inside a resume-state write (each step, both sides) | PASS | 41.0 MiB / 64 MiB | 0.86, 0.68, 0.7, 1.75, 0.88, 0.62, 0.73, 0.64 |
| 5 | one leaf corrupted in the partial file before resuming | PASS | 4.2 MiB / 8 MiB | 0.77 |
| 6 | route change direct → relayed → direct | PASS | 0.0 MiB / 16 MiB | 0.36 |
| 7 | receiver offline mid-transfer, remainder through the hold store | PENDING | – | – |
| 8 | disk full on the receiver, resumes after space is freed | PASS | 12.0 MiB / 16 MiB | 0.18 |

### What the baseline shows (engine at c0233c7; for task 19 and the engine owners)

1. **An address change stalls direct transfers for a minute or more** (`switch`). After
   the receiver moved from 10.77.2.10 to 10.77.4.10 it noticed the dead connection after
   36–37 s (QUIC idle timeout), but its reconnects did not take until the sender's stale
   connection ended: 61 s later in one run; still stuck when the 125 s timeout hit in
   another (`switch / compressible / direct`: 1 of 3 ok). Likely cause: the reconnect
   comes from the same process `instance`, so PROTOCOL §4.1 case (b) (`session.rs
   register` at c0233c7) treats it as a simultaneous dial and keeps the connection
   dialled by the lower transport key — the sender's stale one — while the sender still
   believes it is open. When the switch fell in the first second of a transfer it
   sometimes passed without a pause (`incompressible`: 3/3 ok). Reproduce:
   `just net-build c0233c7 && python3 tests/net/synknet.py run --profiles switch
   --payloads compressible --routes direct --runs 3 --scale 1/64 --max-secs 1`.
   Engine (tasks 17/19); re-measure the working tree, whose idle timeouts are 8 s.
2. **Losing the direct path costs 15 s before the relay takes over** (case 6, relay
   configured as in production): after UDP between the peers was dropped the router
   carried almost nothing for 15 s (iroh's path idle timeout), then `route Relayed`;
   back to `Direct` 1.0 s after unblocking, nothing re-sent.
3. **Goodput on lossy paths is limited like one loss-based TCP flow**: 4g direct 2.3–2.7
   Mbit/s = 11–14% of the rate (one cubic TCP flow on the same path: 2.7–4.3 Mbit/s);
   lossy-wifi direct 2.6–5.0 Mbit/s = 5–10%; good-wifi 33–37% (TCP 24–31 Mbit/s). 3g
   and edge reach 48–90%. The in-flight window (32 leaves) is far above every
   bandwidth-delay product here, so the congestion controller's reaction to random loss
   is the limit — the lever for task 19.
4. **The relayed route collapses under bursty loss**: lossy-wifi relayed finished 0/3,
   2/3, 1/3, 3/3 of its cells within 90 s (the others had 63–92% after 90 s, below
   0.55 Mbit/s); finished ones ran at 0.7–1.5 Mbit/s against 2.6–5 direct. The relay leg
   is TCP/WebSocket, and TCP under 8% bursty loss stalls in retransmission timeouts
   (iperf3's own TCP control connection failed three times). On 4g the relay was faster
   than direct QUIC (3.5–4.5 vs 2.3–2.7 Mbit/s).
5. **A relay configured adds about 3 s to time-to-first-byte** (3.2–3.9 s relayed vs
   0.1–1.1 s direct on lan…4g; 7–9 s vs 1.8–4.8 s on edge): the endpoint waits for its
   first net report before it is online, and the test relay has no QUIC address
   discovery. Check against a relay with QAD before attributing it to production.
6. **Re-sent bytes stay inside the bound but are large next to small files**: case 1
   re-sent 31 MiB for a 9.5 MiB file over 9 connection losses (≈ 13 leaves each); kills
   and crashes 3.2–6 MiB each; disk full 12 MiB over 2 pauses — each retry while the
   disk is still full requests up to the in-flight window again and drops it.
7. **Reconnect after a 35 s outage** took 0.5–2.1 s in 8 of 10 drops and 36–37 s in two
   (the reconnect backoff at its 30 s ceiling); after a 5 s outage (flapping) the
   connection survived and data flowed again within 1.2–1.4 s direct, 3–8 s relayed
   (TCP retransmission backoff on the relay leg).
8. **Restarts are quick and exact**: sender or receiver killed, or aborted at any of the
   4 steps of a state write on either side: data flowing again 0.57–1.75 s after the
   restart, all byte-identical; the leaf corrupted on disk was detected and sent again.
9. **Memory and CPU are small**: peak RSS 16–28 MiB per side for every payload up to
   80 MiB, CPU under 1.3 s per side per transfer. The 5 GiB memory check needs
   `--scale 1` (not run here). The server's relay cap (8 MiB/s, 16 MiB burst) shows only
   on lan: 80 MiB relayed at 79 Mbit/s vs 566 direct.

The working-tree snapshot of 00:39 (tree `5041b37c`: task 22's key store and server mode
plus task 5's compression and adaptive policy; since committed as c0af706 and 5803ab0,
which differ from the snapshot only in `crates/synk-core/src/link/` — the server-link
client, unused by card mode — and one line of `store.rs`) was built and passed
`net-smoke` through the same adapter (`baselines/2026-11-14-c0233c7/smoke-worktree.*`;
`compare-smoke.md` shows `compare` on those single runs, which are not evidence). Its
matrix and fault cases were not run (battery). To get task 19's "before" for the new
engine: `just net-build && just net-run --scale 1/64 --max-secs 1 && just net-faults`,
then `just net-compare tests/net/baselines/2026-11-14-c0233c7/matrix.json <new results>`.

### How long the recipes take (this Mac)

| recipe | time |
|---|---|
| `net-build` | 4.9 min cold (HEAD), 6.3 min for a changed working tree (dependencies cached), 6 s when only `docker/bin` changed |
| `net-calibrate` | 9.5 min for all 8 profiles |
| `net-smoke` | 1.5 min (topology up, 4 runs, down), plus the build if the image is missing |
| `net-run --scale 1/64 --max-secs 1` | 72 min for 183 runs (≈ 85 min for all 228); lan and good-wifi take 4–5 min each, edge 13 min, switch the longest |
| `net-faults` | 19.5 min (case 1 alone 6.5 min, case 4 5 min) |
| `net-compare` | instant |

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

The image is ~220 MB; the cargo cache mounts about 1.9 GB (target 1.5 GB, registry
0.3 GB); the base-image layers in the build cache (`rust:1.99.1-slim-trixie`,
`debian:trixie-slim`, the apt layer) about 1.2 GB; payloads at `--scale 1/64` under
200 MB in a Docker volume. `just net-down` removes the containers, networks, and volumes
(payloads included); `just net-clean` also removes the `synk-net:*` images and the two
cargo cache mounts. Base-image layers stay in the build cache because
`deploy/Dockerfile` uses the same bases; `docker builder prune` removes them. On the host
only `tests/net/results/` remains (git-ignored; about 11 MB for the runs above).
