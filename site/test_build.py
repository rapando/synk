"""Tests for site/build.py (stdlib unittest): python3 -m unittest discover -s site"""

import contextlib
import hashlib
import io
import json
import tempfile
import unittest
from pathlib import Path

import build

CHANGELOG = """# Changelog

## [0.3.0](https://github.com/o/r/compare/v0.2.1...v0.3.0) (2026-12-01)


### ⚠ BREAKING CHANGES

* **server:** drop the old login ([abc1234](https://github.com/o/r/commit/abc1234))

### Features

* **app:** show <script>alert(1)</script> & "quotes" safely ([def5678](https://github.com/o/r/commit/def5678)), closes [#12](https://github.com/o/r/issues/12)
* a long line that
  wraps onto the next line ([1234567](https://github.com/o/r/commit/1234567))
* see [the docs](https://example.com/docs) for `synk-cli`

## [0.2.1](https://github.com/o/r/compare/v0.2.0...v0.2.1) (2026-11-15)


### Bug Fixes

* **app:** end-to-end tests and fixes ([3ae93b1](https://github.com/o/r/commit/3ae93b131186294a35be2e80a1e1fbb5ce06ab5a))

## 0.1.0 (2026-11-13)

### Features

* first ([cda01f6](https://github.com/o/r/commit/cda01f6))
"""


def entry(version, date="2026-11-15", size=1000):
    return {
        "version": version,
        "date": date,
        "files": {
            platform: {
                "name": build.file_name(platform, version),
                "size": size,
                "sha256": "a" * 64,
            }
            for platform in build.PLATFORMS
        },
    }


class ChangelogTest(unittest.TestCase):
    def test_extracts_sections_without_links(self):
        date, sections = build.extract_changelog(CHANGELOG, "0.3.0")
        self.assertEqual(date, "2026-12-01")
        self.assertEqual([h for h, _ in sections], ["⚠ BREAKING CHANGES", "Features"])
        self.assertEqual(sections[0][1], ["server: drop the old login"])
        features = sections[1][1]
        self.assertEqual(features[0], 'app: show <script>alert(1)</script> & "quotes" safely')
        self.assertEqual(features[1], "a long line that wraps onto the next line")
        self.assertEqual(features[2], "see the docs for synk-cli")
        for _, items in sections:
            for item in items:
                self.assertNotIn("http", item)
                self.assertNotIn("](", item)

    def test_stops_at_next_release(self):
        date, sections = build.extract_changelog(CHANGELOG, "0.2.1")
        self.assertEqual(date, "2026-11-15")
        self.assertEqual(sections, [("Bug Fixes", ["app: end-to-end tests and fixes"])])

    def test_heading_without_compare_link(self):
        date, sections = build.extract_changelog(CHANGELOG, "0.1.0")
        self.assertEqual(date, "2026-11-13")
        self.assertEqual(sections, [("Features", ["first"])])

    def test_missing_version(self):
        self.assertEqual(build.extract_changelog(CHANGELOG, "9.9.9"), (None, []))

    def test_real_changelog_has_current_version(self):
        root = Path(__file__).resolve().parent.parent
        manifest = json.loads((root / ".release-please-manifest.json").read_text())
        date, sections = build.extract_changelog(
            (root / "CHANGELOG.md").read_text(encoding="utf-8"), manifest["."])
        self.assertIsNotNone(date)
        self.assertTrue(sections)

    def test_changelog_html_is_escaped(self):
        _, sections = build.extract_changelog(CHANGELOG, "0.3.0")
        out = build.render_changelog("0.3.0", sections)
        self.assertNotIn("<script>", out)
        self.assertIn("&lt;script&gt;alert(1)&lt;/script&gt; &amp; &quot;quotes&quot;", out)
        self.assertIn('<span class="tag tag-new">NEW</span>', out)

    def test_change_tags(self):
        self.assertEqual(build.change_tag("Features"), ("NEW", "new"))
        self.assertEqual(build.change_tag("Bug Fixes"), ("FIX", "fix"))
        self.assertEqual(build.change_tag("⚠ BREAKING CHANGES"), ("BREAKING", "breaking"))
        self.assertEqual(build.change_tag("Performance Improvements"), ("PERF", "perf"))
        self.assertEqual(build.change_tag("Reverts"), ("CHANGE", "change"))
        self.assertEqual(build.change_tag("<b>"), ("CHANGE", "change"))


