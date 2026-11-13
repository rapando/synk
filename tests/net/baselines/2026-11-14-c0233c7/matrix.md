# Synk network results — matrix

- commit `c0233c75432f04baca01144deb230a33b65a5115`, source tree `807c5b3f3ac28e4b69d3674bbf4ef5b89b3e5903` (image `synk-net:c0233c75432f`, built from git HEAD)
- started 2026-11-13T21:57:45Z, finished 2026-11-14T02:09:34+03:00 (stopped early)
- options: profiles=['lan', 'good-wifi', '4g', '3g', 'edge', 'lossy-wifi', 'flapping', 'switch'], payloads=['incompressible', 'compressible', 'small-files', 'large', 'edge-sizes'], routes=['direct', 'relayed'], runs=3, scale=1/64, max_secs=1.0, data_direction=down
- tuning: `{"cli": "identity-file", "cli_env": {}, "engine": {"checkpoint_ms": 1000, "lanes": 4, "leaves_per_request": 4, "note": "fixed: no tuning flags in this CLI", "pipeline_depth": 2}, "note": "", "recv_args": [], "relay_rx_bytes_per_sec": "server default (8388608)", "send_args": []}`
- host: platform Darwin arm64, docker 29.8.1, kernel 7.0.14-linuxkit, cpus 8, mem_gib 3.8
- topology: cpuset 0-3, timer_keeper True
- medians over the successful runs of each cell; `ok` = successful / runs

## Route: direct

