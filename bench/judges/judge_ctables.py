#!/usr/bin/env python3
"""Independent Python oracle judge for Stubhead's SPSS CTABLES engine.

Generates deterministic market-research survey datasets (.sav via pyreadstat or
inline SPSS syntax), runs `stubhead run`, parses the emitted CSV tables, and
independently verifies every cell against numpy / pandas / scipy.stats.

Also checks both PSPP `ctables.at` CSV conformance tests (properly unwrapping
m4 `[[...]]` quoting).

Usage: judge_ctables.py [--json out.json] [--filter substring]
"""
import csv
import json
import math
import os
import re
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np
import pandas as pd
import pyreadstat
import scipy.stats as st

ROOT = Path(__file__).resolve().parents[1]
BIN = os.environ.get(
    "STUBHEAD_BIN", str(ROOT.parent / "target" / "release" / "stubhead")
)
PSPP_CTABLES_AT = ROOT / "tools" / "pspp" / "tests" / "language" / "commands" / "ctables.at"


# --------------------------------------------------------------------------
# Helpers


def parse_tables(text: str):
    tables = []
    current = None
    for line in text.splitlines():
        if line.startswith("Table: "):
            current = {"title": line[len("Table: "):], "header": [], "rows": []}
            tables.append(current)
            continue
        if current is None or not line.strip():
            continue
        cells = next(csv.reader([line]))
        if not current["header"]:
            current["header"] = cells
        else:
            current["rows"].append(cells)
    return tables


def to_num(text: str):
    s = text.strip()
    if s.endswith("%"):
        s = s[:-1]
    try:
        return float(s)
    except ValueError:
        return None


def approx_eq(got_text: str, expected: float, tol: float = 1e-2) -> bool:
    val = to_num(got_text)
    if val is None:
        return False
    return abs(val - expected) <= tol


def run_sps(sps_text: str, tmp: Path):
    sps_path = tmp / "run.sps"
    sps_path.write_text(sps_text)
    proc = subprocess.run(
        [BIN, "run", str(sps_path)],
        cwd=tmp,
        capture_output=True,
        text=True,
        timeout=60,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"stubhead failed (rc={proc.returncode}): {proc.stderr.strip()}")
    return parse_tables(proc.stdout), proc.stdout


def run_sps_html(sps_text: str, tmp: Path) -> str:
    sps_path = tmp / "run_html.sps"
    sps_path.write_text(sps_text)
    proc = subprocess.run(
        [BIN, "run", str(sps_path), "--html"],
        cwd=tmp,
        capture_output=True,
        text=True,
        timeout=60,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"stubhead --html failed (rc={proc.returncode}): {proc.stderr.strip()}")
    return proc.stdout


def write_sav(df: pd.DataFrame, path: Path, weight: str = None, **kwargs):
    pyreadstat.write_sav(df, str(path), **kwargs)
    if weight is not None:
        index = list(df.columns).index(weight) + 1
        data = bytearray(path.read_bytes())
        struct.pack_into("<i", data, 76, index)
        path.write_bytes(data)


def weighted_aempirical(values: np.ndarray, weights: np.ndarray, p_pct: float) -> float:
    """Independent Python implementation of SPSS 32 / R type=2 weighted AEMPIRICAL quantile."""
    df = pd.DataFrame({"x": values, "w": weights})
    df = df[(df["w"] > 0) & df["x"].notna()]
    if df.empty:
        return math.nan
    grouped = df.groupby("x", sort=True)["w"].sum().reset_index()
    xs = grouped["x"].to_numpy(dtype=float)
    ws = grouped["w"].to_numpy(dtype=float)
    total_w = float(ws.sum())
    target = (p_pct / 100.0) * total_w
    eps = 1e-12 * max(total_w, 1.0)
    if target <= eps:
        return float(xs[0])
    if target >= total_w - eps:
        return float(xs[-1])
    cum = 0.0
    for i in range(len(xs)):
        cum += ws[i]
        if cum > target + eps:
            return float(xs[i])
        if abs(cum - target) <= eps:
            if i + 1 < len(xs):
                return float(0.5 * (xs[i] + xs[i + 1]))
            return float(xs[i])
    return float(xs[-1])


def make_survey_df() -> pd.DataFrame:
    """Deterministic 240-respondent market-research survey dataset."""
    rng = np.random.default_rng(20261202)
    n = 240
    gender = rng.choice([1.0, 2.0], size=n, p=[0.48, 0.52])
    age = rng.choice([1.0, 2.0, 3.0], size=n, p=[0.30, 0.40, 0.30])
    region = rng.choice(["North", "South"], size=n, p=[0.55, 0.45])
    brand = rng.choice([1.0, 2.0, 3.0], size=n, p=[0.45, 0.35, 0.20])

    # Make q_sat (1..5 Likert + 99 user-missing) depend strongly on gender & age
    # so banner significance testing has clear true positives and true negatives.
    q_sat = np.zeros(n)
    q_rec = np.zeros(n)
    spend = np.zeros(n)
    for i in range(n):
        if gender[i] == 1.0:
            q_sat[i] = rng.choice([1.0, 2.0, 3.0, 4.0, 5.0], p=[0.35, 0.30, 0.15, 0.12, 0.08])
            q_rec[i] = rng.choice([1.0, 2.0], p=[0.75, 0.25])
            spend[i] = rng.normal(120.0, 25.0)
        else:
            q_sat[i] = rng.choice([1.0, 2.0, 3.0, 4.0, 5.0], p=[0.10, 0.15, 0.20, 0.30, 0.25])
            q_rec[i] = rng.choice([1.0, 2.0], p=[0.30, 0.70])
            spend[i] = rng.normal(85.0, 20.0)
    spend = np.round(np.clip(spend, 10.0, 300.0), 2)

    # Inject user-missing code 99 on a few q_sat rows.
    q_sat_miss = q_sat.copy()
    q_sat_miss[[3, 17, 42, 88, 121]] = 99.0

    # Fractional survey weights + a few 0-weight and negative-weight rows to verify dropping.
    wt = np.round(rng.uniform(0.5, 2.5, size=n), 2)
    wt[[0, 10, 20]] = 0.0
    wt[[5]] = -1.0

    # Small-count variable with rare categories for HIDESMALLCOUNTS.
    rare = np.array([1.0] * 180 + [2.0] * 50 + [3.0] * 7 + [4.0] * 3)

    # Multiple-response columns (separate RNG so cases 01-24 stay bit-identical).
    rng_mr = np.random.default_rng(20261203)
    aw_1 = np.zeros(n)
    aw_2 = np.zeros(n)
    aw_3 = np.zeros(n)
    aw_4 = np.zeros(n)
    co_1 = np.zeros(n)
    co_2 = np.zeros(n)
    co_3 = np.zeros(n)
    co_4 = np.zeros(n)
    for i in range(n):
        if i % 20 == 0:
            # 12 respondents with no brand awareness at all (tests unique base < N)
            continue
        if region[i] == "North":
            aw_1[i] = float(rng_mr.random() < 0.82)
            aw_2[i] = float(rng_mr.random() < 0.70)
            aw_3[i] = float(rng_mr.random() < 0.30)
            aw_4[i] = float(rng_mr.random() < 0.25)
        else:
            aw_1[i] = float(rng_mr.random() < 0.35)
            aw_2[i] = float(rng_mr.random() < 0.40)
            aw_3[i] = float(rng_mr.random() < 0.78)
            aw_4[i] = float(rng_mr.random() < 0.65)
        if i % 16 != 0:
            co_1[i] = float(aw_1[i] == 1.0 and rng_mr.random() < 0.70)
            co_2[i] = float(aw_2[i] == 1.0 and rng_mr.random() < 0.65)
            co_3[i] = float(aw_3[i] == 1.0 and rng_mr.random() < 0.60)
            co_4[i] = float(aw_4[i] == 1.0 and rng_mr.random() < 0.55)

    # MCGROUP: top 3 feature mentions (1..5), with NaNs and deliberate duplicates!
    top1 = rng_mr.choice([1.0, 2.0, 3.0, 4.0, 5.0], size=n, p=[0.30, 0.25, 0.20, 0.15, 0.10])
    top2 = rng_mr.choice([1.0, 2.0, 3.0, 4.0, 5.0], size=n, p=[0.20, 0.30, 0.20, 0.15, 0.15])
    top3 = rng_mr.choice([1.0, 2.0, 3.0, 4.0, 5.0], size=n, p=[0.15, 0.20, 0.25, 0.20, 0.20])
    # Force explicit duplicates on several rows so COUNTDUPLICATES=YES vs NO differs strongly.
    for i in range(0, 60, 2):
        top2[i] = top1[i]
    # Leave some top3 missing and some completely missing respondents.
    top3[180:220] = np.nan
    top1[230:] = np.nan
    top2[230:] = np.nan
    top3[230:] = np.nan

    # String MDGROUP: channels used ("Yes" / "No")
    str_f1 = np.where(rng_mr.random(n) < 0.68, "Yes", "No")
    str_f2 = np.where(rng_mr.random(n) < 0.55, "Yes", "No")
    str_f3 = np.where(rng_mr.random(n) < 0.38, "Yes", "No")
    for i in range(0, n, 24):
        str_f1[i] = "No"
        str_f2[i] = "No"
        str_f3[i] = "No"

    return pd.DataFrame(
        {
            "gender": gender,
            "age": age,
            "region": region,
            "brand": brand,
            "q_sat": q_sat,
            "q_sat_miss": q_sat_miss,
            "q_rec": q_rec,
            "spend": spend,
            "wt": wt,
            "rare": rare,
            "aw_1": aw_1,
            "aw_2": aw_2,
            "aw_3": aw_3,
            "aw_4": aw_4,
            "co_1": co_1,
            "co_2": co_2,
            "co_3": co_3,
            "co_4": co_4,
            "top1": top1,
            "top2": top2,
            "top3": top3,
            "str_f1": str_f1,
            "str_f2": str_f2,
            "str_f3": str_f3,
        }
    )


def col_idx_matching(header, *substrings) -> int:
    for idx, h in enumerate(header):
        if all(s in h for s in substrings):
            return idx
    raise AssertionError(f"no header matching {substrings!r} in {header!r}")


def find_row_by_cat(rows, cat_label: str, stub_col: int = 1):
    for row in rows:
        if stub_col < len(row) and row[stub_col] == cat_label:
            return row
    raise AssertionError(f"row with label {cat_label!r} at col {stub_col} not found in {rows!r}")


def find_row_by_labels(rows, pairs):
    """Find first row where row[idx] == expected for every (idx, expected) pair,
    tracking carried-forward suppressed stub labels."""
    carried = {}
    for row in rows:
        for i, cell in enumerate(row):
            if cell != "":
                carried[i] = cell
                # Clear deeper stub columns when an outer column changes
                for k in list(carried.keys()):
                    if k > i:
                        del carried[k]
        if all(carried.get(idx, row[idx] if idx < len(row) else "") == val for idx, val in pairs):
            return row
    raise AssertionError(f"row matching {pairs!r} not found")


# --------------------------------------------------------------------------
# 35 Independent Oracle Test Cases (24 Core/Banner + 11 MRSETS)


