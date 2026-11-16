#!/usr/bin/env python3
"""Synk download site: render index.html and keep downloads/manifest.json.

Python 3 standard library only. Used by site/deploy.sh (GitHub Actions) and by
`just site-preview`. Layout on the server (/srv/synk-site):

    index.html  site.css  site.js  fonts/  screenshot-*.png
    favicon.svg  favicon-32.png  apple-touch-icon.png  logo.svg
    downloads/manifest.json
    downloads/<version>/Synk-<version>-macos-arm64.zip
    downloads/<version>/Synk-<version>-android.apk

Subcommands:
    add       add (or replace) a version in a manifest from its two files, prune to --keep
    drop      remove versions from a manifest
    versions  print the versions a manifest keeps, newest first
    render    write index.html, site.css, site.js, fonts/, icons for the newest version
"""

from __future__ import annotations

import argparse
import hashlib
import html
import json
import re
import shutil
import sys
from datetime import date as Date
from pathlib import Path

SITE_DIR = Path(__file__).resolve().parent
KEEP = 5
SCHEMA = 1

# Strict x.y.z: versions end up in paths and rsync filter rules.
VERSION_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
DATE_RE = re.compile(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")

# Platform key -> file name pattern, in the page's fixed order.
PLATFORMS = {
    "mac": "Synk-{version}-macos-arm64.zip",
    "android": "Synk-{version}-android.apk",
}

MONTHS = ("Jan", "Feb", "Mar", "Apr", "May", "Jun",
          "Jul", "Aug", "Sep", "Oct", "Nov", "Dec")

# Files copied next to index.html. Fonts: only the weights site.css uses.
STATIC_FILES = ("site.css", "site.js")
# Rendered from assets/brand/ by scripts/brand/render-icons.sh; copied as they are.
BRAND_FILES = ("favicon.svg", "favicon-32.png", "apple-touch-icon.png", "logo.svg")
FONT_FILES = (
    "Inter-Regular.ttf",
    "Inter-SemiBold.ttf",
    "Inter-OFL.txt",
    "IBMPlexMono-400.woff2",
    "IBMPlexMono-500.woff2",
    "IBMPlexMono-OFL.txt",
)
# Screenshots from the app's golden tests (app/test/screens/goldens/screens/conversation_online_*).
IMAGE_FILES = ("screenshot-desktop.png", "screenshot-phone.png")


class SiteError(Exception):
    """Bad input (manifest, version, files); the message says what."""


# --- versions, sizes, dates ---------------------------------------------------


def check_version(version: str) -> str:
    if not isinstance(version, str) or not VERSION_RE.match(version):
        raise SiteError(f"version {version!r} is not x.y.z")
    return version


def version_key(version: str) -> tuple[int, int, int]:
    major, minor, patch = (int(p) for p in check_version(version).split("."))
    return (major, minor, patch)


def file_name(platform: str, version: str) -> str:
    return PLATFORMS[platform].format(version=version)


def check_date(value: str) -> str:
    if not isinstance(value, str) or not DATE_RE.match(value):
        raise SiteError(f"date {value!r} is not YYYY-MM-DD")
    try:
        Date.fromisoformat(value)  # rejects 2026-02-30
    except ValueError as e:
        raise SiteError(f"date {value!r}: {e}") from e
    return value


def format_date(value: str) -> str:
    """2026-11-15 -> 15 Nov 2026 (no locale dependence)."""
    d = Date.fromisoformat(check_date(value))
    return f"{d.day} {MONTHS[d.month - 1]} {d.year}"


def format_size(size: int) -> str:
    """Decimal megabytes, like Finder and Android: 38 MB, 4.2 MB, 512 KB."""
    if size >= 10_000_000:
        return f"{round(size / 1_000_000)} MB"
    if size >= 1_000_000:
        return f"{size / 1_000_000:.1f} MB"
    if size >= 1_000:
        return f"{round(size / 1_000)} KB"
    return f"{size} B"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


# --- manifest -------------------------------------------------------------------


def empty_manifest() -> dict:
    return {"schema": SCHEMA, "versions": []}


def validate_manifest(manifest: dict) -> dict:
    """Check every field the page and deploy.sh rely on; raise SiteError if wrong."""
    if not isinstance(manifest, dict) or manifest.get("schema") != SCHEMA:
        raise SiteError(f"manifest schema must be {SCHEMA}")
    versions = manifest.get("versions")
    if not isinstance(versions, list):
        raise SiteError("manifest versions must be a list")
    seen = set()
    for entry in versions:
        if not isinstance(entry, dict):
            raise SiteError("manifest entry must be an object")
        version = check_version(entry.get("version"))
        if version in seen:
            raise SiteError(f"manifest lists {version} twice")
        seen.add(version)
        check_date(entry.get("date"))
        files = entry.get("files")
        if not isinstance(files, dict) or set(files) != set(PLATFORMS):
            raise SiteError(f"{version}: files must be exactly {sorted(PLATFORMS)}")
        for platform, info in files.items():
            if not isinstance(info, dict):
                raise SiteError(f"{version}/{platform}: not an object")
            if info.get("name") != file_name(platform, version):
                raise SiteError(f"{version}/{platform}: unexpected file name")
            size = info.get("size")
            if not isinstance(size, int) or isinstance(size, bool) or size <= 0:
                raise SiteError(f"{version}/{platform}: size must be a positive integer")
            if not isinstance(info.get("sha256"), str) or not SHA256_RE.match(info["sha256"]):
                raise SiteError(f"{version}/{platform}: sha256 must be 64 lower-case hex")
    return manifest


def load_manifest(path: Path | None) -> dict:
    """The manifest at `path`, or an empty one if there is no such file."""
    if path is None or not path.exists():
        return empty_manifest()
    try:
        manifest = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        raise SiteError(f"cannot read manifest {path}: {e}") from e
    return validate_manifest(manifest)


def sorted_versions(manifest: dict) -> list[dict]:
    return sorted(manifest["versions"], key=lambda e: version_key(e["version"]), reverse=True)


def add_version(manifest: dict, entry: dict, keep: int = KEEP) -> tuple[dict, list[str]]:
    """New manifest with `entry` added (replacing the same version), newest first,
    pruned to `keep` versions. Returns (manifest, pruned versions)."""
    if keep < 1:
        raise SiteError("keep must be at least 1")
    others = [e for e in manifest["versions"] if e["version"] != entry["version"]]
    result = validate_manifest({"schema": SCHEMA, "versions": others + [entry]})
    ordered = sorted_versions(result)
    pruned = [e["version"] for e in ordered[keep:]]
    return {"schema": SCHEMA, "versions": ordered[:keep]}, pruned


def drop_versions(manifest: dict, versions: list[str]) -> dict:
    """New manifest without `versions` (e.g. whose files are gone from the server)."""
    gone = {check_version(v) for v in versions}
    return {"schema": SCHEMA,
            "versions": [e for e in sorted_versions(manifest) if e["version"] not in gone]}


def entry_from_files(version: str, release_date: str, assets: Path) -> dict:
    """A manifest entry from the two release files in `assets`."""
    check_version(version)
    files = {}
    for platform in PLATFORMS:
        path = assets / file_name(platform, version)
        if not path.is_file():
            raise SiteError(f"missing {path}")
        files[platform] = {
            "name": path.name,
            "size": path.stat().st_size,
            "sha256": sha256_file(path),
        }
    return {"version": version, "date": check_date(release_date), "files": files}


def write_json(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")


# --- changelog ------------------------------------------------------------------

# release-please headings: "## [0.2.1](compare-url) (2026-11-15)" or "## 0.1.0 (2026-11-13)".
RELEASE_HEADING_RE = re.compile(
    r"^##\s+\[?v?(?P<version>[0-9]+\.[0-9]+\.[0-9]+)\]?(?:\([^)]*\))?"
    r"(?:\s+\((?P<date>[0-9]{4}-[0-9]{2}-[0-9]{2})\))?"
)
COMMIT_LINK_RE = re.compile(r"\s*\(\[[0-9a-f]{7,40}\]\([^)]*\)\)")
CLOSES_RE = re.compile(r",?\s*closes\s+(?:\[#[0-9]+\]\([^)]*\)|#[0-9]+)(?:\s*,\s*(?:\[#[0-9]+\]\([^)]*\)|#[0-9]+))*",
                       re.IGNORECASE)
LINK_RE = re.compile(r"\[([^\]]*)\]\([^)]*\)")
BULLET_RE = re.compile(r"^\s*[*-]\s+(.*)$")


def clean_item(text: str) -> str:
    """Markdown changelog line -> plain text: no commit or issue links, no emphasis."""
    text = COMMIT_LINK_RE.sub("", text)
    text = CLOSES_RE.sub("", text)
    text = LINK_RE.sub(r"\1", text)
    text = text.replace("**", "").replace("`", "")
    return " ".join(text.split())


def extract_changelog(text: str, version: str) -> tuple[str | None, list[tuple[str, list[str]]]]:
    """The date and sections of `version`'s CHANGELOG.md entry.

    Returns (date or None, [(heading, [items])]); (None, []) if there is no entry."""
    check_version(version)
    release_date = None
    sections: list[tuple[str, list[str]]] = []
    inside = False
    for line in text.splitlines():
        if line.startswith("## "):
            if inside:
                break
            m = RELEASE_HEADING_RE.match(line)
            if m and m.group("version") == version:
                inside = True
                release_date = m.group("date")
            continue
        if not inside:
            continue
        if line.startswith("### "):
            sections.append((clean_item(line[4:]), []))
            continue
        if not line.strip():
            continue
        bullet = BULLET_RE.match(line)
        if not sections:
            sections.append(("Changes", []))
        items = sections[-1][1]
        if bullet:
            items.append(clean_item(bullet.group(1)))
        elif items:
            # A wrapped continuation of the previous item.
            items[-1] = clean_item(items[-1] + " " + line)
    sections = [(heading, [i for i in items if i]) for heading, items in sections]
    return release_date, [(h, items) for h, items in sections if items]


# --- rendering ------------------------------------------------------------------

PLACEHOLDER_RE = re.compile(r"\{\{\s*([a-z0-9_]+)\s*\}\}")


def fill(template: str, values: dict[str, str]) -> str:
    """Replace {{name}}; every placeholder must have a value (no silent blanks)."""
    missing = sorted({m.group(1) for m in PLACEHOLDER_RE.finditer(template)} - set(values))
    if missing:
        raise SiteError(f"template placeholders without a value: {', '.join(missing)}")
    return PLACEHOLDER_RE.sub(lambda m: values[m.group(1)], template)


def esc(value: str) -> str:
    return html.escape(str(value), quote=True)


def download_href(version: str, name: str) -> str:
    # Relative: index.html is served at "/" (and opens from disk in the preview).
    return f"downloads/{version}/{name}"


# Conventional Commit section heading (as release-please writes it) -> row tag.
CHANGE_TAGS = {
    "features": ("NEW", "new"),
    "bug fixes": ("FIX", "fix"),
    "performance improvements": ("PERF", "perf"),
    "⚠ breaking changes": ("BREAKING", "breaking"),
}


def change_tag(heading: str) -> tuple[str, str]:
    """(label, css class suffix) for a changelog section heading; CHANGE if unknown."""
    return CHANGE_TAGS.get(heading.strip().lower(), ("CHANGE", "change"))


def render_changelog(version: str, sections: list[tuple[str, list[str]]]) -> str:
    if not sections:
        return ""
    out = [
        '<section class="changes" aria-labelledby="changes-title">',
        f'<h2 class="label" id="changes-title">Changes in {esc(version)}</h2>',
        '<ul class="rows">',
    ]
    # CHANGELOG.md has one date per release, not per entry, so rows carry no date.
    for heading, items in sections:
        label, kind = change_tag(heading)
        out.extend(
            f'<li><span class="tag tag-{kind}">{label}</span><span>{esc(item)}</span></li>'
            for item in items
        )
    out.append("</ul>")
    out.append("</section>")
    return "\n".join(out)


def render_earlier(entries: list[dict]) -> str:
    if not entries:
        return ""
    out = [
        '<section class="earlier" aria-labelledby="earlier-title">',
        '<h2 class="label" id="earlier-title">Earlier versions</h2>',
        '<ul class="rows">',
    ]
    for entry in entries:
        version = esc(entry["version"])
        mac = entry["files"]["mac"]["name"]
        android = entry["files"]["android"]["name"]
        out.append(
            "<li>"
            f'<span class="mono">{version}</span>'
            f'<span class="when mono">{esc(format_date(entry["date"]))}</span>'
            '<span class="links">'
            f'<a href="{esc(download_href(entry["version"], mac))}" download '
            f'aria-label="Synk {version} for Mac">Mac</a>'
            f'<a href="{esc(download_href(entry["version"], android))}" download '
            f'aria-label="Synk {version} for Android">Android</a>'
            "</span></li>"
        )
    out.append("</ul>")
    out.append("</section>")
    return "\n".join(out)


def short_hash(path: Path) -> str:
    return sha256_file(path)[:12]


def render_page(template: str, manifest: dict, changelog_text: str,
                asset_hashes: dict[str, str]) -> str:
    """index.html for the newest version in `manifest`."""
    entries = sorted_versions(validate_manifest(manifest))
    if not entries:
        raise SiteError("manifest has no versions to show")
    current, earlier = entries[0], entries[1:KEEP]
    version = current["version"]
    _, sections = extract_changelog(changelog_text, version)
    if not sections:
        print(f"warning: no CHANGELOG.md entry for {version}; the changes list is left out",
              file=sys.stderr)
    values = {
        "version": esc(version),
        "date": esc(format_date(current["date"])),
        "css_hash": esc(asset_hashes["site.css"]),
        "js_hash": esc(asset_hashes["site.js"]),
        "changelog": render_changelog(version, sections),
        "earlier": render_earlier(earlier),
    }
    for platform, info in current["files"].items():
        values[f"{platform}_href"] = esc(download_href(version, info["name"]))
        values[f"{platform}_name"] = esc(info["name"])
        values[f"{platform}_size"] = esc(format_size(info["size"]))
        values[f"{platform}_sha256"] = esc(info["sha256"])
        values[f"{platform}_sha_short"] = esc(info["sha256"][:12])
    return fill(template, values)


def render_site(manifest: dict, changelog_text: str, out: Path,
                site_dir: Path = SITE_DIR) -> Path:
    """Write index.html, site.css, site.js, fonts/, and the icons into `out`."""
    out.mkdir(parents=True, exist_ok=True)
    (out / "fonts").mkdir(exist_ok=True)
    hashes = {}
    for name in STATIC_FILES:
        shutil.copyfile(site_dir / name, out / name)
        hashes[name] = short_hash(site_dir / name)
    for name in FONT_FILES:
        shutil.copyfile(site_dir / "fonts" / name, out / "fonts" / name)
    for name in (*BRAND_FILES, *IMAGE_FILES):
        shutil.copyfile(site_dir / name, out / name)
    template = (site_dir / "template.html").read_text(encoding="utf-8")
    page = render_page(template, manifest, changelog_text, hashes)
    index = out / "index.html"
    index.write_text(page, encoding="utf-8")
    return index


# --- command line -----------------------------------------------------------------


def cmd_add(args: argparse.Namespace) -> None:
    manifest = load_manifest(args.manifest)
    release_date = args.date
    if not release_date and args.changelog:
        release_date, _ = extract_changelog(args.changelog.read_text(encoding="utf-8"),
                                            args.version)
    if not release_date:
        release_date = Date.today().isoformat()
    entry = entry_from_files(args.version, release_date, args.assets)
    manifest, pruned = add_version(manifest, entry, args.keep)
    write_json(args.manifest, manifest)
    for version in pruned:
        print(version)


def cmd_drop(args: argparse.Namespace) -> None:
    manifest = load_manifest(args.manifest)
    write_json(args.manifest, drop_versions(manifest, args.versions))


def cmd_versions(args: argparse.Namespace) -> None:
    for entry in sorted_versions(load_manifest(args.manifest)):
        print(entry["version"])


def cmd_render(args: argparse.Namespace) -> None:
    if not args.manifest.exists():
        raise SiteError(f"no manifest at {args.manifest}")
    manifest = load_manifest(args.manifest)
    index = render_site(manifest, args.changelog.read_text(encoding="utf-8"), args.out)
    print(index)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)

    add = sub.add_parser("add", help="add a version's files to a manifest and prune it")
    add.add_argument("--manifest", type=Path, required=True,
                     help="manifest.json to update (created if missing)")
    add.add_argument("--version", required=True)
    add.add_argument("--assets", type=Path, required=True,
                     help="directory holding the version's two files")
    add.add_argument("--date", help="release date YYYY-MM-DD (default: CHANGELOG.md, else today)")
    add.add_argument("--changelog", type=Path, help="CHANGELOG.md to read the date from")
    add.add_argument("--keep", type=int, default=KEEP)
    add.set_defaults(func=cmd_add)

    drop = sub.add_parser("drop", help="remove versions from a manifest")
    drop.add_argument("--manifest", type=Path, required=True)
    drop.add_argument("versions", nargs="+")
    drop.set_defaults(func=cmd_drop)

    versions = sub.add_parser("versions", help="print the manifest's versions, newest first")
    versions.add_argument("--manifest", type=Path, required=True)
    versions.set_defaults(func=cmd_versions)

    render = sub.add_parser("render", help="render the site for the newest version")
    render.add_argument("--manifest", type=Path, required=True)
    render.add_argument("--changelog", type=Path, required=True)
    render.add_argument("--out", type=Path, required=True)
    render.set_defaults(func=cmd_render)

    args = parser.parse_args(argv)
    try:
        args.func(args)
    except SiteError as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
