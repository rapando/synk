---
name: network-testing
description: How to test and benchmark Synk transfers under bad network conditions - packet loss, latency, low bandwidth, flapping links, network switches, and process kills - and how to report results. Use before claiming any speed, resume, or reliability change works, when adding transfer tests, or when investigating a slow or stuck transfer.
---

# Network testing

Speed on bad networks and resume are the product's top priorities. A change in these areas is not done until it has numbers from the profiles below.

## Profiles

Run every benchmark against all of them. Keep the definitions in one file (`tests/net/profiles.toml`) so results stay comparable.

| Profile | Bandwidth | RTT | Loss | Notes |
|---|---|---|---|---|
| lan | unlimited | <1 ms | 0% | baseline |
| good-wifi | 100 Mbit | 20 ms | 0.1% | |
| 4g | 20 Mbit down / 5 up | 60 ms | 1% | asymmetric |
| 3g | 1.5 Mbit | 200 ms | 2% | |
| edge | 200 kbit | 500 ms | 5% | worst case that must still finish |
| lossy-wifi | 50 Mbit | 30 ms | 8% bursty | |
| flapping | 4g, link down 5 s every 30 s | | | resume stress |
| switch | good-wifi → 4g mid-transfer | | | new local address |

## Payloads

- 1 GB incompressible (random)
- 1 GB highly compressible (text/logs)
- 5,000 small files (1–200 KB)
- 5 GB single file (resume and memory check)
- Edge sizes: 0 bytes, 1 byte, exactly one chunk, one chunk ± 1 byte

## How to shape the network

Prefer methods that run in CI:

- **Linux / CI:** two network namespaces (or containers) joined by a veth pair, shaped with `tc netem` (delay, loss, rate). Flapping = toggle the link or add 100% loss on a timer.
- **macOS local:** `dnctl` pipes with `pfctl` rules, or Network Link Conditioner for manual checks. Requires sudo; ask the user before running.
- **Real devices:** Android emulator network settings / developer-options throttling and iOS Network Link Conditioner for manual confirmation only.

Drive transfers with `synk-cli` so results do not depend on the UI. Confirm the tools exist on the machine before scripting against them.

## Fault injection (resume)

Each must end with a byte-identical file and no bytes re-sent beyond the interrupted chunk(s):

1. Drop the connection at random offsets, 10 times in one transfer.
2. Kill the sender process mid-transfer; restart it.
3. Kill the receiver process mid-transfer; restart it.
4. Kill during a resume-state write (verifies atomic persistence).
5. Corrupt one chunk in the partial file on disk before resuming.
6. Change route mid-transfer: direct → relayed → direct.
7. Receiver goes offline mid-transfer; remainder goes through the hold store; receiver finishes from the server.
8. Disk full on the receiver: transfer pauses with a clear state, resumes after space is freed.

## What to measure

- Throughput as a percentage of the shaped link's capacity (goodput / available bandwidth)
- Time to first byte after "send"
- Time to resume after the link returns
- Bytes re-sent after each interruption
- Peak memory and CPU on both sides
- Compression ratio and the CPU it cost

## Reporting

Report a table of profile × payload with before and after values, the commit hashes compared, and the number of runs (minimum 3; report median). State any profile you could not run and why. Never report a speed improvement from a single run or from the `lan` profile alone. A regression on any profile must be called out even if the average improved.
