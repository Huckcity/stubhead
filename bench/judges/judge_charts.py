#!/usr/bin/env python3
"""Independent verification judge for the Stubhead Charts engine.

Drives `spvcli` (crates/output) as a black box against real statistical tables
computed with NumPy and verifies:

  1. SVG rendering for Bar (single + grouped + negative + XSS), Line (multi-
     series + NaN gap), Histogram (compared directly to `np.histogram`),
     Scatter (multi-series 4-quadrant), plus empty and single-point edge cases.
  2. Strict XML validity, accessibility metadata, exact data-attribute fidelity
     within 1e-6, proportional geometry, monotonic screen ordering, and strict
     viewBox containment.
  3. XSS security: zero `<script` tags in SVG and HTML output.
  4. Headless Chromium rendering at desktop (1280x1200) and mobile (380x900),
     decoding PNG pixels directly with zlib+numpy to verify dimensions, pixel
     variance, and non-trivial rendered ink.
  5. Lossless `.spv` chart member round-trip (ZIP integrity, structure XML
     `<graph>` references, chart XML with embedded `<svg>`, read-back equality).
  6. XLSX export containing both table sheets and tidy chart source data sheets
     verified with openpyxl.

Output ends with a single JSON object: {judge, passed, total, metric}.
"""
from __future__ import annotations

import json
import math
import os
import re
import struct
import subprocess
import sys
import tempfile
import zipfile
import zlib
from pathlib import Path
from xml.etree import ElementTree as ET

import numpy as np
from scipy import stats

BENCH = Path(__file__).resolve().parents[1]
REPO = BENCH.parent
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target-output"))
BIN = TARGET / "release" / "spvcli"
CHROME = Path("/usr/bin/google-chrome")

MANIFEST = "META-INF/MANIFEST.MF"
STRUCTURE_RE = re.compile(r"^outputViewer(\d+)(_heading)?\.xml$")
CHART_XML_RE = re.compile(r"^\d+_chart\.xml$")

checks: list[tuple[str, bool, str]] = []


def check(name: str, ok: bool, detail: str = "") -> bool:
    checks.append((name, bool(ok), detail if not ok else ""))
    return bool(ok)


def local(tag: str) -> str:
    return tag.rsplit("}", 1)[-1].rsplit(":", 1)[-1]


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


# ---------------------------------------------------------------------------
# Pure-Python + NumPy PNG decoder for headless Chrome screenshot verification


