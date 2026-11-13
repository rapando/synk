"""Results files (JSON + markdown), medians per cell, and `compare`."""

from __future__ import annotations

import json
import statistics
from pathlib import Path

from .payloads import human_bytes

SCHEMA = 1

# key, column title, better, absolute noise floor for compare
METRICS: list[tuple[str, str, str, float]] = [
    ("goodput_mbit", "goodput Mbit/s", "higher", 0.05),
    ("goodput_pct", "% of rate", "higher", 2.0),
    ("ttfb_s", "TTFB s", "lower", 0.25),
    ("total_s", "total s", "lower", 0.5),
    ("resent_bytes", "re-sent B", "lower", 262144),
    ("resume_s_max", "resume s (max)", "lower", 1.0),
    ("rss_send_mib", "RSS send MiB", "lower", 4.0),
    ("rss_recv_mib", "RSS recv MiB", "lower", 4.0),
    ("cpu_send_s", "CPU send s", "lower", 0.3),
    ("cpu_recv_s", "CPU recv s", "lower", 0.3),
    ("wire_ratio", "wire/payload", "lower", 0.02),
    ("compression_ratio", "zstd wire/raw", "lower", 0.02),
]
TABLE_COLS = ["goodput_mbit", "goodput_pct", "ttfb_s", "total_s", "resent_bytes",
              "resume_s_max", "rss_send_mib", "rss_recv_mib", "cpu_send_s", "cpu_recv_s",
              "wire_ratio", "compression_ratio"]


def cell_key(r: dict) -> tuple:
    return (r["profile"], r["payload"], r["route"], r.get("data_direction", "down"))


def summarize(runs: list[dict]) -> list[dict]:
    """Medians per (profile, payload, route, direction) over the successful runs."""
    cells: dict[tuple, list[dict]] = {}
    for r in runs:
        cells.setdefault(cell_key(r), []).append(r)
    out = []
    for key, rs in cells.items():
        ok = [r for r in rs if r.get("ok")]
        c = {
            "profile": key[0], "payload": key[1], "route": key[2], "data_direction": key[3],
            "bytes": rs[0].get("bytes"), "payload_label": rs[0].get("payload_label"),
            "files": rs[0].get("files"), "n": len(rs), "ok": len(ok),
            "profile_digest": rs[0].get("profile_digest"),
            "capacity_mbit": rs[0].get("capacity_mbit"),
            "fail_reasons": sorted({x for r in rs for x in r.get("fail_reasons", [])})[:6],
            "routes": sorted({x for r in rs for x in r.get("routes", [])}),
        }
        for key_m, *_ in METRICS:
            vals = [r[key_m] for r in ok if r.get(key_m) is not None]
            c[key_m] = round(statistics.median(vals), 3) if vals else None
        out.append(c)
    return out


def _fmt(key: str, v) -> str:
    if v is None:
        return "–"
    if key == "resent_bytes":
        return human_bytes(v) if v else "0"
    if key in ("goodput_pct",):
        return f"{v:.0f}%"
    if isinstance(v, float):
        return f"{v:.2f}" if abs(v) < 100 else f"{v:.0f}"
    return str(v)


def markdown(doc: dict) -> str:
    lines = [f"# Synk network results — {doc.get('kind', 'matrix')}", ""]
    lines.append(f"- commit `{doc.get('commit')}`, source tree `{doc.get('tree')}` "
                 f"(image `{doc.get('image')}`, built from {doc.get('image_src')})")
    lines.append(f"- started {doc.get('started_at')}, finished {doc.get('finished_at')}")
    o = doc.get("options", {})
    if o:
        lines.append("- options: " + ", ".join(f"{k}={v}" for k, v in o.items()))
    t = doc.get("tuning", {})
    if t:
        lines.append(f"- tuning: `{json.dumps(t, sort_keys=True)}`")
    h = doc.get("host", {})
    if h:
        lines.append("- host: " + ", ".join(f"{k} {v}" for k, v in h.items()))
    e = doc.get("environment", {})
    if e:
        lines.append("- topology: " + ", ".join(f"{k} {v}" for k, v in e.items()))
    lines.append("- medians over the successful runs of each cell; `ok` = successful / runs")
    lines.append("")
    cells = doc.get("cells", [])
    for route in sorted({c["route"] for c in cells}):
        lines.append(f"## Route: {route}")
        lines.append("")
        head = ["profile", "payload", "size", "ok"] + [m[1] for m in METRICS if m[0] in TABLE_COLS]
        lines.append("| " + " | ".join(head) + " |")
        lines.append("|" + "---|" * len(head))
        for c in sorted(
            (c for c in cells if c["route"] == route),
            key=lambda c: (_order(doc, c["profile"]), c["payload"]),
        ):
            row = [c["profile"], c["payload"], c.get("payload_label") or human_bytes(c["bytes"] or 0),
                   f"{c['ok']}/{c['n']}"]
            row += [_fmt(k, c.get(k)) for k, *_ in METRICS if k in TABLE_COLS]
            lines.append("| " + " | ".join(row) + " |")
        lines.append("")
        fails = [c for c in cells if c["route"] == route and c["ok"] < c["n"]]
        if fails:
            lines.append("Failures:")
            lines.append("")
            for c in fails:
                lines.append(f"- {c['profile']} / {c['payload']}: {c['n'] - c['ok']} of {c['n']} failed — "
                             + "; ".join(c["fail_reasons"]))
            lines.append("")
    skipped = doc.get("skipped", [])
    if skipped:
        lines.append("## Not run")
        lines.append("")
        for s in skipped:
            lines.append(f"- {s}")
        lines.append("")
    faults = doc.get("faults", [])
    if faults:
        lines.append("## Fault cases")
        lines.append("")
        lines.append("| # | case | status | re-sent / bound | resume s | detail |")
        lines.append("|---|---|---|---|---|---|")
        for f in faults:
            rb = "–"
            if f.get("resent_bytes") is not None:
                rb = f"{human_bytes(f['resent_bytes']) if f['resent_bytes'] else '0'} / {human_bytes(f.get('resent_bound_bytes') or 0)}"
            lines.append(
                f"| {f['case']} | {f['name']} | {f['status']} | {rb} | {_fmt('resume_s_max', f.get('resume_s_max'))} | "
                + (f.get("detail") or "").replace("|", "/") + " |"
            )
        lines.append("")
    notes = doc.get("notes", [])
    if notes:
        lines.append("## Notes")
        lines.append("")
        lines += [f"- {n}" for n in notes]
        lines.append("")
    return "\n".join(lines)


