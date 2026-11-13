"""Unit tests for the harness's pure parts (no Docker):
`python3 -m unittest discover -s tests/net/harness -t tests/net`."""

from __future__ import annotations

import unittest

from harness import cli, metrics, payloads, profiles, report


def _run(profile: str, payload: str, goodput: float, ok: bool = True, **kw) -> dict:
    r = {
        "profile": profile, "payload": payload, "route": "direct", "data_direction": "down",
        "bytes": 1 << 20, "ok": ok, "goodput_mbit": goodput, "ttfb_s": 0.5, "total_s": 3.0,
        "profile_digest": "x", "fail_reasons": [] if ok else ["boom"],
    }
    r.update(kw)
    return r


class CompareTest(unittest.TestCase):
    def test_flags_a_regression_even_when_the_average_improves(self) -> None:
        a = {"runs": [_run("4g", "incompressible", 2.0) for _ in range(3)]
             + [_run("3g", "incompressible", 0.50) for _ in range(3)]}
        b = {"runs": [_run("4g", "incompressible", 10.0) for _ in range(3)]
             + [_run("3g", "incompressible", 0.40) for _ in range(3)]}
        for d in (a, b):
            d["cells"] = report.summarize(d["runs"])
        text, n = report.compare(a, b)
        self.assertEqual(n, 1, text)
        self.assertIn("REGRESSION 3g / incompressible / direct: goodput Mbit/s", text)
        self.assertIn("Mean goodput change", text)
        self.assertIn("+", text.split("Mean goodput change over comparable cells: ")[1][:2])

    def test_fewer_successful_runs_is_a_regression(self) -> None:
        a = {"runs": [_run("edge", "small-files", 0.1) for _ in range(3)]}
        b = {"runs": [_run("edge", "small-files", 0.1) for _ in range(2)]
             + [_run("edge", "small-files", 0.1, ok=False)]}
        for d in (a, b):
            d["cells"] = report.summarize(d["runs"])
        _, n = report.compare(a, b)
        self.assertEqual(n, 1)

    def test_noise_floor(self) -> None:
        a = {"runs": [_run("lan", "edge-sizes", 1.0, ttfb_s=0.05) for _ in range(3)]}
        b = {"runs": [_run("lan", "edge-sizes", 1.0, ttfb_s=0.09) for _ in range(3)]}
        for d in (a, b):
            d["cells"] = report.summarize(d["runs"])
        _, n = report.compare(a, b)
        self.assertEqual(n, 0)

    def test_medians_use_successful_runs_only(self) -> None:
        runs = [_run("4g", "x", 1.0), _run("4g", "x", 3.0), _run("4g", "x", 100.0, ok=False)]
        (cell,) = report.summarize(runs)
        self.assertEqual(cell["goodput_mbit"], 2.0)
        self.assertEqual((cell["ok"], cell["n"]), (2, 3))


class ParseTest(unittest.TestCase):
    def test_cli_output(self) -> None:
        text = "\n".join([
            "100.0 start synk-cli recv",
            "100.5 [0a1b2c3d] state Receiving",
            "101.0 [0a1b2c3d] progress 262144/524288 bytes (50.0%)",
            "101.1 [0a1b2c3d] route Relayed",
            "101.2 [0a1b2c3d] state Paused(Error(StorageFull))",
            "102.0 [0a1b2c3d] state Saved",
            "102.1 exit 0",
        ])
        evs = cli.parse_out(metrics.stamped_lines(text))
        kinds = [(e.kind, e.value) for e in evs]
        self.assertEqual(kinds[0], ("start", "synk-cli recv"))
        self.assertIn(("route", "Relayed"), kinds)
        self.assertEqual(cli.state_text(evs[4]), "Paused(Error(StorageFull))")
        self.assertEqual((evs[2].done, evs[2].total), (262144, 524288))
        self.assertEqual(evs[-1].value, "0")

    def test_identity_conversion(self) -> None:
        p8 = bytes(16) + bytes(range(32)) + bytes(37)
        out = cli.identity_from_keys(b"dev", p8, bytes(32))
        self.assertIn('"transport": "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"', out)

    def test_resume_time(self) -> None:
        rows = [(0.0, 0), (0.1, 10), (0.2, 20), (1.0, 20), (1.1, 100_000), (1.6, 300_000), (2.2, 600_000)]
        self.assertAlmostEqual(metrics.resume_time(rows, 0.5, 100_000), 1.1)
        self.assertAlmostEqual(metrics.resume_time(rows, 0.5, 50_000), 0.6)
        self.assertIsNone(metrics.resume_time(rows, 2.0, 100_000))


class ProfileTest(unittest.TestCase):
    def test_all_eight_profiles(self) -> None:
        p = profiles.load()
        self.assertEqual(
            list(p),
            ["lan", "good-wifi", "4g", "3g", "edge", "lossy-wifi", "flapping", "switch"],
        )
        self.assertEqual((p["4g"].down.rate_kbit, p["4g"].up.rate_kbit), (20_000, 5_000))
        self.assertAlmostEqual(p["lossy-wifi"].down.mean_loss_pct(), 8.0, places=1)
        self.assertEqual(p["flapping"].down, p["4g"].down)
        self.assertIsNone(p["lan"].down.netem_args())
        self.assertIn("100%", " ".join(p["lan"].down.netem_args(blackhole=True)))

    def test_jitter_never_reorders(self) -> None:
        for prof in profiles.load().values():
            args = prof.down.netem_args() or []
            if prof.down.jitter_ms:
                self.assertIn("rate", args, prof.name)

    def test_scaling_and_caps(self) -> None:
        p = profiles.load()
        pl, _ = payloads.sized("incompressible", p["lan"], scale=1 / 16, max_secs=None)
        self.assertEqual(pl.amount, 64 << 20)
        pl, note = payloads.sized("incompressible", p["edge"], scale=1, max_secs=10)
        self.assertLessEqual(pl.amount, 250_000 + 65536 + payloads.LEAF)
        self.assertIn("capped", note)


if __name__ == "__main__":
    unittest.main()