def _paeth(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa = abs(p - a)
    pb = abs(p - b)
    pc = abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def decode_png(path: Path) -> np.ndarray:
    """Decode an 8-bit non-interlaced RGB/RGBA PNG into an (H, W, C) uint8 array."""
    raw = path.read_bytes()
    if raw[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("invalid PNG signature")
    pos = 8
    width = height = bit_depth = color_type = 0
    idat_parts: list[bytes] = []
    while pos + 8 <= len(raw):
        length = struct.unpack(">I", raw[pos : pos + 4])[0]
        ctype = raw[pos + 4 : pos + 8]
        cdata = raw[pos + 8 : pos + 8 + length]
        pos += 12 + length
        if ctype == b"IHDR":
            width, height, bit_depth, color_type, _, _, interlace = struct.unpack(
                ">IIBBBBB", cdata
            )
            if bit_depth != 8 or interlace != 0:
                raise ValueError(f"unsupported PNG depth={bit_depth} interlace={interlace}")
        elif ctype == b"IDAT":
            idat_parts.append(cdata)
        elif ctype == b"IEND":
            break

    channels = {2: 3, 6: 4, 0: 1, 4: 2}.get(color_type)
    if channels is None:
        raise ValueError(f"unsupported PNG color_type={color_type}")

    inflated = zlib.decompress(b"".join(idat_parts))
    stride = width * channels
    out = np.zeros((height, stride), dtype=np.uint8)
    idx = 0
    for y in range(height):
        flt = inflated[idx]
        idx += 1
        row = np.frombuffer(inflated[idx : idx + stride], dtype=np.uint8).astype(np.int32)
        idx += stride
        prev = out[y - 1].astype(np.int32) if y > 0 else np.zeros(stride, dtype=np.int32)
        if flt == 0:
            recon = row
        elif flt == 1:
            recon = row.copy()
            for i in range(channels, stride):
                recon[i] = (recon[i] + recon[i - channels]) & 0xFF
        elif flt == 2:
            recon = (row + prev) & 0xFF
        elif flt == 3:
            recon = row.copy()
            for i in range(stride):
                left = recon[i - channels] if i >= channels else 0
                recon[i] = (recon[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif flt == 4:
            recon = row.copy()
            for i in range(stride):
                a = int(recon[i - channels]) if i >= channels else 0
                b = int(prev[i])
                c = int(prev[i - channels]) if i >= channels else 0
                recon[i] = (int(recon[i]) + _paeth(a, b, c)) & 0xFF
        else:
            raise ValueError(f"unknown PNG filter {flt}")
        out[y] = recon.astype(np.uint8)

    return out.reshape((height, width, channels))


# ---------------------------------------------------------------------------
# Test fixture builder (paired NumPy statistical tables + all 4 chart kinds)


def build_fixtures() -> tuple[dict, dict]:
    rng = np.random.default_rng(42)

    # 1. Single-series bar chart: regional sales means computed with numpy.
    regions = ["North", "South", "East", "West", "Central"]
    regional_samples = {
        "North": rng.normal(84.0, 5.0, 40),
        "South": rng.normal(62.0, 6.0, 40),
        "East": rng.normal(115.0, 7.0, 40),
        "West": rng.normal(48.0, 4.0, 40),
        "Central": rng.normal(93.0, 5.5, 40),
    }
    bar_single_means = [round(float(np.mean(regional_samples[r])), 4) for r in regions]
    bar_single_table = {
        "type": "table",
        "title": "Regional Sales Summary",
        "columns": ["Region", "N", "Mean"],
        "rows": [
            [{"text": r}, {"num": len(regional_samples[r]), "decimals": 0}, {"num": m, "decimals": 2}]
            for r, m in zip(regions, bar_single_means)
        ],
        "footnotes": ["Computed from regional sales samples."],
    }
    bar_single_chart = {
        "type": "chart",
        "kind": "bar",
        "title": "Mean Sales by Region",
        "subtitle": "N = 40 per region",
        "x_label": "Region",
        "y_label": "Mean Sales ($k)",
        "series": [
            {
                "name": "Mean Sales",
                "categories": regions,
                "x": [],
                "y": bar_single_means,
            }
        ],
    }

    # 2. Grouped multi-series bar chart with negative values + hostile XSS strings.
    xss = "<script>alert(1)</script>"
    grp_cats = ["Alpha", "Beta", f"Gamma {xss}", "Delta"]
    grp_s1 = [18.5, -12.25, 34.0, 9.75]
    grp_s2 = [24.0, 6.5, -15.5, 29.25]
    bar_grouped_table = {
        "type": "table",
        "title": "Quarterly Variance Comparison",
        "columns": ["Segment", "2025", "2026"],
        "rows": [
            [{"text": c}, {"num": v1, "decimals": 2}, {"num": v2, "decimals": 2}]
            for c, v1, v2 in zip(grp_cats, grp_s1, grp_s2)
        ],
        "footnotes": [],
    }
    bar_grouped_chart = {
        "type": "chart",
        "kind": "bar",
        "title": f"Variance YoY {xss}",
        "subtitle": f"Audit & {xss}",
        "x_label": "Segment",
        "y_label": "Net Change (%)",
        "series": [
            {"name": "2025", "categories": grp_cats, "x": [], "y": grp_s1},
            {"name": f"2026 {xss}", "categories": grp_cats, "x": [], "y": grp_s2},
        ],
    }

    # 3. Multi-series line chart (7 months -> angled labels + NaN gap).
    months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul"]
    line_a = [12.4, 15.8, None, 21.2, 24.6, 23.1, 28.9]
    line_b = [10.0, 11.5, 14.2, 16.0, 19.4, 22.8, 25.5]
    line_table = {
        "type": "table",
        "title": "Monthly Performance Trend",
        "columns": ["Month", "Cohort A", "Cohort B"],
        "rows": [
            [
                {"text": m},
                ({"num": a, "decimals": 1} if a is not None else None),
                {"num": b, "decimals": 1},
            ]
            for m, a, b in zip(months, line_a, line_b)
        ],
        "footnotes": [],
    }
    line_chart = {
        "type": "chart",
        "kind": "line",
        "title": "Monthly Score Progression",
        "subtitle": "Two cohorts (Mar missing in Cohort A)",
        "x_label": "Month",
        "y_label": "Composite Score",
        "series": [
            {"name": "Cohort A", "categories": months, "x": [], "y": line_a},
            {"name": "Cohort B", "categories": months, "x": [], "y": line_b},
        ],
    }

    # 4. Histogram computed from real numpy sample with np.histogram.
    hist_samples = rng.normal(loc=50.0, scale=12.0, size=400)
    hist_counts, hist_edges = np.histogram(hist_samples, bins=10)
    hist_mids = [round(float(0.5 * (hist_edges[i] + hist_edges[i + 1])), 4) for i in range(10)]
    hist_labels = [
        f"{hist_edges[i]:.1f}-{hist_edges[i + 1]:.1f}" for i in range(10)
    ]
    hist_counts_f = [float(c) for c in hist_counts]
    hist_mean = float(np.mean(hist_samples))
    hist_sd = float(np.std(hist_samples, ddof=1))
    hist_table = {
        "type": "table",
        "title": "Score Histogram Bins",
        "columns": ["Bin", "Midpoint", "Count"],
        "rows": [
            [{"text": lbl}, {"num": mid, "decimals": 2}, {"num": cnt, "decimals": 0}]
            for lbl, mid, cnt in zip(hist_labels, hist_mids, hist_counts_f)
        ],
        "footnotes": [f"Mean = {hist_mean:.2f}, SD = {hist_sd:.2f}, N = {len(hist_samples)}"],
    }
    hist_chart = {
        "type": "chart",
        "kind": "histogram",
        "title": "Distribution of Test Scores",
        "subtitle": f"Mean = {hist_mean:.2f}, SD = {hist_sd:.2f}, N = {len(hist_samples)}",
        "x_label": "Test Score",
        "y_label": "Frequency",
        "series": [
            {
                "name": "Frequency",
                "categories": hist_labels,
                "x": hist_mids,
                "y": hist_counts_f,
            }
        ],
    }

    # 5. Multi-series scatter plot with negative & positive coordinates.
    sx1 = [round(float(v), 4) for v in np.linspace(-12.0, 14.0, 15)]
    sy1 = [round(float(1.4 * x - 2.5 + rng.normal(0.0, 2.0)), 4) for x in sx1]
    sx2 = [round(float(v), 4) for v in np.linspace(-10.0, 16.0, 12)]
    sy2 = [round(float(-0.8 * x + 4.0 + rng.normal(0.0, 1.8)), 4) for x in sx2]
    scatter_table = {
        "type": "table",
        "title": "Scatter Summary",
        "columns": ["Group", "N", "Mean X", "Mean Y"],
        "rows": [
            [
                {"text": "Control"},
                {"num": len(sx1), "decimals": 0},
                {"num": float(np.mean(sx1)), "decimals": 3},
                {"num": float(np.mean(sy1)), "decimals": 3},
            ],
            [
                {"text": "Treatment"},
                {"num": len(sx2), "decimals": 0},
                {"num": float(np.mean(sx2)), "decimals": 3},
                {"num": float(np.mean(sy2)), "decimals": 3},
            ],
        ],
        "footnotes": [],
    }
    scatter_chart = {
        "type": "chart",
        "kind": "scatter",
        "title": "Response vs Centered Predictor",
        "subtitle": "Control and Treatment cohorts",
        "x_label": "Predictor (z)",
        "y_label": "Response (y)",
        "series": [
            {"name": "Control", "categories": [], "x": sx1, "y": sy1},
            {"name": "Treatment", "categories": [], "x": sx2, "y": sy2},
        ],
    }

    # 6 & 7. Edge-case charts: empty & single-point.
    empty_chart = {
        "type": "chart",
        "kind": "bar",
        "title": "Empty Series Edge Case",
        "subtitle": None,
        "x_label": "Category",
        "y_label": "Count",
        "series": [],
    }
    single_chart = {
        "type": "chart",
        "kind": "scatter",
        "title": "Single Point Edge Case",
        "subtitle": None,
        "x_label": "X",
        "y_label": "Y",
        "series": [{"name": "Lone", "categories": [], "x": [3.5], "y": [-2.25]}],
    }

    # 8. Multi-group Boxplot with negative values and Tukey 1.5x IQR outliers.
    bp_raw = {
        "Control": np.concatenate([rng.normal(-5.0, 6.0, 50), np.array([-32.5, 24.0])]),
        "Treatment A": np.concatenate([rng.normal(12.0, 5.0, 50), np.array([34.5])]),
        "Treatment B": rng.normal(22.0, 4.5, 50),
    }
    bp_series = []
    bp_truth = []
    bp_rows = []
    for gname, arr in bp_raw.items():
        q1, med, q3 = [float(v) for v in np.percentile(arr, [25, 50, 75])]
        iqr = q3 - q1
        lo_fence = q1 - 1.5 * iqr
        hi_fence = q3 + 1.5 * iqr
        inliers = arr[(arr >= lo_fence) & (arr <= hi_fence)]
        outliers = [round(float(v), 4) for v in np.sort(arr[(arr < lo_fence) | (arr > hi_fence)])]
        w_lo = round(float(np.min(inliers)), 4)
        w_hi = round(float(np.max(inliers)), 4)
        q1_r, med_r, q3_r = round(q1, 4), round(med, 4), round(q3, 4)
        bp_series.append({
            "name": gname,
            "categories": [],
            "x": outliers,
            "y": [w_lo, q1_r, med_r, q3_r, w_hi],
        })
        bp_truth.append((gname, w_lo, q1_r, med_r, q3_r, w_hi, outliers))
        bp_rows.append([
            {"text": gname},
            {"num": w_lo, "decimals": 2},
            {"num": q1_r, "decimals": 2},
            {"num": med_r, "decimals": 2},
            {"num": q3_r, "decimals": 2},
            {"num": w_hi, "decimals": 2},
        ])
    boxplot_table = {
        "type": "table",
        "title": "Boxplot Five-Number Summary",
        "columns": ["Group", "Min Whisker", "Q1", "Median", "Q3", "Max Whisker"],
        "rows": bp_rows,
        "footnotes": ["Tukey 1.5x IQR whisker bounds."],
    }
    boxplot_chart = {
        "type": "chart",
        "kind": "boxplot",
        "title": "Outcome Distribution by Group",
        "subtitle": "Includes negative control values and Tukey outliers",
        "x_label": "Group",
        "y_label": "Outcome Score",
        "series": bp_series,
    }

    # 9. Normal Q-Q Plot computed with scipy.stats.norm.ppf (2 series for legend + dual ref lines).
    qq_n = 24
    qq_probs = (np.arange(1, qq_n + 1) - 0.5) / qq_n
    qq_theo = [round(float(v), 4) for v in stats.norm.ppf(qq_probs)]
    qq_obs1 = [round(float(v), 4) for v in np.sort(rng.normal(50.0, 8.0, qq_n))]
    qq_obs2 = [round(float(v), 4) for v in np.sort(rng.normal(62.0, 10.0, qq_n))]
    qq_table = {
        "type": "table",
        "title": "Normal Q-Q Summary",
        "columns": ["Series", "N", "Mean", "SD"],
        "rows": [
            [
                {"text": "Cohort 1"},
                {"num": qq_n, "decimals": 0},
                {"num": float(np.mean(qq_obs1)), "decimals": 2},
                {"num": float(np.std(qq_obs1, ddof=1)), "decimals": 2},
            ],
            [
                {"text": "Cohort 2"},
                {"num": qq_n, "decimals": 0},
                {"num": float(np.mean(qq_obs2)), "decimals": 2},
                {"num": float(np.std(qq_obs2, ddof=1)), "decimals": 2},
            ],
        ],
        "footnotes": ["Theoretical quantiles from scipy.stats.norm.ppf."],
    }
    qq_chart = {
        "type": "chart",
        "kind": "qq_plot",
        "title": "Normal Q-Q Plot of Cohort Scores",
        "subtitle": "Dashed reference lines through Q1 and Q3",
        "x_label": "Theoretical Quantiles",
        "y_label": "Observed Scores",
        "series": [
            {"name": "Cohort 1", "categories": [], "x": qq_theo, "y": qq_obs1},
            {"name": "Cohort 2", "categories": [], "x": qq_theo, "y": qq_obs2},
        ],
    }

    spec = {
        "items": [
            {"type": "heading", "label": "Charts Verification Report", "command": "GRAPH", "level": 1},
            bar_single_table,
            bar_single_chart,
            bar_grouped_table,
            bar_grouped_chart,
            line_table,
            line_chart,
            hist_table,
            hist_chart,
            scatter_table,
            scatter_chart,
            empty_chart,
            single_chart,
            boxplot_table,
            boxplot_chart,
            qq_table,
            qq_chart,
        ]
    }
    truth = {
        "xss": xss,
        "bar_single": (regions, bar_single_means),
        "bar_grouped": (grp_cats, [("2025", grp_s1), (f"2026 {xss}", grp_s2)]),
        "line": (months, [("Cohort A", line_a), ("Cohort B", line_b)]),
        "histogram": (hist_labels, hist_mids, hist_counts_f),
        "scatter": [("Control", sx1, sy1), ("Treatment", sx2, sy2)],
        "boxplot": bp_truth,
        "qq_plot": [("Cohort 1", qq_theo, qq_obs1), ("Cohort 2", qq_theo, qq_obs2)],
    }
    return spec, truth


# ---------------------------------------------------------------------------
# SVG mathematical, geometric, accessibility, and security verification


def parse_viewbox(root: ET.Element) -> tuple[float, float, float, float]:
    vb = root.get("viewBox", "")
    parts = [float(p) for p in vb.split()]
    if len(parts) != 4:
        raise ValueError(f"bad viewBox {vb!r}")
    return parts[0], parts[1], parts[2], parts[3]


def check_viewbox_bounds(root: ET.Element, label: str) -> None:
    vx, vy, vw, vh = parse_viewbox(root)
    x_max = vx + vw
    y_max = vy + vh
    eps = 0.5
    bad: list[str] = []
    for el in root.iter():
        tag = local(el.tag)
        cls = el.get("class", "")
        if tag == "rect" and ("sh-bar" in cls or "sh-boxplot-box" in cls):
            x = float(el.get("x", "0"))
            y = float(el.get("y", "0"))
            w = float(el.get("width", "0"))
            h = float(el.get("height", "0"))
            if not (vx - eps <= x and x + w <= x_max + eps and vy - eps <= y and y + h <= y_max + eps):
                bad.append(f"rect({x},{y},{w},{h}) outside ({vx},{vy},{vw},{vh})")
        elif tag == "circle" and "sh-point" in cls:
            cx = float(el.get("cx", "0"))
            cy = float(el.get("cy", "0"))
            r = float(el.get("r", "0"))
            if not (vx - eps <= cx - r and cx + r <= x_max + eps and vy - eps <= cy - r and cy + r <= y_max + eps):
                bad.append(f"circle({cx},{cy},r={r}) outside ({vx},{vy},{vw},{vh})")
        elif tag == "line" and any(
            k in cls for k in ("sh-boxplot-whisker", "sh-boxplot-cap", "sh-boxplot-median", "sh-qq-refline")
        ):
            for px, py in [
                (float(el.get("x1", "0")), float(el.get("y1", "0"))),
                (float(el.get("x2", "0")), float(el.get("y2", "0"))),
            ]:
                if not (vx - eps <= px <= x_max + eps and vy - eps <= py <= y_max + eps):
                    bad.append(f"line({px},{py}) outside ({vx},{vy},{vw},{vh})")
        elif tag == "polyline":
            for pair in (el.get("points") or "").split():
                px, py = [float(v) for v in pair.split(",")]
                if not (vx - eps <= px <= x_max + eps and vy - eps <= py <= y_max + eps):
                    bad.append(f"polyline({px},{py}) outside ({vx},{vy},{vw},{vh})")
    check(f"svg[{label}]: all plotted coordinates lie inside viewBox", not bad, "; ".join(bad[:3]))


def check_svg_basics(svg_path: Path, label: str) -> ET.Element | None:
    if not check(f"svg[{label}]: file exists", svg_path.exists(), str(svg_path)):
        return None
    text = svg_path.read_text(encoding="utf-8")
    try:
        root = ET.fromstring(text)
    except ET.ParseError as exc:
        check(f"svg[{label}]: parses as strict XML", False, str(exc))
        return None
    check(f"svg[{label}]: parses as strict XML", local(root.tag) == "svg", f"root={root.tag}")
    has_title = any(local(c.tag) == "title" and (c.text or "").strip() for c in root)
    has_desc = any(local(c.tag) == "desc" and (c.text or "").strip() for c in root)
    a11y_ok = (
        root.get("role") == "img"
        and bool(root.get("aria-label"))
        and bool(root.get("viewBox"))
        and has_title
        and has_desc
    )
    check(f"svg[{label}]: accessible role/aria-label/title/desc/viewBox", a11y_ok)
    check(
        f"svg[{label}]: no raw <script tag",
        "<script" not in text.lower(),
        "found raw <script tag in SVG",
    )
    check(
        f"svg[{label}]: no NaN or Infinity in SVG markup",
        "NaN" not in text and "Infinity" not in text,
        "found NaN/Infinity in SVG",
    )
    check_viewbox_bounds(root, label)
    return root


def verify_bar_single(root: ET.Element, regions: list[str], means: list[float]) -> None:
    bars = [el for el in root.iter() if local(el.tag) == "rect" and "sh-bar" in el.get("class", "")]
    check("bar[single]: bar count matches categories", len(bars) == len(regions), f"got={len(bars)}")
    if len(bars) != len(regions):
        return

    data_ok = True
    data_detail = ""
    heights: list[tuple[float, float, float]] = []  # (value, height, y)
    for el, cat, want in zip(bars, regions, means):
        got_cat = el.get("data-category")
        got_val = float(el.get("data-value", "nan"))
        h = float(el.get("height", "0"))
        y = float(el.get("y", "0"))
        if got_cat != cat or abs(got_val - want) > 1e-6:
            data_ok = False
            data_detail = f"got ({got_cat!r}, {got_val}) != ({cat!r}, {want})"
        heights.append((want, h, y))
    check("bar[single]: data-category and data-value match table within 1e-6", data_ok, data_detail)

    # Proportionality: h_i / v_i should be constant across all positive bars.
    ratios = [h / v for v, h, _ in heights if v > 0]
    ratio_err = (max(ratios) - min(ratios)) / max(ratios) if ratios else 1.0
    check("bar[single]: bar heights strictly proportional to values", ratio_err < 1e-2, f"rel_err={ratio_err:.4f}")

    # Monotonicity: sorted by value ascending -> strictly larger height & lower SVG y.
    ordered = sorted(heights, key=lambda t: t[0])
    mono_ok = all(
        ordered[i][1] < ordered[i + 1][1] and ordered[i][2] > ordered[i + 1][2]
        for i in range(len(ordered) - 1)
    )
    check("bar[single]: larger value has taller height and lower SVG y", mono_ok, str(ordered))


def verify_bar_grouped(
    root: ET.Element,
    svg_text: str,
    cats: list[str],
    series_list: list[tuple[str, list[float]]],
    xss: str,
) -> None:
    bars = [el for el in root.iter() if local(el.tag) == "rect" and "sh-bar" in el.get("class", "")]
    expected_total = sum(len(vals) for _, vals in series_list)
    check("bar[grouped]: bar count matches all series*categories", len(bars) == expected_total, f"got={len(bars)}")

    by_key = {(el.get("data-series"), el.get("data-category")): el for el in bars}
    data_ok = True
    data_detail = ""
    ratios: list[float] = []
    pos_bottoms: list[float] = []
    neg_tops: list[float] = []
    for sname, vals in series_list:
        for cat, want in zip(cats, vals):
            el = by_key.get((sname, cat))
            if el is None:
                data_ok = False
                data_detail = f"missing bar ({sname!r}, {cat!r})"
                continue
            got_val = float(el.get("data-value", "nan"))
            if abs(got_val - want) > 1e-6:
                data_ok = False
                data_detail = f"({sname}, {cat}): {got_val} != {want}"
            y = float(el.get("y", "0"))
            h = float(el.get("height", "0"))
            if abs(want) > 0:
                ratios.append(h / abs(want))
            if want > 0:
                pos_bottoms.append(y + h)
            elif want < 0:
                neg_tops.append(y)
    check("bar[grouped]: all grouped bar data attributes match within 1e-6", data_ok, data_detail)

    ratio_err = (max(ratios) - min(ratios)) / max(ratios) if ratios else 1.0
    check("bar[grouped]: bar heights proportional to |value| across positive & negative", ratio_err < 1e-2, f"rel_err={ratio_err:.4f}")

    # Positive bars sit above the zero baseline (y + h == zero_y), negative bars hang below it (y == zero_y).
    baseline_ok = bool(pos_bottoms and neg_tops) and all(
        abs(pb - nt) < 0.2 for pb in pos_bottoms for nt in neg_tops
    )
    check(
        "bar[grouped]: positive and negative bars meet cleanly at zero baseline",
        baseline_ok,
        f"pos_bottoms={pos_bottoms[:2]} neg_tops={neg_tops[:2]}",
    )

    escaped_xss = "&lt;script&gt;alert(1)&lt;/script&gt;"
    check(
        "bar[grouped]: XSS payload XML-escaped in title/labels",
        escaped_xss in svg_text and xss not in svg_text,
    )


def verify_line(
    root: ET.Element,
    months: list[str],
    series_list: list[tuple[str, list[float | None]]],
) -> None:
    points = [el for el in root.iter() if local(el.tag) == "circle" and "sh-point" in el.get("class", "")]
    polylines = [el for el in root.iter() if local(el.tag) == "polyline"]
    legend = [el for el in root.iter() if "sh-legend" in el.get("class", "")]

    expected_pts = sum(1 for _, vals in series_list for v in vals if v is not None)
    check("line: point count matches finite points (NaN skipped)", len(points) == expected_pts, f"got={len(points)} want={expected_pts}")
    check("line: polylines drawn for contiguous segments", len(polylines) >= 3, f"polylines={len(polylines)}")
    check("line: legend rendered for multi-series chart", bool(legend))

    by_key = {(el.get("data-series"), el.get("data-category")): el for el in points}
    data_ok = True
    data_detail = ""
    for sname, vals in series_list:
        prev_cx = -1e9
        for m, want in zip(months, vals):
            if want is None:
                if (sname, m) in by_key:
                    data_ok = False
                    data_detail = f"unexpected marker for missing value ({sname}, {m})"
                continue
            el = by_key.get((sname, m))
            if el is None:
                data_ok = False
                data_detail = f"missing marker ({sname}, {m})"
                continue
            got_y = float(el.get("data-y", "nan"))
            if abs(got_y - want) > 1e-6:
                data_ok = False
                data_detail = f"({sname}, {m}): {got_y} != {want}"
            cx = float(el.get("cx", "0"))
            if cx <= prev_cx:
                data_ok = False
                data_detail = f"non-monotonic x at ({sname}, {m}): {cx} <= {prev_cx}"
            prev_cx = cx
    check("line: every marker matches source table within 1e-6 and advances left-to-right", data_ok, data_detail)


def verify_histogram(
    root: ET.Element,
    labels: list[str],
    mids: list[float],
    counts: list[float],
) -> None:
    bins = [el for el in root.iter() if local(el.tag) == "rect" and "sh-hist-bin" in el.get("class", "")]
    check("histogram: bin count matches np.histogram", len(bins) == len(counts), f"got={len(bins)}")
    if len(bins) != len(counts):
        return

    data_ok = True
    data_detail = ""
    ratios: list[float] = []
    geom: list[tuple[float, float]] = []  # (x, x+w)
    for el, lbl, mid, cnt in zip(bins, labels, mids, counts):
        got_bin = el.get("data-bin")
        got_x = float(el.get("data-x", "nan"))
        got_cnt = float(el.get("data-count", "nan"))
        if got_bin != lbl or abs(got_x - mid) > 1e-6 or abs(got_cnt - cnt) > 1e-6:
            data_ok = False
            data_detail = f"got ({got_bin!r}, {got_x}, {got_cnt}) != ({lbl!r}, {mid}, {cnt})"
        x = float(el.get("x", "0"))
        w = float(el.get("width", "0"))
        h = float(el.get("height", "0"))
        geom.append((x, x + w))
        if cnt > 0:
            ratios.append(h / cnt)
    check("histogram: bin labels, midpoints and counts match np.histogram within 1e-6", data_ok, data_detail)

    contiguous = all(abs(geom[i][1] - geom[i + 1][0]) < 0.25 for i in range(len(geom) - 1))
    check("histogram: bin rectangles are contiguous", contiguous, str(geom[:4]))

    ratio_err = (max(ratios) - min(ratios)) / max(ratios) if ratios else 1.0
    check("histogram: bin heights strictly proportional to np.histogram counts", ratio_err < 1e-2, f"rel_err={ratio_err:.4f}")


def verify_scatter(
    root: ET.Element,
    series_list: list[tuple[str, list[float], list[float]]],
) -> None:
    pts = [el for el in root.iter() if local(el.tag) == "circle" and "sh-scatter-point" in el.get("class", "")]
    expected_n = sum(len(xs) for _, xs, _ in series_list)
    check("scatter: point count matches all series points", len(pts) == expected_n, f"got={len(pts)} want={expected_n}")

    expected_rows = [
        (sname, xv, yv)
        for sname, xs, ys in series_list
        for xv, yv in zip(xs, ys)
    ]
    data_ok = len(pts) == len(expected_rows)
    data_detail = ""
    plotted: list[tuple[float, float, float, float]] = []  # (x, y, cx, cy)
    for el, (sname, wx, wy) in zip(pts, expected_rows):
        gs = el.get("data-series")
        gx = float(el.get("data-x", "nan"))
        gy = float(el.get("data-y", "nan"))
        cx = float(el.get("cx", "0"))
        cy = float(el.get("cy", "0"))
        if gs != sname or abs(gx - wx) > 1e-6 or abs(gy - wy) > 1e-6:
            data_ok = False
            data_detail = f"got ({gs!r}, {gx}, {gy}) != ({sname!r}, {wx}, {wy})"
        plotted.append((wx, wy, cx, cy))
    check("scatter: every point data-series/data-x/data-y matches within 1e-6", data_ok, data_detail)

    by_x = sorted(plotted, key=lambda t: t[0])
    mono_x = all(
        by_x[i][2] < by_x[i + 1][2]
        for i in range(len(by_x) - 1)
        if by_x[i + 1][0] - by_x[i][0] > 1e-6
    )
    check("scatter: screen cx is strictly monotonic with data x", mono_x)

    by_y = sorted(plotted, key=lambda t: t[1])
    mono_y = all(
        by_y[i][3] > by_y[i + 1][3]
        for i in range(len(by_y) - 1)
        if by_y[i + 1][1] - by_y[i][1] > 1e-6
    )
    check("scatter: screen cy is strictly inverted-monotonic with data y", mono_y)


def verify_boxplot(
    root: ET.Element,
    groups: list[tuple[str, float, float, float, float, float, list[float]]],
) -> None:
    check("boxplot: data-chart-kind is boxplot", root.get("data-chart-kind") == "boxplot")
    box_groups = [
        el for el in root.iter()
        if local(el.tag) == "g" and "sh-boxplot-group" in el.get("class", "")
    ]
    check("boxplot: group count matches fixture groups", len(box_groups) == len(groups), f"got={len(box_groups)}")
    if len(box_groups) != len(groups):
        return

    data_ok = True
    data_detail = ""
    geom_ok = True
    geom_detail = ""
    tooltip_ok = True
    outlier_ok = True
    outlier_detail = ""

    for el, (gname, w_lo, q1, med, q3, w_hi, outliers) in zip(box_groups, groups):
        got_g = el.get("data-group")
        got_min = float(el.get("data-min", "nan"))
        got_q1 = float(el.get("data-q1", "nan"))
        got_med = float(el.get("data-median", "nan"))
        got_q3 = float(el.get("data-q3", "nan"))
        got_max = float(el.get("data-max", "nan"))
        if (
            got_g != gname
            or abs(got_min - w_lo) > 1e-6
            or abs(got_q1 - q1) > 1e-6
            or abs(got_med - med) > 1e-6
            or abs(got_q3 - q3) > 1e-6
            or abs(got_max - w_hi) > 1e-6
        ):
            data_ok = False
            data_detail = f"{gname}: got ({got_min},{got_q1},{got_med},{got_q3},{got_max}) != ({w_lo},{q1},{med},{q3},{w_hi})"

        if not any(local(c.tag) == "title" and (c.text or "").strip() for c in el):
            tooltip_ok = False

        box_rect = next((c for c in el if local(c.tag) == "rect" and "sh-boxplot-box" in c.get("class", "")), None)
        med_line = next((c for c in el if local(c.tag) == "line" and "sh-boxplot-median" in c.get("class", "")), None)
        hi_cap = next((c for c in el if local(c.tag) == "line" and "sh-boxplot-cap-hi" in c.get("class", "")), None)
        lo_cap = next((c for c in el if local(c.tag) == "line" and "sh-boxplot-cap-lo" in c.get("class", "")), None)
        if box_rect is None or med_line is None or hi_cap is None or lo_cap is None:
            geom_ok = False
            geom_detail = f"{gname}: missing box/median/whisker elements"
        else:
            box_top = float(box_rect.get("y", "0"))
            box_bot = box_top + float(box_rect.get("height", "0"))
            med_y = float(med_line.get("y1", "0"))
            hi_y = float(hi_cap.get("y1", "0"))
            lo_y = float(lo_cap.get("y1", "0"))
            # In SVG coordinates (y increases downward): hi_y <= box_top < med_y < box_bot <= lo_y.
            if not (hi_y <= box_top + 0.1 and box_top < med_y < box_bot and box_bot <= lo_y + 0.1):
                geom_ok = False
                geom_detail = f"{gname}: hi={hi_y} top={box_top} med={med_y} bot={box_bot} lo={lo_y}"

        out_circles = [
            c for c in el
            if local(c.tag) == "circle" and "sh-boxplot-outlier" in c.get("class", "")
        ]
        if len(out_circles) != len(outliers):
            outlier_ok = False
            outlier_detail = f"{gname}: got {len(out_circles)} outliers != {len(outliers)}"
        else:
            for oc, want_ov in zip(out_circles, outliers):
                got_ov = float(oc.get("data-outlier", "nan"))
                if oc.get("data-group") != gname or abs(got_ov - want_ov) > 1e-6:
                    outlier_ok = False
                    outlier_detail = f"{gname}: outlier {got_ov} != {want_ov}"

    check("boxplot: group data-min/q1/median/q3/max match numpy truth within 1e-6", data_ok, data_detail)
    check("boxplot: Q3 box edge above median above Q1, whiskers outside box", geom_ok, geom_detail)
    check("boxplot: outlier circles and data-outlier attributes match within 1e-6", outlier_ok, outlier_detail)
    check("boxplot: every box group carries an accessible <title> tooltip", tooltip_ok)


def verify_qq_plot(
    root: ET.Element,
    series_list: list[tuple[str, list[float], list[float]]],
) -> None:
    check("qq_plot: data-chart-kind is qq_plot", root.get("data-chart-kind") == "qq_plot")
    pts = [el for el in root.iter() if local(el.tag) == "circle" and "sh-qq-point" in el.get("class", "")]
    reflines = [el for el in root.iter() if local(el.tag) == "line" and "sh-qq-refline" in el.get("class", "")]
    legend = [el for el in root.iter() if "sh-legend" in el.get("class", "")]

    expected_n = sum(len(xs) for _, xs, _ in series_list)
    check("qq_plot: point count matches all series quantiles", len(pts) == expected_n, f"got={len(pts)} want={expected_n}")
    check("qq_plot: dashed reference line rendered for every series", len(reflines) == len(series_list) and all(bool(rl.get("stroke-dasharray")) for rl in reflines), f"lines={len(reflines)}")
    check("qq_plot: legend rendered for multi-series Q-Q plot", bool(legend))

    expected_rows = [
        (sname, xv, yv)
        for sname, xs, ys in series_list
        for xv, yv in zip(xs, ys)
    ]
    data_ok = len(pts) == len(expected_rows)
    data_detail = ""
    per_series: dict[str, list[tuple[float, float, float, float]]] = {}
    for el, (sname, wx, wy) in zip(pts, expected_rows):
        gs = el.get("data-series")
        gx = float(el.get("data-x", "nan"))
        gy = float(el.get("data-y", "nan"))
        cx = float(el.get("cx", "0"))
        cy = float(el.get("cy", "0"))
        if gs != sname or abs(gx - wx) > 1e-6 or abs(gy - wy) > 1e-6:
            data_ok = False
            data_detail = f"got ({gs!r}, {gx}, {gy}) != ({sname!r}, {wx}, {wy})"
        per_series.setdefault(sname, []).append((wx, wy, cx, cy))
    check("qq_plot: every point data-series/data-x/data-y matches scipy.stats.norm.ppf within 1e-6", data_ok, data_detail)

    mono_ok = True
    for sname, rows in per_series.items():
        by_x = sorted(rows, key=lambda t: t[0])
        if not all(by_x[i][2] < by_x[i + 1][2] for i in range(len(by_x) - 1) if by_x[i + 1][0] - by_x[i][0] > 1e-6):
            mono_ok = False
        if not all(by_x[i][3] >= by_x[i + 1][3] - 0.1 for i in range(len(by_x) - 1) if by_x[i + 1][1] - by_x[i][1] > 1e-6):
            mono_ok = False
    check("qq_plot: sorted points advance left-to-right and bottom-to-top", mono_ok)

    # Reference lines should have positive slope (upward left-to-right -> y2 < y1 in SVG coords).
    ref_ok = bool(reflines) and all(
        float(rl.get("x2", "0")) > float(rl.get("x1", "0"))
        and float(rl.get("y2", "0")) < float(rl.get("y1", "0"))
        and float(rl.get("data-slope", "0")) > 0.0
        for rl in reflines
    )
    check("qq_plot: dashed reference lines slope positively upward inside plot", ref_ok)


# ---------------------------------------------------------------------------
# Headless Chrome rendering verification


def check_headless_chrome(html_path: Path, tmp: Path) -> None:
    if not check("chrome: /usr/bin/google-chrome exists", CHROME.exists(), str(CHROME)):
        return

    for label, width, height in [("desktop", 1280, 1200), ("mobile", 380, 900)]:
        png = tmp / f"render_{label}.png"
        cmd = [
            str(CHROME),
            "--headless",
            "--disable-gpu",
            "--no-sandbox",
            "--disable-dev-shm-usage",
            f"--window-size={width},{height}",
            f"--screenshot={png}",
            html_path.resolve().as_uri(),
        ]
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
        if not check(
            f"chrome[{label}]: headless screenshot succeeds",
            proc.returncode == 0 and png.exists() and png.stat().st_size > 1000,
            f"rc={proc.returncode} size={png.stat().st_size if png.exists() else 0} err={proc.stderr.strip()[:200]}",
        ):
            continue
        try:
            img = decode_png(png)
        except Exception as exc:  # noqa: BLE001
            check(f"chrome[{label}]: PNG decodes cleanly", False, f"{type(exc).__name__}: {exc}")
            continue
        check(
            f"chrome[{label}]: PNG dimensions match {width}x{height}",
            img.shape[0] == height and img.shape[1] == width,
            f"shape={img.shape}",
        )
        rgb = img[:, :, :3].astype(np.float32)
        std = float(np.std(rgb))
        # Non-blank ink: pixels meaningfully darker than white (#ffffff) and warm paper (#faf8f3).
        not_white = np.any(np.abs(rgb - 255.0) > 12.0, axis=2)
        not_paper = np.any(np.abs(rgb - np.array([250.0, 248.0, 243.0])) > 12.0, axis=2)
        ink_fraction = float(np.mean(not_white & not_paper))
        check(
            f"chrome[{label}]: rendered image is non-blank with visible chart ink",
            std > 5.0 and ink_fraction > 0.01,
            f"std={std:.2f} ink_fraction={ink_fraction:.4f}",
        )


# ---------------------------------------------------------------------------
# SPV chart round-trip verification


def floats_equal(a: list[float | None], b: list[float | None]) -> bool:
    if len(a) != len(b):
        return False
    for va, vb in zip(a, b):
        if va is None and vb is None:
            continue
        if va is None or vb is None:
            return False
        if math.isnan(va) and math.isnan(vb):
            continue
        if abs(float(va) - float(vb)) > 1e-9 * max(1.0, abs(float(va))):
            return False
    return True


def check_spv_charts(spec: dict, spec_path: Path, tmp: Path) -> None:
    spv_path = tmp / "charts.spv"
    proc = run_cli("write-spv", str(spec_path), str(spv_path))
    if not check("spv: write-spv with charts succeeds", proc.returncode == 0 and spv_path.exists(), proc.stderr.strip()[:300]):
        return

    with zipfile.ZipFile(spv_path) as zf:
        bad = zf.testzip()
        check("spv: zip CRCs are valid", bad is None, f"bad={bad}")
        names = zf.namelist()
        check("spv: manifest is final member", bool(names) and names[-1] == MANIFEST)
        structures = [n for n in names if STRUCTURE_RE.match(n)]
        chart_members = [n for n in names if CHART_XML_RE.match(n)]
        expected_charts = [i for i in spec["items"] if i["type"] == "chart"]
        check(
            "spv: one chart XML member per chart",
            len(chart_members) == len(expected_charts),
            f"got={len(chart_members)} want={len(expected_charts)}",
        )

        referenced: list[str] = []
        xml_ok = True
        xml_detail = ""
        for name in structures:
            try:
                root = ET.fromstring(zf.read(name))
            except ET.ParseError as exc:
                xml_ok = False
                xml_detail = f"{name}: {exc}"
                continue
            for node in root.iter():
                if local(node.tag) == "graph":
                    paths = [c.text.strip() for c in node if local(c.tag) == "path" and c.text]
                    referenced.extend(paths)
        check("spv: structure XML parses and references every chart member", xml_ok and sorted(referenced) == sorted(chart_members), xml_detail or f"ref={referenced}")

        svg_payload_ok = True
        svg_detail = ""
        for cm in chart_members:
            try:
                croot = ET.fromstring(zf.read(cm))
            except ET.ParseError as exc:
                svg_payload_ok = False
                svg_detail = f"{cm}: {exc}"
                continue
            has_svg = any(local(el.tag) == "svg" for el in croot.iter())
            if local(croot.tag) != "chart" or not has_svg:
                svg_payload_ok = False
                svg_detail = f"{cm}: missing <chart> or embedded <svg>"
        check("spv: chart XML members parse and contain embedded SVG", svg_payload_ok, svg_detail)

    out_json = tmp / "roundtrip.json"
    proc = run_cli("read-spv", str(spv_path), str(out_json))
    if not check("spv: read-spv succeeds", proc.returncode == 0 and out_json.exists(), proc.stderr.strip()[:300]):
        return

    loaded = json.loads(out_json.read_text(encoding="utf-8"))
    orig_charts = [i for i in spec["items"] if i["type"] == "chart"]
    got_charts = [i for i in loaded["items"] if i["type"] == "chart"]
    check("spv: read-spv recovers all charts", len(got_charts) == len(orig_charts), f"got={len(got_charts)} want={len(orig_charts)}")

    rt_ok = len(got_charts) == len(orig_charts)
    rt_detail = ""
    for idx, (want, got) in enumerate(zip(orig_charts, got_charts)):
        if (
            want["kind"] != got["kind"]
            or want["title"] != got["title"]
            or want.get("subtitle") != got.get("subtitle")
            or want["x_label"] != got["x_label"]
            or want["y_label"] != got["y_label"]
            or len(want["series"]) != len(got["series"])
        ):
            rt_ok = False
            rt_detail = f"chart[{idx}] metadata mismatch: want={want['title']!r} got={got['title']!r}"
            break
        for sidx, (ws, gs) in enumerate(zip(want["series"], got["series"])):
            if (
                ws["name"] != gs["name"]
                or ws["categories"] != gs["categories"]
                or not floats_equal(ws["x"], gs["x"])
                or not floats_equal(ws["y"], gs["y"])
            ):
                rt_ok = False
                rt_detail = f"chart[{idx}].series[{sidx}] mismatch"
                break
    check("spv: every chart kind, title, labels, and series values round-trip identically", rt_ok, rt_detail)


# ---------------------------------------------------------------------------
# XLSX chart data sheets verification


def check_xlsx_charts(spec: dict, spec_path: Path, tmp: Path) -> None:
    xlsx_path = tmp / "charts.xlsx"
    proc = run_cli("write-xlsx", str(spec_path), str(xlsx_path))
    if not check("xlsx: write-xlsx with charts succeeds", proc.returncode == 0 and xlsx_path.exists(), proc.stderr.strip()[:300]):
        return

    try:
        from openpyxl import load_workbook

        wb = load_workbook(xlsx_path)
    except Exception as exc:  # noqa: BLE001
        check("xlsx: openpyxl opens workbook with charts", False, f"{type(exc).__name__}: {exc}")
        return
    check("xlsx: openpyxl opens workbook with charts", True)

    n_tables = sum(1 for i in spec["items"] if i["type"] == "table")
    n_charts = sum(1 for i in spec["items"] if i["type"] == "chart")
    check(
        "xlsx: worksheet count equals tables + charts",
        len(wb.sheetnames) == n_tables + n_charts,
        f"sheets={len(wb.sheetnames)} expected={n_tables + n_charts} ({wb.sheetnames})",
    )

    # Verify every chart sheet contains its title, kind footnote, and numeric values.
    chart_items = [i for i in spec["items"] if i["type"] == "chart"]
    data_items = [i for i in spec["items"] if i["type"] in ("table", "chart")]
    sheets_ok = len(wb.sheetnames) == len(data_items)
    detail = ""
    kind_labels = {
        "bar": "Bar",
        "line": "Line",
        "histogram": "Histogram",
        "scatter": "Scatter",
        "boxplot": "Boxplot",
        "qq_plot": "Q-Q Plot",
    }
    bp_sheet_ok = False
    qq_sheet_ok = False
    for item, sheet_name in zip(data_items, wb.sheetnames):
        if item["type"] != "chart":
            continue
        ws = wb[sheet_name]
        title_val = ws.cell(row=1, column=1).value
        if title_val != item["title"]:
            sheets_ok = False
            detail = f"{sheet_name}: title {title_val!r} != {item['title']!r}"
            break
        all_vals = [
            cell.value
            for row in ws.iter_rows()
            for cell in row
            if cell.value is not None
        ]
        kind_tag = f"Chart kind: {kind_labels[item['kind']]}"
        if kind_tag not in all_vals:
            sheets_ok = False
            detail = f"{sheet_name}: missing {kind_tag!r}"
            break
        nums = [float(v) for v in all_vals if isinstance(v, (int, float)) and not isinstance(v, bool)]
        for s in item["series"]:
            for yv in s["y"]:
                if yv is not None and not any(abs(n - float(yv)) < 1e-6 for n in nums):
                    sheets_ok = False
                    detail = f"{sheet_name}: missing numeric value {yv}"
                    break
        headers = [ws.cell(row=2, column=c).value for c in range(1, ws.max_column + 1)]
        if item["kind"] == "boxplot":
            bp_sheet_ok = headers == ["Group", "Min Whisker", "Q1", "Median", "Q3", "Max Whisker", "Outliers"]
        elif item["kind"] == "qq_plot":
            qq_sheet_ok = (
                "Theoretical Quantile" in headers and "Observed Value" in headers
            )
    check("xlsx: chart data sheets contain titles, chart kinds, and exact numeric values", sheets_ok, detail)
    check("xlsx: boxplot sheet exports tidy five-number summary and outliers columns", bp_sheet_ok)
    check("xlsx: Q-Q plot sheet exports Theoretical Quantile and Observed Value columns", qq_sheet_ok)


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
        "judge": "charts-svg-spv",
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

    spec, truth = build_fixtures()

    with tempfile.TemporaryDirectory(prefix="stubhead-charts-judge-") as raw_tmp:
        tmp = Path(raw_tmp)
        spec_path = tmp / "charts_spec.json"
        spec_path.write_text(json.dumps(spec, ensure_ascii=False), encoding="utf-8")

        # 1. Render all charts to standalone SVG files.
        svg_dir = tmp / "svgs"
        proc = run_cli("svg", str(spec_path), str(svg_dir))
        if check("cli: spvcli svg renders all charts", proc.returncode == 0, proc.stderr.strip()[:300]):
            r0 = check_svg_basics(svg_dir / "chart_0.svg", "bar-single")
            if r0 is not None:
                verify_bar_single(r0, *truth["bar_single"])

            r1 = check_svg_basics(svg_dir / "chart_1.svg", "bar-grouped-xss")
            if r1 is not None:
                verify_bar_grouped(
                    r1,
                    (svg_dir / "chart_1.svg").read_text(encoding="utf-8"),
                    truth["bar_grouped"][0],
                    truth["bar_grouped"][1],
                    truth["xss"],
                )

            r2 = check_svg_basics(svg_dir / "chart_2.svg", "line-multi")
            if r2 is not None:
                verify_line(r2, *truth["line"])

            r3 = check_svg_basics(svg_dir / "chart_3.svg", "histogram")
            if r3 is not None:
                verify_histogram(r3, *truth["histogram"])

            r4 = check_svg_basics(svg_dir / "chart_4.svg", "scatter-multi")
            if r4 is not None:
                verify_scatter(r4, truth["scatter"])

            r5 = check_svg_basics(svg_dir / "chart_5.svg", "empty")
            if r5 is not None:
                check(
                    "edge[empty]: renders fallback message",
                    "No data to display" in (svg_dir / "chart_5.svg").read_text(encoding="utf-8"),
                )

            r6 = check_svg_basics(svg_dir / "chart_6.svg", "single-point")
            if r6 is not None:
                pts = [el for el in r6.iter() if local(el.tag) == "circle" and "sh-scatter-point" in el.get("class", "")]
                check("edge[single]: renders exact single scatter point", len(pts) == 1)

            r7 = check_svg_basics(svg_dir / "chart_7.svg", "boxplot-multi")
            if r7 is not None:
                verify_boxplot(r7, truth["boxplot"])

            r8 = check_svg_basics(svg_dir / "chart_8.svg", "qq-plot-multi")
            if r8 is not None:
                verify_qq_plot(r8, truth["qq_plot"])

        # 2. Render standalone HTML and verify escaping + headless Chrome screenshots.
        html_path = tmp / "report.html"
        proc = run_cli("write-html", str(spec_path), str(html_path))
        if check("html: write-html with charts succeeds", proc.returncode == 0 and html_path.exists(), proc.stderr.strip()[:300]):
            html_text = html_path.read_text(encoding="utf-8")
            n_charts = sum(1 for item in spec["items"] if item["type"] == "chart")
            check(
                "html: embeds inline <svg> inside <figure class=\"sh-chart\"> for every chart",
                html_text.count('<figure class="sh-chart">') == n_charts
                and html_text.count("<svg ") == n_charts,
                f"figures={html_text.count('<figure class=\"sh-chart\">')} svgs={html_text.count('<svg ')}",
            )
            check(
                "html: hostile <script> is escaped with zero raw script tags",
                "<script" not in html_text.lower()
                and "&lt;script&gt;alert(1)&lt;/script&gt;" in html_text,
            )
            check_headless_chrome(html_path, tmp)

        # 3. SPV round-trip.
        check_spv_charts(spec, spec_path, tmp)

        # 4. XLSX chart data sheets.
        check_xlsx_charts(spec, spec_path, tmp)

    return finish(json_out)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
