# Synk network results — faults

- commit `c0233c75432f04baca01144deb230a33b65a5115`, source tree `807c5b3f3ac28e4b69d3674bbf4ef5b89b3e5903` (image `synk-net:c0233c75432f`, built from git HEAD)
- started 2026-11-13T23:09:36Z, finished 2026-11-14T02:33:15+03:00
- options: cases=[2, 3, 5, 8, 6, 4, 7, 1], profile=4g, secs=4.0, drop_secs=35.0
- tuning: `{"cli": "identity-file", "cli_env": {}, "engine": {"checkpoint_ms": 1000, "lanes": 4, "leaves_per_request": 4, "note": "fixed: no tuning flags in this CLI", "pipeline_depth": 2}, "note": "timer keeper off to save battery (laptop on battery): 4g RTT about 67 ms instead of 60", "recv_args": [], "relay_rx_bytes_per_sec": "server default (8388608)", "send_args": []}`
- host: platform Darwin arm64, docker 29.8.1, kernel 7.0.14-linuxkit, cpus 8, mem_gib 3.8
- topology: cpuset 0-3, timer_keeper False
- medians over the successful runs of each cell; `ok` = successful / runs

## Fault cases

| # | case | status | re-sent / bound | resume s | detail |
|---|---|---|---|---|---|
| 1 | connection dropped 10 times at random offsets | PASS | 31 MiB / 80 MiB | 37.02 | 10 outages of 35 s at 19%, 26%, 34%, 41%, 51%, 57%, 64%, 78%, 85%, 94% on 4g; resume after each: [1.41, 1.95, 36.44, 1.3, 37.02, 1.63, 0.52, 1.74, 2.09, 1.97]; ok |
| 2 | sender killed (SIGKILL) mid-transfer, restarted | PASS | 4 MiB / 8 MiB | 0.68 | sender killed at 48% on 4g; resume [0.68] s; ok |
| 3 | receiver killed (SIGKILL) mid-transfer, restarted | PASS | 3.2 MiB / 8 MiB | 0.57 | receiver killed at 54% on 4g; resume [0.57] s; ok |
| 4 | process killed inside a resume-state write (each step, both sides) | PASS | 41 MiB / 64 MiB | 1.75 | 8 runs on 4g (9.5 MiB); all byte-identical |
| 5 | one leaf corrupted in the partial file before resuming | PASS | 4.2 MiB / 8.2 MiB | 0.77 | corrupted {'leaf': 10, 'file': 0, 'partial': '/work/out/data.bin.synkpart', 'progress': 5242880}; corrupted leaf sent again: True; ok |
| 6 | route change direct → relayed → direct | PASS | 0 / 16 MiB | 0.36 | receiver route events ['Direct', 'Relayed', 'Direct']; ok; route Relayed reported 15.1 s after UDP was blocked, Direct 1.0 s after unblocking (re-run at 02:29 after a harness fix: the first attempt counted the initial 'route Relayed' line printed before the first Direct, so it unblocked too early) |
| 7 | receiver offline mid-transfer, remainder through the hold store | PENDING | – | – | needs the engine's held route (PLAN task 10, todo): the server hold store exists (task 9) but the engine never uploads to it, so there is nothing to drive yet |
| 8 | disk full on the receiver, resumes after space is freed | PASS | 12 MiB / 16 MiB | 0.18 | receiver states ['Receiving', 'Paused(Error(StorageFull))', 'Receiving', 'Paused(Error(StorageFull))', 'Receiving', 'Saved']; sender states ['Sending', 'Paused(Error(StorageFull))', 'Sending', 'Paused(Error(StorageFull))', 'Sending', 'Delivered']; ok |

## Notes

- Run with --timer-keeper off (laptop on battery): netem delays overshoot by 0-10 ms per hop, so 4g measured about 67 ms RTT instead of 60. Resume behaviour, not speed, is what these cases check.
