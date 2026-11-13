# Compare

- A: commit `c0233c75432f04baca01144deb230a33b65a5115` git HEAD (2026-11-13T21:54:38Z), tuning `{"cli": "identity-file", "cli_env": {}, "engine": {"checkpoint_ms": 1000, "lanes": 4, "leaves_per_request": 4, "note": "fixed: no tuning flags in this CLI", "pipeline_depth": 2}, "note": "", "recv_args": [], "relay_rx_bytes_per_sec": "server default (8388608)", "send_args": []}`
- B: commit `c0233c75432f04baca01144deb230a33b65a5115` worktree tree 5041b37c1d4e on c0233c75432f (uncommitted) (2026-11-13T21:56:09Z), tuning `{"cli": "key-store", "cli_env": {}, "engine": {"adaptive": true, "checkpoint_ms": 1000, "compression": true, "max_in_flight_leaves": 32, "note": "Tuning::default() of the build; --tuning overrides in cli args", "zstd_level": 1}, "note": "", "recv_args": [], "relay_rx_bytes_per_sec": "server default (8388608)", "send_args": []}`
- tolerance 10% relative, plus a per-metric noise floor; medians per cell

| cell | ok | goodput Mbit/s | % of rate | TTFB s | total s | re-sent B | resume s (max) | RSS send MiB | RSS recv MiB | CPU send s | CPU recv s | wire/payload | zstd wire/raw |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 4g / incompressible / direct | 1/1 → 1/1 | 2.19 → 2.61 ✓ | 11% → 13% ✓ | 0.53 → 0.67 | 31.19 → 26.41 ✓ | 0 → 0 | – → – | 21.96 → 18.77 | 16.65 → 16.95 | 0.96 → 0.96 | 0.90 → 0.99 | 1.05 → 1.06 | – → 1.00 |
| 4g / incompressible / relayed | 1/1 → 1/1 | 4.31 → 3.45 ⚠ | 22% → 17% ⚠ | 3.62 → 3.87 | 19.18 → 23.30 ⚠ | 0 → 0 | – → – | 25.77 → 23.02 | 18.96 → 20.28 | 0.39 → 0.71 ⚠ | 0.54 → 0.96 ⚠ | 1.08 → 1.08 | – → 1.00 |
| lan / incompressible / direct | 1/1 → 1/1 | 490 → 359 ⚠ | – → – | 0.07 → 0.10 | 0.21 → 0.28 | 0 → 0 | – → – | 23.04 → 19.53 | 16.65 → 20.38 | 0.09 → 0.16 | 0.12 → 0.14 | 1.05 → 1.05 | – → 1.00 |
| lan / incompressible / relayed | 1/1 → 1/1 | 552 → 191 ⚠ | – → – | 3.08 → 3.30 | 3.20 → 3.65 | 0 → 0 | – → – | 25.96 → 21.84 ✓ | 22.53 → 23.21 | 0.14 → 0.27 | 0.15 → 0.25 | 1.08 → 1.08 | – → 1.00 |

Note: 4 cell(s) have fewer than 3 runs on one side; the skill asks for medians of at least 3 before any claim.

Mean goodput change over comparable cells: -23.2% (4 cells); improvements flagged: 4.

## REGRESSIONS (7)

- REGRESSION 4g / incompressible / relayed: goodput Mbit/s 4.31 → 3.45 (-20%)
- REGRESSION 4g / incompressible / relayed: % of rate 22% → 17% (-20%)
- REGRESSION 4g / incompressible / relayed: total s 19.18 → 23.30 (+21%)
- REGRESSION 4g / incompressible / relayed: CPU send s 0.39 → 0.71 (+82%)
- REGRESSION 4g / incompressible / relayed: CPU recv s 0.54 → 0.96 (+78%)
- REGRESSION lan / incompressible / direct: goodput Mbit/s 490 → 359 (-27%)
- REGRESSION lan / incompressible / relayed: goodput Mbit/s 552 → 191 (-65%)

