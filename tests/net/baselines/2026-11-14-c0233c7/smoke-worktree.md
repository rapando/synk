# Synk network results — smoke

- commit `c0233c75432f04baca01144deb230a33b65a5115`, source tree `5041b37c1d4eb9d162d1d280e4b4a7b60290b34f` (image `synk-net:c0233c75432f-wt-5041b37c1d4e`, built from worktree tree 5041b37c1d4e on c0233c75432f (uncommitted))
- started 2026-11-13T21:56:09Z, finished 2026-11-13T21:57:42Z
- options: profiles=['lan', '4g'], payloads=['incompressible'], routes=['direct', 'relayed'], runs=1, scale=1/128, max_secs=20, data_direction=down
- tuning: `{"cli": "key-store", "cli_env": {}, "engine": {"adaptive": true, "checkpoint_ms": 1000, "compression": true, "max_in_flight_leaves": 32, "note": "Tuning::default() of the build; --tuning overrides in cli args", "zstd_level": 1}, "note": "", "recv_args": [], "relay_rx_bytes_per_sec": "server default (8388608)", "send_args": []}`
- host: platform Darwin arm64, docker 29.8.1, kernel 7.0.14-linuxkit, cpus 8, mem_gib 3.8
- topology: cpuset 0-3, timer_keeper True
- medians over the successful runs of each cell; `ok` = successful / runs

## Route: direct

| profile | payload | size | ok | goodput Mbit/s | % of rate | TTFB s | total s | re-sent B | resume s (max) | RSS send MiB | RSS recv MiB | CPU send s | CPU recv s | wire/payload | zstd wire/raw |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| lan | incompressible | 8 MiB | 1/1 | 359 | – | 0.10 | 0.28 | 0 | – | 19.53 | 20.38 | 0.16 | 0.14 | 1.05 | 1.00 |
| 4g | incompressible | 8 MiB | 1/1 | 2.61 | 13% | 0.67 | 26.41 | 0 | – | 18.77 | 16.95 | 0.96 | 0.99 | 1.06 | 1.00 |

## Route: relayed

| profile | payload | size | ok | goodput Mbit/s | % of rate | TTFB s | total s | re-sent B | resume s (max) | RSS send MiB | RSS recv MiB | CPU send s | CPU recv s | wire/payload | zstd wire/raw |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| lan | incompressible | 8 MiB | 1/1 | 191 | – | 3.30 | 3.65 | 0 | – | 21.84 | 23.21 | 0.27 | 0.25 | 1.08 | 1.00 |
| 4g | incompressible | 8 MiB | 1/1 | 3.45 | 17% | 3.87 | 23.30 | 0 | – | 23.02 | 20.28 | 0.71 | 0.96 | 1.08 | 1.00 |
