#!/usr/bin/env python3
"""Migration telemetry ledger for the zen-mcp Python -> Rust migration.

This is a local re-implementation of the telemetry CLI described by the
``migrate-to-rust`` skill (the skill bundle in this installation only ships
``SKILL.md``).  Every migration event -- timer buckets, codebase scans,
benchmark stages, test-heal iterations, A/B parity runs, opportunities and the
first-person story -- is appended to a single ``migration_telemetry.json``
ledger, and ``render-infographic`` turns that ledger into a self-contained HTML
report.

Usage
-----
    python3 scripts/telemetry.py init --telemetry migration_telemetry.json \
        --project-name zen-mcp --legacy-lang python
    python3 scripts/telemetry.py start-bucket --bucket discovery
    python3 scripts/telemetry.py scan-codebase --phase before --path /path/to/src
    python3 scripts/telemetry.py log-benchmark --stage legacy_baseline \
        --wall-ms 123.4 --peak-rss-mb 21.5
    python3 scripts/telemetry.py end-bucket --bucket discovery
    python3 scripts/telemetry.py render-infographic --out artifacts/migration_infographic.html

Only the Python standard library is used.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import html
import json
import os
import re
import statistics
import sys

DEFAULT_TELEMETRY = "migration_telemetry.json"
BUCKETS = ("discovery", "blueprint", "rewrite", "test_heal", "parity", "pgo_bench")
BENCH_STAGES = ("legacy_baseline", "safe_rust", "soa_simd", "pgo_lto")
SOURCE_SUFFIXES = {
    ".py", ".js", ".mjs", ".ts", ".rs", ".nix", ".c", ".cc", ".cpp", ".h",
    ".hpp", ".f90", ".java", ".go", ".sh",
}
COMMENT_PREFIXES = ("#", "//", "/*", "*", "--", ";")
HAZARD_PATTERNS = {
    "python": [
        (r"\bglobal\s+\w+", "module-level mutable state via global"),
        (r"threading\.(Condition|Event|Lock|Thread)", "manual thread synchronisation"),
        (r"\.wait\(", "blocking wait"),
        (r"except\s+Exception", "broad exception catch"),
        (r"urllib\.request", "raw network access"),
    ],
    "javascript": [
        (r"\bComponents\.classes\b", "privileged XPCOM access"),
        (r"\bCi\.nsI\w+", "privileged XPCOM interface"),
        (r"\beval\(", "eval"),
        (r"\bnew Function\(", "dynamic code"),
    ],
    "rust": [
        (r"\bunsafe\b", "unsafe block"),
        (r"\.unwrap\(\)", "panic-on-error unwrap"),
        (r"\.expect\(", "panic-on-error expect"),
    ],
}


# --------------------------------------------------------------------------- io


def _now() -> str:
    return _dt.datetime.now(_dt.timezone.utc).isoformat(timespec="seconds")


def load(path: str) -> dict:
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


def save(path: str, data: dict) -> None:
    data["updated_at"] = _now()
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as handle:
        json.dump(data, handle, indent=2, sort_keys=False)
        handle.write("\n")
    os.replace(tmp, path)


def _telemetry(args) -> str:
    return getattr(args, "telemetry", None) or DEFAULT_TELEMETRY


# -------------------------------------------------------------------- commands


def cmd_init(args) -> None:
    if os.path.exists(args.telemetry):
        print(f"telemetry already exists: {args.telemetry} (left untouched)")
        return
    data = {
        "schema_version": 1,
        "project": args.project_name,
        "legacy_lang": args.legacy_lang,
        "source_path": args.source_path,
        "workspace": os.path.abspath(os.getcwd()),
        "created_at": _now(),
        "updated_at": _now(),
        "buckets": {},
        "scan": {},
        "opportunities": [],
        "benchmarks": [],
        "test_runs": [],
        "parity_runs": [],
        "spotlight": None,
        "story": {"chapters": []},
    }
    save(args.telemetry, data)
    print(f"initialized telemetry: {args.telemetry}")


def cmd_start_bucket(args) -> None:
    data = load(args.telemetry)
    bucket = data["buckets"].setdefault(args.bucket, {"started_at": None, "ended_at": None, "seconds": 0.0})
    if bucket.get("started_at"):
        print(f"bucket {args.bucket} already running since {bucket['started_at']}")
        return
    bucket["started_at"] = _now()
    save(args.telemetry, data)
    print(f"started bucket: {args.bucket}")


def cmd_end_bucket(args) -> None:
    data = load(args.telemetry)
    bucket = data["buckets"].get(args.bucket)
    if not bucket or not bucket.get("started_at"):
        print(f"bucket {args.bucket} was never started")
        return
    start = _dt.datetime.fromisoformat(bucket["started_at"])
    end = _dt.datetime.now(_dt.timezone.utc)
    bucket["ended_at"] = end.isoformat(timespec="seconds")
    bucket["seconds"] = round(bucket.get("seconds", 0.0) + (end - start).total_seconds(), 1)
    bucket["started_at"] = None
    save(args.telemetry, data)
    print(f"ended bucket: {args.bucket} (+{bucket['seconds']}s total)")


def _iter_source_files(root: str, extensions):
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(d for d in dirnames if d not in {
            ".git", "node_modules", "target", "__pycache__", ".venv", "venv",
        })
        for name in sorted(filenames):
            suffix = os.path.splitext(name)[1]
            if extensions and suffix not in extensions:
                continue
            if not extensions and suffix not in SOURCE_SUFFIXES:
                continue
            yield os.path.join(dirpath, name)


def _scan_file(path: str, lang: str) -> dict:
    with open(path, encoding="utf-8", errors="replace") as handle:
        lines = handle.read().splitlines()
    code = comment = blank = 0
    depth = 0
    max_depth = 0
    func_lengths = []
    func_start = None
    in_block_comment = False
    hazards = []
    for number, line in enumerate(lines, start=1):
        stripped = line.strip()
        if not stripped:
            blank += 1
            continue
        is_comment = False
        if in_block_comment:
            is_comment = True
            if "*/" in stripped:
                in_block_comment = False
        elif stripped.startswith("/*"):
            is_comment = True
            if "*/" not in stripped:
                in_block_comment = True
        elif stripped.startswith(COMMENT_PREFIXES):
            is_comment = True
        if is_comment:
            comment += 1
            continue
        code += 1
        indent = len(line) - len(line.lstrip())
        depth = indent // (2 if lang in ("python", "javascript") else 4)
        max_depth = max(max_depth, depth)
        if re.match(r"\s*(def|async def|fn|function|class|impl|func)\b", line):
            if func_start is not None:
                func_lengths.append(number - func_start)
            func_start = number
        for pattern, label in HAZARD_PATTERNS.get(lang, []):
            if re.search(pattern, line):
                hazards.append({"line": number, "kind": label, "text": stripped[:120]})
    if func_start is not None:
        func_lengths.append(len(lines) - func_start)
    return {
        "path": path,
        "lines": len(lines),
        "code_lines": code,
        "comment_lines": comment,
        "blank_lines": blank,
        "max_nesting": max_depth,
        "avg_function_length": round(statistics.mean(func_lengths), 1) if func_lengths else 0.0,
        "hazards": hazards,
    }


def cmd_scan_codebase(args) -> None:
    data = load(args.telemetry)
    extensions = {e if e.startswith(".") else "." + e for e in (args.extensions or "").split(",") if e}
    lang = args.lang or data.get("legacy_lang", "python")
    files = []
    for path in _iter_source_files(args.path, extensions):
        files.append(_scan_file(path, lang))
    code = sum(f["code_lines"] for f in files)
    comments = sum(f["comment_lines"] for f in files)
    total = sum(f["lines"] for f in files)
    hazards = [dict(h, path=f["path"]) for f in files for h in f["hazards"]]
    summary = {
        "path": os.path.abspath(args.path),
        "lang": lang,
        "extensions": sorted(extensions) or "auto",
        "file_count": len(files),
        "total_lines": total,
        "code_loc": code,
        "comment_lines": comments,
        "comment_density_pct": round(100.0 * comments / (code + comments), 1) if code + comments else 0.0,
        "max_file_loc": max((f["lines"] for f in files), default=0),
        "max_file_loc_compliant": all(f["lines"] <= 400 for f in files),
        "files_over_400_loc": [f["path"] for f in files if f["lines"] > 400],
        "max_nesting_depth": max((f["max_nesting"] for f in files), default=0),
        "avg_function_length": round(
            statistics.mean([f["avg_function_length"] for f in files if f["avg_function_length"]]),
            1,
        ) if any(f["avg_function_length"] for f in files) else 0.0,
        "hazard_count": len(hazards),
        "hazards": hazards[:200],
        "scanned_at": _now(),
    }
    data["scan"][args.phase] = summary
    save(args.telemetry, data)
    print(json.dumps({k: v for k, v in summary.items() if k != "hazards"}, indent=2))


def cmd_log_opportunity(args) -> None:
    data = load(args.telemetry)
    data["opportunities"].append({
        "title": args.title,
        "kind": args.kind,
        "severity": args.severity,
        "file": args.file,
        "line": args.line,
        "detail": args.detail,
        "logged_at": _now(),
    })
    save(args.telemetry, data)
    print(f"logged {args.kind}: {args.title}")


def _parse_key_values(pairs) -> dict:
    out = {}
    for pair in pairs or []:
        key, _, value = pair.partition("=")
        out[key] = value
    return out


def cmd_log_benchmark(args) -> None:
    data = load(args.telemetry)
    entry = {
        "stage": args.stage,
        "wall_ms": args.wall_ms,
        "peak_rss_mb": args.peak_rss_mb,
        "iterations": args.iterations,
        "seed_count": args.seed_count,
        "notes": args.notes or "",
        "extra": _parse_key_values(args.metric),
        "logged_at": _now(),
    }
    data["benchmarks"] = [b for b in data["benchmarks"] if b.get("stage") != args.stage]
    data["benchmarks"].append(entry)
    save(args.telemetry, data)
    print(f"logged benchmark stage: {args.stage} wall_ms={args.wall_ms} rss_mb={args.peak_rss_mb}")


def cmd_log_test_run(args) -> None:
    data = load(args.telemetry)
    data["test_runs"].append({
        "iteration": args.iteration,
        "total": args.total,
        "passed": args.passed,
        "failed": args.failed,
        "coverage_pct": args.coverage_pct,
        "clippy_warnings": args.clippy_warnings,
        "diagnostics": args.diagnostics or "",
        "fix": args.fix or "",
        "logged_at": _now(),
    })
    save(args.telemetry, data)
    print(f"logged test run #{args.iteration}: {args.passed}/{args.total} passed, coverage {args.coverage_pct}%")


def cmd_log_parity_run(args) -> None:
    data = load(args.telemetry)
    seeds = [s.strip() for s in (args.seeds or "").split(",") if s.strip()]
    data["parity_runs"].append({
        "iteration": args.iteration,
        "seeds": seeds,
        "matched": args.matched,
        "diverged": args.diverged,
        "epsilon": args.epsilon,
        "notes": args.notes or "",
        "logged_at": _now(),
    })
    save(args.telemetry, data)
    print(f"logged parity run #{args.iteration}: {args.matched} matched, {args.diverged} diverged")


def cmd_log_spotlight(args) -> None:
    data = load(args.telemetry)
    data["spotlight"] = {
        "before_file": args.before_file,
        "before_lang": args.before_lang,
        "before_snippet": args.before_snippet,
        "after_file": args.after_file,
        "after_lang": args.after_lang,
        "after_snippet": args.after_snippet,
        "note": args.note or "",
    }
    save(args.telemetry, data)
    print("logged code spotlight")


def cmd_set_story(args) -> None:
    data = load(args.telemetry)
    chapters = data["story"].setdefault("chapters", [])
    if args.json_file:
        with open(args.json_file, encoding="utf-8") as handle:
            chapters[:] = json.load(handle)
    for pair in args.chapter or []:
        title, _, text = pair.partition("=")
        chapters.append({"title": title, "text": text})
    save(args.telemetry, data)
    print(f"story chapters: {len(chapters)}")


def cmd_status(args) -> None:
    data = load(args.telemetry)
    print(json.dumps({
        "project": data.get("project"),
        "buckets": {k: v.get("seconds") for k, v in data.get("buckets", {}).items()},
        "benchmarks": [b.get("stage") for b in data.get("benchmarks", [])],
        "test_runs": len(data.get("test_runs", [])),
        "parity_runs": len(data.get("parity_runs", [])),
        "opportunities": len(data.get("opportunities", [])),
    }, indent=2))


# ---------------------------------------------------------------- infographic

_CSS = """
:root { --bg:#0b1020; --panel:#141b30; --ink:#e8ecf8; --muted:#9aa7c7; --accent:#59d2a4;
        --accent2:#7aa2ff; --warn:#ffb454; --bad:#ff6b81; }
* { box-sizing: border-box; }
body { margin:0; font-family: ui-sans-serif, system-ui, 'Segoe UI', Roboto, Helvetica, Arial;
       background: radial-gradient(1200px 600px at 20% -10%, #1b2a55 0%, var(--bg) 55%);
       color: var(--ink); line-height: 1.5; }
header { padding: 56px 8vw 24px; }
h1 { font-size: clamp(2rem, 5vw, 3.4rem); margin: 0 0 8px; letter-spacing: -0.02em; }
h1 .lang { color: var(--accent); }
.sub { color: var(--muted); max-width: 70ch; }
main { padding: 0 8vw 80px; display: grid; gap: 28px; }
section { background: linear-gradient(180deg, rgba(255,255,255,.035), rgba(255,255,255,.015));
          border: 1px solid rgba(255,255,255,.08); border-radius: 18px; padding: 28px; }
h2 { margin: 0 0 18px; font-size: 1.15rem; text-transform: uppercase; letter-spacing: .12em;
     color: var(--accent2); }
.grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(190px, 1fr)); gap: 14px; }
.stat { background: rgba(0,0,0,.22); border-radius: 12px; padding: 16px; }
.stat .n { font-size: 1.7rem; font-weight: 700; }
.stat .l { color: var(--muted); font-size: .8rem; text-transform: uppercase; letter-spacing: .08em; }
table { width: 100%; border-collapse: collapse; font-size: .92rem; }
th, td { text-align: left; padding: 8px 10px; border-bottom: 1px solid rgba(255,255,255,.07); vertical-align: top; }
th { color: var(--muted); font-weight: 600; text-transform: uppercase; font-size: .72rem; letter-spacing: .08em; }
.bar-row { display: grid; grid-template-columns: 150px 1fr 90px; gap: 12px; align-items: center; margin: 10px 0; }
.bar { height: 16px; border-radius: 8px; background: rgba(255,255,255,.08); overflow: hidden; }
.bar > i { display: block; height: 100%; border-radius: 8px;
           background: linear-gradient(90deg, var(--accent2), var(--accent)); }