def build_cases(df: pd.DataFrame, sav_path: Path, sav_wt_path: Path):
    cases = []

    def add(name, fn):
        cases.append((name, fn))

    # 1. 1-way categorical counts
    def c01(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\nCTABLES /TABLE brand [COUNT F8.0].\n", tmp
        )
        t = tables[0]
        vc = df["brand"].value_counts()
        for code, lbl in [(1.0, "Brand A"), (2.0, "Brand B"), (3.0, "Brand C")]:
            row = find_row_by_cat(t["rows"], lbl)
            ci = col_idx_matching(t["header"], "Count")
            assert approx_eq(row[ci], float(vc[code]), 1e-6), f"{lbl}: {row[ci]} != {vc[code]}"

    add("01_one_way_counts", c01)

    # 2. 1-way categorical counts + column/table %
    def c02(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\nCTABLES /TABLE brand [COUNT F8.0, COLPCT.COUNT PCT40.1, TABLEPCT.COUNT PCT40.1].\n",
            tmp,
        )
        t = tables[0]
        vc = df["brand"].value_counts()
        tot = len(df)
        c_cnt = col_idx_matching(t["header"], "Count")
        c_cp = col_idx_matching(t["header"], "Column %")
        c_tp = col_idx_matching(t["header"], "Table %")
        for code, lbl in [(1.0, "Brand A"), (2.0, "Brand B"), (3.0, "Brand C")]:
            row = find_row_by_cat(t["rows"], lbl)
            exp_pct = 100.0 * vc[code] / tot
            assert approx_eq(row[c_cnt], float(vc[code]), 1e-6)
            assert approx_eq(row[c_cp], exp_pct, 0.06)
            assert approx_eq(row[c_tp], exp_pct, 0.06)

    add("02_one_way_counts_col_table_pct", c02)

    # 3. 2-way stub BY banner counts
    def c03(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\nCTABLES /TABLE brand [COUNT F8.0] BY gender.\n", tmp
        )
        t = tables[0]
        ct = pd.crosstab(df["brand"], df["gender"])
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            ci = col_idx_matching(t["header"], g_lbl, "Count")
            for b_code, b_lbl in [(1.0, "Brand A"), (2.0, "Brand B"), (3.0, "Brand C")]:
                row = find_row_by_cat(t["rows"], b_lbl)
                assert approx_eq(row[ci], float(ct.loc[b_code, g_code]), 1e-6)

    add("03_two_way_counts", c03)

    # 4. 2-way stub BY banner column %
    def c04(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\nCTABLES /TABLE brand [COLPCT.COUNT PCT40.2] BY gender.\n",
            tmp,
        )
        t = tables[0]
        ct = pd.crosstab(df["brand"], df["gender"], normalize="columns") * 100.0
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            ci = col_idx_matching(t["header"], g_lbl, "Column %")
            for b_code, b_lbl in [(1.0, "Brand A"), (2.0, "Brand B"), (3.0, "Brand C")]:
                row = find_row_by_cat(t["rows"], b_lbl)
                assert approx_eq(row[ci], float(ct.loc[b_code, g_code]), 0.01)

    add("04_two_way_colpct", c04)

    # 5. 2-way stub BY banner row %
    def c05(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\nCTABLES /TABLE brand [ROWPCT.COUNT PCT40.2] BY gender.\n",
            tmp,
        )
        t = tables[0]
        ct = pd.crosstab(df["brand"], df["gender"], normalize="index") * 100.0
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            ci = col_idx_matching(t["header"], g_lbl, "Row %")
            for b_code, b_lbl in [(1.0, "Brand A"), (2.0, "Brand B"), (3.0, "Brand C")]:
                row = find_row_by_cat(t["rows"], b_lbl)
                assert approx_eq(row[ci], float(ct.loc[b_code, g_code]), 0.01)

    add("05_two_way_rowpct", c05)

    # 6. 2-way stub BY banner table %
    def c06(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\nCTABLES /TABLE brand [TABLEPCT.COUNT PCT40.2] BY gender.\n",
            tmp,
        )
        t = tables[0]
        ct = pd.crosstab(df["brand"], df["gender"], normalize="all") * 100.0
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            ci = col_idx_matching(t["header"], g_lbl, "Table %")
            for b_code, b_lbl in [(1.0, "Brand A"), (2.0, "Brand B"), (3.0, "Brand C")]:
                row = find_row_by_cat(t["rows"], b_lbl)
                assert approx_eq(row[ci], float(ct.loc[b_code, g_code]), 0.01)

    add("06_two_way_tablepct", c06)

    # 7. Stacked banners (stub BY b1 + b2)
    def c07(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\nCTABLES /TABLE brand [COUNT F8.0, COLPCT.COUNT PCT40.1] BY gender + age.\n",
            tmp,
        )
        t = tables[0]
        ct_g = pd.crosstab(df["brand"], df["gender"])
        ct_a = pd.crosstab(df["brand"], df["age"])
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            ci = col_idx_matching(t["header"], g_lbl, "Count")
            for b_code, b_lbl in [(1.0, "Brand A"), (2.0, "Brand B"), (3.0, "Brand C")]:
                row = find_row_by_cat(t["rows"], b_lbl)
                assert approx_eq(row[ci], float(ct_g.loc[b_code, g_code]), 1e-6)
        for a_code, a_lbl in [(1.0, "18-34"), (2.0, "35-54"), (3.0, "55+")]:
            ci = col_idx_matching(t["header"], a_lbl, "Count")
            cp = col_idx_matching(t["header"], a_lbl, "Column %")
            col_tot = ct_a[a_code].sum()
            for b_code, b_lbl in [(1.0, "Brand A"), (2.0, "Brand B"), (3.0, "Brand C")]:
                row = find_row_by_cat(t["rows"], b_lbl)
                assert approx_eq(row[ci], float(ct_a.loc[b_code, a_code]), 1e-6)
                assert approx_eq(row[cp], 100.0 * ct_a.loc[b_code, a_code] / col_tot, 0.06)

    add("07_stacked_banners", c07)

    # 8. Stacked stubs (s1 + s2 BY banner)
    def c08(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\nCTABLES /TABLE brand + q_rec [COUNT F8.0, COLPCT.COUNT PCT40.1] BY gender.\n",
            tmp,
        )
        t = tables[0]
        ct_b = pd.crosstab(df["brand"], df["gender"])
        ct_r = pd.crosstab(df["q_rec"], df["gender"])
        ci_m = col_idx_matching(t["header"], "Male", "Count")
        cp_m = col_idx_matching(t["header"], "Male", "Column %")
        row_ba = find_row_by_labels(t["rows"], [(0, "Preferred Brand"), (1, "Brand A")])
        assert approx_eq(row_ba[ci_m], float(ct_b.loc[1.0, 1.0]), 1e-6)
        assert approx_eq(row_ba[cp_m], 100.0 * ct_b.loc[1.0, 1.0] / ct_b[1.0].sum(), 0.06)
        row_yes = find_row_by_labels(t["rows"], [(0, "Would Recommend"), (1, "Yes")])
        assert approx_eq(row_yes[ci_m], float(ct_r.loc[1.0, 1.0]), 1e-6)
        assert approx_eq(row_yes[cp_m], 100.0 * ct_r.loc[1.0, 1.0] / ct_r[1.0].sum(), 0.06)

    add("08_stacked_stubs", c08)

    # 9. Stacked stubs BY stacked banners (s1 + s2 BY b1 + b2)
    def c09(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\nCTABLES /TABLE brand + q_rec [COUNT F8.0] BY gender + region.\n",
            tmp,
        )
        t = tables[0]
        ct_br = pd.crosstab(df["brand"], df["region"])
        ct_rr = pd.crosstab(df["q_rec"], df["region"])
        ci_n = col_idx_matching(t["header"], "North", "Count")
        ci_s = col_idx_matching(t["header"], "South", "Count")
        r1 = find_row_by_labels(t["rows"], [(0, "Preferred Brand"), (1, "Brand B")])
        assert approx_eq(r1[ci_n], float(ct_br.loc[2.0, "North"]), 1e-6)
        assert approx_eq(r1[ci_s], float(ct_br.loc[2.0, "South"]), 1e-6)
        r2 = find_row_by_labels(t["rows"], [(0, "Would Recommend"), (1, "No")])
        assert approx_eq(r2[ci_n], float(ct_rr.loc[2.0, "North"]), 1e-6)
        assert approx_eq(r2[ci_s], float(ct_rr.loc[2.0, "South"]), 1e-6)

    add("09_stacked_stubs_by_stacked_banners", c09)

    # 10. Nested banners (stub BY b1 > b2)
    def c10(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\nCTABLES /TABLE brand [COUNT F8.0] BY region > gender.\n",
            tmp,
        )
        t = tables[0]
        for reg in ["North", "South"]:
            for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
                ci = col_idx_matching(t["header"], reg, g_lbl, "Count")
                sub = df[(df["region"] == reg) & (df["gender"] == g_code)]
                for b_code, b_lbl in [(1.0, "Brand A"), (2.0, "Brand B"), (3.0, "Brand C")]:
                    row = find_row_by_cat(t["rows"], b_lbl)
                    exp = float((sub["brand"] == b_code).sum())
                    assert approx_eq(row[ci], exp, 1e-6)

    add("10_nested_banners", c10)

    # 11. Nested stubs (s1 > s2 BY banner)
    def c11(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\nCTABLES /TABLE region > brand [COUNT F8.0] BY gender.\n",
            tmp,
        )
        t = tables[0]
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            ci = col_idx_matching(t["header"], g_lbl, "Count")
            for reg in ["North", "South"]:
                for b_code, b_lbl in [(1.0, "Brand A"), (2.0, "Brand B"), (3.0, "Brand C")]:
                    row = find_row_by_labels(t["rows"], [(1, reg), (3, b_lbl)])
                    exp = float(
                        ((df["region"] == reg) & (df["brand"] == b_code) & (df["gender"] == g_code)).sum()
                    )
                    assert approx_eq(row[ci], exp, 1e-6)

    add("11_nested_stubs", c11)

    # 12. Scale variable summary (MEAN, STDDEV, SEMEAN, MINIMUM, MAXIMUM, SUM)
    def c12(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES /TABLE gender > spend [MEAN F8.4, STDDEV F8.4, SEMEAN F8.4, MINIMUM F8.2, MAXIMUM F8.2, SUM F8.2, VALIDN F8.0].\n",
            tmp,
        )
        t = tables[0]
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            vals = df.loc[df["gender"] == g_code, "spend"].to_numpy()
            row = find_row_by_cat(t["rows"], g_lbl)
            assert approx_eq(row[col_idx_matching(t["header"], "Mean")], float(np.mean(vals)), 1e-3)
            assert approx_eq(
                row[col_idx_matching(t["header"], "Standard Deviation")],
                float(np.std(vals, ddof=1)),
                1e-3,
            )
            assert approx_eq(
                row[col_idx_matching(t["header"], "Standard Error")],
                float(st.sem(vals, ddof=1)),
                1e-3,
            )
            assert approx_eq(row[col_idx_matching(t["header"], "Minimum")], float(np.min(vals)), 1e-2)
            assert approx_eq(row[col_idx_matching(t["header"], "Maximum")], float(np.max(vals)), 1e-2)
            assert approx_eq(row[col_idx_matching(t["header"], "Sum")], float(np.sum(vals)), 1e-1)
            assert approx_eq(row[col_idx_matching(t["header"], "Valid N")], float(len(vals)), 1e-6)

    add("12_scale_summary", c12)

    # 13. Scale variable percentiles & median unweighted (PTILE 10, 25, MEDIAN, 75, 90)
    def c13(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES /TABLE gender > spend [PTILE 10 F8.4, PTILE 25 F8.4, MEDIAN F8.4, PTILE 75 F8.4, PTILE 90 F8.4]\n"
            "  /CATEGORIES VARIABLES=gender TOTAL=YES.\n",
            tmp,
        )
        t = tables[0]
        checks = [
            ("Male", df.loc[df["gender"] == 1.0, "spend"].to_numpy()),
            ("Female", df.loc[df["gender"] == 2.0, "spend"].to_numpy()),
            ("Total", df["spend"].to_numpy()),
        ]
        for lbl, arr in checks:
            row = find_row_by_cat(t["rows"], lbl)
            for hdr, q in [
                ("Percentile 10.00", 0.10),
                ("Percentile 25.00", 0.25),
                ("Median", 0.50),
                ("Percentile 75.00", 0.75),
                ("Percentile 90.00", 0.90),
            ]:
                # numpy 'averaged_inverted_cdf' == R quantile(type=2) == SPSS AEMPIRICAL
                exp = float(np.quantile(arr, q, method="averaged_inverted_cdf"))
                assert approx_eq(row[col_idx_matching(t["header"], hdr)], exp, 1e-3), (
                    f"{lbl} {hdr}: got {row[col_idx_matching(t['header'], hdr)]} exp {exp}"
                )

    add("13_scale_ptiles_unweighted", c13)

    # 14. Weighted categorical banner table (with WEIGHT BY and weight<=0 cases)
    def c14(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_wt_path}'.\n"
            "CTABLES /TABLE brand [COUNT F8.2, COLPCT.COUNT PCT40.2] BY gender.\n",
            tmp,
        )
        t = tables[0]
        pos = df[df["wt"] > 0]
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            ci = col_idx_matching(t["header"], g_lbl, "Count")
            cp = col_idx_matching(t["header"], g_lbl, "Column %")
            g_tot = pos.loc[pos["gender"] == g_code, "wt"].sum()
            for b_code, b_lbl in [(1.0, "Brand A"), (2.0, "Brand B"), (3.0, "Brand C")]:
                row = find_row_by_cat(t["rows"], b_lbl)
                exp_w = float(pos.loc[(pos["brand"] == b_code) & (pos["gender"] == g_code), "wt"].sum())
                assert approx_eq(row[ci], exp_w, 0.01)
                assert approx_eq(row[cp], 100.0 * exp_w / g_tot, 0.02)

    add("14_weighted_categorical_banner", c14)

    # 15. Weighted scale percentiles (fractional weights matching SPSS AEMPIRICAL)
    def c15(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "WEIGHT BY wt.\n"
            "CTABLES /TABLE gender > spend [COUNT F8.2, PTILE 25 F8.4, MEDIAN F8.4, PTILE 75 F8.4]\n"
            "  /CATEGORIES VARIABLES=gender TOTAL=YES.\n",
            tmp,
        )
        t = tables[0]
        pos = df[df["wt"] > 0]
        for lbl, sub in [
            ("Male", pos[pos["gender"] == 1.0]),
            ("Female", pos[pos["gender"] == 2.0]),
            ("Total", pos),
        ]:
            row = find_row_by_cat(t["rows"], lbl)
            xs = sub["spend"].to_numpy()
            ws = sub["wt"].to_numpy()
            assert approx_eq(row[col_idx_matching(t["header"], "Count")], float(ws.sum()), 0.01)
            for hdr, p in [("Percentile 25.00", 25.0), ("Median", 50.0), ("Percentile 75.00", 75.0)]:
                exp = weighted_aempirical(xs, ws, p)
                assert approx_eq(row[col_idx_matching(t["header"], hdr)], exp, 1e-3)

    add("15_weighted_scale_ptiles", c15)

    # 16. Totals (TOTAL=YES, POSITION=AFTER and POSITION=BEFORE, custom LABEL)
    def c16(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES /TABLE brand [COUNT F8.0, COLPCT.COUNT PCT40.1] BY gender\n"
            "  /CATEGORIES VARIABLES=brand TOTAL=YES LABEL='All Brands' POSITION=AFTER\n"
            "  /CATEGORIES VARIABLES=gender TOTAL=YES LABEL='All Respondents' POSITION=BEFORE.\n",
            tmp,
        )
        t = tables[0]
        # Total column must appear BEFORE Male & Female
        ci_tot = col_idx_matching(t["header"], "All Respondents", "Count")
        ci_male = col_idx_matching(t["header"], "Male", "Count")
        assert ci_tot < ci_male, f"expected All Respondents before Male: {t['header']}"
        # Total row must be last row
        assert t["rows"][-1][1] == "All Brands"
        assert approx_eq(t["rows"][-1][ci_tot], float(len(df)), 1e-6)
        cp_tot = col_idx_matching(t["header"], "All Respondents", "Column %")
        assert approx_eq(t["rows"][-1][cp_tot], 100.0, 0.01)

    add("16_totals_after_before_custom_label", c16)

    # 17. Subtotals (Top 2 Box, Neutral, Bottom 2 Box)
    def c17(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES /TABLE q_sat [COUNT F8.0, COLPCT.COUNT PCT40.1] BY gender\n"
            "  /CATEGORIES VARIABLES=q_sat [1 THRU 2, SUBTOTAL='Top 2 Box', 3, SUBTOTAL='Neutral', 4 THRU 5, SUBTOTAL='Bottom 2 Box'] TOTAL=YES.\n",
            tmp,
        )
        t = tables[0]
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            ci = col_idx_matching(t["header"], g_lbl, "Count")
            cp = col_idx_matching(t["header"], g_lbl, "Column %")
            sub = df[df["gender"] == g_code]["q_sat"]
            t2b = float(sub.isin([1.0, 2.0]).sum())
            b2b = float(sub.isin([4.0, 5.0]).sum())
            r_t2b = find_row_by_cat(t["rows"], "Top 2 Box")
            r_b2b = find_row_by_cat(t["rows"], "Bottom 2 Box")
            assert approx_eq(r_t2b[ci], t2b, 1e-6)
            assert approx_eq(r_t2b[cp], 100.0 * t2b / len(sub), 0.06)
            assert approx_eq(r_b2b[ci], b2b, 1e-6)
            assert approx_eq(r_b2b[cp], 100.0 * b2b / len(sub), 0.06)

    add("17_subtotals_boxes", c17)

    # 18. PCOMPUTE net score (NPS) and ratio expression
    def c18(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /PCOMPUTE &nps = EXPR([4 THRU 5] - [1 THRU 2])\n"
            "  /PPROPERTIES &nps LABEL='NPS Net'\n"
            "  /PCOMPUTE &promo_ratio = EXPR([4 THRU 5] / ([1 THRU 5]) * 100)\n"
            "  /PPROPERTIES &promo_ratio LABEL='% Promoters' FORMAT=COUNT PCT40.1\n"
            "  /TABLE q_sat [COUNT F8.0, COLPCT.COUNT PCT40.1] BY gender\n"
            "  /CATEGORIES VARIABLES=q_sat [1, 2, 3, 4, 5, &nps, &promo_ratio] TOTAL=YES.\n",
            tmp,
        )
        t = tables[0]
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            ci = col_idx_matching(t["header"], g_lbl, "Count")
            cp = col_idx_matching(t["header"], g_lbl, "Column %")
            sub = df[df["gender"] == g_code]["q_sat"]
            prom = float(sub.isin([4.0, 5.0]).sum())
            detr = float(sub.isin([1.0, 2.0]).sum())
            n_g = float(len(sub))
            r_nps = find_row_by_cat(t["rows"], "NPS Net")
            r_rat = find_row_by_cat(t["rows"], "% Promoters")
            assert approx_eq(r_nps[ci], prom - detr, 1e-6)
            assert approx_eq(r_nps[cp], 100.0 * (prom - detr) / n_g, 0.08)
            assert r_rat[ci].endswith("%"), f"expected PCT format on ratio, got {r_rat[ci]!r}"
            assert approx_eq(r_rat[ci], 100.0 * prom / n_g, 0.06)

    add("18_pcompute_nps_and_ratio", c18)

    # 19. MISSING=INCLUDE vs MISSING=EXCLUDE with user-missing codes
    def c19(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "MISSING VALUES q_sat_miss (99).\n"
            "CTABLES /TABLE q_sat_miss [COUNT F8.0] /CATEGORIES VARIABLES=q_sat_miss MISSING=EXCLUDE TOTAL=YES.\n"
            "CTABLES /TABLE q_sat_miss [COUNT F8.0] /CATEGORIES VARIABLES=q_sat_miss MISSING=INCLUDE TOTAL=YES.\n",
            tmp,
        )
        t_excl, t_incl = tables[0], tables[1]
        c_excl = col_idx_matching(t_excl["header"], "Count")
        c_incl = col_idx_matching(t_incl["header"], "Count")
        r_tot_excl = find_row_by_cat(t_excl["rows"], "Total")
        r_tot_incl = find_row_by_cat(t_incl["rows"], "Total")
        n_miss = int((df["q_sat_miss"] == 99.0).sum())
        assert approx_eq(r_tot_excl[c_excl], float(len(df) - n_miss), 1e-6)
        assert approx_eq(r_tot_incl[c_incl], float(len(df)), 1e-6)
        r_99 = find_row_by_cat(t_incl["rows"], "Refused")
        assert approx_eq(r_99[c_incl], float(n_miss), 1e-6)

    add("19_missing_include_vs_exclude", c19)

    # 20. Column-proportion significance testing (COMPARETEST TYPE=PROP) vs scipy.stats
    def c20(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES /TABLE q_rec [COUNT F8.0, COLPCT.COUNT PCT40.1] BY gender\n"
            "  /COMPARETEST TYPE=PROP ALPHA=0.05 ADJUST=NONE.\n",
            tmp,
        )
        assert len(tables) == 2, f"expected main + comparison table, got {len(tables)}"
        comp = tables[1]
        assert comp["title"] == "Comparisons of Column Proportions"
        # Independently compute two-proportion z-test with scipy.stats.norm.sf
        ct = pd.crosstab(df["q_rec"], df["gender"])
        n_m, n_f = float(ct[1.0].sum()), float(ct[2.0].sum())

        def sig_pair(c1, n1, c2, n2, alpha=0.05):
            p1, p2 = c1 / n1, c2 / n2
            pp = (c1 + c2) / (n1 + n2)
            se = math.sqrt(pp * (1.0 - pp) * (1.0 / n1 + 1.0 / n2))
            z = (p1 - p2) / se
            pval = 2.0 * float(st.norm.sf(abs(z)))
            return (p1 > p2) and (pval < alpha)

        ci_a = col_idx_matching(comp["header"], "Male", "(A)")
        ci_b = col_idx_matching(comp["header"], "Female", "(B)")
        for code, lbl in [(1.0, "Yes"), (2.0, "No")]:
            c_m, c_f = float(ct.loc[code, 1.0]), float(ct.loc[code, 2.0])
            exp_a = "B" if sig_pair(c_m, n_m, c_f, n_f) else ""
            exp_b = "A" if sig_pair(c_f, n_f, c_m, n_m) else ""
            row = find_row_by_cat(comp["rows"], lbl)
            assert row[ci_a] == exp_a, f"{lbl} col A: got {row[ci_a]!r} exp {exp_a!r}"
            assert row[ci_b] == exp_b, f"{lbl} col B: got {row[ci_b]!r} exp {exp_b!r}"

    add("20_comparetest_prop_ztest", c20)

    # 21. String categorical variables, value labels display, VLABELS, & KEY=COUNT ORDER=D
    def c21(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /VLABELS VARIABLES=brand DISPLAY=NAME\n"
            "  /TABLE brand [COUNT F8.0] BY region\n"
            "  /CATEGORIES VARIABLES=brand ORDER=D KEY=COUNT.\n",
            tmp,
        )
        t = tables[0]
        assert t["rows"][0][0] == "brand", f"expected VLABELS NAME 'brand', got {t['rows'][0][0]!r}"
        # Check descending order by total count
        order_exp = df["brand"].value_counts().index.tolist()
        lbl_map = {1.0: "Brand A", 2.0: "Brand B", 3.0: "Brand C"}
        got_order = [r[1] for r in t["rows"]]
        assert got_order == [lbl_map[c] for c in order_exp], f"got {got_order} exp {[lbl_map[c] for c in order_exp]}"
        # String banner North & South counts exact
        ct = pd.crosstab(df["brand"], df["region"])
        for reg in ["North", "South"]:
            ci = col_idx_matching(t["header"], reg, "Count")
            for code, lbl in lbl_map.items():
                row = find_row_by_cat(t["rows"], lbl)
                assert approx_eq(row[ci], float(ct.loc[code, reg]), 1e-6)

    add("21_string_vars_value_labels_vlabels", c21)

    # 22. Custom /TITLES, /HIDESMALLCOUNTS COUNT=5, and /FORMAT EMPTY='-'
    def c22(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /TITLES TITLE='Confidential Rare Segment Audit' CORNER='Segment'\n"
            "  /HIDESMALLCOUNTS COUNT=5\n"
            "  /FORMAT EMPTY='-'\n"
            "  /TABLE rare [COUNT F8.0].\n",
            tmp,
        )
        t = tables[0]
        assert t["title"] == "Confidential Rare Segment Audit"
        assert t["header"][0] == "Segment"
        ci = col_idx_matching(t["header"], "Count")
        # rare: 1->180, 2->50, 3->7, 4->3 (<5)
        r3 = find_row_by_cat(t["rows"], "3.00")
        r4 = find_row_by_cat(t["rows"], "4.00")
        assert approx_eq(r3[ci], 7.0, 1e-6)
        assert r4[ci] == "<5", f"expected '<5' for count=3, got {r4[ci]!r}"

    add("22_titles_hidesmallcounts_format", c22)

    # 23 & 24. Exact PSPP ctables.at CSV conformance tests (properly unwrapping m4 [[...]])
    def check_pspp_block(setup_title: str):
        def _fn(tmp):
            if not PSPP_CTABLES_AT.exists():
                raise RuntimeError(f"missing {PSPP_CTABLES_AT}")
            at_text = PSPP_CTABLES_AT.read_text(errors="replace")
            blk = at_text.split(f"AT_SETUP([{setup_title}])")[1].split("AT_CLEANUP")[0]
            sps = re.search(r"AT_DATA\(\[ctables\.sps\],\s*\[\[(.*?)\]\]\)", blk, re.S).group(1)
            exp = re.search(
                r"AT_CHECK\(\[pspp ctables\.sps -O format=csv\],\s*\[0\],\s*\[\[(.*?)\]\]\)",
                blk,
                re.S,
            ).group(1)
            _, stdout = run_sps(sps, tmp)
            norm = lambda s: "\n".join(ln.rstrip() for ln in s.splitlines() if ln.strip())
            if norm(stdout) != norm(exp):
                el = norm(exp).splitlines()
                gl = norm(stdout).splitlines()
                for i in range(max(len(el), len(gl))):
                    e = el[i] if i < len(el) else "<missing>"
                    g = gl[i] if i < len(gl) else "<missing>"
                    if e != g:
                        raise AssertionError(f"line {i + 1}: expected {e!r} got {g!r}")
                raise AssertionError("output mismatch")
        return _fn

    add("23_pspp_ctables_ptile", check_pspp_block("CTABLES PTILE"))
    add("24_pspp_ctables_aempirical", check_pspp_block("CTABLES PTILE and MEDIAN like SPSS"))

    # ------------------------------------------------------------------
    # Cases 25–35: Multiple Response Sets (MDGROUP & MCGROUP)

    aw_vars = ["aw_1", "aw_2", "aw_3", "aw_4"]
    aw_labels = {"aw_1": "Apex", "aw_2": "Beacon", "aw_3": "Crest", "aw_4": "Delta"}
    co_vars = ["co_1", "co_2", "co_3", "co_4"]
    co_labels = {
        "co_1": "Consider Apex",
        "co_2": "Consider Beacon",
        "co_3": "Consider Crest",
        "co_4": "Consider Delta",
    }
    top_vars = ["top1", "top2", "top3"]
    top_labels = {1.0: "Price", 2.0: "Quality", 3.0: "Design", 4.0: "Support", 5.0: "Speed"}
    str_vars = ["str_f1", "str_f2", "str_f3"]
    str_labels = {"str_f1": "Mobile App", "str_f2": "Web Portal", "str_f3": "API Access"}

    # 25. MDGROUP 1-way counts + % of cases (>100%) + % of responses (=100%) + Total unique base
    def c25(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /MDGROUP NAME=$brands LABEL='Brand Awareness' VARIABLES=aw_1 TO aw_4 VALUE=1\n"
            "  /TABLE $brands [COUNT F8.0, RESPONSES F8.0, COLPCT.COUNT PCT40.2, COLPCT.RESPONSES.COUNT PCT40.2, VALIDN F8.0]\n"
            "  /CATEGORIES VARIABLES=$brands TOTAL=YES.\n",
            tmp,
        )
        t = tables[0]
        mat = (df[aw_vars].to_numpy() == 1.0)
        any_resp = mat.any(axis=1)
        base_n = float(any_resp.sum())
        tot_resp = float(mat.sum())
        assert base_n < len(df), "expected some respondents with 0 awareness"

        c_cnt = col_idx_matching(t["header"], "Count")
        c_rsp = col_idx_matching(t["header"], "Responses")
        c_cp = col_idx_matching(t["header"], "Column %")
        c_crp = col_idx_matching(t["header"], "Column Responses %")
        c_vn = col_idx_matching(t["header"], "Valid N")

        sum_cp = 0.0
        sum_crp = 0.0
        for v in aw_vars:
            lbl = aw_labels[v]
            cnt = float((df[v] == 1.0).sum())
            exp_cp = 100.0 * cnt / base_n
            exp_crp = 100.0 * cnt / tot_resp
            sum_cp += exp_cp
            sum_crp += exp_crp
            row = find_row_by_cat(t["rows"], lbl)
            assert approx_eq(row[c_cnt], cnt, 1e-6)
            assert approx_eq(row[c_rsp], cnt, 1e-6)
            assert approx_eq(row[c_cp], exp_cp, 0.02)
            assert approx_eq(row[c_crp], exp_crp, 0.02)
            assert approx_eq(row[c_vn], cnt, 1e-6)

        assert sum_cp > 100.0, f"expected multi-select COLPCT sum > 100%, got {sum_cp}"
        assert abs(sum_crp - 100.0) < 1e-9
        r_tot = find_row_by_cat(t["rows"], "Total")
        assert approx_eq(r_tot[c_cnt], base_n, 1e-6)
        assert approx_eq(r_tot[c_rsp], tot_resp, 1e-6)
        assert approx_eq(r_tot[c_cp], 100.0, 0.01)
        assert approx_eq(r_tot[c_crp], 100.0, 0.01)
        assert approx_eq(r_tot[c_vn], base_n, 1e-6)

    add("25_mrset_mdgroup_1way_counts_pcts_total", c25)

    # 26. MDGROUP 2-way banner ($brands BY region) counts + COLPCT.COUNT + COLPCT.RESPONSES.COUNT + ROWPCT + TABLEPCT
    def c26(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /MDGROUP NAME=$brands LABEL='Brand Awareness' VARIABLES=aw_1 aw_2 aw_3 aw_4 VALUE=1\n"
            "  /TABLE $brands [COUNT F8.0, COLPCT.COUNT PCT40.2, COLPCT.RESPONSES.COUNT PCT40.2, ROWPCT.COUNT PCT40.2, TABLEPCT.COUNT PCT40.2] BY region\n"
            "  /CATEGORIES VARIABLES=$brands TOTAL=YES.\n",
            tmp,
        )
        t = tables[0]
        table_base = float((df[aw_vars].to_numpy() == 1.0).any(axis=1).sum())
        for reg in ["North", "South"]:
            sub = df[df["region"] == reg]
            mat = (sub[aw_vars].to_numpy() == 1.0)
            col_base = float(mat.any(axis=1).sum())
            col_resp = float(mat.sum())
            ci_cnt = col_idx_matching(t["header"], reg, "Count")
            ci_cp = col_idx_matching(t["header"], reg, "Column %")
            ci_crp = col_idx_matching(t["header"], reg, "Column Responses %")
            ci_rp = col_idx_matching(t["header"], reg, "Row %")
            ci_tp = col_idx_matching(t["header"], reg, "Table %")
            for v in aw_vars:
                lbl = aw_labels[v]
                cnt = float((sub[v] == 1.0).sum())
                row_base = float((df[v] == 1.0).sum())
                row = find_row_by_cat(t["rows"], lbl)
                assert approx_eq(row[ci_cnt], cnt, 1e-6)
                assert approx_eq(row[ci_cp], 100.0 * cnt / col_base, 0.02)
                assert approx_eq(row[ci_crp], 100.0 * cnt / col_resp, 0.02)
                assert approx_eq(row[ci_rp], 100.0 * cnt / row_base, 0.02)
                assert approx_eq(row[ci_tp], 100.0 * cnt / table_base, 0.02)
            r_tot = find_row_by_cat(t["rows"], "Total")
            assert approx_eq(r_tot[ci_cnt], col_base, 1e-6)
            assert approx_eq(r_tot[ci_cp], 100.0, 0.01)
            assert approx_eq(r_tot[ci_crp], 100.0, 0.01)

    add("26_mrset_mdgroup_2way_banner", c26)

    # 27. MDGROUP sorted descending by count (ORDER=D KEY=COUNT) + custom Total label
    def c27(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /MDGROUP NAME=$brands LABEL='Brand Awareness' VARIABLES=aw_1 TO aw_4 VALUE=1\n"
            "  /TABLE $brands [COUNT F8.0]\n"
            "  /CATEGORIES VARIABLES=$brands ORDER=D KEY=COUNT TOTAL=YES LABEL='Unique Aware Base' POSITION=BEFORE.\n",
            tmp,
        )
        t = tables[0]
        counts = [(aw_labels[v], float((df[v] == 1.0).sum())) for v in aw_vars]
        counts.sort(key=lambda x: -x[1])
        expected_labels = ["Unique Aware Base"] + [lbl for lbl, _ in counts]
        got_labels = [r[1] for r in t["rows"]]
        assert got_labels == expected_labels, f"got {got_labels} exp {expected_labels}"
        ci = col_idx_matching(t["header"], "Count")
        base_n = float((df[aw_vars].to_numpy() == 1.0).any(axis=1).sum())
        assert approx_eq(t["rows"][0][ci], base_n, 1e-6)
        for idx, (_, exp_c) in enumerate(counts, start=1):
            assert approx_eq(t["rows"][idx][ci], exp_c, 1e-6)

    add("27_mrset_mdgroup_sort_desc_custom_total", c27)

    # 28. MCGROUP ($top3 BY gender) with COUNTDUPLICATES=NO (deduplicated per respondent)
    def c28(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /MCGROUP NAME=$top3 LABEL='Top 3 Features' VARIABLES=top1 top2 top3\n"
            "  /MRSETS COUNTDUPLICATES=NO\n"
            "  /TABLE $top3 [COUNT F8.0, RESPONSES F8.0, COLPCT.COUNT PCT40.2, COLPCT.RESPONSES.COUNT PCT40.2] BY gender\n"
            "  /CATEGORIES VARIABLES=$top3 TOTAL=YES.\n",
            tmp,
        )
        t = tables[0]
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            sub = df[df["gender"] == g_code]
            vals = sub[top_vars].to_numpy()
            # Deduplicate per respondent
            per_code = {k: 0.0 for k in top_labels}
            base_n = 0.0
            tot_resp = 0.0
            for r in vals:
                valid = {float(x) for x in r if not math.isnan(x)}
                if valid:
                    base_n += 1.0
                    tot_resp += len(valid)
                    for k in valid:
                        per_code[k] += 1.0
            ci_cnt = col_idx_matching(t["header"], g_lbl, "Count")
            ci_rsp = col_idx_matching(t["header"], g_lbl, "Responses")
            ci_cp = col_idx_matching(t["header"], g_lbl, "Column %")
            ci_crp = col_idx_matching(t["header"], g_lbl, "Column Responses %")
            for code, lbl in top_labels.items():
                row = find_row_by_cat(t["rows"], lbl)
                assert approx_eq(row[ci_cnt], per_code[code], 1e-6)
                assert approx_eq(row[ci_rsp], per_code[code], 1e-6)
                assert approx_eq(row[ci_cp], 100.0 * per_code[code] / base_n, 0.02)
                assert approx_eq(row[ci_crp], 100.0 * per_code[code] / tot_resp, 0.02)
            r_tot = find_row_by_cat(t["rows"], "Total")
            assert approx_eq(r_tot[ci_cnt], base_n, 1e-6)
            assert approx_eq(r_tot[ci_rsp], tot_resp, 1e-6)
            assert approx_eq(r_tot[ci_cp], 100.0, 0.01)
            assert approx_eq(r_tot[ci_crp], 100.0, 0.01)

    add("28_mrset_mcgroup_countduplicates_no", c28)

    # 29. MCGROUP ($top3 BY gender) with COUNTDUPLICATES=YES (all mentions counted)
    def c29(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /MCGROUP NAME=$top3 LABEL='Top 3 Features' VARIABLES=top1 top2 top3\n"
            "  /MRSETS COUNTDUPLICATES=YES\n"
            "  /TABLE $top3 [COUNT F8.0, RESPONSES F8.0, COLPCT.COUNT PCT40.2, COLPCT.RESPONSES.COUNT PCT40.2] BY gender\n"
            "  /CATEGORIES VARIABLES=$top3 TOTAL=YES.\n",
            tmp,
        )
        t = tables[0]
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            sub = df[df["gender"] == g_code]
            vals = sub[top_vars].to_numpy()
            per_code = {k: 0.0 for k in top_labels}
            dedup_total = 0.0
            base_n = 0.0
            tot_resp = 0.0
            for r in vals:
                valid_list = [float(x) for x in r if not math.isnan(x)]
                if valid_list:
                    base_n += 1.0
                    tot_resp += len(valid_list)
                    dedup_total += len(set(valid_list))
                    for k in valid_list:
                        per_code[k] += 1.0
            assert tot_resp > dedup_total, "expected duplicate mentions in test data"
            ci_cnt = col_idx_matching(t["header"], g_lbl, "Count")
            ci_rsp = col_idx_matching(t["header"], g_lbl, "Responses")
            ci_cp = col_idx_matching(t["header"], g_lbl, "Column %")
            ci_crp = col_idx_matching(t["header"], g_lbl, "Column Responses %")
            for code, lbl in top_labels.items():
                row = find_row_by_cat(t["rows"], lbl)
                assert approx_eq(row[ci_cnt], per_code[code], 1e-6)
                assert approx_eq(row[ci_rsp], per_code[code], 1e-6)
                assert approx_eq(row[ci_cp], 100.0 * per_code[code] / base_n, 0.02)
                assert approx_eq(row[ci_crp], 100.0 * per_code[code] / tot_resp, 0.02)
            r_tot = find_row_by_cat(t["rows"], "Total")
            # Total COUNT must remain unique respondent base while RESPONSES counts all mentions!
            assert approx_eq(r_tot[ci_cnt], base_n, 1e-6)
            assert approx_eq(r_tot[ci_rsp], tot_resp, 1e-6)
            assert approx_eq(r_tot[ci_cp], 100.0, 0.01)
            assert approx_eq(r_tot[ci_crp], 100.0, 0.01)

    add("29_mrset_mcgroup_countduplicates_yes", c29)

    # 30. Weighted MDGROUP banner table (fractional weights + weight<=0 cases dropped)
    def c30(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_wt_path}'.\n"
            "CTABLES\n"
            "  /MDGROUP NAME=$brands LABEL='Brand Awareness' VARIABLES=aw_1 TO aw_4 VALUE=1\n"
            "  /TABLE $brands [COUNT F8.2, RESPONSES F8.2, COLPCT.COUNT PCT40.2, COLPCT.RESPONSES.COUNT PCT40.2] BY region\n"
            "  /CATEGORIES VARIABLES=$brands TOTAL=YES.\n",
            tmp,
        )
        t = tables[0]
        pos = df[df["wt"] > 0]
        for reg in ["North", "South"]:
            sub = pos[pos["region"] == reg]
            w = sub["wt"].to_numpy()
            mat = (sub[aw_vars].to_numpy() == 1.0)
            col_base = float(w[mat.any(axis=1)].sum())
            col_resp = float((mat.sum(axis=1) * w).sum())
            ci_cnt = col_idx_matching(t["header"], reg, "Count")
            ci_rsp = col_idx_matching(t["header"], reg, "Responses")
            ci_cp = col_idx_matching(t["header"], reg, "Column %")
            ci_crp = col_idx_matching(t["header"], reg, "Column Responses %")
            for j, v in enumerate(aw_vars):
                lbl = aw_labels[v]
                w_cnt = float(w[mat[:, j]].sum())
                row = find_row_by_cat(t["rows"], lbl)
                assert approx_eq(row[ci_cnt], w_cnt, 0.02)
                assert approx_eq(row[ci_rsp], w_cnt, 0.02)
                assert approx_eq(row[ci_cp], 100.0 * w_cnt / col_base, 0.02)
                assert approx_eq(row[ci_crp], 100.0 * w_cnt / col_resp, 0.02)
            r_tot = find_row_by_cat(t["rows"], "Total")
            assert approx_eq(r_tot[ci_cnt], col_base, 0.02)
            assert approx_eq(r_tot[ci_rsp], col_resp, 0.02)
            assert approx_eq(r_tot[ci_cp], 100.0, 0.01)
            assert approx_eq(r_tot[ci_crp], 100.0, 0.01)

    add("30_mrset_weighted_mdgroup_banner", c30)

    # 31. Stacked stub combining $brands + q_sat BY region + gender
    def c31(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /MDGROUP NAME=$brands LABEL='Brand Awareness' VARIABLES=aw_1 TO aw_4 VALUE=1\n"
            "  /TABLE $brands + q_sat [COUNT F8.0, COLPCT.COUNT PCT40.1] BY region + gender.\n",
            tmp,
        )
        t = tables[0]
        for reg in ["North", "South"]:
            sub = df[df["region"] == reg]
            base_b = float((sub[aw_vars].to_numpy() == 1.0).any(axis=1).sum())
            ci_c = col_idx_matching(t["header"], reg, "Count")
            ci_p = col_idx_matching(t["header"], reg, "Column %")
            r_apex = find_row_by_labels(t["rows"], [(0, "Brand Awareness"), (1, "Apex")])
            cnt_apex = float((sub["aw_1"] == 1.0).sum())
            assert approx_eq(r_apex[ci_c], cnt_apex, 1e-6)
            assert approx_eq(r_apex[ci_p], 100.0 * cnt_apex / base_b, 0.06)
            r_sat5 = find_row_by_labels(t["rows"], [(0, "Overall Satisfaction"), (1, "Very Satisfied")])
            cnt_sat5 = float((sub["q_sat"] == 5.0).sum())
            assert approx_eq(r_sat5[ci_c], cnt_sat5, 1e-6)
            assert approx_eq(r_sat5[ci_p], 100.0 * cnt_sat5 / len(sub), 0.06)
        for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
            sub = df[df["gender"] == g_code]
            base_b = float((sub[aw_vars].to_numpy() == 1.0).any(axis=1).sum())
            ci_c = col_idx_matching(t["header"], g_lbl, "Count")
            ci_p = col_idx_matching(t["header"], g_lbl, "Column %")
            r_crest = find_row_by_labels(t["rows"], [(0, "Brand Awareness"), (1, "Crest")])
            cnt_crest = float((sub["aw_3"] == 1.0).sum())
            assert approx_eq(r_crest[ci_c], cnt_crest, 1e-6)
            assert approx_eq(r_crest[ci_p], 100.0 * cnt_crest / base_b, 0.06)

    add("31_mrset_stacked_stub_and_banner", c31)

    # 32. Nested banner ($brands BY region > gender) and nested stub (region > $brands BY gender)
    def c32(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /MDGROUP NAME=$brands LABEL='Brand Awareness' VARIABLES=aw_1 TO aw_4 VALUE=1\n"
            "  /TABLE $brands [COUNT F8.0, COLPCT.COUNT PCT40.2] BY region > gender\n"
            "  /TABLE region > $brands [COUNT F8.0] BY gender.\n",
            tmp,
        )
        t_ban, t_stub = tables[0], tables[1]
        for reg in ["North", "South"]:
            for g_code, g_lbl in [(1.0, "Male"), (2.0, "Female")]:
                sub = df[(df["region"] == reg) & (df["gender"] == g_code)]
                base_n = float((sub[aw_vars].to_numpy() == 1.0).any(axis=1).sum())
                ci_c = col_idx_matching(t_ban["header"], reg, g_lbl, "Count")
                ci_p = col_idx_matching(t_ban["header"], reg, g_lbl, "Column %")
                ci_stub = col_idx_matching(t_stub["header"], g_lbl, "Count")
                for v in aw_vars:
                    lbl = aw_labels[v]
                    cnt = float((sub[v] == 1.0).sum())
                    r_ban = find_row_by_cat(t_ban["rows"], lbl)
                    assert approx_eq(r_ban[ci_c], cnt, 1e-6)
                    assert approx_eq(r_ban[ci_p], 100.0 * cnt / base_n, 0.02)
                    r_st = find_row_by_labels(t_stub["rows"], [(1, reg), (3, lbl)])
                    assert approx_eq(r_st[ci_stub], cnt, 1e-6)

    add("32_mrset_nested_banner_and_stub", c32)

    # 33. MDGROUP x MDGROUP cross ($awareness BY $consideration)
    def c33(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /MDGROUP NAME=$awareness LABEL='Awareness' VARIABLES=aw_1 TO aw_4 VALUE=1\n"
            "  /MDGROUP NAME=$consideration LABEL='Consideration' VARIABLES=co_1 TO co_4 VALUE=1\n"
            "  /TABLE $awareness [COUNT F8.0, COLPCT.COUNT PCT40.2, ROWPCT.COUNT PCT40.2, TABLEPCT.COUNT PCT40.2] BY $consideration\n"
            "  /CATEGORIES VARIABLES=$awareness TOTAL=YES\n"
            "  /CATEGORIES VARIABLES=$consideration TOTAL=YES.\n",
            tmp,
        )
        t = tables[0]
        aw_mat = (df[aw_vars].to_numpy() == 1.0)
        co_mat = (df[co_vars].to_numpy() == 1.0)
        aw_any = aw_mat.any(axis=1)
        co_any = co_mat.any(axis=1)
        grand_base = float((aw_any & co_any).sum())

        for j, cv in enumerate(co_vars):
            c_lbl = co_labels[cv]
            col_mask = co_mat[:, j]
            col_base = float((aw_any & col_mask).sum())
            ci_cnt = col_idx_matching(t["header"], c_lbl, "Count")
            ci_cp = col_idx_matching(t["header"], c_lbl, "Column %")
            ci_rp = col_idx_matching(t["header"], c_lbl, "Row %")
            ci_tp = col_idx_matching(t["header"], c_lbl, "Table %")
            for i, av in enumerate(aw_vars):
                a_lbl = aw_labels[av]
                row_mask = aw_mat[:, i]
                row_base = float((row_mask & co_any).sum())
                cnt = float((row_mask & col_mask).sum())
                row = find_row_by_cat(t["rows"], a_lbl)
                assert approx_eq(row[ci_cnt], cnt, 1e-6)
                assert approx_eq(row[ci_cp], 100.0 * cnt / col_base, 0.02)
                assert approx_eq(row[ci_rp], 100.0 * cnt / row_base, 0.02)
                assert approx_eq(row[ci_tp], 100.0 * cnt / grand_base, 0.02)
            r_tot = find_row_by_cat(t["rows"], "Total")
            assert approx_eq(r_tot[ci_cnt], col_base, 1e-6)
            assert approx_eq(r_tot[ci_cp], 100.0, 0.01)

        ci_tot_cnt = col_idx_matching(t["header"], "Consideration: Total", "Count")
        ci_tot_tp = col_idx_matching(t["header"], "Consideration: Total", "Table %")
        r_tot = find_row_by_cat(t["rows"], "Total")
        assert approx_eq(r_tot[ci_tot_cnt], grand_base, 1e-6)
        assert approx_eq(r_tot[ci_tot_tp], 100.0, 0.01)

    add("33_mrset_by_mrset_cross", c33)

    # 34. MDGROUP with COMPARETEST TYPE=PROP ALPHA=0.05 (verified vs scipy.stats on respondent bases)
    def c34(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /MDGROUP NAME=$brands LABEL='Brand Awareness' VARIABLES=aw_1 TO aw_4 VALUE=1\n"
            "  /TABLE $brands [COUNT F8.0, COLPCT.COUNT PCT40.1] BY region\n"
            "  /CATEGORIES VARIABLES=$brands TOTAL=YES\n"
            "  /COMPARETEST TYPE=PROP ALPHA=0.05 ADJUST=NONE.\n",
            tmp,
        )
        assert len(tables) == 2, f"expected main + comparison table, got {len(tables)}"
        comp = tables[1]
        assert comp["title"] == "Comparisons of Column Proportions"
        # Total row must be excluded from comparison table
        assert len(comp["rows"]) == len(aw_vars), f"expected {len(aw_vars)} rows, got {len(comp['rows'])}"

        sub_n = df[df["region"] == "North"]
        sub_s = df[df["region"] == "South"]
        n_north = float((sub_n[aw_vars].to_numpy() == 1.0).any(axis=1).sum())
        n_south = float((sub_s[aw_vars].to_numpy() == 1.0).any(axis=1).sum())

        def sig_pair(c1, n1, c2, n2, alpha=0.05):
            p1, p2 = c1 / n1, c2 / n2
            pp = (c1 + c2) / (n1 + n2)
            se = math.sqrt(pp * (1.0 - pp) * (1.0 / n1 + 1.0 / n2))
            z = (p1 - p2) / se
            pval = 2.0 * float(st.norm.sf(abs(z)))
            return (p1 > p2) and (pval < alpha)

        ci_a = col_idx_matching(comp["header"], "North", "(A)")
        ci_b = col_idx_matching(comp["header"], "South", "(B)")
        for v in aw_vars:
            lbl = aw_labels[v]
            c_n = float((sub_n[v] == 1.0).sum())
            c_s = float((sub_s[v] == 1.0).sum())
            exp_a = "B" if sig_pair(c_n, n_north, c_s, n_south) else ""
            exp_b = "A" if sig_pair(c_s, n_south, c_n, n_north) else ""
            row = find_row_by_cat(comp["rows"], lbl)
            assert row[ci_a] == exp_a, f"{lbl} North(A): got {row[ci_a]!r} exp {exp_a!r}"
            assert row[ci_b] == exp_b, f"{lbl} South(B): got {row[ci_b]!r} exp {exp_b!r}"

    add("34_mrset_comparetest_prop_ztest", c34)

    # 35. String MDGROUP (VALUE='Yes') in rows and in columns
    def c35(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES\n"
            "  /MDGROUP NAME=$channels LABEL='Active Channels' VARIABLES=str_f1 TO str_f3 VALUE='Yes'\n"
            "  /TABLE $channels [COUNT F8.0, COLPCT.COUNT PCT40.2, COLPCT.RESPONSES.COUNT PCT40.2] BY region\n"
            "  /TABLE region [COUNT F8.0, ROWPCT.COUNT PCT40.2] BY $channels\n"
            "  /CATEGORIES VARIABLES=$channels TOTAL=YES.\n",
            tmp,
        )
        t_row, t_col = tables[0], tables[1]
        for reg in ["North", "South"]:
            sub = df[df["region"] == reg]
            mat = (sub[str_vars].to_numpy() == "Yes")
            base_n = float(mat.any(axis=1).sum())
            tot_resp = float(mat.sum())
            ci_cnt = col_idx_matching(t_row["header"], reg, "Count")
            ci_cp = col_idx_matching(t_row["header"], reg, "Column %")
            ci_crp = col_idx_matching(t_row["header"], reg, "Column Responses %")
            r_reg = find_row_by_cat(t_col["rows"], reg)
            for j, v in enumerate(str_vars):
                lbl = str_labels[v]
                cnt = float(mat[:, j].sum())
                r_ch = find_row_by_cat(t_row["rows"], lbl)
                assert approx_eq(r_ch[ci_cnt], cnt, 1e-6)
                assert approx_eq(r_ch[ci_cp], 100.0 * cnt / base_n, 0.02)
                assert approx_eq(r_ch[ci_crp], 100.0 * cnt / tot_resp, 0.02)
                # Also verify MRSET in columns (region BY $channels)
                ci_cc = col_idx_matching(t_col["header"], lbl, "Count")
                ci_cr = col_idx_matching(t_col["header"], lbl, "Row %")
                assert approx_eq(r_reg[ci_cc], cnt, 1e-6)
                assert approx_eq(r_reg[ci_cr], 100.0 * cnt / base_n, 0.02)
            r_tot = find_row_by_cat(t_row["rows"], "Total")
            assert approx_eq(r_tot[ci_cnt], base_n, 1e-6)
            ci_ctot = col_idx_matching(t_col["header"], "Active Channels: Total", "Count")
            assert approx_eq(r_reg[ci_ctot], base_n, 1e-6)

    add("35_mrset_string_mdgroup_and_columns", c35)

    # 36. Stacked multi-banner COMPARETEST TYPE=PROP (region + gender, separate comparison table + footnotes)
    def c36(tmp):
        sps = (
            f"GET FILE='{sav_path}'.\n"
            "CTABLES /TABLE q_rec [COUNT F8.0, COLPCT.COUNT PCT40.1] BY region + gender\n"
            "  /COMPARETEST TYPE=PROP ALPHA=0.05 ADJUST=NONE.\n"
        )
        tables, _ = run_sps(sps, tmp)
        html = run_sps_html(sps, tmp)
        assert len(tables) == 2, f"expected main + comparison table, got {len(tables)}"
        comp = tables[1]
        assert comp["title"] == "Comparisons of Column Proportions"

        def sig_pair(c1, n1, c2, n2, alpha=0.05):
            p1, p2 = c1 / n1, c2 / n2
            pp = (c1 + c2) / (n1 + n2)
            se = math.sqrt(pp * (1.0 - pp) * (1.0 / n1 + 1.0 / n2))
            z = (p1 - p2) / se
            pval = 2.0 * float(st.norm.sf(abs(z)))
            return (p1 > p2) and (pval < alpha)

        # Group 1: region (North=A, South=B)
        ci_rn = col_idx_matching(comp["header"], "North", "(A)")
        ci_rs = col_idx_matching(comp["header"], "South", "(B)")
        # Group 2: gender (Male=A, Female=B)
        ci_gm = col_idx_matching(comp["header"], "Male", "(A)")
        ci_gf = col_idx_matching(comp["header"], "Female", "(B)")

        ct_r = pd.crosstab(df["q_rec"], df["region"])
        ct_g = pd.crosstab(df["q_rec"], df["gender"])
        n_n, n_s = float(ct_r["North"].sum()), float(ct_r["South"].sum())
        n_m, n_f = float(ct_g[1.0].sum()), float(ct_g[2.0].sum())

        for code, lbl in [(1.0, "Yes"), (2.0, "No")]:
            row = find_row_by_cat(comp["rows"], lbl)
            cn, cs = float(ct_r.loc[code, "North"]), float(ct_r.loc[code, "South"])
            cm, cf = float(ct_g.loc[code, 1.0]), float(ct_g.loc[code, 2.0])
            assert row[ci_rn] == ("B" if sig_pair(cn, n_n, cs, n_s) else "")
            assert row[ci_rs] == ("A" if sig_pair(cs, n_s, cn, n_n) else "")
            assert row[ci_gm] == ("B" if sig_pair(cm, n_m, cf, n_f) else "")
            assert row[ci_gf] == ("A" if sig_pair(cf, n_f, cm, n_m) else "")
        assert "Comparison groups:" in html, "expected multi-banner Comparison groups footnote"
        assert "Group 1:" in html and "Group 2:" in html, "expected Group 1 and Group 2 in footnote"

    add("36_stacked_banner_comparetest_prop_separate", c36)

    # 37. Stacked multi-banner COMPARETEST APA=YES (merged into Column % cells, headers (A)/(B), footnotes)
    def c37(tmp):
        sps = (
            f"GET FILE='{sav_path}'.\n"
            "CTABLES /TABLE q_rec [COUNT F8.0, COLPCT.COUNT PCT40.1] BY region + gender\n"
            "  /COMPARETEST TYPE=PROP ALPHA=0.05 ADJUST=NONE APA=YES.\n"
        )
        tables, _ = run_sps(sps, tmp)
        html = run_sps_html(sps, tmp)
        assert len(tables) == 1, f"APA=YES should merge into main table, got {len(tables)}"
        t = tables[0]
        # Verify column letter headers (A), (B) on BOTH stacked banners
        ci_rn_cnt = col_idx_matching(t["header"], "North", "(A)", "Count")
        ci_rn_pct = col_idx_matching(t["header"], "North", "(A)", "Column %")
        ci_rs_pct = col_idx_matching(t["header"], "South", "(B)", "Column %")
        ci_gm_pct = col_idx_matching(t["header"], "Male", "(A)", "Column %")
        ci_gf_pct = col_idx_matching(t["header"], "Female", "(B)", "Column %")

        ct_r = pd.crosstab(df["q_rec"], df["region"])
        ct_g = pd.crosstab(df["q_rec"], df["gender"])
        n_n, n_s = float(ct_r["North"].sum()), float(ct_r["South"].sum())
        n_m, n_f = float(ct_g[1.0].sum()), float(ct_g[2.0].sum())

        def sig_pair(c1, n1, c2, n2):
            p1, p2 = c1 / n1, c2 / n2
            pp = (c1 + c2) / (n1 + n2)
            se = math.sqrt(pp * (1.0 - pp) * (1.0 / n1 + 1.0 / n2))
            z = (p1 - p2) / se
            return (p1 > p2) and (2.0 * float(st.norm.sf(abs(z))) < 0.05)

        row_yes = find_row_by_cat(t["rows"], "Yes")
        # Count column must NOT carry significance letters; letters attach to Column %
        assert "B" not in row_yes[ci_rn_cnt] and "A" not in row_yes[ci_rn_cnt]
        cn, cs = float(ct_r.loc[1.0, "North"]), float(ct_r.loc[1.0, "South"])
        cm, cf = float(ct_g.loc[1.0, 1.0]), float(ct_g.loc[1.0, 2.0])
        assert ("B" in row_yes[ci_rn_pct]) == sig_pair(cn, n_n, cs, n_s)
        assert ("A" in row_yes[ci_rs_pct]) == sig_pair(cs, n_s, cn, n_n)
        assert ("B" in row_yes[ci_gm_pct]) == sig_pair(cm, n_m, cf, n_f)
        assert ("A" in row_yes[ci_gf_pct]) == sig_pair(cf, n_f, cm, n_m)
        assert "sh-footnotes" in html and "Comparison groups:" in html

    add("37_stacked_banner_comparetest_prop_merged_apa", c37)

    # 38. Stacked multi-banner COMPARETEST TYPE=MEAN ADJUST=BONFERRONI MERGE=YES
    def c38(tmp):
        sps = (
            f"GET FILE='{sav_path}'.\n"
            "CTABLES /TABLE spend [COUNT F8.0, MEAN F8.2] BY region + age\n"
            "  /COMPARETEST TYPE=MEAN ALPHA=0.05 ADJUST=BONFERRONI MERGE=YES.\n"
        )
        tables, _ = run_sps(sps, tmp)
        html = run_sps_html(sps, tmp)
        assert len(tables) == 1
        t = tables[0]
        # region: North (A), South (B) -> 1 pair (alpha=0.05)
        # age: 18-34 (A), 35-54 (B), 55+ (C) -> 3 pairs (alpha=0.05/3)
        ci_age = [
            col_idx_matching(t["header"], "18-34", "(A)", "Mean"),
            col_idx_matching(t["header"], "35-54", "(B)", "Mean"),
            col_idx_matching(t["header"], "55+", "(C)", "Mean"),
        ]
        ci_age_cnt = col_idx_matching(t["header"], "18-34", "(A)", "Count")
        row = t["rows"][0]
        # Count must not have sig letters; Mean gets sig letters
        assert not any(ch in row[ci_age_cnt] for ch in "ABC")
        age_vals = [df.loc[df["age"] == lv, "spend"].dropna().to_numpy() for lv in [1.0, 2.0, 3.0]]
        letters = ["A", "B", "C"]
        for i in range(3):
            expected_beaten = []
            for j in range(3):
                if i == j:
                    continue
                if age_vals[i].mean() > age_vals[j].mean():
                    # SPSS default MEANSVARIANCE=ALLCATS: variance pooled over all categories
                    w_df = sum(len(v) - 1 for v in age_vals)
                    s2 = sum((len(v) - 1) * v.var(ddof=1) for v in age_vals) / w_df
                    t_ij = (age_vals[i].mean() - age_vals[j].mean()) / math.sqrt(
                        s2 * (1.0 / len(age_vals[i]) + 1.0 / len(age_vals[j]))
                    )
                    pval = 2.0 * float(st.t.sf(abs(t_ij), w_df))
                    if float(pval) < 0.05 / 3.0:
                        expected_beaten.append(letters[j])
            got_cell = row[ci_age[i]]
            exp_num = f"{age_vals[i].mean():.2f}"
            assert got_cell.startswith(exp_num), f"age {i}: got {got_cell!r} exp prefix {exp_num!r}"
            got_letters = got_cell[len(exp_num):].strip()
            assert got_letters == " ".join(expected_beaten), (
                f"age {i}: got letters {got_letters!r} exp {' '.join(expected_beaten)!r}"
            )
        assert "Bonferroni" in html and "Comparison groups:" in html

    add("38_stacked_banner_comparetest_mean_bonferroni", c38)

    # 39. Stacked banner COMPARETEST with TOTAL=YES (Total column gets NO letter)
    def c39(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_path}'.\n"
            "CTABLES /TABLE q_rec [COLPCT.COUNT PCT40.1] BY region + gender\n"
            "  /CATEGORIES VARIABLES=region TOTAL=YES\n"
            "  /COMPARETEST TYPE=PROP ALPHA=0.05 ADJUST=NONE MERGE=YES.\n",
            tmp,
        )
        t = tables[0]
        ci_tot = col_idx_matching(t["header"], "Region: Total")
        assert "(" not in t["header"][ci_tot], f"Total column must not get letter: {t['header'][ci_tot]!r}"
        # Region concrete cols still get (A), (B) and Gender gets (A), (B)
        col_idx_matching(t["header"], "North", "(A)")
        col_idx_matching(t["header"], "South", "(B)")
        col_idx_matching(t["header"], "Male", "(A)")
        col_idx_matching(t["header"], "Female", "(B)")

    add("39_stacked_banner_comparetest_total_excluded", c39)

    # 40. Weighted banner with UNWEIGHTED COUNT + WEIGHTED COUNT side-by-side + Total base row
    def c40(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_wt_path}'.\n"
            "CTABLES\n"
            "  /TABLE q_sat [UNWEIGHTED COUNT F8.0, WEIGHTED COUNT F8.1, COLPCT.COUNT PCT40.1] BY region + gender\n"
            "  /CATEGORIES VARIABLES=q_sat TOTAL=YES POSITION=BEFORE.\n",
            tmp,
        )
        t = tables[0]
        r_tot = find_row_by_cat(t["rows"], "Total")
        pos_w = df["wt"] > 0
        # Check North, South, Male, Female base rows and category rows
        for label, mask in [
            ("North", df["region"] == "North"),
            ("South", df["region"] == "South"),
            ("Male", df["gender"] == 1.0),
            ("Female", df["gender"] == 2.0),
        ]:
            sub = df[pos_w & mask & df["q_sat"].notna()]
            ci_u = col_idx_matching(t["header"], label, "Unweighted Count")
            ci_w = col_idx_matching(t["header"], label, "Weighted Count")
            ci_p = col_idx_matching(t["header"], label, "Column %")
            unw_tot = float(len(sub))
            wt_tot = float(sub["wt"].sum())
            assert approx_eq(r_tot[ci_u], unw_tot, 1e-6), f"{label} unw total: {r_tot[ci_u]} vs {unw_tot}"
            assert approx_eq(r_tot[ci_w], wt_tot, 0.15), f"{label} wt total: {r_tot[ci_w]} vs {wt_tot}"
            assert approx_eq(r_tot[ci_p], 100.0, 0.15)
            for code, cat_lbl in [(1.0, "Very Dissatisfied"), (5.0, "Very Satisfied")]:
                r_cat = find_row_by_cat(t["rows"], cat_lbl)
                sub_c = sub[sub["q_sat"] == code]
                assert approx_eq(r_cat[ci_u], float(len(sub_c)), 1e-6)
                assert approx_eq(r_cat[ci_w], float(sub_c["wt"].sum()), 0.15)
                assert approx_eq(r_cat[ci_p], 100.0 * float(sub_c["wt"].sum()) / wt_tot, 0.15)

    add("40_weighted_unweighted_count_side_by_side", c40)

    # 41. Row-stats weighted banner with UNWEIGHTED COUNT, WEIGHTED COUNT, EFFECTIVE BASE base rows
    def c41(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_wt_path}'.\n"
            "CTABLES\n"
            "  /SLABELS POSITION=ROW\n"
            "  /TABLE q_rec [UNWEIGHTED COUNT F8.0, WEIGHTED COUNT F8.1, EFFECTIVE BASE F8.1, COLPCT.COUNT PCT40.1] BY region + gender\n"
            "  /CATEGORIES VARIABLES=q_rec TOTAL=YES POSITION=BEFORE.\n",
            tmp,
        )
        t = tables[0]
        # First 4 rows belong to Total (Unweighted Count, Weighted Count, Effective Base, Column %)
        assert t["rows"][0][1] == "Total"
        assert t["rows"][0][2] == "Unweighted Count"
        assert t["rows"][1][2] == "Weighted Count"
        assert t["rows"][2][2] == "Effective Base"
        assert t["rows"][3][2] == "Column %"
        pos_w = df["wt"] > 0
        for label, mask in [
            ("North", df["region"] == "North"),
            ("South", df["region"] == "South"),
            ("Male", df["gender"] == 1.0),
            ("Female", df["gender"] == 2.0),
        ]:
            sub = df[pos_w & mask & df["q_rec"].notna()]
            ws = sub["wt"].to_numpy(dtype=float)
            eff = (ws.sum() ** 2) / float(np.sum(ws**2))
            ci = col_idx_matching(t["header"], label)
            assert approx_eq(t["rows"][0][ci], float(len(sub)), 1e-6)
            assert approx_eq(t["rows"][1][ci], float(ws.sum()), 0.15)
            assert approx_eq(t["rows"][2][ci], eff, 0.15)
            assert approx_eq(t["rows"][3][ci], 100.0, 0.15)

    add("41_weighted_base_rows_unweighted_weighted_effbase", c41)

    # 42. Scale variable UCOUNT, WCOUNT, EFFBASE + COMPARETEST MINBASE suppression
    def c42(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_wt_path}'.\n"
            "CTABLES\n"
            "  /TABLE spend [UCOUNT F8.0, WCOUNT F8.1, EFFBASE F8.1, MEAN F8.2] BY region + gender\n"
            "  /COMPARETEST TYPE=MEAN ALPHA=0.05 ADJUST=NONE MINBASE=5000 MERGE=YES.\n",
            tmp,
        )
        t = tables[0]
        row = t["rows"][0]
        pos_w = df["wt"] > 0
        for label, mask in [("North", df["region"] == "North"), ("Male", df["gender"] == 1.0)]:
            sub = df[pos_w & mask & df["spend"].notna()]
            ws = sub["wt"].to_numpy(dtype=float)
            xs = sub["spend"].to_numpy(dtype=float)
            eff = (ws.sum() ** 2) / float(np.sum(ws**2))
            wmean = float(np.sum(ws * xs) / ws.sum())
            ci_u = col_idx_matching(t["header"], label, "Unweighted Count")
            ci_w = col_idx_matching(t["header"], label, "Weighted Count")
            ci_e = col_idx_matching(t["header"], label, "Effective Base")
            ci_m = col_idx_matching(t["header"], label, "Mean")
            assert approx_eq(row[ci_u], float(len(sub)), 1e-6)
            assert approx_eq(row[ci_w], float(ws.sum()), 0.15)
            assert approx_eq(row[ci_e], eff, 0.15)
            # MINBASE=5000 suppresses all sig letters since bases < 5000
            assert not any(ch in row[ci_m] for ch in "AB"), f"MINBASE=5000 should suppress letters: {row[ci_m]!r}"
            assert approx_eq(row[ci_m], wmean, 0.02)

    add("42_scale_ucount_wcount_effbase_minbase", c42)

    # 43. Weighted MRSET MDGROUP across stacked banner with UNWEIGHTED COUNT + WEIGHTED COUNT + COMPARETEST
    def c43(tmp):
        sps = (
            f"GET FILE='{sav_wt_path}'.\n"
            "CTABLES\n"
            "  /MDGROUP NAME=$brands LABEL='Brand Awareness' VARIABLES=aw_1 TO aw_4 VALUE=1\n"
            "  /TABLE $brands [UNWEIGHTED COUNT F8.0, WEIGHTED COUNT F8.1, COLPCT.COUNT PCT40.1] BY region + gender\n"
            "  /CATEGORIES VARIABLES=$brands TOTAL=YES POSITION=BEFORE\n"
            "  /COMPARETEST TYPE=PROP ALPHA=0.05 ADJUST=NONE MERGE=YES.\n"
        )
        tables, _ = run_sps(sps, tmp)
        html = run_sps_html(sps, tmp)
        assert len(tables) == 1
        t = tables[0]
        r_tot = find_row_by_cat(t["rows"], "Total")
        pos_w = df["wt"] > 0
        for label, mask in [
            ("North", df["region"] == "North"),
            ("South", df["region"] == "South"),
            ("Male", df["gender"] == 1.0),
            ("Female", df["gender"] == 2.0),
        ]:
            sub = df[pos_w & mask]
            any_aw = (sub[aw_vars].to_numpy() == 1.0).any(axis=1)
            unw_base = float(any_aw.sum())
            wt_base = float(sub.loc[any_aw, "wt"].sum())
            ci_u = col_idx_matching(t["header"], label, "Unweighted Count")
            ci_w = col_idx_matching(t["header"], label, "Weighted Count")
            assert approx_eq(r_tot[ci_u], unw_base, 1e-6)
            assert approx_eq(r_tot[ci_w], wt_base, 0.15)
        assert "Comparison groups:" in html

    add("43_weighted_mrset_stacked_banner_comparetest", c43)

    # 44. Weighted PCOMPUTE Top-2-Box net row with UNWEIGHTED COUNT + WEIGHTED COUNT + COLPCT across stacked banner
    def c44(tmp):
        tables, _ = run_sps(
            f"GET FILE='{sav_wt_path}'.\n"
            "CTABLES\n"
            "  /PCOMPUTE &t2b = EXPR([4] + [5])\n"
            "  /PPROPERTIES &t2b LABEL='Top 2 Box' FORMAT=COUNT F8.0 COLPCT.COUNT PCT40.1\n"
            "  /TABLE q_sat [UNWEIGHTED COUNT F8.0, WEIGHTED COUNT F8.1, COLPCT.COUNT PCT40.1] BY region + gender\n"
            "  /CATEGORIES VARIABLES=q_sat [1, 2, 3, 4, 5, &t2b] TOTAL=YES POSITION=BEFORE.\n",
            tmp,
        )
        t = tables[0]
        r_t2b = find_row_by_cat(t["rows"], "Top 2 Box")
        pos_w = df["wt"] > 0
        for label, mask in [
            ("North", df["region"] == "North"),
            ("South", df["region"] == "South"),
            ("Male", df["gender"] == 1.0),
            ("Female", df["gender"] == 2.0),
        ]:
            sub = df[pos_w & mask & df["q_sat"].notna()]
            sub_t2b = sub[sub["q_sat"].isin([4.0, 5.0])]
            ci_u = col_idx_matching(t["header"], label, "Unweighted Count")
            ci_w = col_idx_matching(t["header"], label, "Weighted Count")
            ci_p = col_idx_matching(t["header"], label, "Column %")
            assert approx_eq(r_t2b[ci_u], float(len(sub_t2b)), 1e-6)
            assert approx_eq(r_t2b[ci_w], float(sub_t2b["wt"].sum()), 0.15)
            assert approx_eq(r_t2b[ci_p], 100.0 * float(sub_t2b["wt"].sum()) / float(sub["wt"].sum()), 0.15)

    add("44_weighted_pcompute_t2b_unweighted_weighted_banner", c44)

    # 45-49. COMPARETEST against "Column Means / Column Proportions Tests" and "Multiple Comparison
    # Adjustments" in IBM SPSS Statistics Algorithms (CTABLES), recomputed here from the formulas.
    # SHOWSIG=YES prints the adjusted p-values, so the numbers are compared, not only the letters.
    def ibm_adjust(pvals, how):
        m = len(pvals)
        if how == "NONE":
            return dict(pvals)
        if how == "BONFERRONI":
            return {k: min(1.0, m * p) for k, p in pvals.items()}
        keys = sorted(pvals, key=pvals.get)
        adj = st.false_discovery_control([pvals[k] for k in keys], method="bh") if keys else []
        return dict(zip(keys, map(float, adj)))

    def expected_cells(values, pvals, excluded, how, alphas):
        """values: {column: mean or proportion}; returns {column: cell text}."""
        adj = ibm_adjust(pvals, how)
        cells = {}
        for i in values:
            marks = []
            for j in values:
                p = adj.get((min(i, j), max(i, j)))
                if i == j or p is None or values[i] <= values[j]:
                    continue
                key = "ABCDEFGH"[j]
                if p < alphas[0]:
                    marks.append((key, p))
                elif len(alphas) > 1 and p < alphas[1]:
                    marks.append((key.lower(), p))
            cells[i] = marks
        return {i: ("." if i in excluded else cells.get(i, [])) for i in set(values) | set(excluded)}

    def check_cells(got_row, first, want, where):
        for i, w in want.items():
            got = got_row[first + i].strip()
            if w == ".":
                assert got == ".", f"{where} col {i}: got {got!r}, expected '.'"
                continue
            marks = re.findall(r"([A-Za-z]) \(([\d.]+)\)", got)
            assert [k for k, _ in marks] == [k for k, _ in w], f"{where} col {i}: got {got!r} exp {w}"
            for (_, g), (_, p) in zip(marks, w):
                assert abs(float(g) - p) <= 0.00051, f"{where} col {i}: p {g} exp {p:.5f}"

    def rnd_survey(seed):
        rng = np.random.default_rng(seed)
        n = 420
        seg = rng.choice([1.0, 2.0, 3.0, 4.0, 5.0], n, p=[0.3, 0.3, 0.2, 0.195, 0.005])
        seg[:1] = 5.0  # a very small base
        base = np.array([0.1, 0.3, 0.42, 0.18])
        ans = np.array([
            rng.choice([1.0, 2.0, 3.0, 4.0], p=np.roll(base, int(s) % 2) if s != 2 else [0.0, 0.5, 0.3, 0.2])
            for s in seg
        ])  # answer 1 never occurs in segment 2: a zero proportion
        d = pd.DataFrame({"ans": ans, "seg": seg, "wt": np.round(rng.uniform(0.4, 1.9, n), 2)})
        d["score"] = np.round(rng.normal(50 + 4 * seg, 6 + 3 * seg), 1)
        for k in range(3):
            d[f"m{k + 1}"] = (rng.random(n) < 0.35 + 0.1 * k).astype(float)
        return d

    def compare_case(how, alphas, weighted, kind, tested="ALLCATS"):
        def run(tmp):
            checked = 0
            for seed in range(6):
                d = rnd_survey(1000 + seed)
                write_sav(d, tmp / "c.sav")
                w = d["wt"] if weighted else pd.Series(1.0, index=d.index)
                body = "ans [COLPCT.COUNT F8.1]" if kind == "PROP" else "score [MEAN F8.2]"
                tables, _ = run_sps(
                    "GET FILE='c.sav'.\nVARIABLE LEVEL score (SCALE) /ans seg (NOMINAL).\n"
                    + ("WEIGHT BY wt.\n" if weighted else "")
                    + f"CTABLES /TABLE {body} BY seg\n  /COMPARETEST TYPE={kind} "
                    f"ALPHA={','.join(map(str, alphas))} ADJUST={how} MEANSVARIANCE={tested} SHOWSIG=YES.\n",
                    tmp,
                )
                comp = tables[1]
                segs = sorted(d["seg"].unique())
                first = len(comp["header"]) - len(segs)
                if kind == "PROP":
                    bases = [float(w[d["seg"] == s].sum()) for s in segs]
                    for ri, a in enumerate(sorted(d["ans"].unique())):
                        props = [float(w[(d["seg"] == s) & (d["ans"] == a)].sum()) / b for s, b in zip(segs, bases)]
                        ok = {i: p for i, p in enumerate(props) if 1e-9 < p < 1 - 1e-9 and bases[i] >= 2}
                        pv = {}
                        for i in ok:
                            for j in ok:
                                if i < j:
                                    ni, nj = math.floor(bases[i] + 0.5), math.floor(bases[j] + 0.5)
                                    pp = (ok[i] * ni + ok[j] * nj) / (ni + nj)
                                    z = (ok[i] - ok[j]) / math.sqrt(pp * (1 - pp) * (1 / ni + 1 / nj))
                                    pv[i, j] = 2.0 * float(st.norm.sf(abs(z)))
                        out = {i for i in range(len(segs)) if i not in ok}
                        checked += len(out)
                        check_cells(comp["rows"][ri], first, expected_cells(ok, pv, out, how, alphas), f"seed {seed} ans {a}")
                else:
                    g = [(d.loc[d["seg"] == s, "score"].to_numpy(), w[d["seg"] == s].to_numpy()) for s in segs]
                    mean = [float((x * k).sum() / k.sum()) for x, k in g]
                    ss = [float((k * (x - m) ** 2).sum()) for (x, k), m in zip(g, mean)]
                    ws = [float(k.sum()) for _, k in g]
                    pv = {}
                    for i in range(len(segs)):
                        for j in range(i + 1, len(segs)):
                            use = [i, j] if tested == "TESTEDCATS" else range(len(segs))
                            use = [u for u in use if len(g[u][0]) >= 2]
                            dof = sum(ws[u] - 1 for u in use)
                            s2 = sum(ss[u] for u in use) / dof
                            t_ij = (mean[i] - mean[j]) / math.sqrt(s2 * (1 / ws[i] + 1 / ws[j]))
                            pv[i, j] = 2.0 * float(st.t.sf(abs(t_ij), dof))
                    if all(len(x) >= 2 for x, _ in g):
                        checked += 1
                        check_cells(comp["rows"][0], first, expected_cells(dict(enumerate(mean)), pv, set(), how, alphas), f"seed {seed}")
            assert checked > 0, "nothing was exercised"
        return run

    add("45_compare_prop_zero_cells_bonferroni", compare_case("BONFERRONI", [0.05], False, "PROP"))
    add("46_compare_prop_weighted_bh", compare_case("BH", [0.05], True, "PROP"))
    add("47_compare_prop_two_alphas", compare_case("NONE", [0.05, 0.2], True, "PROP"))
    add("48_compare_mean_allcats_bonferroni", compare_case("BONFERRONI", [0.05, 0.1], False, "MEAN"))
    add("49_compare_mean_testedcats_weighted_bh", compare_case("BH", [0.05], True, "MEAN", "TESTEDCATS"))

    # 50. Multiple response columns share respondents: IBM's overlap term.
    def c50(tmp):
        for seed in range(6):
            d = rnd_survey(2000 + seed)
            write_sav(d, tmp / "c.sav")
            tables, _ = run_sps(
                "GET FILE='c.sav'.\nVARIABLE LEVEL score (SCALE) /ans (NOMINAL).\nWEIGHT BY wt.\n"
                "CTABLES /MDGROUP NAME=$m LABEL='M' VARIABLES=m1 m2 m3 VALUE=1\n"
                "  /TABLE ans [COLPCT.COUNT F8.1] BY $m\n"
                "  /COMPARETEST TYPE=PROP ALPHA=.3 ADJUST=NONE SHOWSIG=YES.\n",
                tmp,
            )
            comp = tables[1]
            w = d["wt"]
            sel = [d[f"m{k}"] == 1.0 for k in (1, 2, 3)]
            base = [float(w[s].sum()) for s in sel]
            for ri, a in enumerate([1.0, 2.0, 3.0, 4.0]):
                p = {i: float(w[s & (d["ans"] == a)].sum()) / base[i] for i, s in enumerate(sel)}
                pv = {}
                for i in p:
                    for j in p:
                        if i < j:
                            ni, nj = math.floor(base[i] + 0.5), math.floor(base[j] + 0.5)
                            nij = math.floor(float(w[sel[i] & sel[j]].sum()) + 0.5)
                            pp = (p[i] * ni + p[j] * nj) / (ni + nj)
                            z = (p[i] - p[j]) / math.sqrt(pp * (1 - pp) * (1 / ni + 1 / nj - 2 * nij / (ni * nj)))
                            pv[i, j] = 2.0 * float(st.norm.sf(abs(z)))
                check_cells(comp["rows"][ri], len(comp["header"]) - 3, expected_cells(p, pv, set(), "NONE", [0.3]), f"seed {seed} ans {a}")

    add("50_compare_prop_mrset_columns_overlap", c50)

    return cases