| profile | payload | size | ok | goodput Mbit/s | % of rate | TTFB s | total s | re-sent B | resume s (max) | RSS send MiB | RSS recv MiB | CPU send s | CPU recv s | wire/payload | zstd wire/raw |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| lan | compressible | 16 MiB | 3/3 | 670 | – | 0.13 | 0.41 | 0 | – | 22.71 | 17.84 | 0.26 | 0.23 | 1.05 | – |
| lan | edge-sizes | 5 files | 3/3 | 98.08 | – | 0.10 | 0.17 | 0 | – | 16.27 | 18.27 | 0.03 | 0.03 | 1.07 | – |
| lan | incompressible | 16 MiB | 3/3 | 455 | – | 0.20 | 0.49 | 0 | – | 22.15 | 19.28 | 0.26 | 0.24 | 1.05 | – |
| lan | large | 80 MiB | 3/3 | 566 | – | 0.39 | 1.60 | 0 | – | 27.72 | 20.54 | 1.17 | 1.22 | 1.05 | – |
| lan | small-files | 78 files | 3/3 | 166 | – | 0.18 | 0.59 | 0 | – | 19.46 | 20.28 | 0.17 | 0.18 | 1.06 | – |
| good-wifi | compressible | 11.9 MiB | 3/3 | 37.13 | 37% | 0.49 | 3.17 | 0 | – | 24.57 | 17.65 | 0.39 | 0.33 | 1.05 | – |
| good-wifi | edge-sizes | 5 files | 3/3 | 23.02 | 23% | 0.31 | 0.63 | 0 | – | 16.09 | 16.09 | 0.06 | 0.05 | 1.07 | – |
| good-wifi | incompressible | 11.9 MiB | 3/3 | 34.50 | 34% | 1.06 | 3.49 | 0 | – | 24.14 | 17.82 | 0.56 | 0.54 | 1.05 | – |
| good-wifi | small-files | 78 files | 3/3 | 33.15 | 33% | 0.82 | 3.05 | 0 | – | 22.46 | 17.96 | 0.44 | 0.55 | 1.06 | – |
| 4g | compressible | 2.4 MiB | 3/3 | 2.25 | 11% | 0.71 | 9.55 | 0 | – | 17.51 | 15.84 | 0.25 | 0.25 | 1.06 | – |
| 4g | edge-sizes | 5 files | 3/3 | 8.09 | 40% | 0.61 | 1.55 | 0 | – | 16.65 | 16.09 | 0.10 | 0.12 | 1.08 | – |
| 4g | incompressible | 2.4 MiB | 3/3 | 2.53 | 13% | 0.59 | 10.20 | 0 | – | 17.58 | 15.84 | 0.28 | 0.26 | 1.06 | – |
| 4g | small-files | 24 files | 3/3 | 2.74 | 14% | 0.66 | 8.85 | 0 | – | 18.77 | 16.57 | 0.38 | 0.42 | 1.06 | – |
| 3g | compressible | 320 KiB | 3/3 | 0.84 | 56% | 1.19 | 4.48 | 0 | – | 15.84 | 15.45 | 0.11 | 0.13 | 1.12 | – |
| 3g | edge-sizes | 5 files | 3/3 | 0.90 | 60% | 1.24 | 8.07 | 0 | – | 16.59 | 15.96 | 0.15 | 0.15 | 1.08 | – |
| 3g | incompressible | 320 KiB | 3/3 | 0.71 | 48% | 1.49 | 5.16 | 0 | – | 16.01 | 15.65 | 0.16 | 0.15 | 1.12 | – |
| 3g | small-files | 3 files | 3/3 | 0.44 | 29% | 1.10 | 9.17 | 0 | – | 15.71 | 15.59 | 0.09 | 0.11 | 1.10 | – |
| edge | compressible | 320 KiB | 3/3 | 0.15 | 75% | 2.49 | 19.89 | 0 | – | 16.15 | 15.84 | 0.11 | 0.18 | 1.14 | – |
| edge | edge-sizes | 5 files | 3/3 | 0.16 | 79% | 4.83 | 43.99 | 0 | – | 17.92 | 15.96 | 0.07 | 0.09 | 1.08 | – |
| edge | incompressible | 320 KiB | 3/3 | 0.18 | 88% | 2.47 | 17.34 | 0 | – | 15.71 | 15.71 | 0.07 | 0.07 | 1.13 | – |
| edge | small-files | 3 files | 3/3 | 0.14 | 69% | 1.77 | 25.68 | 0 | – | 15.84 | 15.46 | 0.06 | 0.06 | 1.11 | – |
| lossy-wifi | compressible | 5.9 MiB | 3/3 | 2.61 | 5% | 0.30 | 21.07 | 0 | – | 22.87 | 18.22 | 0.43 | 0.35 | 1.05 | – |
| lossy-wifi | edge-sizes | 5 files | 3/3 | 4.98 | 10% | 0.24 | 1.50 | 0 | – | 16.46 | 17.79 | 0.02 | 0.02 | 1.07 | – |
| lossy-wifi | incompressible | 5.9 MiB | 3/3 | 2.56 | 5% | 0.24 | 19.68 | 0 | – | 21.08 | 17.01 | 0.13 | 0.14 | 1.05 | – |
| lossy-wifi | small-files | 60 files | 3/3 | 3.63 | 7% | 0.34 | 14.36 | 0 | – | 21.59 | 17.32 | 0.30 | 0.32 | 1.06 | – |
| flapping | compressible | 2.4 MiB | 3/3 | 1.51 | 8% | 0.40 | 13.63 | 0 | 1.25 | 17.46 | 16.09 | 0.06 | 0.06 | 1.06 | – |
| flapping | edge-sizes | 5 files | 3/3 | 7.48 | 37% | 0.46 | 1.46 | 0 | – | 16.71 | 16.15 | 0.04 | 0.05 | 1.07 | – |
| flapping | incompressible | 2.4 MiB | 3/3 | 4.35 | 22% | 0.38 | 4.95 | 0 | 1.36 | 17.65 | 16.46 | 0.06 | 0.05 | 1.06 | – |
| flapping | small-files | 24 files | 3/3 | 1.46 | 7% | 0.51 | 14.96 | 0 | 1.29 | 18.84 | 16.45 | 0.16 | 0.16 | 1.06 | – |
| switch | compressible | 11.9 MiB | 1/3 | 3.03 | 3% | 0.32 | 33.21 | 0 | 2.10 | 24.85 | 19.46 | 0.25 | 0.25 | 1.12 | – |
| switch | incompressible | 11.9 MiB | 3/3 | 3.35 | 3% | 0.23 | 29.96 | 0 | 1.07 | 23.78 | 18.21 | 0.69 | 0.36 | 1.11 | – |

Failures:

- switch / compressible: 2 of 3 failed — .synkpart left; exit codes {'sender': 137, 'receiver': 137}; not byte-identical; receiver never Saved; sender never Delivered; timeout

## Route: relayed

