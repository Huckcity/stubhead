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