class ManifestTest(unittest.TestCase):
    def test_add_sorts_newest_first_by_semver(self):
        manifest = build.empty_manifest()
        for v in ["0.9.0", "0.10.0", "0.2.1"]:
            manifest, pruned = build.add_version(manifest, entry(v))
            self.assertEqual(pruned, [])
        self.assertEqual([e["version"] for e in manifest["versions"]],
                         ["0.10.0", "0.9.0", "0.2.1"])

    def test_prunes_to_keep(self):
        manifest = build.empty_manifest()
        pruned_all = []
        for v in ["0.1.0", "0.2.0", "0.2.1", "0.3.0", "0.4.0", "1.0.0"]:
            manifest, pruned = build.add_version(manifest, entry(v))
            pruned_all += pruned
        self.assertEqual(pruned_all, ["0.1.0"])
        self.assertEqual([e["version"] for e in manifest["versions"]],
                         ["1.0.0", "0.4.0", "0.3.0", "0.2.1", "0.2.0"])

    def test_readding_a_version_replaces_it(self):
        manifest, _ = build.add_version(build.empty_manifest(), entry("0.2.1", size=1))
        manifest, _ = build.add_version(manifest, entry("0.2.1", size=2))
        self.assertEqual(len(manifest["versions"]), 1)
        self.assertEqual(manifest["versions"][0]["files"]["mac"]["size"], 2)

    def test_adding_an_old_version_prunes_it_when_full(self):
        manifest = build.empty_manifest()
        for v in ["0.2.0", "0.3.0", "0.4.0", "0.5.0", "0.6.0"]:
            manifest, _ = build.add_version(manifest, entry(v))
        manifest, pruned = build.add_version(manifest, entry("0.1.0"))
        self.assertEqual(pruned, ["0.1.0"])
        self.assertNotIn("0.1.0", [e["version"] for e in manifest["versions"]])

    def test_drop_versions(self):
        manifest = build.empty_manifest()
        for v in ["0.1.0", "0.2.0", "0.2.1"]:
            manifest, _ = build.add_version(manifest, entry(v))
        manifest = build.drop_versions(manifest, ["0.2.0", "9.9.9"])
        self.assertEqual([e["version"] for e in manifest["versions"]], ["0.2.1", "0.1.0"])
        with self.assertRaises(build.SiteError):
            build.drop_versions(manifest, ["../x"])

    def test_rejects_bad_input(self):
        bad_versions = ["1.2", "v1.2.3", "1.2.3-dev", "01.2.3", "1.2.3/../x", "../1.2.3"]
        for v in bad_versions:
            with self.subTest(version=v), self.assertRaises(build.SiteError):
                build.add_version(build.empty_manifest(), entry(v))
        bad = entry("0.2.1")
        bad["files"]["mac"]["sha256"] = "A" * 64
        with self.assertRaises(build.SiteError):
            build.validate_manifest({"schema": 1, "versions": [bad]})
        bad = entry("0.2.1")
        bad["files"]["android"]["name"] = "../../evil.apk"
        with self.assertRaises(build.SiteError):
            build.validate_manifest({"schema": 1, "versions": [bad]})
        with self.assertRaises(build.SiteError):
            build.validate_manifest({"schema": 1, "versions": [entry("0.2.1", date="2026-02-30")]})

    def test_entry_from_files_and_cli(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            assets = tmp / "assets"
            assets.mkdir()
            (assets / "Synk-0.3.0-macos-arm64.zip").write_bytes(b"mac")
            (assets / "Synk-0.3.0-android.apk").write_bytes(b"android!")
            changelog = tmp / "CHANGELOG.md"
            changelog.write_text(CHANGELOG, encoding="utf-8")
            manifest_path = tmp / "manifest.json"
            existing = {"schema": 1, "versions": [entry(v) for v in
                                                  ["0.1.0", "0.2.0", "0.2.1", "0.2.2", "0.2.3"]]}
            manifest_path.write_text(json.dumps(existing))
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                code = build.main(["add", "--manifest", str(manifest_path), "--version", "0.3.0",
                                   "--assets", str(assets), "--changelog", str(changelog)])
            self.assertEqual(code, 0)
            self.assertEqual(out.getvalue().split(), ["0.1.0"])
            manifest = json.loads(manifest_path.read_text())
            newest = manifest["versions"][0]
            self.assertEqual(newest["version"], "0.3.0")
            self.assertEqual(newest["date"], "2026-12-01")
            self.assertEqual(newest["files"]["mac"]["size"], 3)
            self.assertEqual(newest["files"]["android"]["sha256"],
                             hashlib.sha256(b"android!").hexdigest())
            self.assertEqual(len(manifest["versions"]), 5)

    def test_missing_file_is_an_error(self):
        with tempfile.TemporaryDirectory() as tmp, self.assertRaises(build.SiteError):
            build.entry_from_files("0.3.0", "2026-12-01", Path(tmp))


class FormatTest(unittest.TestCase):
    def test_size(self):
        self.assertEqual(build.format_size(38_412_345), "38 MB")
        self.assertEqual(build.format_size(95_000_000), "95 MB")
        self.assertEqual(build.format_size(4_200_000), "4.2 MB")
        self.assertEqual(build.format_size(512_000), "512 KB")

    def test_date(self):
        self.assertEqual(build.format_date("2026-11-15"), "15 Nov 2026")
        self.assertEqual(build.format_date("2027-01-02"), "2 Jan 2027")


class RenderTest(unittest.TestCase):
    def test_page_fills_every_placeholder(self):
        manifest = {"schema": 1, "versions": [entry(v) for v in
                                              ["0.1.0", "0.2.0", "0.2.1", "0.3.0", "0.2.2"]]}
        with tempfile.TemporaryDirectory() as tmp:
            index = build.render_site(manifest, CHANGELOG, Path(tmp))
            page = index.read_text(encoding="utf-8")
            for name in ["site.css", "site.js", "fonts/Inter-Regular.ttf",
                         "fonts/Inter-OFL.txt", "fonts/IBMPlexMono-400.woff2",
                         "fonts/IBMPlexMono-500.woff2", "fonts/IBMPlexMono-OFL.txt",
                         *build.BRAND_FILES, *build.IMAGE_FILES]:
                self.assertTrue((Path(tmp) / name).is_file(), name)
        self.assertNotIn("{{", page)
        self.assertIn('<link rel="icon" href="/favicon.svg" type="image/svg+xml">', page)
        self.assertIn('<img class="logo" src="logo.svg"', page)
        self.assertIn('srcset="screenshot-phone.png"', page)
        self.assertIn('title="' + "a" * 64 + '"', page)
        self.assertIn(">aaaaaaaaaaaa…<", page)
        self.assertIn("v0.3.0</span><span class=\"release-date\"> · 15 Nov 2026", page)
        self.assertIn('href="downloads/0.3.0/Synk-0.3.0-macos-arm64.zip" download', page)
        self.assertIn("Changes in 0.3.0", page)
        self.assertNotIn("<script>alert", page)
        # Earlier versions: the next four, newest first.
        earlier = page[page.index("Earlier versions"):]
        self.assertLess(earlier.index("0.2.2"), earlier.index("0.2.1"))
        self.assertIn("downloads/0.1.0/Synk-0.1.0-android.apk", earlier)
        self.assertNotIn('href="downloads/0.3.0', earlier)

    def test_single_version_has_no_earlier_section(self):
        manifest = {"schema": 1, "versions": [entry("0.2.1")]}
        page = build.render_page("{{earlier}}|" + "".join(
            "{{%s}}" % k for k in ["version", "date", "css_hash", "js_hash", "changelog",
                                   "mac_href", "mac_name", "mac_size", "mac_sha256",
                                   "android_href", "android_name", "android_size",
                                   "android_sha256", "mac_sha_short", "android_sha_short"]),
            manifest, CHANGELOG, {"site.css": "x", "site.js": "y"})
        self.assertTrue(page.startswith("|"))

    def test_unknown_placeholder_fails(self):
        with self.assertRaises(build.SiteError):
            build.fill("{{nope}}", {})


if __name__ == "__main__":
    unittest.main()