def main(argv):
    json_out = None
    filt = ""
    i = 1
    while i < len(argv):
        if argv[i] == "--json":
            json_out = argv[i + 1]
            i += 2
        elif argv[i] == "--filter":
            filt = argv[i + 1]
            i += 2
        else:
            i += 1

    df = make_survey_df()
    col_labels = {
        "gender": "Gender",
        "age": "Age Group",
        "region": "Region",
        "brand": "Preferred Brand",
        "q_sat": "Overall Satisfaction",
        "q_sat_miss": "Overall Satisfaction (with Missing)",
        "q_rec": "Would Recommend",
        "spend": "Monthly Spend",
        "wt": "Survey Weight",
        "rare": "Rare Segment",
        "aw_1": "Apex",
        "aw_2": "Beacon",
        "aw_3": "Crest",
        "aw_4": "Delta",
        "co_1": "Consider Apex",
        "co_2": "Consider Beacon",
        "co_3": "Consider Crest",
        "co_4": "Consider Delta",
        "top1": "First Feature",
        "top2": "Second Feature",
        "top3": "Third Feature",
        "str_f1": "Mobile App",
        "str_f2": "Web Portal",
        "str_f3": "API Access",
    }
    top_vlabels = {
        1.0: "Price",
        2.0: "Quality",
        3.0: "Design",
        4.0: "Support",
        5.0: "Speed",
    }
    val_labels = {
        "gender": {1.0: "Male", 2.0: "Female"},
        "age": {1.0: "18-34", 2.0: "35-54", 3.0: "55+"},
        "brand": {1.0: "Brand A", 2.0: "Brand B", 3.0: "Brand C"},
        "q_sat": {
            1.0: "Very Dissatisfied",
            2.0: "Dissatisfied",
            3.0: "Neutral",
            4.0: "Satisfied",
            5.0: "Very Satisfied",
        },
        "q_sat_miss": {
            1.0: "Very Dissatisfied",
            2.0: "Dissatisfied",
            3.0: "Neutral",
            4.0: "Satisfied",
            5.0: "Very Satisfied",
            99.0: "Refused",
        },
        "q_rec": {1.0: "Yes", 2.0: "No"},
        "top1": top_vlabels,
        "top2": top_vlabels,
        "top3": top_vlabels,
    }
    var_measure = {
        "gender": "nominal",
        "age": "ordinal",
        "region": "nominal",
        "brand": "nominal",
        "q_sat": "ordinal",
        "q_sat_miss": "ordinal",
        "q_rec": "nominal",
        "spend": "scale",
        "wt": "scale",
        "rare": "nominal",
        "aw_1": "nominal",
        "aw_2": "nominal",
        "aw_3": "nominal",
        "aw_4": "nominal",
        "co_1": "nominal",
        "co_2": "nominal",
        "co_3": "nominal",
        "co_4": "nominal",
        "top1": "nominal",
        "top2": "nominal",
        "top3": "nominal",
        "str_f1": "nominal",
        "str_f2": "nominal",
        "str_f3": "nominal",
    }

    with tempfile.TemporaryDirectory() as td:
        tmp = Path(td)
        sav_path = tmp / "survey.sav"
        sav_wt_path = tmp / "survey_wt.sav"
        write_sav(
            df,
            sav_path,
            column_labels=col_labels,
            variable_value_labels=val_labels,
            variable_measure=var_measure,
        )
        write_sav(
            df,
            sav_wt_path,
            weight="wt",
            column_labels=col_labels,
            variable_value_labels=val_labels,
            variable_measure=var_measure,
        )

        cases = build_cases(df, sav_path, sav_wt_path)
        if filt:
            cases = [(n, fn) for n, fn in cases if filt.lower() in n.lower()]

        results = []
        passed = 0
        for name, fn in cases:
            try:
                fn(tmp)
                passed += 1
                results.append({"case": name, "ok": True})
            except Exception as e:  # noqa: BLE001
                results.append({"case": name, "ok": False, "error": str(e)})
                print(f"FAIL {name}: {e}")

    total = len(results)
    pct = 100.0 * passed / max(1, total)
    print(f"\n{passed}/{total} CTABLES oracle checks pass ({pct:.1f}%)")
    summary = {
        "judge": "ctables-banner",
        "passed": passed,
        "total": total,
        "metric": pct,
        "cases": results,
    }
    if json_out:
        out_path = Path(json_out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(summary, indent=2))
    return 0 if passed == total else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
