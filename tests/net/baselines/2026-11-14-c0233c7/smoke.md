# Synk network results — smoke

- commit `c0233c75432f04baca01144deb230a33b65a5115`, source tree `807c5b3f3ac28e4b69d3674bbf4ef5b89b3e5903` (image `synk-net:c0233c75432f`, built from git HEAD)
- started 2026-11-13T21:54:38Z, finished 2026-11-13T21:56:08Z
- options: profiles=['lan', '4g'], payloads=['incompressible'], routes=['direct', 'relayed'], runs=1, scale=1/128, max_secs=20, data_direction=down
- tuning: `{"cli": "identity-file", "cli_env": {}, "engine": {"checkpoint_ms": 1000, "lanes": 4, "leaves_per_request": 4, "note": "fixed: no tuning flags in this CLI", "pipeline_depth": 2}, "note": "", "recv_args": [], "relay_rx_bytes_per_sec": "server default (8388608)", "send_args": []}`
- host: platform Darwin arm64, docker 29.8.1, kernel 7.0.14-linuxkit, cpus 8, mem_gib 3.8
- topology: cpuset 0-3, timer_keeper True
- medians over the successful runs of each cell; `ok` = successful / runs

## Route: direct

| profile | payload | size | ok | goodput Mbit/s | % of rate | TTFB s | total s | re-sent B | resume s (max) | RSS send MiB | RSS recv MiB | CPU send s | CPU recv s | wire/payload | zstd wire/raw |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| lan | incompressible | 8 MiB | 1/1 | 490 | – | 0.07 | 0.21 | 0 | – | 23.04 | 16.65 | 0.09 | 0.12 | 1.05 | – |
| 4g | incompressible | 8 MiB | 1/1 | 2.19 | 11% | 0.53 | 31.19 | 0 | – | 21.96 | 16.65 | 0.96 | 0.90 | 1.05 | – |

## Route: relayed

| profile | payload | size | ok | goodput Mbit/s | % of rate | TTFB s | total s | re-sent B | resume s (max) | RSS send MiB | RSS recv MiB | CPU send s | CPU recv s | wire/payload | zstd wire/raw |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| lan | incompressible | 8 MiB | 1/1 | 552 | – | 3.08 | 3.20 | 0 | – | 25.96 | 22.53 | 0.14 | 0.15 | 1.08 | – |
| 4g | incompressible | 8 MiB | 1/1 | 4.31 | 22% | 3.62 | 19.18 | 0 | – | 25.77 | 18.96 | 0.39 | 0.54 | 1.08 | – |