| profile | payload | size | ok | goodput Mbit/s | % of rate | TTFB s | total s | re-sent B | resume s (max) | RSS send MiB | RSS recv MiB | CPU send s | CPU recv s | wire/payload | zstd wire/raw |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| lan | compressible | 16 MiB | 3/3 | 368 | – | 3.18 | 3.57 | 0 | – | 27.03 | 24.59 | 0.33 | 0.31 | 1.08 | – |
| lan | edge-sizes | 5 files | 3/3 | 108 | – | 3.17 | 3.23 | 0 | – | 18.96 | 18.57 | 0.09 | 0.06 | 1.11 | – |
| lan | incompressible | 16 MiB | 3/3 | 281 | – | 3.26 | 3.76 | 0 | – | 27.34 | 24.84 | 0.34 | 0.36 | 1.09 | – |
| lan | large | 80 MiB | 3/3 | 79.05 | – | 3.29 | 11.75 | 0 | – | 27.59 | 26.62 | 1.30 | 1.23 | 1.08 | – |
| lan | small-files | 78 files | 3/3 | 232 | – | 3.17 | 3.47 | 0 | – | 22.78 | 23.34 | 0.17 | 0.20 | 1.09 | – |
| good-wifi | compressible | 11.9 MiB | 3/3 | 44.51 | 44% | 3.62 | 5.89 | 0 | – | 24.59 | 19.34 | 0.46 | 0.45 | 1.08 | – |
| good-wifi | edge-sizes | 5 files | 3/3 | 21.99 | 22% | 3.58 | 3.86 | 0 | – | 19.03 | 18.84 | 0.12 | 0.08 | 1.12 | – |
| good-wifi | incompressible | 11.9 MiB | 3/3 | 33.93 | 34% | 3.63 | 6.61 | 0 | – | 25.59 | 19.92 | 0.49 | 0.60 | 1.08 | – |
| good-wifi | small-files | 78 files | 3/3 | 31.16 | 31% | 3.72 | 6.04 | 0 | – | 23.02 | 22.34 | 0.32 | 0.50 | 1.08 | – |
| 4g | compressible | 2.4 MiB | 3/3 | 4.51 | 22% | 3.72 | 8.44 | 0 | – | 20.20 | 18.84 | 0.18 | 0.23 | 1.09 | – |
| 4g | edge-sizes | 5 files | 3/3 | 4.51 | 23% | 3.74 | 5.26 | 0 | – | 18.90 | 20.59 | 0.09 | 0.15 | 1.11 | – |
| 4g | incompressible | 2.4 MiB | 3/3 | 3.88 | 19% | 3.73 | 8.84 | 0 | – | 20.21 | 19.87 | 0.15 | 0.18 | 1.09 | – |
| 4g | small-files | 24 files | 3/3 | 3.51 | 18% | 3.79 | 9.71 | 0 | – | 20.71 | 18.39 | 0.37 | 0.35 | 1.09 | – |
| 3g | compressible | 320 KiB | 3/3 | 0.84 | 56% | 4.64 | 7.75 | 0 | – | 18.21 | 18.20 | 0.18 | 0.20 | 1.18 | – |
| 3g | edge-sizes | 5 files | 3/3 | 0.66 | 44% | 4.84 | 14.46 | 0 | – | 17.76 | 20.31 | 0.22 | 0.17 | 1.13 | – |
| 3g | incompressible | 320 KiB | 3/3 | 0.56 | 38% | 4.87 | 10.04 | 0 | – | 18.15 | 18.27 | 0.17 | 0.13 | 1.19 | – |
| 3g | small-files | 3 files | 3/3 | 0.87 | 58% | 4.52 | 8.36 | 0 | – | 18.00 | 18.09 | 0.13 | 0.18 | 1.16 | – |
| edge | compressible | 320 KiB | 3/3 | 0.16 | 82% | 7.78 | 23.75 | 0 | – | 18.34 | 18.52 | 0.14 | 0.17 | 1.19 | – |
| edge | edge-sizes | 5 files | 3/3 | 0.16 | 79% | 7.82 | 47.77 | 0 | – | 19.13 | 18.78 | 0.12 | 0.12 | 1.15 | – |
| edge | incompressible | 320 KiB | 3/3 | 0.17 | 83% | 7.87 | 23.61 | 0 | – | 18.52 | 18.58 | 0.19 | 0.20 | 1.19 | – |
| edge | small-files | 3 files | 3/3 | 0.16 | 82% | 7.07 | 27.36 | 0 | – | 19.32 | 19.40 | 0.06 | 0.06 | 1.17 | – |
| lossy-wifi | compressible | 5.9 MiB | 2/3 | 1.46 | 3% | 5.05 | 40.88 | 0 | – | 24.87 | 21.79 | 0.42 | 0.37 | 1.09 | – |
| lossy-wifi | edge-sizes | 5 files | 3/3 | 1.06 | 2% | 3.32 | 9.24 | 0 | – | 19.40 | 20.08 | 0.03 | 0.03 | 1.12 | – |
| lossy-wifi | incompressible | 5.9 MiB | 0/3 | – | – | – | – | – | – | – | – | – | – | – | – |
| lossy-wifi | small-files | 60 files | 1/3 | 0.96 | 2% | 3.45 | 55.35 | 0 | – | 26.02 | 24.06 | 0.19 | 0.18 | 1.09 | – |
| flapping | compressible | 2.4 MiB | 3/3 | 1.37 | 7% | 3.54 | 18.05 | 0 | 6.48 | 20.02 | 18.46 | 0.06 | 0.06 | 1.09 | – |
| flapping | edge-sizes | 5 files | 3/3 | 5.31 | 27% | 3.55 | 4.67 | 0 | – | 18.21 | 18.59 | 0.05 | 0.04 | 1.11 | – |
| flapping | incompressible | 2.4 MiB | 3/3 | 1.20 | 6% | 3.52 | 20.15 | 0 | 8.00 | 19.90 | 18.84 | 0.07 | 0.07 | 1.09 | – |
| flapping | small-files | 24 files | 3/3 | 1.50 | 8% | 3.76 | 17.89 | 0 | 3.00 | 21.94 | 19.09 | 0.25 | 0.20 | 1.09 | – |
| switch | incompressible | 11.9 MiB | 3/3 | 5.62 | 6% | 3.45 | 21.19 | 0 | 0.85 | 25.77 | 21.90 | 0.54 | 0.61 | 1.09 | – |