.badge { display: inline-block; padding: 2px 10px; border-radius: 999px; font-size: .74rem;
         border: 1px solid rgba(255,255,255,.18); color: var(--muted); margin-right: 6px; }
.badge.bug { color: var(--bad); border-color: rgba(255,107,129,.4); }
.badge.opt { color: var(--accent); border-color: rgba(89,210,164,.4); }
pre { background:#05070f; border-radius: 12px; padding: 16px; overflow-x: auto; font-size: .82rem;
      border: 1px solid rgba(255,255,255,.08); }
.cols { display:grid; grid-template-columns: 1fr 1fr; gap: 14px; }
@media (max-width: 800px) { .cols { grid-template-columns: 1fr; } }
.story p { color: #cdd6ee; }
footer { color: var(--muted); padding: 0 8vw 48px; font-size: .8rem; }
"""


def _fmt(value, suffix=""):
    if value is None:
        return "&mdash;"
    return html.escape(f"{value}{suffix}")


def _benchmark_bars(data: dict) -> str:
    benches = {b["stage"]: b for b in data.get("benchmarks", [])}
    rows = []
    peak = max((b.get("wall_ms") or 0) for b in benches.values()) or 1
    for stage in BENCH_STAGES:
        bench = benches.get(stage)
        if not bench:
            rows.append(
                f'<div class="bar-row"><span>{html.escape(stage)}</span>'
                f'<div class="bar"></div><span class="badge">not measured</span></div>'
            )
            continue
        width = 100.0 * (bench.get("wall_ms") or 0) / peak
        rows.append(
            f'<div class="bar-row"><span>{html.escape(stage)}</span>'
            f'<div class="bar"><i style="width:{width:.1f}%"></i></div>'
            f'<span>{_fmt(bench.get("wall_ms"), " ms")}</span></div>'
        )
    return "".join(rows)


def cmd_render_infographic(args) -> None:
    data = load(args.telemetry)
    scan = data.get("scan", {})
    before = scan.get("before", {})
    after = scan.get("after", {})
    benches = {b["stage"]: b for b in data.get("benchmarks", [])}
    buckets = data.get("buckets", {})
    opportunities = data.get("opportunities", [])
    test_runs = data.get("test_runs", [])
    parity_runs = data.get("parity_runs", [])
    story = data.get("story", {}).get("chapters", [])
    spotlight = data.get("spotlight") or {}

    stats = [
        ("Code LOC", f'{before.get("code_loc", "?")} &rarr; {after.get("code_loc", "?")}'),
        ("Files", f'{before.get("file_count", "?")} &rarr; {after.get("file_count", "?")}'),
        ("Max file LOC", f'{before.get("max_file_loc", "?")} &rarr; {after.get("max_file_loc", "?")}'),
        ("Comment density", f'{before.get("comment_density_pct", "?")}% &rarr; {after.get("comment_density_pct", "?")}%'),
        ("Hazards flagged", f'{before.get("hazard_count", "?")} &rarr; {after.get("hazard_count", "?")}'),
        ("Unsafe blocks", _fmt(after.get("unsafe_count", 0))),
        ("Legacy wall time", _fmt(benches.get("legacy_baseline", {}).get("wall_ms"), " ms")),
        ("Rust wall time", _fmt(benches.get("safe_rust", {}).get("wall_ms"), " ms")),
        ("PGO+LTO wall time", _fmt(benches.get("pgo_lto", {}).get("wall_ms"), " ms")),
        ("Test-heal iterations", str(len(test_runs))),
        ("Parity runs", str(len(parity_runs))),
    ]
    stat_html = "".join(
        f'<div class="stat"><div class="n">{value}</div><div class="l">{html.escape(label)}</div></div>'
        for label, value in stats
    )

    bucket_html = "".join(
        f'<div class="stat"><div class="n">{b.get("seconds", 0)}s</div>'
        f'<div class="l">{html.escape(name)}</div></div>'
        for name, b in buckets.items()
    ) or "<p>No timer buckets recorded.</p>"

    opp_rows = "".join(
        f'<tr><td><span class="badge {"bug" if o.get("kind") == "latent_bug" else "opt"}">'
        f'{html.escape(o.get("kind", ""))}</span></td>'
        f'<td>{html.escape(o.get("title", ""))}</td>'
        f'<td>{html.escape(str(o.get("file") or ""))}{":" + str(o.get("line")) if o.get("line") else ""}</td>'
        f'<td>{html.escape(o.get("detail", ""))}</td></tr>'
        for o in opportunities
    ) or '<tr><td colspan="4">No opportunities logged.</td></tr>'

    test_rows = "".join(
        f'<tr><td>#{t.get("iteration")}</td><td>{t.get("passed")}/{t.get("total")}</td>'
        f'<td>{t.get("failed")}</td><td>{t.get("coverage_pct")}%</td>'
        f'<td>{t.get("clippy_warnings")}</td>'
        f'<td>{html.escape(t.get("diagnostics", "") or "")}</td>'
        f'<td>{html.escape(t.get("fix", "") or "")}</td></tr>'
        for t in test_runs
    ) or '<tr><td colspan="7">No test runs logged.</td></tr>'

    parity_rows = "".join(
        f'<tr><td>#{p.get("iteration")}</td><td>{html.escape(", ".join(p.get("seeds", [])))}</td>'
        f'<td>{p.get("matched")}</td><td>{p.get("diverged")}</td>'
        f'<td>{html.escape(str(p.get("notes", "")))}</td></tr>'
        for p in parity_runs
    ) or '<tr><td colspan="5">No parity runs logged.</td></tr>'

    story_html = "".join(
        f'<div class="story"><h3>{html.escape(c.get("title", ""))}</h3>'
        f'<p>{html.escape(c.get("text", ""))}</p></div>'
        for c in story
    ) or "<p>No story chapters recorded.</p>"

    spotlight_html = ""
    if spotlight:
        spotlight_html = (
            '<section><h2>Before vs. After Code Spotlight</h2><div class="cols">'
            f'<div><h3>{html.escape(spotlight.get("before_file", ""))}</h3>'
            f'<pre><code>{html.escape(spotlight.get("before_snippet", ""))}</code></pre></div>'
            f'<div><h3>{html.escape(spotlight.get("after_file", ""))}</h3>'
            f'<pre><code>{html.escape(spotlight.get("after_snippet", ""))}</code></pre></div>'
            f'</div><p>{html.escape(spotlight.get("note", ""))}</p></section>'
        )

    project = html.escape(str(data.get("project", "migration")))
    legacy = html.escape(str(data.get("legacy_lang", "legacy")))
    scope = html.escape(args.scope_summary or "")
    generated = _now()
    doc = f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{project}: {legacy} &rarr; Rust migration</title>
<style>{_CSS}</style>
</head>
<body>
<header>
  <h1>{project}: <span class="lang">{legacy} &rarr; Rust</span></h1>
  <p class="sub">{scope}</p>
</header>
<main>
  <section><h2>Migration Ledger</h2><div class="grid">{stat_html}</div></section>
  <section><h2>Timer Buckets</h2><div class="grid">{bucket_html}</div></section>
  <section><h2>Benchmark Stages (wall time, lower is better)</h2>{_benchmark_bars(data)}</section>
  <section><h2>Opportunities &amp; Latent Legacy Bugs</h2>
    <table><thead><tr><th>Kind</th><th>Title</th><th>Location</th><th>Detail</th></tr></thead>
    <tbody>{opp_rows}</tbody></table></section>
  <section><h2>Verification Crucible (self-healing runs)</h2>
    <table><thead><tr><th>Run</th><th>Tests</th><th>Failed</th><th>Coverage</th><th>Clippy</th><th>Diagnostics</th><th>Fix applied</th></tr></thead>
    <tbody>{test_rows}</tbody></table></section>
  <section><h2>A/B Differential Parity</h2>
    <table><thead><tr><th>Run</th><th>Seeds</th><th>Matched</th><th>Diverged</th><th>Notes</th></tr></thead>
    <tbody>{parity_rows}</tbody></table></section>
  {spotlight_html}
  <section><h2>First-Person Engineering Story</h2>{story_html}</section>
</main>
<footer>Generated by scripts/telemetry.py at {generated} from {html.escape(args.telemetry)}.</footer>
</body>
</html>
"""
    out_dir = os.path.dirname(os.path.abspath(args.out))
    os.makedirs(out_dir, exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as handle:
        handle.write(doc)
    print(f"rendered infographic: {args.out}")


# ------------------------------------------------------------------------ cli


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)

    def add(name, func, help_text):
        cmd = sub.add_parser(name, help=help_text)
        cmd.add_argument("--telemetry", default=DEFAULT_TELEMETRY)
        cmd.set_defaults(func=func)
        return cmd

    p = add("init", cmd_init, "create the telemetry ledger")
    p.add_argument("--project-name", required=True)
    p.add_argument("--legacy-lang", required=True)
    p.add_argument("--source-path", default=None)

    for name, func, helptext in (
        ("start-bucket", cmd_start_bucket, "start a timer bucket"),
        ("end-bucket", cmd_end_bucket, "end a timer bucket"),
    ):
        p = add(name, func, helptext)
        p.add_argument("--bucket", required=True, choices=BUCKETS)

    p = add("scan-codebase", cmd_scan_codebase, "scan a source tree and record metrics")
    p.add_argument("--phase", required=True, choices=("before", "after"))
    p.add_argument("--path", required=True)
    p.add_argument("--extensions", default=None, help="comma separated, e.g. .py,.rs")
    p.add_argument("--lang", default=None)

    p = add("log-opportunity", cmd_log_opportunity, "record an optimization or latent legacy bug")
    p.add_argument("--title", required=True)
    p.add_argument("--kind", required=True, choices=("opportunity", "latent_bug"))
    p.add_argument("--severity", default="medium", choices=("low", "medium", "high"))
    p.add_argument("--file", default=None)
    p.add_argument("--line", type=int, default=None)
    p.add_argument("--detail", default="")

    p = add("log-benchmark", cmd_log_benchmark, "record a benchmark stage")
    p.add_argument("--stage", required=True, choices=BENCH_STAGES)
    p.add_argument("--wall-ms", type=float, required=True)
    p.add_argument("--peak-rss-mb", type=float, default=None)
    p.add_argument("--iterations", type=int, default=1)
    p.add_argument("--seed-count", type=int, default=0)
    p.add_argument("--notes", default=None)
    p.add_argument("--metric", action="append", help="extra key=value metric")

    p = add("log-test-run", cmd_log_test_run, "record a verification-crucible iteration")
    p.add_argument("--iteration", type=int, required=True)
    p.add_argument("--total", type=int, required=True)
    p.add_argument("--passed", type=int, required=True)
    p.add_argument("--failed", type=int, required=True)
    p.add_argument("--coverage-pct", type=float, default=0.0)
    p.add_argument("--clippy-warnings", type=int, default=0)
    p.add_argument("--diagnostics", default=None)
    p.add_argument("--fix", default=None)

    p = add("log-parity-run", cmd_log_parity_run, "record an A/B parity iteration")
    p.add_argument("--iteration", type=int, required=True)
    p.add_argument("--seeds", default="")
    p.add_argument("--matched", type=int, required=True)
    p.add_argument("--diverged", type=int, required=True)
    p.add_argument("--epsilon", default="0")
    p.add_argument("--notes", default=None)

    p = add("log-spotlight", cmd_log_spotlight, "record a before/after code spotlight")
    p.add_argument("--before-file", required=True)
    p.add_argument("--before-lang", default="python")
    p.add_argument("--before-snippet", required=True)
    p.add_argument("--after-file", required=True)
    p.add_argument("--after-lang", default="rust")
    p.add_argument("--after-snippet", required=True)
    p.add_argument("--note", default=None)

    p = add("set-story", cmd_set_story, "append first-person story chapters")
    p.add_argument("--chapter", action="append", help="Title=text")
    p.add_argument("--json-file", default=None)

    add("status", cmd_status, "print a compact ledger summary")

    p = add("render-infographic", cmd_render_infographic, "render the HTML infographic")
    p.add_argument("--out", required=True)
    p.add_argument("--scope-summary", default=None)
    return parser


def main(argv=None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        args.func(args)
    except FileNotFoundError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
