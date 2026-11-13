"""Synk network test harness (tests/net). Entry point: tests/net/synknet.py.

Python 3.11+ standard library only. Modules:

- ``cli``       the only module that knows synk-cli's command line and output (adapter)
- ``docker``    docker / docker compose calls
- ``profiles``  tests/net/profiles.toml → netem settings
- ``topology``  the shaped container topology: up/down, shaping, events, identities
- ``payloads``  payload kinds, scaling, generation inside the sender container
- ``runner``    one transfer with its scripted events, and the profile × payload matrix
- ``metrics``   logs → numbers (goodput, TTFB, re-sent bytes, resume time, RSS, CPU)
- ``faults``    fault-injection cases 1–8
- ``report``    results JSON + markdown, medians, compare
- ``calibrate`` proves the shaper enforces each profile
"""