Failures:

- lossy-wifi / incompressible: 3 of 3 failed — .synkpart left; INVALID: the host slept 01:37:00-01:39:47 during this run (VM clock jumped); not a measurement; exit codes {'sender': 137, 'receiver': 137}; not byte-identical; receiver never Saved; sender never Delivered
- lossy-wifi / compressible: 1 of 3 failed — exit codes {'sender': 137, 'receiver': 0}; timeout; timeout after 90 s
- lossy-wifi / small-files: 2 of 3 failed — .synkpart left; exit codes {'sender': 137, 'receiver': 137}; not byte-identical; receiver never Saved; sender never Delivered; timeout

## Not run

- good-wifi / large: same payload as incompressible after the cap (11.9 MiB); not repeated
- 4g / large: same payload as incompressible after the cap (2.4 MiB); not repeated
- 3g / large: same payload as incompressible after the cap (320 KiB); not repeated
- edge / large: same payload as incompressible after the cap (320 KiB); not repeated
- lossy-wifi / large: same payload as incompressible after the cap (5.9 MiB); not repeated
- flapping / large: same payload as incompressible after the cap (2.4 MiB); not repeated
- switch / compressible / relayed (3 runs), switch / small-files and switch / edge-sizes (direct and relayed): not run — the matrix was stopped at 02:09 to leave battery for the fault cases (the laptop was on battery)

## Notes

- Measured 2026-11-14 00:57–02:09 on the development Mac (Docker Desktop, cpuset 0-3, timer keeper on for delayed profiles); 183 runs; the Mac was on battery and slept once (01:37:00–01:39:47; one run marked invalid). `caffeinate` protection was added to the harness afterwards.
- Scale: --scale 1/64 --max-secs 1 (payloads capped at 1 s of the configured rate; at least one leaf + 64 KiB). Runs per cell: 3.
- Fractional triggers (the switch at 40%) used the bytes the sender had served in this run; the sender queues up to 8 MiB ahead, so the switch happened 0.3–2 s into each transfer. The harness now triggers on the receiver's verified progress.
- Relayed TTFB includes about 3 s for the endpoint to come online with a relay configured (no QAD on the test relay).
- lossy-wifi relayed timeouts: the run timeout (90 s minimum) is shorter than these transfers take over the TCP relay path under 8% bursty loss; the receiver had verified 63–92% of 5.9 MiB after 90 s (< 0.55 Mbit/s).
