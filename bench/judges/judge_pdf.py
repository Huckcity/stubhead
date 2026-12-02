#!/usr/bin/env python3
"""Independent verification judge for the Stubhead pure-Rust PDF 1.4 exporter.

Drives `spvcli write-pdf` as a black box on four realistic and adversarial
documents and verifies EVERY output with `pypdf.PdfReader(strict=True)`:

  1. Multi-section statistical report with level 1/2/3 headings, monospaced log
     text, a wide 7-column table with footnotes, an explicit PageBreak, and ALL
     six vector chart kinds (Bar, Line, Histogram, Scatter, Boxplot, QqPlot).
  2. Large 80-row table forcing multi-page pagination with repeated column
     headers and `(continued)` markers on subsequent pages.
  3. Empty document & empty table/chart edge cases.
  4. Hostile strings (`<script>`, `(parens)`, `\\backslash`) and Unicode
     statistical notation (`Scheffé`, `r × c`, `Šidák`, `em—dash`).

Output ends with a single JSON object: {judge, passed, total, metric}.
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np
from pypdf import PdfReader
from scipy import stats

BENCH = Path(__file__).resolve().parents[1]
REPO = BENCH.parent
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target-output"))
BIN = TARGET / "release" / "spvcli"

checks: list[tuple[str, bool, str]] = []


def check(name: str, ok: bool, detail: str = "") -> bool:
    checks.append((name, bool(ok), detail if not ok else ""))
    return bool(ok)


def run_cli(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        [str(BIN), *args], capture_output=True, text=True, timeout=120
    )


def build() -> str | None:
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(TARGET)
    env.setdefault("CARGO_BUILD_JOBS", "3")
    proc = subprocess.run(
        [
            "cargo",
            "build",
            "--release",
            "-p",
            "stubhead-output",
            "--bin",
            "spvcli",
            "--offline",
        ],
        cwd=REPO,
        env=env,
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        return (proc.stderr or proc.stdout).strip()[-2000:]
    if not BIN.exists():
        return f"{BIN} was not produced"
    return None


def open_and_check_pdf(pdf_path: Path, label: str) -> PdfReader | None:
    if not check(f"pdf[{label}]: file created", pdf_path.exists() and pdf_path.stat().st_size > 100, str(pdf_path)):
        return None
    raw = pdf_path.read_bytes()
    check(
        f"pdf[{label}]: starts with %PDF-1.4 and ends with %%EOF",
        raw.startswith(b"%PDF-1.4") and raw.rstrip().endswith(b"%%EOF"),
        f"head={raw[:16]!r} tail={raw[-16:]!r}",
    )
    try:
        reader = PdfReader(str(pdf_path), strict=True)
        _ = len(reader.pages)
    except Exception as exc:  # noqa: BLE001
        check(f"pdf[{label}]: opens cleanly in pypdf strict mode", False, f"{type(exc).__name__}: {exc}")
        return None
    check(f"pdf[{label}]: opens cleanly in pypdf strict mode", True)
    return reader


def page_stream_text(page) -> str:
    contents = page.get_contents()
    if contents is None:
        return ""
    return contents.get_data().decode("latin-1", errors="replace")


def check_page_numbers(reader: PdfReader, label: str) -> None:
    total = len(reader.pages)
    ok = True
    detail = ""
    for idx, page in enumerate(reader.pages, start=1):
        txt = page.extract_text() or ""
        want = f"Page {idx} of {total}"
        if want not in txt:
            ok = False
            detail = f"page {idx} missing {want!r}"
            break
    check(f"pdf[{label}]: running footer shows exact Page N of {total} on every page", ok, detail)


# ---------------------------------------------------------------------------
# Case 1: Comprehensive multi-section report with all 6 chart kinds


def build_full_report_spec() -> dict:
    rng = np.random.default_rng(123)
    qq_vals = np.sort(rng.normal(loc=100.0, scale=15.0, size=20))
    probs = (np.arange(1, len(qq_vals) + 1) - 0.5) / len(qq_vals)
    qq_theo = stats.norm.ppf(probs)

    return {
        "items": [
            {"type": "heading", "label": "Executive Statistical Summary", "command": "TITLE", "level": 1},
            {"type": "text", "text": "Stubhead run log: N = 120 valid cases.\nMethod = REML; alpha = 0.05."},
            {"type": "heading", "label": "Model Estimates Table", "command": "GLM", "level": 2},
            {
                "type": "table",
                "title": "Regression Parameter Estimates",
                "columns": ["Parameter", "B", "Std. Error", "t", "Sig.", "Lower 95%", "Upper 95%"],
                "rows": [
                    [
                        {"text": "Intercept"},
                        {"num": 42.15, "decimals": 2},
                        {"num": 3.12, "decimals": 2},
                        {"num": 13.51, "decimals": 2},
                        {"num": 0.001, "decimals": 3},
                        {"num": 35.97, "decimals": 2},
                        {"num": 48.33, "decimals": 2},
                    ],
                    [
                        {"text": "Dosage"},
                        {"num": 1.84, "decimals": 2},
                        {"num": 0.41, "decimals": 2},
                        {"num": 4.49, "decimals": 2},
                        {"num": 0.002, "decimals": 3},
                        {"num": 1.03, "decimals": 2},
                        {"num": 2.65, "decimals": 2},
                    ],
                    [
                        {"text": "AgeCentered"},
                        {"num": -0.37, "decimals": 2},
                        {"num": 0.14, "decimals": 2},
                        {"num": -2.64, "decimals": 2},
                        {"num": 0.011, "decimals": 3},
                        {"num": -0.65, "decimals": 2},
                        {"num": -0.09, "decimals": 2},
                    ],
                ],
                "footnotes": [
                    "a. Dependent Variable: ClinicalOutcomeScore.",
                    "b. Confidence intervals computed at 95% nominal coverage.",
                ],
            },
            {"type": "page_break"},
            {"type": "heading", "label": "Visual Diagnostics Gallery", "command": "GRAPH", "level": 1},
            {"type": "heading", "label": "All Six Chart Families", "command": None, "level": 3},
            {
                "type": "chart",
                "kind": "bar",
                "title": "Bar Chart Regional Means",
                "subtitle": "FY 2026 cohorts",
                "x_label": "Region",
                "y_label": "Mean",
                "series": [
                    {"name": "Q1", "categories": ["North", "South", "East"], "x": [], "y": [24.5, -8.25, 39.0]},
                    {"name": "Q2", "categories": ["North", "South", "East"], "x": [], "y": [29.0, 12.5, 44.0]},
                ],
            },
            {
                "type": "chart",
                "kind": "line",
                "title": "Line Chart Longitudinal Trend",
                "subtitle": "Monthly scores",
                "x_label": "Month",
                "y_label": "Score",
                "series": [
                    {"name": "Arm A", "categories": ["M1", "M2", "M3", "M4"], "x": [], "y": [10.0, 14.5, None, 22.0]},
                    {"name": "Arm B", "categories": ["M1", "M2", "M3", "M4"], "x": [], "y": [9.5, 11.0, 15.5, 18.0]},
                ],
            },
            {
                "type": "chart",
                "kind": "histogram",
                "title": "Histogram Residual Distribution",
                "subtitle": "N = 120",
                "x_label": "Residual",
                "y_label": "Count",
                "series": [
                    {
                        "name": "Freq",
                        "categories": ["-2 to -1", "-1 to 0", "0 to 1", "1 to 2"],
                        "x": [-1.5, -0.5, 0.5, 1.5],
                        "y": [14.0, 46.0, 44.0, 16.0],
                    }
                ],
            },
            {
                "type": "chart",
                "kind": "scatter",
                "title": "Scatter Predictor vs Outcome",
                "subtitle": "Two arms",
                "x_label": "Predictor",
                "y_label": "Outcome",
                "series": [
                    {"name": "Control", "categories": [], "x": [-3.0, -1.0, 1.0, 3.0], "y": [-2.5, 0.2, 2.4, 5.1]},
                    {"name": "Active", "categories": [], "x": [-2.5, 0.0, 2.0, 4.0], "y": [1.0, 3.5, 5.8, 7.9]},
                ],
            },
            {
                "type": "chart",
                "kind": "boxplot",
                "title": "Boxplot Outcome by Arm",
                "subtitle": "Tukey whiskers with outliers",
                "x_label": "Arm",
                "y_label": "Score",
                "series": [
                    {"name": "Placebo", "categories": [], "x": [-14.0, 58.0], "y": [2.0, 12.0, 20.0, 29.0, 41.0]},
                    {"name": "LowDose", "categories": [], "x": [64.0], "y": [8.0, 19.0, 27.0, 36.0, 48.0]},
                    {"name": "HighDose", "categories": [], "x": [], "y": [14.0, 24.0, 33.0, 42.0, 52.0]},
                ],
            },
            {
                "type": "chart",
                "kind": "qq_plot",
                "title": "Normal Q-Q Plot of Scores",
                "subtitle": "Observed vs theoretical normal quantiles",
                "x_label": "Theoretical Quantiles",
                "y_label": "Observed Values",
                "series": [
                    {
                        "name": "Sample",
                        "categories": [],
                        "x": [round(float(v), 4) for v in qq_theo],
                        "y": [round(float(v), 4) for v in qq_vals],
                    }
                ],
            },
        ]
    }


def verify_full_report(tmp: Path) -> None:
    spec = build_full_report_spec()
    spec_path = tmp / "full_report.json"
    pdf_path = tmp / "full_report.pdf"
    spec_path.write_text(json.dumps(spec), encoding="utf-8")

    proc = run_cli("write-pdf", str(spec_path), str(pdf_path))
    if not check("pdf[full]: spvcli write-pdf succeeds", proc.returncode == 0, proc.stderr.strip()[:300]):
        return

    reader = open_and_check_pdf(pdf_path, "full")
    if reader is None:
        return

    # Verify A4 portrait MediaBox (595 x 842 pt).
    box = reader.pages[0].mediabox
    check(
        "pdf[full]: page MediaBox is A4 portrait (595x842 pt)",
        abs(float(box.width) - 595.0) < 0.5 and abs(float(box.height) - 842.0) < 0.5,
        f"got={float(box.width)}x{float(box.height)}",
    )

    page_texts = [p.extract_text() or "" for p in reader.pages]
    full_text = "\n".join(page_texts)

    # PageBreak separates Executive Summary/Table (page 1) from Visual Diagnostics Gallery (page 2+).
    check(
        "pdf[full]: multi-page document spans >= 3 pages",
        len(reader.pages) >= 3,
        f"pages={len(reader.pages)}",
    )
    check(
        "pdf[full]: PageBreak places Visual Diagnostics Gallery on a new page",
        "Executive Statistical Summary" in page_texts[0]
        and "Visual Diagnostics Gallery" not in page_texts[0]
        and len(page_texts) >= 2
        and "Visual Diagnostics Gallery" in page_texts[1],
        f"p0_has_diag={'Visual Diagnostics Gallery' in page_texts[0]}",
    )
    check_page_numbers(reader, "full")

    # Verify every heading, log line, table title, numeric cell, footnote, and chart title.
    required_strings = [
        "Executive Statistical Summary",
        "Model Estimates Table",
        "Visual Diagnostics Gallery",
        "All Six Chart Families",
        "Stubhead run log: N = 120 valid cases.",
        "Regression Parameter Estimates",
        "42.15",
        "13.51",
        "-.37",
        "Dependent Variable: ClinicalOutcomeScore.",
        "Bar Chart Regional Means",
        "Line Chart Longitudinal Trend",
        "Histogram Residual Distribution",
        "Scatter Predictor vs Outcome",
        "Boxplot Outcome by Arm",
        "Normal Q-Q Plot of Scores",
    ]
    missing = [s for s in required_strings if s not in full_text]
    check(
        "pdf[full]: pypdf text contains all headings, text, table values, footnotes, and 6 chart titles",
        not missing,
        f"missing={missing}",
    )

    # Verify raw page streams contain real vector PDF drawing operators (rects, lines, circles, dashes).
    all_streams = "\n".join(page_stream_text(p) for p in reader.pages)
    has_rects = bool(re.search(r"\bre\s+[fBS]\b", all_streams))
    has_lines = bool(re.search(r"\bm\s+[\d.-]+\s+[\d.-]+\s+l\s+S\b", all_streams))
    has_curves = " c " in all_streams
    has_dash = "] 0 d " in all_streams
    check(
        "pdf[full]: content streams contain native vector operators (re, m/l, cubic curves, dash)",
        has_rects and has_lines and has_curves and has_dash,
        f"rects={has_rects} lines={has_lines} curves={has_curves} dash={has_dash}",
    )


# ---------------------------------------------------------------------------
# Case 2: Large 80-row table forcing multi-page continuation with repeated headers


def verify_large_table(tmp: Path) -> None:
    rows = [
        [
            {"text": f"Case_{i:03d}"},
            {"text": "Alpha" if i % 2 == 0 else "Beta"},
            {"num": 50.0 + i * 0.5, "decimals": 2},
            {"num": 55.0 + i * 0.75, "decimals": 2},
            {"num": 5.0 + i * 0.25, "decimals": 2},
        ]
        for i in range(1, 81)
    ]
    spec = {
        "items": [
            {"type": "heading", "label": "Longitudinal Case Listing", "command": "LIST", "level": 1},
            {
                "type": "table",
                "title": "Respondent Measurements",
                "columns": ["CaseID", "Cohort", "Baseline", "FollowUp", "Delta"],
                "rows": rows,
                "footnotes": ["End of 80-row respondent table."],
            },
        ]
    }
    spec_path = tmp / "large_table.json"
    pdf_path = tmp / "large_table.pdf"
    spec_path.write_text(json.dumps(spec), encoding="utf-8")

    proc = run_cli("write-pdf", str(spec_path), str(pdf_path))
    if not check("pdf[large]: spvcli write-pdf succeeds", proc.returncode == 0, proc.stderr.strip()[:300]):
        return

    reader = open_and_check_pdf(pdf_path, "large")
    if reader is None:
        return

    n_pages = len(reader.pages)
    check("pdf[large]: 80-row table spans >= 2 pages", n_pages >= 2, f"pages={n_pages}")
    check_page_numbers(reader, "large")

    page_texts = [p.extract_text() or "" for p in reader.pages]
    check(
        "pdf[large]: first row on page 1 and 80th row on final page",
        "Case_001" in page_texts[0] and "Case_080" in page_texts[-1],
        f"p1_has_001={'Case_001' in page_texts[0]} last_has_080={'Case_080' in page_texts[-1]}",
    )

    headers_repeated = all(
        all(h in txt for h in ["CaseID", "Cohort", "Baseline", "FollowUp", "Delta"])
        for txt in page_texts
    )
    check(
        "pdf[large]: column headers are re-emitted on every continued page",
        headers_repeated,
        f"page_count={n_pages}",
    )
    check(
        "pdf[large]: continued marker printed on page 2+",
        n_pages >= 2 and "Respondent Measurements (continued)" in page_texts[1],
    )
    check(
        "pdf[large]: table footnote appears on final page",
        "End of 80-row respondent table." in page_texts[-1],
    )


# ---------------------------------------------------------------------------
# Case 3: Empty document & empty table/chart edge cases


def verify_edge_cases(tmp: Path) -> None:
    empty_spec = {"items": []}
    empty_json = tmp / "empty.json"
    empty_pdf = tmp / "empty.pdf"
    empty_json.write_text(json.dumps(empty_spec), encoding="utf-8")

    proc = run_cli("write-pdf", str(empty_json), str(empty_pdf))
    if check("pdf[empty]: spvcli write-pdf succeeds on empty document", proc.returncode == 0, proc.stderr.strip()[:300]):
        reader = open_and_check_pdf(empty_pdf, "empty")
        if reader is not None:
            check("pdf[empty]: produces exactly 1 valid page", len(reader.pages) == 1, f"pages={len(reader.pages)}")
            check_page_numbers(reader, "empty")

    edge_spec = {
        "items": [
            {"type": "table", "title": "Zero Column Table", "columns": [], "rows": [], "footnotes": ["Empty note"]},
            {"type": "table", "title": "Zero Row Table", "columns": ["ColA", "ColB"], "rows": [], "footnotes": []},
            {"type": "chart", "kind": "boxplot", "title": "Empty Boxplot", "x_label": "G", "y_label": "Y", "series": []},
            {"type": "chart", "kind": "qq_plot", "title": "Empty QQ Plot", "x_label": "X", "y_label": "Y", "series": []},
        ]
    }
    edge_json = tmp / "edges.json"
    edge_pdf = tmp / "edges.pdf"
    edge_json.write_text(json.dumps(edge_spec), encoding="utf-8")

    proc = run_cli("write-pdf", str(edge_json), str(edge_pdf))
    if check("pdf[edges]: spvcli write-pdf succeeds on empty tables & charts", proc.returncode == 0, proc.stderr.strip()[:300]):
        reader = open_and_check_pdf(edge_pdf, "edges")
        if reader is not None:
            txt = "\n".join(p.extract_text() or "" for p in reader.pages)
            check(
                "pdf[edges]: retains table/chart titles and fallback message",
                all(s in txt for s in ["Zero Column Table", "Zero Row Table", "Empty Boxplot", "Empty QQ Plot", "No data to display"]),
            )


# ---------------------------------------------------------------------------
# Case 4: Hostile strings & Unicode sanitization


def verify_hostile_and_unicode(tmp: Path) -> None:
    spec = {
        "items": [
            {"type": "heading", "label": "Post-Hoc Scheffé & Šidák (r × c) — Test", "command": "ONEWAY", "level": 1},
            {"type": "text", "text": r"Path C:\Users\demo\file (alpha) <script>alert(1)</script>"},
            {
                "type": "table",
                "title": "Pairwise Contrasts (A vs B) \\ Escaped",
                "columns": ["Contrast", "Label", "Stat"],
                "rows": [
                    [{"text": "Scheffé (1)"}, {"text": "r × c — Šá"}, {"num": 3.45, "decimals": 2}],
                    [{"text": "<script>x()</script>"}, {"text": r"a\b\c (ok)"}, {"num": -1.25, "decimals": 2}],
                ],
                "footnotes": ["Note: Scheffé & Šidák adjustments (p ≤ 0.05)."],
            },
            {
                "type": "chart",
                "kind": "bar",
                "title": "Chart (Parens) \\ Slash & Scheffé",
                "x_label": "Group (r × c)",
                "y_label": "Score",
                "series": [
                    {"name": "S", "categories": ["Šidák", "Scheffé"], "x": [], "y": [4.0, 7.0]}
                ],
            },
        ]
    }
    spec_path = tmp / "hostile.json"
    pdf_path = tmp / "hostile.pdf"
    spec_path.write_text(json.dumps(spec, ensure_ascii=False), encoding="utf-8")

    proc = run_cli("write-pdf", str(spec_path), str(pdf_path))
    if not check("pdf[hostile]: spvcli write-pdf succeeds", proc.returncode == 0, proc.stderr.strip()[:300]):
        return

    reader = open_and_check_pdf(pdf_path, "hostile")
    if reader is None:
        return

    txt = "\n".join(p.extract_text() or "" for p in reader.pages)
    expected_tokens = [
        "Scheffe",
        "Sidak",
        "r x c",
        "--",
        "<script>alert(1)</script>",
        "(alpha)",
        r"C:\Users\demo\file",
        "(A vs B)",
        r"a\b\c (ok)",
        "Sa",
        "p <= 0.05",
    ]
    missing = [tok for tok in expected_tokens if tok not in txt]
    check(
        "pdf[hostile]: pypdf extracts escaped parens, backslashes, <script>, and sanitized Unicode",
        not missing,
        f"missing={missing}",
    )


# ---------------------------------------------------------------------------
# Entry point


def emit(result: dict, json_out: Path | None) -> None:
    text = json.dumps(result, indent=2)
    if json_out is not None:
        json_out.parent.mkdir(parents=True, exist_ok=True)
        json_out.write_text(text + "\n", encoding="utf-8")
    print(json.dumps(result))


def finish(json_out: Path | None) -> int:
    passed = sum(1 for _, ok, _ in checks if ok)
    total = len(checks)
    for name, ok, detail in checks:
        if not ok:
            print(f"FAIL {name}" + (f" — {detail}" if detail else ""))
    result = {
        "judge": "pdf-report",
        "passed": passed,
        "total": total,
        "metric": round(100.0 * passed / max(1, total), 2),
    }
    emit(result, json_out)
    return 0 if passed == total else 1


def main(argv: list[str]) -> int:
    json_out: Path | None = None
    i = 0
    while i < len(argv):
        if argv[i] == "--json" and i + 1 < len(argv):
            json_out = Path(argv[i + 1])
            i += 2
        else:
            i += 1

    err = build()
    if not check("build: spvcli compiles cleanly", err is None, err or ""):
        return finish(json_out)

    with tempfile.TemporaryDirectory(prefix="stubhead-pdf-judge-") as raw_tmp:
        tmp = Path(raw_tmp)
        verify_full_report(tmp)
        verify_large_table(tmp)
        verify_edge_cases(tmp)
        verify_hostile_and_unicode(tmp)

    return finish(json_out)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