def _order(doc: dict, profile: str) -> int:
    names = list(doc.get("profiles", {}))
    return names.index(profile) if profile in names else 99


def write(doc: dict, out_dir: Path) -> tuple[Path, Path]:
    out_dir.mkdir(parents=True, exist_ok=True)
    doc["schema"] = SCHEMA
    if "runs" in doc:
        doc["cells"] = summarize(doc["runs"])
    j = out_dir / "results.json"
    j.write_text(json.dumps(doc, indent=2) + "\n")
    md = out_dir / "results.md"
    md.write_text(markdown(doc))
    return j, md


def load(path: Path) -> dict:
    p = Path(path)
    if p.is_dir():
        p = p / "results.json"
    return json.loads(p.read_text())


def compare(a: dict, b: dict, tolerance: float = 0.10) -> tuple[str, int]:
    """Markdown diff of two results files; returns (text, number of regressions).

    A regression is any cell metric that got worse by more than `tolerance` (relative)
    and more than the metric's noise floor, or a cell with fewer successful runs. Every
    regression is listed, whatever the average did."""
    ca = {cell_key(c): c for c in a.get("cells", [])}
    cb = {cell_key(c): c for c in b.get("cells", [])}
    lines = [
        "# Compare",
        "",
        f"- A: commit `{a.get('commit')}` {a.get('image_src')} ({a.get('started_at')}), tuning `{json.dumps(a.get('tuning', {}), sort_keys=True)}`",
        f"- B: commit `{b.get('commit')}` {b.get('image_src')} ({b.get('started_at')}), tuning `{json.dumps(b.get('tuning', {}), sort_keys=True)}`",
        f"- tolerance {tolerance:.0%} relative, plus a per-metric noise floor; medians per cell",
        "",
    ]
    regressions: list[str] = []
    improvements = 0
    gp_changes = []
    rows = []
    not_comparable = []
    for key in sorted(set(ca) | set(cb)):
        x, y = ca.get(key), cb.get(key)
        name = " / ".join(key[:3]) + ("" if key[3] == "down" else f" ({key[3]})")
        if x is None or y is None:
            not_comparable.append(f"{name}: only in {'B' if x is None else 'A'}")
            continue
        if x.get("bytes") != y.get("bytes") or (
            x.get("profile_digest") and y.get("profile_digest") and x["profile_digest"] != y["profile_digest"]
        ):
            not_comparable.append(f"{name}: payload size or profile definition differs")
            continue
        if y["ok"] * x["n"] < x["ok"] * y["n"]:
            regressions.append(f"{name}: successful runs {x['ok']}/{x['n']} → {y['ok']}/{y['n']}")
        cells = []
        for k, title, better, floor in METRICS:
            va, vb = x.get(k), y.get(k)
            if va is None or vb is None:
                cells.append(f"{_fmt(k, va)} → {_fmt(k, vb)}")
                continue
            delta = vb - va
            rel = delta / va if va else (0.0 if delta == 0 else float("inf"))
            worse = (delta < 0) if better == "higher" else (delta > 0)
            flag = ""
            if abs(delta) > floor and abs(rel) > tolerance:
                if worse:
                    flag = " ⚠"
                    regressions.append(
                        f"{name}: {title} {_fmt(k, va)} → {_fmt(k, vb)} ({rel:+.0%})"
                    )
                else:
                    flag = " ✓"
                    improvements += 1
            if k == "goodput_mbit" and va:
                gp_changes.append(rel)
            cells.append(f"{_fmt(k, va)} → {_fmt(k, vb)}{flag}")
        rows.append((name, f"{x['ok']}/{x['n']} → {y['ok']}/{y['n']}", cells))
    head = ["cell", "ok"] + [m[1] for m in METRICS]
    lines.append("| " + " | ".join(head) + " |")
    lines.append("|" + "---|" * len(head))
    for name, ok, cells in rows:
        lines.append("| " + " | ".join([name, ok] + cells) + " |")
    lines.append("")
    few = [" / ".join(k[:3]) for k in sorted(set(ca) & set(cb)) if min(ca[k]["n"], cb[k]["n"]) < 3]
    if few:
        lines.append(f"Note: {len(few)} cell(s) have fewer than 3 runs on one side; the skill asks for "
                     "medians of at least 3 before any claim.")
        lines.append("")
    if gp_changes:
        lines.append(f"Mean goodput change over comparable cells: {statistics.mean(gp_changes):+.1%} "
                     f"({len(gp_changes)} cells); improvements flagged: {improvements}.")
        lines.append("")
    if not_comparable:
        lines.append("Not comparable:")
        lines += [f"- {n}" for n in not_comparable]
        lines.append("")
    if regressions:
        lines.append(f"## REGRESSIONS ({len(regressions)})")
        lines.append("")
        lines += [f"- REGRESSION {r}" for r in regressions]
    else:
        lines.append("No regression beyond the tolerance.")
    lines.append("")
    return "\n".join(lines), len(regressions)
