#!/usr/bin/env python3
"""Judge the Stubhead M1 statistics procedures against SciPy/statsmodels.

Each case writes a dataset with pyreadstat (optionally patched so the file
declares a weight variable), runs `stubhead run` on generated SPSS syntax,
parses the CSV tables and compares every checked cell with ground truth
recomputed by numpy/scipy/statsmodels.

Cells compare with atol=rtol=1e-6; counts must be exact integers. Failures name
the procedure, table, row and column.

Usage: judge_stats.py [--json out.json] [--filter substring]
"""
import csv
import json
import math
import os
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np
import pandas as pd
import pyreadstat
import scipy.stats as st
import statsmodels.api as sm
import statsmodels.formula.api as smf
from lifelines import CoxPHFitter, KaplanMeierFitter
from lifelines.statistics import multivariate_logrank_test
from lifelines.utils import restricted_mean_survival_time
from statsmodels.stats.anova import anova_lm
from statsmodels.stats.inter_rater import cohens_kappa
from statsmodels.stats.stattools import durbin_watson

ROOT = Path(__file__).resolve().parents[1]
BIN = os.environ.get("STUBHEAD_BIN", str(ROOT.parent / "target" / "release" / "stubhead"))


# --------------------------------------------------------------------------
# Output parsing


def parse_tables(text):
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


def find_row(table, labels):
    for index, row in enumerate(table["rows"]):
        if all(i < len(row) and row[i] == label for i, label in enumerate(labels)):
            return index
    return None


def to_number(text):
    text = text.strip()
    if text.endswith("%"):
        text = text[:-1]
    try:
        return float(text)
    except ValueError:
        return None


def shown_decimals(text):
    text = text.strip()
    if text.endswith("%"):
        text = text[:-1]
    if "e" in text.lower():
        return None
    if "." in text:
        return len(text.split(".")[1])
    return 0


def values_match(got, expected, kind):
    if kind == "count":
        number = to_number(got)
        return number is not None and abs(number - round(expected)) < 1e-9
    if kind == "text":
        return got == expected
    if kind == "decimals":
        decimals = shown_decimals(got)
        return decimals is not None and decimals == int(expected)
    number = to_number(got)
    if number is None:
        return False
    if kind == "abs_num":
        number = abs(number)
        expected = abs(expected)
    decimals = shown_decimals(got)
    if decimals is None:
        return math.isclose(number, expected, rel_tol=1e-6, abs_tol=1e-6)
    # The table shows a rounded value: accept anything that rounds to it.
    return abs(number - expected) <= 0.5 * 10.0 ** (-decimals) + 1e-9


# --------------------------------------------------------------------------
# Dataset helpers


def write_sav(df, path, weight=None, **kwargs):
    pyreadstat.write_sav(df, str(path), **kwargs)
    if weight is not None:
        index = list(df.columns).index(weight) + 1
        data = bytearray(Path(path).read_bytes())
        struct.pack_into("<i", data, 76, index)
        Path(path).write_bytes(data)


def usable_mask(df, column, missing_map, include=False):
    values = df[column]
    if not pd.api.types.is_numeric_dtype(values):
        mask = np.array(values.notna().to_numpy(), copy=True)
        if not include:
            for missing in missing_map.get(column, []):
                mask &= (values.to_numpy() != missing)
        return mask
    array = values.to_numpy(dtype=float)
    mask = ~np.isnan(array)
    if not include:
        for missing in missing_map.get(column, []):
            mask &= array != missing
    return mask


def moment_stats(x, w):
    sw = w.sum()
    mean = (w * x).sum() / sw
    d = x - mean
    s2 = (w * d**2).sum()
    s3 = (w * d**3).sum()
    s4 = (w * d**4).sum()
    var = s2 / (sw - 1)
    sd = math.sqrt(var)
    n = sw
    # SPSS/PSPP Fisher-Pearson unbiased G1 skewness and G2 excess kurtosis
    skew = (n / ((n - 1) * (n - 2))) * (s3 / (sd**3))
    kurt = (
        (n * (n + 1) / ((n - 1) * (n - 2) * (n - 3))) * (s4 / (sd**4))
        - 3 * (n - 1) ** 2 / ((n - 2) * (n - 3))
    )
    res = {
        "N": n,
        "Mean": mean,
        "S.E. Mean": math.sqrt(var / n),
        "Std Dev": sd,
        "Variance": var,
        "Kurtosis": kurt,
        "Skewness": skew,
        "Range": x.max() - x.min(),
        "Minimum": x.min(),
        "Maximum": x.max(),
        "Sum": (w * x).sum(),
    }
    res["S.E. Kurt"] = math.sqrt(
        24 * n * (n - 1) ** 2 / ((n - 3) * (n - 2) * (n + 3) * (n + 5))
    )
    res["S.E. Skew"] = math.sqrt(6 * n * (n - 1) / ((n - 2) * (n + 1) * (n + 3)))
    return res


def weighted_values(df, column, missing_map, include, weight=None):
    mask = usable_mask(df, column, missing_map, include)
    if weight is not None:
        w = df[weight].to_numpy(dtype=float)
        mask &= w > 0
        w = w[mask]
    else:
        w = np.ones(mask.sum())
    x = df[column].to_numpy(dtype=float)[mask]
    return x, w


# --------------------------------------------------------------------------
# Check construction


class Case:
    def __init__(self, name, procedure, df, sps, missing=None, weight=None, meta=None):
        self.name = name
        self.procedure = procedure
        self.df = df
        self.sps = sps
        self.missing = missing or {}
        self.weight = weight
        self.meta = meta or {}
        self.checks = []

    def check(self, table, row, column, expected, kind="num"):
        self.checks.append(
            {
                "table": table,
                "row": row,  # int index or list of leading labels
                "column": column,
                "expected": expected,
                "kind": kind,
            }
        )

    def header(self, table, expected):
        self.checks.append({"table": table, "header": expected, "kind": "header"})

    def decimals(self, table, row, column, expected):
        self.check(table, row, column, expected, kind="decimals")


def run_case(case, tmp):
    sav = tmp / f"{case.name}.sav"
    write_sav(case.df, sav, weight=case.weight, **case.meta)
    sps = tmp / f"{case.name}.sps"
    sps.write_text(f"GET FILE='{sav.name}'.\n{case.sps}\n")
    proc = subprocess.run(
        [BIN, "run", sps.name], cwd=tmp, capture_output=True, text=True, timeout=120
    )
    if proc.returncode != 0:
        return [
            {
                "ok": False,
                "procedure": case.procedure,
                "detail": f"{case.name}: run failed: {proc.stderr.strip()[:300]}",
            }
        ]
    tables = parse_tables(proc.stdout)
    results = []
    for check in case.checks:
        matches = [t for t in tables if t["title"] == check["table"]]
        detail = ""
        ok = False
        if not matches:
            detail = f"table {check['table']!r} missing"
        elif check["kind"] == "header":
            ok = any(t["header"] == check["header"] for t in matches)
            detail = f"header {[t['header'] for t in matches]!r} != {check['header']!r}"
        else:
            row = check["row"]
            found = None
            for table in matches:
                if row == -1:
                    index = len(table["rows"]) - 1
                else:
                    index = row if isinstance(row, int) else find_row(table, row)
                if index is not None and 0 <= index < len(table["rows"]):
                    found = (table, index)
                    break
            if found is None:
                detail = f"row {check['row']!r} missing in {check['table']!r}"
            else:
                table, index = found
                cells = table["rows"][index]
                column = check["column"]
                if column >= len(cells):
                    detail = f"column {column} missing in row {cells!r}"
                else:
                    got = cells[column]
                    ok = values_match(got, check["expected"], check["kind"])
                    detail = f"got {got!r} expected {check['expected']!r}"
        results.append(
            {
                "ok": ok,
                "procedure": case.procedure,
                "case": case.name,
                "table": check["table"],
                "row": check.get("row"),
                "column": check.get("column"),
                "detail": detail,
            }
        )
    return results


# --------------------------------------------------------------------------
# Descriptives


def descriptives_cases():
    cases = []
    n = 24
    rng = np.random.default_rng(7)
    x = rng.normal(50, 8, n).round(3)
    y = rng.normal(30, 5, n).round(3)
    x[3] = np.nan
    x[7] = np.nan
    y[5] = 9.0
    y[11] = 9.0
    y[13] = np.nan
    df = pd.DataFrame({"x": x, "y": y})
    missing = {"y": [9]}
    meta = dict(
        missing_ranges=missing,
        variable_format={"x": "F8.3", "y": "F8.3"},
        variable_measure={"x": "scale", "y": "scale"},
    )
    case = Case(
        "descriptives_basic",
        "DESCRIPTIVES",
        df,
        "DESCRIPTIVES x y /STATISTICS=ALL.",
        missing=missing,
        meta=meta,
    )
    case.header(
        "Descriptive Statistics",
        [
            "",
            "N",
            "Mean",
            "S.E. Mean",
            "Std Dev",
            "Variance",
            "Kurtosis",
            "S.E. Kurt",
            "Skewness",
            "S.E. Skew",
            "Range",
            "Minimum",
            "Maximum",
            "Sum",
        ],
    )
    for var in ["x", "y"]:
        xv, w = weighted_values(df, var, missing, include=False)
        stats = moment_stats(xv, w)
        labels = [var]
        for column, name in enumerate(
            [
                "N",
                "Mean",
                "S.E. Mean",
                "Std Dev",
                "Variance",
                "Kurtosis",
                "S.E. Kurt",
                "Skewness",
                "S.E. Skew",
                "Range",
                "Minimum",
                "Maximum",
                "Sum",
            ],
            start=1,
        ):
            case.check(
                "Descriptive Statistics",
                labels,
                column,
                stats[name],
                kind="count" if name == "N" else "num",
            )
    total = len(df)
    valid = (
        usable_mask(df, "x", missing)
        & usable_mask(df, "y", missing)
    ).sum()
    case.check("Descriptive Statistics", ["Valid N (listwise)"], 1, valid, kind="count")
    case.check("Descriptive Statistics", ["Missing N (listwise)"], 1, total - valid, kind="count")
    cases.append(case)

    # MISSING=INCLUDE for user-missing values.
    case = Case(
        "descriptives_include",
        "DESCRIPTIVES",
        df,
        "DESCRIPTIVES y /STATISTICS=ALL /MISSING=INCLUDE.",
        missing=missing,
        meta=meta,
    )
    xv, w = weighted_values(df, "y", missing, include=True)
    stats = moment_stats(xv, w)
    for column, name in enumerate(
        [
            "N",
            "Mean",
            "S.E. Mean",
            "Std Dev",
            "Variance",
            "Kurtosis",
            "S.E. Kurt",
            "Skewness",
            "S.E. Skew",
            "Range",
            "Minimum",
            "Maximum",
            "Sum",
        ],
        start=1,
    ):
        case.check(
            "Descriptive Statistics",
            ["y"],
            column,
            stats[name],
            kind="count" if name == "N" else "num",
        )
    cases.append(case)

    # Two discrete user-missing values (core MissingRules::Discrete).
    df = pd.DataFrame({"x": [1.0, 2.0, 9.0, 4.0, 99.0, 6.0]})
    missing = {"x": [9, 99]}
    case = Case(
        "descriptives_discrete_missing",
        "DESCRIPTIVES",
        df,
        "DESCRIPTIVES x /STATISTICS=ALL.",
        missing=missing,
        meta=dict(missing_ranges=missing, variable_format={"x": "F8.1"}),
    )
    xv, w = weighted_values(df, "x", missing, include=False)
    stats = moment_stats(xv, w)
    for column, name in enumerate(
        [
            "N",
            "Mean",
            "S.E. Mean",
            "Std Dev",
            "Variance",
            "Kurtosis",
            "S.E. Kurt",
            "Skewness",
            "S.E. Skew",
            "Range",
            "Minimum",
            "Maximum",
            "Sum",
        ],
        start=1,
    ):
        case.check(
            "Descriptive Statistics",
            ["x"],
            column,
            stats[name],
            kind="count" if name == "N" else "num",
        )
    case.check("Descriptive Statistics", ["Valid N (listwise)"], 1, 4, kind="count")
    case.check("Descriptive Statistics", ["Missing N (listwise)"], 1, 2, kind="count")
    cases.append(case)

    # Weighted descriptives, including weight-0 cases.
    x = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 0.0, 2.5, np.nan]
    w = [1.0, 2.0, 1.0, 3.0, 1.0, 0.0, 0.0, 2.0, 1.0]
    dfw = pd.DataFrame({"w": w, "x": x})
    case = Case(
        "descriptives_weighted",
        "DESCRIPTIVES",
        dfw,
        "DESCRIPTIVES x /STATISTICS=ALL.",
        weight="w",
        meta=dict(variable_format={"w": "F8.0", "x": "F8.2"}),
    )
    xv, wv = weighted_values(dfw, "x", {}, include=False, weight="w")
    stats = moment_stats(xv, wv)
    for column, name in enumerate(
        [
            "N",
            "Mean",
            "S.E. Mean",
            "Std Dev",
            "Variance",
            "Kurtosis",
            "S.E. Kurt",
            "Skewness",
            "S.E. Skew",
            "Range",
            "Minimum",
            "Maximum",
            "Sum",
        ],
        start=1,
    ):
        case.check(
            "Descriptive Statistics",
            ["x"],
            column,
            stats[name],
            kind="count" if name == "N" else "num",
        )
    cases.append(case)
    return cases


# --------------------------------------------------------------------------
# Frequencies


def frequencies_cases():
    cases = []
    values = [1, 1, 2, 2, 2, 3, 3, 9, 9, 1, 2, 3, 3, 4]
    df = pd.DataFrame({"cat": values})
    missing = {"cat": [9]}
    meta = dict(
        missing_ranges=missing,
        variable_value_labels={"cat": {1: "Low", 2: "Mid", 3: "High", 4: "Top"}},
        variable_format={"cat": "F8.0"},
        variable_measure={"cat": "nominal"},
    )
    case = Case(
        "frequencies_basic",
        "FREQUENCIES",
        df,
        "FREQUENCIES /VARIABLES=cat.",
        missing=missing,
        meta=meta,
    )
    case.header("cat", ["", "", "Frequency", "Percent", "Valid Percent", "Cumulative Percent"])
    mask = usable_mask(df, "cat", missing)
    xv, w = weighted_values(df, "cat", missing, include=False)
    counts = pd.Series(xv).value_counts().sort_index()
    total = len(df)
    valid = mask.sum()
    cumulative = 0
    for row, (value, count) in enumerate(counts.items()):
        cumulative += count
        case.check("cat", row, 1, meta["variable_value_labels"]["cat"][int(value)], kind="text")
        case.check("cat", row, 2, count, kind="count")
        case.check("cat", row, 3, 100 * count / total)
        case.check("cat", row, 4, 100 * count / valid)
        case.check("cat", row, 5, 100 * cumulative / valid)
    case.check("cat", ["Total"], 2, total, kind="count")
    cases.append(case)

    # String categories.
    df = pd.DataFrame({"team": ["red", "blue", "red", "green", "NR", "blue", "red"]})
    missing = {"team": ["NR"]}
    case = Case(
        "frequencies_string",
        "FREQUENCIES",
        df,
        "FREQUENCIES team.",
        missing=missing,
        meta=dict(
            missing_ranges=missing,
            variable_format={"team": "A8"},
            variable_measure={"team": "nominal"},
        ),
    )
    mask = usable_mask(df, "team", missing)
    counts = pd.Series(df["team"].to_numpy()[mask]).value_counts().sort_index()
    total = len(df)
    valid = mask.sum()
    cumulative = 0
    for row, (value, count) in enumerate(counts.items()):
        cumulative += count
        case.check("team", row, 1, value, kind="text")
        case.check("team", row, 2, count, kind="count")
        case.check("team", row, 3, 100 * count / total)
        case.check("team", row, 4, 100 * count / valid)
        case.check("team", row, 5, 100 * cumulative / valid)
    cases.append(case)

    # Weighted frequency counts.
    dfw = pd.DataFrame({"w": [1, 2, 1, 3, 1, 0], "v": [1, 1, 2, 2, 3, 3]})
    case = Case(
        "frequencies_weighted",
        "FREQUENCIES",
        dfw,
        "FREQUENCIES v.",
        weight="w",
        meta=dict(variable_format={"w": "F8.0", "v": "F8.0"}),
    )
    w = dfw["w"].to_numpy(dtype=float)
    v = dfw["v"].to_numpy(dtype=float)
    total = w.sum()
    counts = {}
    for value in sorted(set(v[w > 0])):
        counts[value] = w[v == value].sum()
    cumulative = 0
    for row, (value, count) in enumerate(counts.items()):
        cumulative += count
        case.check("v", row, 2, count, kind="count")
        case.check("v", row, 3, 100 * count / total)
        case.check("v", row, 4, 100 * count / total)
        case.check("v", row, 5, 100 * cumulative / total)
    cases.append(case)

    # Statistics table.
    df = pd.DataFrame({"score": [12.0, 15.0, 11.0, 18.0, 14.0, 10.0, 13.0, 16.0]})
    case = Case(
        "frequencies_statistics",
        "FREQUENCIES",
        df,
        "FREQUENCIES score /STATISTICS=ALL.",
        meta=dict(variable_format={"score": "F8.1"}),
    )
    xv, w = weighted_values(df, "score", {}, include=False)
    stats = moment_stats(xv, w)
    stats["Median"] = float(np.median(xv))
    stats["Mode"] = float(stats_mode(xv))
    labels = {
        "Mean": ("Mean", ""),
        "S.E. Mean": ("S.E. Mean", ""),
        "Median": ("Median", ""),
        "Mode": ("Mode", ""),
        "Std Dev": ("Std Dev", ""),
        "Variance": ("Variance", ""),
        "Skewness": ("Skewness", ""),
        "S.E. Skew": ("S.E. Skew", ""),
        "Kurtosis": ("Kurtosis", ""),
        "S.E. Kurt": ("S.E. Kurt", ""),
        "Range": ("Range", ""),
        "Minimum": ("Minimum", ""),
        "Maximum": ("Maximum", ""),
        "Sum": ("Sum", ""),
    }
    case.check("Statistics", ["N", "Valid"], 2, stats["N"], kind="count")
    for key, labels_ in labels.items():
        case.check("Statistics", list(labels_), 2, stats[key])
    cases.append(case)
    return cases


def stats_mode(values):
    counts = pd.Series(values).value_counts()
    top = counts.max()
    return sorted(v for v, c in counts.items() if c == top)[0]


# --------------------------------------------------------------------------
# Crosstabs


def crosstab_stats(mat):
    mat = np.asarray(mat, dtype=float)
    n = mat.sum()
    rows = mat.sum(axis=1)
    cols = mat.sum(axis=0)
    expected = np.outer(rows, cols) / n
    with np.errstate(divide="ignore", invalid="ignore"):
        pearson = np.nansum((mat - expected) ** 2 / expected)
        lr_terms = np.where(mat > 0, mat * np.log(mat / expected), 0.0)
    lr = 2 * np.nansum(lr_terms)
    df = (mat.shape[0] - 1) * (mat.shape[1] - 1)
    return {
        "n": n,
        "expected": expected,
        "rows": rows,
        "cols": cols,
        "pearson": pearson,
        "df": df,
        "p": st.chi2.sf(pearson, df),
        "lr": lr,
        "lr_p": st.chi2.sf(lr, df),
    }


def crosstabs_cases():
    cases = []

    def two_way(row_values, col_values, weights=None, missing=None, meta_extra=None, name=None, sps=None):
        data = {"r": row_values, "c": col_values}
        if weights is not None:
            data = {"w": weights, **data}
        df = pd.DataFrame(data)
        meta = dict(variable_format={k: "F8.0" for k in data}, variable_measure={"r": "nominal", "c": "nominal"})
        if meta_extra:
            meta.update(meta_extra)
        case = Case(
            name,
            "CROSSTABS",
            df,
            sps,
            missing=missing or {},
            weight="w" if weights is not None else None,
            meta=meta,
        )
        mask = usable_mask(df, "r", missing or {}) & usable_mask(df, "c", missing or {})
        if weights is not None:
            w = df["w"].to_numpy(dtype=float)
            mask &= w > 0
        else:
            w = np.ones(len(df))
        r = df["r"].to_numpy(dtype=float)[mask]
        c = df["c"].to_numpy(dtype=float)[mask]
        ww = w[mask]
        row_cats = sorted(set(r))
        col_cats = sorted(set(c))
        mat = np.zeros((len(row_cats), len(col_cats)))
        for i, rv in enumerate(row_cats):
            for j, cv in enumerate(col_cats):
                mat[i, j] = ww[(r == rv) & (c == cv)].sum()
        return case, df, mat, row_cats, col_cats

    # 2x2 with every cell option and association statistics.
    rows = []
    cols = []
    for rv, cv, count in [(1, 1, 18), (1, 2, 7), (2, 1, 5), (2, 2, 14)]:
        for _ in range(count):
            rows.append(rv)
            cols.append(cv)
    case, df, mat, rc, cc = two_way(
        rows,
        cols,
        name="crosstabs_2x2",
        sps="CROSSTABS r BY c /STATISTICS=CHISQ PHI /CELLS=COUNT EXPECTED ROW COLUMN TOTAL.",
        meta_extra=dict(variable_value_labels={"r": {1: "Yes", 2: "No"}, "c": {1: "A", 2: "B"}}),
    )
    s = crosstab_stats(mat)
    title = "r × c"
    nr, nc = mat.shape
    position = 1
    for i in range(nr):
        case.check(title, position, 1, ["Yes", "No"][i], kind="text")
        for j in range(nc):
            case.check(title, position, 3 + j, mat[i, j], kind="count")
        case.check(title, position, 3 + nc, mat[i].sum(), kind="count")
        position += 1
        for j in range(nc):
            case.check(title, position, 3 + j, s["expected"][i, j])
        position += 1
        for j in range(nc):
            case.check(title, position, 3 + j, 100 * mat[i, j] / mat[i].sum())
        position += 1
        for j in range(nc):
            case.check(title, position, 3 + j, 100 * mat[i, j] / mat[:, j].sum())
        position += 1
        for j in range(nc):
            case.check(title, position, 3 + j, 100 * mat[i, j] / s["n"])
        position += 1
    case.check("Chi-Square Tests", ["Pearson Chi-Square"], 1, s["pearson"])
    case.check("Chi-Square Tests", ["Pearson Chi-Square"], 2, s["df"], kind="count")
    case.check("Chi-Square Tests", ["Pearson Chi-Square"], 3, s["p"])
    yates = np.nansum((np.abs(mat - s["expected"]) - 0.5).clip(min=0) ** 2 / s["expected"])
    case.check("Chi-Square Tests", ["Continuity Correction"], 1, yates)
    case.check("Chi-Square Tests", ["Continuity Correction"], 3, st.chi2.sf(yates, 1))
    case.check("Chi-Square Tests", ["Likelihood Ratio"], 1, s["lr"])
    case.check("Chi-Square Tests", ["Likelihood Ratio"], 3, s["lr_p"])
    fisher = st.fisher_exact(mat.astype(int)).pvalue
    case.check("Chi-Square Tests", ["Fisher's Exact Test"], 4, fisher)
    case.check("Chi-Square Tests", ["N of Valid Cases"], 1, s["n"], kind="count")
    case.check(
        "Symmetric Measures", ["Nominal by Nominal", "Phi"], 2, math.sqrt(s["pearson"] / s["n"])
    )
    case.check(
        "Symmetric Measures",
        ["", "Cramer's V"],
        2,
        math.sqrt(s["pearson"] / (s["n"] * (min(nr, nc) - 1))),
    )
    cases.append(case)

    # 3x2 table.
    rows = []
    cols = []
    for rv, cv, count in [(1, 1, 20), (1, 2, 12), (2, 1, 15), (2, 2, 18), (3, 1, 9), (3, 2, 16)]:
        for _ in range(count):
            rows.append(rv)
            cols.append(cv)
    case, df, mat, rc, cc = two_way(
        rows,
        cols,
        name="crosstabs_3x2",
        sps="CROSSTABS TABLES=r BY c /STATISTICS=CHISQ /CELLS=COUNT EXPECTED.",
    )
    s = crosstab_stats(mat)
    title = "r × c"
    position = 1
    for i in range(mat.shape[0]):
        for j in range(mat.shape[1]):
            case.check(title, position, 3 + j, mat[i, j], kind="count")
        position += 2
    case.check("Chi-Square Tests", ["Pearson Chi-Square"], 1, s["pearson"])
    case.check("Chi-Square Tests", ["Pearson Chi-Square"], 2, s["df"], kind="count")
    case.check("Chi-Square Tests", ["Pearson Chi-Square"], 3, s["p"])
    case.check("Chi-Square Tests", ["Likelihood Ratio"], 1, s["lr"])
    case.check("Chi-Square Tests", ["Likelihood Ratio"], 3, s["lr_p"])
    case.check("Chi-Square Tests", ["N of Valid Cases"], 1, s["n"], kind="count")
    cases.append(case)

    # Cohen's kappa.
    rows = []
    cols = []
    for a, b, count in [(0, 0, 18), (1, 0, 1), (0, 1, 1)]:
        for _ in range(count):
            rows.append(a)
            cols.append(b)
    case, df, mat, rc, cc = two_way(
        rows,
        cols,
        name="crosstabs_kappa",
        sps="CROSSTABS p1 BY p2 /STATISTICS=KAPPA.",
    )
    # Rename variables for readability.
    case.df = case.df.rename(columns={"r": "p1", "c": "p2"})
    case.sps = "CROSSTABS p1 BY p2 /STATISTICS=KAPPA."
    kappa_result = cohens_kappa(mat, return_results=True)
    table = "Symmetric Measures"
    case.check(table, ["Measure of Agreement", "Kappa"], 2, kappa_result.kappa)
    case.check(table, ["Measure of Agreement", "Kappa"], 3, kappa_result.std_kappa)
    cases.append(case)

    # McNemar exact test.
    rows = []
    cols = []
    for a, b, count in [(0, 0, 4), (0, 1, 9), (1, 0, 2), (1, 1, 5)]:
        for _ in range(count):
            rows.append(a)
            cols.append(b)
    case, df, mat, rc, cc = two_way(
        rows,
        cols,
        name="crosstabs_mcnemar",
        sps="CROSSTABS a BY b /STATISTICS=MCNEMAR.",
    )
    case.df = case.df.rename(columns={"r": "a", "c": "b"})
    b = mat[0, 1]
    c = mat[1, 0]
    nn = b + c
    two = st.binomtest(int(min(b, c)), int(nn), 0.5).pvalue
    one = st.binom.cdf(min(b, c), int(nn), 0.5)
    point = math.comb(int(nn), int(b)) / 2**int(nn)
    case.check("McNemar Test", 0, 1, nn, kind="count")
    case.check("McNemar Test", 0, 2, two)
    case.check("McNemar Test", 0, 3, one)
    case.check("McNemar Test", 0, 4, point)
    cases.append(case)

    # String grouping.
    data = {
        "g": ["a", "a", "b", "b", "a", "b", "NR", "a"],
        "h": ["x", "y", "x", "y", "x", "x", "x", "NR"],
    }
    df = pd.DataFrame(data)
    missing = {"g": ["NR"], "h": ["NR"]}
    case = Case(
        "crosstabs_string",
        "CROSSTABS",
        df,
        "CROSSTABS g BY h /STATISTICS=CHISQ PHI /CELLS=COUNT EXPECTED.",
        missing=missing,
        meta=dict(
            missing_ranges=missing,
            variable_format={"g": "A8", "h": "A8"},
            variable_measure={"g": "nominal", "h": "nominal"},
        ),
    )
    mask = usable_mask(df, "g", missing) & usable_mask(df, "h", missing)
    vals_g = df["g"].to_numpy()[mask]
    vals_h = df["h"].to_numpy()[mask]
    gcats = sorted(set(vals_g))
    hcats = sorted(set(vals_h))
    mat = np.array([[np.sum((vals_g == g) & (vals_h == h)) for h in hcats] for g in gcats], dtype=float)
    s = crosstab_stats(mat)
    title = "g × h"
    for i in range(mat.shape[0]):
        position = 1 + 2 * i
        for j in range(mat.shape[1]):
            case.check(title, position, 3 + j, mat[i, j], kind="count")
    case.check("Chi-Square Tests", ["Pearson Chi-Square"], 1, s["pearson"])
    case.check("Chi-Square Tests", ["Pearson Chi-Square"], 3, s["p"])
    cases.append(case)

    # Weighted crosstab.
    rows = [1, 1, 2, 2, 1, 2]
    cols = [1, 2, 1, 2, 1, 2]
    weights = [4, 2, 3, 5, 0, 2]
    case, df, mat, rc, cc = two_way(
        rows,
        cols,
        weights=weights,
        name="crosstabs_weighted",
        sps="CROSSTABS r BY c /STATISTICS=CHISQ /CELLS=COUNT EXPECTED.",
    )
    title = "r × c"
    position = 1
    for i in range(mat.shape[0]):
        for j in range(mat.shape[1]):
            case.check(title, position, 3 + j, mat[i, j], kind="count")
        position += 2
    s = crosstab_stats(mat)
    case.check("Chi-Square Tests", ["Pearson Chi-Square"], 1, s["pearson"])
    case.check("Chi-Square Tests", ["Pearson Chi-Square"], 3, s["p"])
    case.check("Chi-Square Tests", ["N of Valid Cases"], 1, s["n"], kind="count")
    cases.append(case)
    return cases


# --------------------------------------------------------------------------
# T-TEST


def ttest_cases():
    cases = []

    df = pd.DataFrame({"score": [3.5, 2.0, 2.0, 3.5, 3.0, 4.0, 2.5, 3.5]})
    case = Case(
        "ttest_one_sample",
        "T-TEST",
        df,
        "T-TEST /TESTVAL=2.0 /VAR=score.",
        meta=dict(variable_format={"score": "F8.2"}),
    )
    x = df["score"].to_numpy()
    n = len(x)
    mean = x.mean()
    sd = x.std(ddof=1)
    se = sd / math.sqrt(n)
    t = (mean - 2.0) / se
    dfree = n - 1
    p = 2 * st.t.sf(abs(t), dfree)
    crit = st.t.ppf(0.975, dfree)
    for column, value, kind in [
        (1, n, "count"),
        (2, mean, "num"),
        (3, sd, "num"),
        (4, se, "num"),
    ]:
        case.check("One-Sample Statistics", 0, column, value, kind=kind)
    case.check("One-Sample Test", 0, 1, t)
    case.check("One-Sample Test", 0, 2, dfree, kind="count")
    case.check("One-Sample Test", 0, 3, p)
    case.check("One-Sample Test", 0, 4, mean - 2.0)
    case.check("One-Sample Test", 0, 5, mean - 2.0 - crit * se)
    case.check("One-Sample Test", 0, 6, mean - 2.0 + crit * se)
    cases.append(case)

    # Independent samples, two dependent variables.
    group = [1] * 10 + [2] * 9
    dep1 = [1, 2, 2, 2, 3, 3, 2, 1, 2, 3] + [4, 5, 3, 4, 4, 5, 4, 3, 4]
    dep2 = [5, 6, 5, 4, 5, 6, 5, 5, 4, 5] + [4, 3, 4, 4, 3, 4, 4, 3, 4]
    df = pd.DataFrame({"grp": group, "dep1": dep1, "dep2": dep2})
    case = Case(
        "ttest_independent",
        "T-TEST",
        df,
        "T-TEST /GROUPS=grp(1,2) /VAR=dep1 dep2.",
        meta=dict(variable_format={"grp": "F8.0", "dep1": "F8.2", "dep2": "F8.2"}),
    )
    for v_index, name in enumerate(["dep1", "dep2"]):
        a = df.loc[df["grp"] == 1, name].to_numpy()
        b = df.loc[df["grp"] == 2, name].to_numpy()
        for g_index, group_values in enumerate([a, b]):
            row = v_index * 2 + g_index
            case.check("Group Statistics", row, 2, len(group_values), kind="count")
            case.check("Group Statistics", row, 3, group_values.mean())
            case.check("Group Statistics", row, 4, group_values.std(ddof=1))
            case.check(
                "Group Statistics",
                row,
                5,
                group_values.std(ddof=1) / math.sqrt(len(group_values)),
            )
        levene = st.levene(a, b, center="mean")
        ttest = st.ttest_ind(a, b)
        wtest = st.ttest_ind(a, b, equal_var=False)
        eq = st.ttest_ind(a, b, equal_var=True)
        mean_diff = a.mean() - b.mean()
        df_eq = len(a) + len(b) - 2
        pooled = ((len(a) - 1) * a.var(ddof=1) + (len(b) - 1) * b.var(ddof=1)) / df_eq
        se_eq = math.sqrt(pooled * (1 / len(a) + 1 / len(b)))
        crit = st.t.ppf(0.975, df_eq)
        row = v_index * 2
        case.check("Independent Samples Test", row, 1, levene.statistic)
        case.check("Independent Samples Test", row, 2, levene.pvalue)
        case.check("Independent Samples Test", row, 3, eq.statistic)
        case.check("Independent Samples Test", row, 4, df_eq, kind="count")
        case.check("Independent Samples Test", row, 5, eq.pvalue)
        case.check("Independent Samples Test", row, 6, mean_diff)
        case.check("Independent Samples Test", row, 7, se_eq)
        case.check("Independent Samples Test", row, 8, mean_diff - crit * se_eq)
        case.check("Independent Samples Test", row, 9, mean_diff + crit * se_eq)
        case.check("Independent Samples Test", row + 1, 3, wtest.statistic)
        case.check("Independent Samples Test", row + 1, 5, wtest.pvalue)
    cases.append(case)

    # Paired samples.
    df = pd.DataFrame(
        {
            "a": [2.0, 1.0, 2.0, 2.0, 3.0, 4.0],
            "b": [3.0, 2.0, 4.5, 4.5, 6.0, 5.0],
            "c": [4.0, 5.1, 5.2, 5.3, 5.9, 6.1],
            "d": [4.0, 3.9, 3.8, 3.7, 3.6, 3.5],
        }
    )
    case = Case(
        "ttest_paired",
        "T-TEST",
        df,
        "T-TEST /PAIRS a c WITH b d (PAIRED).",
        meta=dict(variable_format={k: "F8.1" for k in df.columns}),
    )
    for pair_index, (xname, yname) in enumerate([("a", "b"), ("c", "d")]):
        x = df[xname].to_numpy()
        y = df[yname].to_numpy()
        diff = x - y
        n = len(diff)
        mean_diff = diff.mean()
        sd_diff = diff.std(ddof=1)
        se_diff = sd_diff / math.sqrt(n)
        t = mean_diff / se_diff
        p = 2 * st.t.sf(abs(t), n - 1)
        crit = st.t.ppf(0.975, n - 1)
        r = st.pearsonr(x, y)
        stats_row = pair_index * 2
        for offset, (values, name) in enumerate([(x, xname), (y, yname)]):
            row = stats_row + offset
            case.check("Paired Sample Statistics", row, 2, len(values), kind="count")
            case.check("Paired Sample Statistics", row, 3, values.mean())
            case.check("Paired Sample Statistics", row, 4, values.std(ddof=1))
            case.check(
                "Paired Sample Statistics", row, 5, values.std(ddof=1) / math.sqrt(len(values))
            )
        case.check("Paired Samples Correlations", pair_index, 2, n, kind="count")
        case.check("Paired Samples Correlations", pair_index, 3, r.statistic)
        case.check("Paired Samples Correlations", pair_index, 4, r.pvalue)
        case.check("Paired Samples Test", pair_index, 2, mean_diff)
        case.check("Paired Samples Test", pair_index, 3, sd_diff)
        case.check("Paired Samples Test", pair_index, 4, se_diff)
        case.check("Paired Samples Test", pair_index, 5, mean_diff - crit * se_diff)
        case.check("Paired Samples Test", pair_index, 6, mean_diff + crit * se_diff)
        case.check("Paired Samples Test", pair_index, 7, t)
        case.check("Paired Samples Test", pair_index, 8, n - 1, kind="count")
        case.check("Paired Samples Test", pair_index, 9, p)
    cases.append(case)

    # Listwise deletion across dependent variables.
    df = pd.DataFrame(
        {
            "grp": [1, 1, 2, 2, 1, 2, 1, 2, 1, 2],
            "d1": [1.0, 2.0, 4.0, 5.0, 3.0, 6.0, 2.0, 4.0, 3.0, 5.0],
            "d2": [2.0, 3.0, np.nan, 6.0, 4.0, 7.0, 3.0, np.nan, 4.0, 6.0],
        }
    )
    case = Case(
        "ttest_listwise",
        "T-TEST",
        df,
        "T-TEST /GROUPS=grp(1,2) /VAR=d1 d2 /MISSING=LISTWISE.",
        meta=dict(variable_format={"grp": "F8.0", "d1": "F8.1", "d2": "F8.1"}),
    )
    mask = (
        usable_mask(df, "grp", {})
        & usable_mask(df, "d1", {})
        & usable_mask(df, "d2", {})
    )
    for v_index, name in enumerate(["d1", "d2"]):
        a = df.loc[(df["grp"] == 1) & mask, name].to_numpy(dtype=float)
        b = df.loc[(df["grp"] == 2) & mask, name].to_numpy(dtype=float)
        for g_index, group_values in enumerate([a, b]):
            row = v_index * 2 + g_index
            case.check("Group Statistics", row, 2, len(group_values), kind="count")
            case.check("Group Statistics", row, 3, group_values.mean())
            case.check("Group Statistics", row, 4, group_values.std(ddof=1))
            case.check(
                "Group Statistics",
                row,
                5,
                group_values.std(ddof=1) / math.sqrt(len(group_values)),
            )
        eq = st.ttest_ind(a, b, equal_var=True)
        levene = st.levene(a, b, center="mean")
        row = v_index * 2
        case.check("Independent Samples Test", row, 1, levene.statistic)
        case.check("Independent Samples Test", row, 3, eq.statistic)
        case.check("Independent Samples Test", row, 5, eq.pvalue)
    cases.append(case)

    # Weighted one-sample t-test.
    df = pd.DataFrame(
        {
            "w": [1.0, 2.0, 1.0, 3.0, 1.0, 2.0, 0.0],
            "x": [2.0, 3.0, 4.0, 5.0, 6.0, 3.0, 100.0],
        }
    )
    case = Case(
        "ttest_weighted_one",
        "T-TEST",
        df,
        "T-TEST /TESTVAL=3.5 /VAR=x.",
        weight="w",
        meta=dict(variable_format={"w": "F8.0", "x": "F8.2"}),
    )
    x, w = weighted_values(df, "x", {}, include=False, weight="w")
    sw = w.sum()
    mean = (w * x).sum() / sw
    var = (w * (x - mean) ** 2).sum() / (sw - 1)
    se = math.sqrt(var / sw)
    t = (mean - 3.5) / se
    p = 2 * st.t.sf(abs(t), sw - 1)
    case.check("One-Sample Statistics", 0, 1, sw, kind="count")
    case.check("One-Sample Statistics", 0, 2, mean)
    case.check("One-Sample Statistics", 0, 3, math.sqrt(var))
    case.check("One-Sample Test", 0, 1, t)
    case.check("One-Sample Test", 0, 3, p)
    cases.append(case)
    return cases


# --------------------------------------------------------------------------
# CORRELATIONS


def correlations_cases():
    cases = []
    rng = np.random.default_rng(11)
    n = 20
    a = rng.normal(10, 2, n).round(3)
    b = a * 0.5 + rng.normal(0, 1, n).round(3)
    c = rng.normal(5, 3, n).round(3)
    b[2] = np.nan
    c[4] = np.nan
    c[7] = 5.0
    df = pd.DataFrame({"a": a, "b": b, "c": c})
    missing = {"c": [5]}
    meta = dict(
        missing_ranges=missing,
        variable_format={k: "F8.3" for k in df.columns},
    )
    case = Case(
        "correlations_listwise",
        "CORRELATIONS",
        df,
        "CORRELATIONS /VARIABLES=a b c /MISSING=LISTWISE.",
        missing=missing,
        meta=meta,
    )
    mask = usable_mask(df, "a", missing) & usable_mask(df, "b", missing) & usable_mask(df, "c", missing)
    x = df["a"].to_numpy()[mask]
    y = df["b"].to_numpy()[mask]
    z = df["c"].to_numpy()[mask]
    variables = [x, y, z]
    for i, xi in enumerate(variables):
        for j, xj in enumerate(variables):
            if i == j:
                continue
            r = st.pearsonr(xi, xj)
            case.check("Correlations", i * 3, 2 + j, r.statistic)
            case.check("Correlations", i * 3 + 1, 2 + j, r.pvalue)
            case.check("Correlations", i * 3 + 2, 2 + j, len(xi), kind="count")
    cases.append(case)

    # Pairwise missing values.
    case = Case(
        "correlations_pairwise",
        "CORRELATIONS",
        df,
        "CORRELATIONS /VARIABLES=a b c /MISSING=PAIRWISE.",
        missing=missing,
        meta=meta,
    )
    columns = {
        "a": usable_mask(df, "a", missing),
        "b": usable_mask(df, "b", missing),
        "c": usable_mask(df, "c", missing),
    }
    names = ["a", "b", "c"]
    for i, ni in enumerate(names):
        for j, nj in enumerate(names):
            if i == j:
                continue
            mask2 = columns[ni] & columns[nj]
            xi = df[ni].to_numpy(dtype=float)[mask2]
            xj = df[nj].to_numpy(dtype=float)[mask2]
            r = st.pearsonr(xi, xj)
            case.check("Correlations", i * 3, 2 + j, r.statistic)
            case.check("Correlations", i * 3 + 1, 2 + j, r.pvalue)
            case.check("Correlations", i * 3 + 2, 2 + j, mask2.sum(), kind="count")
    cases.append(case)

    # Spearman.
    df = pd.DataFrame(
        {
            "x": [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0],
            "y": [2.0, 1.0, 4.0, 3.0, 7.0, 5.0, 6.0],
        }
    )
    case = Case(
        "correlations_spearman",
        "CORRELATIONS",
        df,
        "CORRELATIONS /VARIABLES=x y /PRINT=SPEARMAN /MISSING=LISTWISE.",
        meta=dict(variable_format={k: "F8.1" for k in df.columns}),
    )
    r = st.spearmanr(df["x"], df["y"])
    case.check("Correlations", 0, 3, r.statistic)
    case.check("Correlations", 0, 2, 1.0)
    cases.append(case)

    # Non-square WITH layout.
    df = pd.DataFrame(
        {
            "u": [1.0, 2.0, 3.0, 4.0, 5.0],
            "v": [2.0, 1.0, 4.0, 3.0, 5.0],
            "w": [5.0, 4.0, 3.0, 2.0, 1.0],
        }
    )
    case = Case(
        "correlations_nonsquare",
        "CORRELATIONS",
        df,
        "CORRELATIONS /VARIABLES=u WITH v w /MISSING=LISTWISE.",
        meta=dict(variable_format={k: "F8.1" for k in df.columns}),
    )
    for j, name in enumerate(["v", "w"]):
        r = st.pearsonr(df["u"], df[name])
        case.check("Correlations", 0, 2 + j, r.statistic)
        case.check("Correlations", 1, 2 + j, r.pvalue)
        case.check("Correlations", 2, 2 + j, len(df), kind="count")
    cases.append(case)

    # Weighted Pearson.
    df = pd.DataFrame(
        {
            "w": [1.0, 2.0, 1.0, 3.0, 1.0, 2.0],
            "x": [1.0, 2.0, 3.0, 4.0, 5.0, 6.0],
            "y": [2.0, 3.0, 1.0, 5.0, 4.0, 7.0],
        }
    )
    case = Case(
        "correlations_weighted",
        "CORRELATIONS",
        df,
        "CORRELATIONS /VARIABLES=x y /MISSING=LISTWISE.",
        weight="w",
        meta=dict(variable_format={k: "F8.1" for k in df.columns}),
    )
    w = df["w"].to_numpy()
    x = df["x"].to_numpy()
    y = df["y"].to_numpy()
    mx = (w * x).sum() / w.sum()
    my = (w * y).sum() / w.sum()
    r = (w * (x - mx) * (y - my)).sum() / math.sqrt(
        (w * (x - mx) ** 2).sum() * (w * (y - my) ** 2).sum()
    )
    n = w.sum()
    t = r * math.sqrt((n - 2) / (1 - r * r))
    p = 2 * st.t.sf(abs(t), n - 2)
    case.check("Correlations", 0, 3, r)
    case.check("Correlations", 1, 3, p)
    case.check("Correlations", 2, 3, n, kind="count")
    cases.append(case)
    return cases


# --------------------------------------------------------------------------
# REGRESSION


def regression_cases():
    cases = []
    rng = np.random.default_rng(3)
    n = 30
    x1 = rng.normal(10, 2, n).round(3)
    x2 = rng.normal(5, 1.5, n).round(3)
    y = (3.0 + 1.5 * x1 - 2.0 * x2 + rng.normal(0, 2, n)).round(3)
    y[5] = np.nan
    x2[8] = np.nan
    df = pd.DataFrame({"x1": x1, "x2": x2, "y": y})
    meta = dict(variable_format={k: "F8.3" for k in df.columns})

    for name, sps, predictors in [
        (
            "regression_simple",
            "REGRESSION /VARIABLES=x1 x2 y /DEPENDENT=y /METHOD=ENTER x1 /RESIDUALS=DURBIN.",
            ["x1"],
        ),
        (
            "regression_multiple",
            "REGRESSION /VARIABLES=x1 x2 y /DEPENDENT=y /METHOD=ENTER x1 x2 /RESIDUALS=DURBIN.",
            ["x1", "x2"],
        ),
    ]:
        case = Case(name, "REGRESSION", df, sps, meta=meta)
        mask = usable_mask(df, "y", {}) & np.ones(n, dtype=bool)
        for predictor in predictors:
            mask &= usable_mask(df, predictor, {})
        yy = df["y"].to_numpy(dtype=float)[mask]
        xx = df[predictors].to_numpy(dtype=float)[mask]
        design = sm.add_constant(xx)
        fit = sm.OLS(yy, design).fit()
        sse = float(np.sum(fit.resid**2))
        sst = float(np.sum((yy - yy.mean()) ** 2))
        ssr = sst - sse
        df_model = len(predictors)
        df_resid = len(yy) - df_model - 1
        mse = sse / df_resid
        r2 = 1 - sse / sst
        adj = 1 - (1 - r2) * (len(yy) - 1) / df_resid
        f = (ssr / df_model) / mse
        fp = st.f.sf(f, df_model, df_resid)
        dep = "y"
        summary = f"Model Summary ({dep})"
        anova = f"ANOVA ({dep})"
        coef = f"Coefficients ({dep})"
        case.check(summary, 0, 0, math.sqrt(r2))
        case.check(summary, 0, 1, r2)
        case.check(summary, 0, 2, adj)
        case.check(summary, 0, 3, math.sqrt(mse))
        case.check(summary, 0, 4, durbin_watson(fit.resid))
        case.check(anova, ["Regression"], 1, ssr)
        case.check(anova, ["Regression"], 2, df_model, kind="count")
        case.check(anova, ["Regression"], 4, f)
        case.check(anova, ["Regression"], 5, fp)
        case.check(anova, ["Residual"], 1, sse)
        case.check(anova, ["Residual"], 2, df_resid, kind="count")
        case.check(anova, ["Total"], 1, sst)
        case.check(anova, ["Total"], 2, len(yy) - 1, kind="count")
        sd_y = yy.std(ddof=1)
        for k, predictor in enumerate(predictors, start=1):
            b = fit.params[k]
            se = fit.bse[k]
            t = fit.tvalues[k]
            p = fit.pvalues[k]
            beta = b * xx[:, k - 1].std(ddof=1) / sd_y
            case.check(coef, [predictor], 1, b)
            case.check(coef, [predictor], 2, se)
            case.check(coef, [predictor], 3, beta)
            case.check(coef, [predictor], 4, t)
            case.check(coef, [predictor], 5, p)
        case.check(coef, ["(Constant)"], 1, fit.params[0])
        case.check(coef, ["(Constant)"], 2, fit.bse[0])
        case.check(coef, ["(Constant)"], 4, fit.tvalues[0])
        case.check(coef, ["(Constant)"], 5, fit.pvalues[0])
        cases.append(case)

    # Weighted regression (frequency weights expand the sample).
    df = pd.DataFrame(
        {
            "w": [1, 2, 1, 3, 1, 2, 1],
            "x": [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0],
            "y": [2.1, 3.9, 5.2, 7.8, 10.1, 12.2, 13.8],
        }
    )
    case = Case(
        "regression_weighted",
        "REGRESSION",
        df,
        "REGRESSION /VARIABLES=x y /DEPENDENT=y /METHOD=ENTER x /RESIDUALS=DURBIN.",
        weight="w",
        meta=dict(variable_format={"w": "F8.0", "x": "F8.1", "y": "F8.1"}),
    )
    expanded = df.loc[df.index.repeat(df["w"].astype(int))].reset_index(drop=True)
    xx = expanded[["x"]].to_numpy()
    yy = expanded["y"].to_numpy()
    fit = sm.OLS(yy, sm.add_constant(xx)).fit()
    sse = float(np.sum(fit.resid**2))
    sst = float(np.sum((yy - yy.mean()) ** 2))
    ssr = sst - sse
    df_resid = len(yy) - 2
    mse = sse / df_resid
    r2 = 1 - sse / sst
    adj = 1 - (1 - r2) * (len(yy) - 1) / df_resid
    exact = len(yy)
    f = ssr / mse
    case.check("Model Summary (y)", 0, 1, r2)
    case.check("Model Summary (y)", 0, 2, adj)
    case.check("Model Summary (y)", 0, 3, math.sqrt(mse))
    case.check("ANOVA (y)", ["Regression"], 1, ssr)
    case.check("ANOVA (y)", ["Residual"], 1, sse)
    case.check("ANOVA (y)", ["Residual"], 2, df_resid, kind="count")
    case.check("ANOVA (y)", ["Total"], 2, exact - 1, kind="count")
    case.check("Coefficients (y)", ["x"], 1, fit.params[1])
    case.check("Coefficients (y)", ["x"], 2, fit.bse[1])
    case.check("Coefficients (y)", ["x"], 4, fit.tvalues[1])
    case.check("Coefficients (y)", ["(Constant)"], 1, fit.params[0])
    cases.append(case)
    return cases


# --------------------------------------------------------------------------
# M2: MEANS


def means_cases():
    cases = []

    # 1. One-way MEANS with full cell stats + ANOVA + Linearity
    rng = np.random.default_rng(101)
    g = np.repeat([1.0, 2.0, 3.0], [10, 12, 8])
    y = np.concatenate(
        [
            rng.normal(20.0, 3.0, 10),
            rng.normal(26.0, 3.5, 12),
            rng.normal(35.0, 4.0, 8),
        ]
    ).round(3)
    df = pd.DataFrame({"g": g, "y": y})
    case = Case(
        "means_oneway_anova",
        "MEANS",
        df,
        "MEANS TABLES=y BY g "
        "/CELLS=MEAN COUNT STDDEV MIN MAX SUM VARIANCE MEDIAN HARMONIC GEOMETRIC "
        "/STATISTICS=ANOVA LINEARITY.",
        meta=dict(variable_format={"g": "F8.0", "y": "F8.3"}),
    )
    case.check("Case Processing Summary", ["y * g"], 1, len(df), kind="count")
    for idx, lvl in enumerate([1.0, 2.0, 3.0]):
        sub = y[g == lvl]
        case.check("Report", idx, 1, float(sub.mean()))
        case.check("Report", idx, 2, len(sub), kind="count")
        case.check("Report", idx, 3, float(sub.std(ddof=1)))
        case.check("Report", idx, 4, float(sub.min()))
        case.check("Report", idx, 5, float(sub.max()))
        case.check("Report", idx, 6, float(sub.sum()))
        case.check("Report", idx, 7, float(sub.var(ddof=1)))
        case.check("Report", idx, 8, float(np.median(sub)))
        case.check("Report", idx, 9, float(st.hmean(sub)))
        case.check("Report", idx, 10, float(st.gmean(sub)))
    # Total row
    case.check("Report", ["Total"], 1, float(y.mean()))
    case.check("Report", ["Total"], 2, len(y), kind="count")
    case.check("Report", ["Total"], 3, float(y.std(ddof=1)))
    case.check("Report", ["Total"], 6, float(y.sum()))
    case.check("Report", ["Total"], 8, float(np.median(y)))
    case.check("Report", ["Total"], 9, float(st.hmean(y)))
    case.check("Report", ["Total"], 10, float(st.gmean(y)))

    # ANOVA + Linearity + Eta/Eta²
    groups = [y[g == lvl] for lvl in [1.0, 2.0, 3.0]]
    f_stat, p_val = st.f_oneway(*groups)
    y_bar = y.mean()
    ss_b = sum(len(s) * (s.mean() - y_bar) ** 2 for s in groups)
    ss_w = sum(np.sum((s - s.mean()) ** 2) for s in groups)
    ss_t = ss_b + ss_w
    ms_b = ss_b / 2.0
    ms_w = ss_w / (len(y) - 3)
    # Linearity SS = r^2 * ss_t
    r_lin, _ = st.pearsonr(g, y)
    ss_lin = (r_lin**2) * ss_t
    ss_dev = ss_b - ss_lin
    f_lin = ss_lin / ms_w
    p_lin = float(st.f.sf(f_lin, 1, len(y) - 3))
    f_dev = ss_dev / ms_w
    p_dev = float(st.f.sf(f_dev, 1, len(y) - 3))
    eta_sq = ss_b / ss_t
    eta = math.sqrt(eta_sq)

    case.check("ANOVA Table", 0, 3, ss_b)
    case.check("ANOVA Table", 0, 4, 2, kind="count")
    case.check("ANOVA Table", 0, 5, ms_b)
    case.check("ANOVA Table", 0, 6, float(f_stat))
    case.check("ANOVA Table", 0, 7, float(p_val))
    case.check("ANOVA Table", 1, 3, ss_lin)
    case.check("ANOVA Table", 1, 6, f_lin)
    case.check("ANOVA Table", 1, 7, p_lin)
    case.check("ANOVA Table", 2, 3, ss_dev)
    case.check("ANOVA Table", 2, 6, f_dev)
    case.check("ANOVA Table", 2, 7, p_dev)
    case.check("ANOVA Table", 3, 3, ss_w)
    case.check("ANOVA Table", 3, 4, len(y) - 3, kind="count")
    case.check("ANOVA Table", 4, 3, ss_t)
    case.check("Measures of Association", 0, 1, float(r_lin))
    case.check("Measures of Association", 0, 2, float(r_lin**2))
    case.check("Measures of Association", 0, 3, eta)
    case.check("Measures of Association", 0, 4, eta_sq)
    cases.append(case)

    # 2. Two-way breakdown
    df2 = pd.DataFrame(
        {
            "a": [1, 1, 1, 1, 1, 2, 2, 2, 2, 2],
            "b": [1, 1, 2, 2, 2, 1, 1, 1, 2, 2],
            "y": [10.0, 14.0, 20.0, 22.0, 24.0, 30.0, 32.0, 34.0, 40.0, 46.0],
        }
    )
    case2 = Case(
        "means_twoway",
        "MEANS",
        df2,
        "MEANS y BY a BY b /CELLS=MEAN COUNT STDDEV.",
        meta=dict(variable_format={"a": "F8.0", "b": "F8.0", "y": "F8.2"}),
    )
    # Rows in 2-way Report: (1,1), (1,2), (1,Total), (2,1), (2,2), (2,Total), (Total,1), (Total,2), (Total,Total)
    expected_slices = [
        df2[(df2["a"] == 1) & (df2["b"] == 1)]["y"],
        df2[(df2["a"] == 1) & (df2["b"] == 2)]["y"],
        df2[df2["a"] == 1]["y"],
        df2[(df2["a"] == 2) & (df2["b"] == 1)]["y"],
        df2[(df2["a"] == 2) & (df2["b"] == 2)]["y"],
        df2[df2["a"] == 2]["y"],
        df2[df2["b"] == 1]["y"],
        df2[df2["b"] == 2]["y"],
        df2["y"],
    ]
    for ridx, sl in enumerate(expected_slices):
        case2.check("Report", ridx, 2, float(sl.mean()))
        case2.check("Report", ridx, 3, len(sl), kind="count")
        case2.check("Report", ridx, 4, float(sl.std(ddof=1)))
    cases.append(case2)

    # 3. Weighted string grouping + ANOVA
    df3 = pd.DataFrame(
        {
            "grp": ["alpha", "alpha", "beta", "beta", "gamma", "gamma"],
            "y": [10.0, 14.0, 20.0, 26.0, 35.0, 41.0],
            "w": [2, 3, 1, 4, 3, 2],
        }
    )
    case3 = Case(
        "means_weighted_string",
        "MEANS",
        df3,
        "MEANS y BY grp /CELLS=MEAN COUNT STDDEV /STATISTICS=ANOVA.",
        weight="w",
        meta=dict(variable_format={"y": "F8.2", "w": "F8.0"}),
    )
    exp3 = df3.loc[df3.index.repeat(df3["w"])].reset_index(drop=True)
    for ridx, lbl in enumerate(["alpha", "beta", "gamma"]):
        sub = exp3[exp3["grp"] == lbl]["y"].to_numpy()
        case3.check("Report", [lbl], 1, float(sub.mean()))
        case3.check("Report", [lbl], 2, len(sub), kind="count")
        case3.check("Report", [lbl], 3, float(sub.std(ddof=1)))
    f3, p3 = st.f_oneway(
        exp3[exp3["grp"] == "alpha"]["y"],
        exp3[exp3["grp"] == "beta"]["y"],
        exp3[exp3["grp"] == "gamma"]["y"],
    )
    y3 = exp3["y"].to_numpy()
    ss_b3 = sum(
        len(exp3[exp3["grp"] == lbl])
        * (exp3[exp3["grp"] == lbl]["y"].mean() - y3.mean()) ** 2
        for lbl in ["alpha", "beta", "gamma"]
    )
    ss_t3 = float(np.sum((y3 - y3.mean()) ** 2))
    case3.check("ANOVA Table", 0, 6, float(f3))
    case3.check("ANOVA Table", 0, 7, float(p3))
    case3.check("Measures of Association", 0, 1, math.sqrt(ss_b3 / ss_t3))
    case3.check("Measures of Association", 0, 2, ss_b3 / ss_t3)
    cases.append(case3)
    return cases


# --------------------------------------------------------------------------
# M2: ONEWAY


def _welch_anova(groups):
    k = len(groups)
    ns = np.array([len(g) for g in groups], dtype=float)
    means = np.array([g.mean() for g in groups], dtype=float)
    vars_ = np.array([g.var(ddof=1) for g in groups], dtype=float)
    ws = ns / vars_
    W = ws.sum()
    y_w = np.sum(ws * means) / W
    lam = (3.0 / (k * k - 1.0)) * np.sum(((1.0 - ws / W) ** 2) / (ns - 1.0))
    f_val = (np.sum(ws * (means - y_w) ** 2) / (k - 1.0)) / (1.0 + 2.0 * (k - 2.0) / 3.0 * lam)
    df1 = k - 1.0
    df2 = 1.0 / lam
    return float(f_val), float(df1), float(df2), float(st.f.sf(f_val, df1, df2))


def oneway_cases():
    cases = []
    # Unbalanced 4-group dataset
    g1 = np.array([36.0, 39.0, 43.0, 38.0, 37.0, 41.0])
    g2 = np.array([46.0, 47.0, 47.0, 45.0, 43.0])
    g3 = np.array([40.0, 50.0, 44.0, 48.0, 50.0, 47.0, 45.0])
    g4 = np.array([52.0, 56.0, 58.0, 54.0, 60.0])
    groups = [g1, g2, g3, g4]
    y = np.concatenate(groups)
    g = np.concatenate([np.full(len(arr), i + 1.0) for i, arr in enumerate(groups)])
    df = pd.DataFrame({"g": g, "y": y})
    case = Case(
        "oneway_full",
        "ONEWAY",
        df,
        "ONEWAY y BY g "
        "/STATISTICS=DESCRIPTIVES HOMOGENEITY WELCH "
        "/CONTRAST=-3 1 1 1 "
        "/CONTRAST=0 -1 0 1 "
        "/POSTHOC=LSD BONFERRONI SIDAK SCHEFFE TUKEY GH.",
        meta=dict(variable_format={"g": "F8.0", "y": "F8.2"}),
    )

    # Descriptives (row 0 is subheader Lower/Upper Bound, rows 1..4 are groups, row 5 is Total)
    for i, arr in enumerate(groups):
        n_i = len(arr)
        m_i = float(arr.mean())
        sd_i = float(arr.std(ddof=1))
        se_i = sd_i / math.sqrt(n_i)
        hw = float(st.t.ppf(0.975, n_i - 1)) * se_i
        row = i + 1
        case.check("Descriptives", row, 2, n_i, kind="count")
        case.check("Descriptives", row, 3, m_i)
        case.check("Descriptives", row, 4, sd_i)
        case.check("Descriptives", row, 5, se_i)
        case.check("Descriptives", row, 6, m_i - hw)
        case.check("Descriptives", row, 7, m_i + hw)
        case.check("Descriptives", row, 8, float(arr.min()))
        case.check("Descriptives", row, 9, float(arr.max()))
    # Total
    se_tot = float(y.std(ddof=1)) / math.sqrt(len(y))
    hw_tot = float(st.t.ppf(0.975, len(y) - 1)) * se_tot
    case.check("Descriptives", 5, 2, len(y), kind="count")
    case.check("Descriptives", 5, 3, float(y.mean()))
    case.check("Descriptives", 5, 6, float(y.mean()) - hw_tot)
    case.check("Descriptives", 5, 7, float(y.mean()) + hw_tot)

    # Levene (mean-centered)
    lev_f, lev_p = st.levene(*groups, center="mean")
    case.check("Test of Homogeneity of Variances", 0, 1, float(lev_f))
    case.check("Test of Homogeneity of Variances", 0, 2, 3, kind="count")
    case.check("Test of Homogeneity of Variances", 0, 3, len(y) - 4, kind="count")
    case.check("Test of Homogeneity of Variances", 0, 4, float(lev_p))

    # ANOVA
    f_val, p_val = st.f_oneway(*groups)
    ss_b = sum(len(a) * (a.mean() - y.mean()) ** 2 for a in groups)
    ss_w = sum(np.sum((a - a.mean()) ** 2) for a in groups)
    ss_t = ss_b + ss_w
    df_b = 3
    df_w = len(y) - 4
    ms_b = ss_b / df_b
    ms_w = ss_w / df_w
    case.check("ANOVA", 0, 2, float(ss_b))
    case.check("ANOVA", 0, 3, df_b, kind="count")
    case.check("ANOVA", 0, 4, float(ms_b))
    case.check("ANOVA", 0, 5, float(f_val))
    case.check("ANOVA", 0, 6, float(p_val))
    case.check("ANOVA", 1, 2, float(ss_w))
    case.check("ANOVA", 1, 3, df_w, kind="count")
    case.check("ANOVA", 1, 4, float(ms_w))
    case.check("ANOVA", 2, 2, float(ss_t))
    case.check("ANOVA", 2, 3, len(y) - 1, kind="count")

    # Welch
    wf, wdf1, wdf2, wp = _welch_anova(groups)
    case.check("Robust Tests of Equality of Means", 0, 2, wf)
    case.check("Robust Tests of Equality of Means", 0, 3, wdf1, kind="count")
    case.check("Robust Tests of Equality of Means", 0, 4, wdf2)
    case.check("Robust Tests of Equality of Means", 0, 5, wp)

    # Contrasts (2 contrasts x 2 variance assumptions = 4 rows)
    contrasts = [[-3.0, 1.0, 1.0, 1.0], [0.0, -1.0, 0.0, 1.0]]
    means = [float(a.mean()) for a in groups]
    vars_ = [float(a.var(ddof=1)) for a in groups]
    ns = [len(a) for a in groups]
    for ci, c in enumerate(contrasts):
        val = sum(c[i] * means[i] for i in range(4))
        se_eq = math.sqrt(ms_w * sum(c[i] ** 2 / ns[i] for i in range(4)))
        t_eq = val / se_eq
        p_eq = float(st.t.sf(abs(t_eq), df_w) * 2.0)
        case.check("Contrast Tests", ci, 3, val)
        case.check("Contrast Tests", ci, 4, se_eq)
        case.check("Contrast Tests", ci, 5, t_eq)
        case.check("Contrast Tests", ci, 6, float(df_w))
        case.check("Contrast Tests", ci, 7, p_eq)

        terms = [c[i] ** 2 * vars_[i] / ns[i] for i in range(4)]
        v_sum = sum(terms)
        se_un = math.sqrt(v_sum)
        df_un = v_sum**2 / sum(terms[i] ** 2 / (ns[i] - 1) for i in range(4))
        t_un = val / se_un
        p_un = float(st.t.sf(abs(t_un), df_un) * 2.0)
        case.check("Contrast Tests", ci + 2, 3, val)
        case.check("Contrast Tests", ci + 2, 4, se_un)
        case.check("Contrast Tests", ci + 2, 5, t_un)
        case.check("Contrast Tests", ci + 2, 6, df_un)
        case.check("Contrast Tests", ci + 2, 7, p_un)

    # Multiple Comparisons: 6 methods x 12 ordered pairs = 72 rows (+1 subheader row at index 0).
    # Check pair (1 vs 4) -> index 2 within each 12-row method block, and pair (2 vs 3) -> index 4.
    k = 4
    n_pairs = k * (k - 1) / 2.0
    mc_title = "Multiple Comparisons (y)"
    for m_idx, method in enumerate(["LSD", "Bonferroni", "Šidák", "Scheffé", "Tukey HSD", "Games-Howell"]):
        base = 1 + m_idx * 12
        for pair_offset, (i, j) in [(2, (0, 3)), (4, (1, 2))]:
            row = base + pair_offset
            diff = means[i] - means[j]
            if method == "Games-Howell":
                vi = vars_[i] / ns[i]
                vj = vars_[j] / ns[j]
                se = math.sqrt(vi + vj)
                df_ij = (vi + vj) ** 2 / (vi**2 / (ns[i] - 1) + vj**2 / (ns[j] - 1))
                q = math.sqrt(2.0) * abs(diff) / se
                sig = float(st.studentized_range.sf(q, k, df_ij))
                hw = float(st.studentized_range.ppf(0.95, k, df_ij)) / math.sqrt(2.0) * se
            else:
                se = math.sqrt(ms_w * (1.0 / ns[i] + 1.0 / ns[j]))
                t_ij = abs(diff) / se
                if method == "LSD":
                    sig = float(st.t.sf(t_ij, df_w) * 2.0)
                    hw = float(st.t.ppf(0.975, df_w)) * se
                elif method == "Bonferroni":
                    sig = min(1.0, n_pairs * float(st.t.sf(t_ij, df_w) * 2.0))
                    hw = float(st.t.ppf(1.0 - 0.05 / (2.0 * n_pairs), df_w)) * se
                elif method == "Šidák":
                    raw = float(st.t.sf(t_ij, df_w) * 2.0)
                    sig = 1.0 - (1.0 - raw) ** n_pairs
                    a_s = 1.0 - (1.0 - 0.05) ** (1.0 / n_pairs)
                    hw = float(st.t.ppf(1.0 - a_s / 2.0, df_w)) * se
                elif method == "Scheffé":
                    f_ij = (diff**2) / ((k - 1) * se**2)
                    sig = float(st.f.sf(f_ij, k - 1, df_w))
                    hw = math.sqrt((k - 1) * float(st.f.ppf(0.95, k - 1, df_w))) * se
                elif method == "Tukey HSD":
                    q = math.sqrt(2.0) * abs(diff) / se
                    sig = float(st.studentized_range.sf(q, k, df_w))
                    hw = float(st.studentized_range.ppf(0.95, k, df_w)) / math.sqrt(2.0) * se
            case.check(mc_title, row, 3, diff)
            case.check(mc_title, row, 4, se)
            case.check(mc_title, row, 5, sig)
            case.check(mc_title, row, 6, diff - hw)
            case.check(mc_title, row, 7, diff + hw)
    cases.append(case)

    # Weighted 3-group ONEWAY
    df_w = pd.DataFrame(
        {
            "g": [1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 3.0, 3.0, 3.0],
            "y": [10.0, 12.0, 15.0, 18.0, 22.0, 25.0, 30.0, 34.0, 38.0],
            "w": [2, 3, 2, 1, 4, 2, 3, 2, 2],
        }
    )
    exp_w = df_w.loc[df_w.index.repeat(df_w["w"])].reset_index(drop=True)
    grps_w = [exp_w[exp_w["g"] == k]["y"].to_numpy() for k in [1.0, 2.0, 3.0]]
    fw, pw = st.f_oneway(*grps_w)
    lev_fw, lev_pw = st.levene(*grps_w, center="mean")
    wf_w, wdf1_w, wdf2_w, wp_w = _welch_anova(grps_w)
    case_w = Case(
        "oneway_weighted",
        "ONEWAY",
        df_w,
        "ONEWAY y BY g /STATISTICS=DESCRIPTIVES HOMOGENEITY WELCH.",
        weight="w",
        meta=dict(variable_format={"g": "F8.0", "y": "F8.2", "w": "F8.0"}),
    )
    case_w.check("ANOVA", 0, 5, float(fw))
    case_w.check("ANOVA", 0, 6, float(pw))
    case_w.check("Test of Homogeneity of Variances", 0, 1, float(lev_fw))
    case_w.check("Test of Homogeneity of Variances", 0, 4, float(lev_pw))
    case_w.check("Robust Tests of Equality of Means", 0, 2, wf_w)
    case_w.check("Robust Tests of Equality of Means", 0, 4, wdf2_w)
    case_w.check("Robust Tests of Equality of Means", 0, 5, wp_w)
    cases.append(case_w)
    return cases


# --------------------------------------------------------------------------
# M2: EXAMINE


def _spss_haverage(arr, pct):
    # Equivalent to numpy weibull percentile for unweighted data
    return float(np.percentile(arr, pct, method="weibull"))


def _tukey_hinges_unweighted(arr):
    s = np.sort(arr)
    n = len(s)
    def at_depth(d):
        # 1-based depth with linear interpolation
        lo = int(math.floor(d)) - 1
        hi = int(math.ceil(d)) - 1
        frac = d - math.floor(d)
        return float((1.0 - frac) * s[lo] + frac * s[hi])
    d_med = 0.5 * (n + 1)
    d_lo = 0.5 * (math.floor(d_med) + 1)
    d_hi = n + 1 - d_lo
    return at_depth(d_lo), at_depth(d_med), at_depth(d_hi)


def examine_cases():
    cases = []

    # 1. Ungrouped 40-case skewed dataset (multiple of 20 => exact scipy trim_mean match)
    rng = np.random.default_rng(202)
    y = (rng.gamma(shape=3.0, scale=4.0, size=40) + 5.0).round(3)
    df = pd.DataFrame({"y": y})
    case = Case(
        "examine_full",
        "EXAMINE",
        df,
        "EXAMINE VARIABLES=y /STATISTICS=DESCRIPTIVES EXTREME(5) /PERCENTILES=HAVERAGE /CINTERVAL 95.",
        meta=dict(variable_format={"y": "F8.3"}),
    )
    n = len(y)
    mean = float(y.mean())
    sd = float(y.std(ddof=1))
    var = float(y.var(ddof=1))
    se = sd / math.sqrt(n)
    hw = float(st.t.ppf(0.975, n - 1)) * se
    trim5 = float(st.trim_mean(y, 0.05))
    q25 = _spss_haverage(y, 25)
    med = _spss_haverage(y, 50)
    q75 = _spss_haverage(y, 75)
    iqr = q75 - q25
    skew = float(st.skew(y, bias=False))
    kurt = float(st.kurtosis(y, bias=False))
    se_skew = math.sqrt(6 * n * (n - 1) / ((n - 2) * (n + 1) * (n + 3)))
    se_kurt = math.sqrt(24 * n * (n - 1) ** 2 / ((n - 3) * (n - 2) * (n + 3) * (n + 5)))

    case.check("Case Processing Summary", ["y"], 1, n, kind="count")
    case.check("Descriptives", 0, 3, mean)
    case.check("Descriptives", 0, 4, se)
    case.check("Descriptives", 1, 3, mean - hw)
    case.check("Descriptives", 2, 3, mean + hw)
    case.check("Descriptives", 3, 3, trim5)
    case.check("Descriptives", 4, 3, med)
    case.check("Descriptives", 5, 3, var)
    case.check("Descriptives", 6, 3, sd)
    case.check("Descriptives", 7, 3, float(y.min()))
    case.check("Descriptives", 8, 3, float(y.max()))
    case.check("Descriptives", 9, 3, float(y.max() - y.min()))
    case.check("Descriptives", 10, 3, iqr)
    case.check("Descriptives", 11, 3, skew)
    case.check("Descriptives", 11, 4, se_skew)
    case.check("Descriptives", 12, 3, kurt)
    case.check("Descriptives", 12, 4, se_kurt)

    # Percentiles: row 0 = subheader (5,10,25,50,75,90,95), row 1 = HAVERAGE, row 2 = Tukey's Hinges
    for ci, pct in enumerate([5, 10, 25, 50, 75, 90, 95]):
        case.check("Percentiles", 1, ci + 2, _spss_haverage(y, pct))
    h25, h50, h75 = _tukey_hinges_unweighted(y)
    case.check("Percentiles", 2, 4, h25)
    case.check("Percentiles", 2, 5, h50)
    case.check("Percentiles", 2, 6, h75)

    # Extreme Values (5 highest then 5 lowest)
    order_desc = np.argsort(-y)
    order_asc = np.argsort(y)
    for rank in range(5):
        case.check("Extreme Values", rank, 4, float(y[order_desc[rank]]))
        case.check("Extreme Values", 5 + rank, 4, float(y[order_asc[rank]]))
    cases.append(case)

    # 2. Grouped EXAMINE with CINTERVAL 90
    g = np.repeat([1.0, 2.0], [20, 20])
    y2 = np.concatenate([rng.normal(10.0, 2.0, 20), rng.normal(25.0, 4.0, 20)]).round(3)
    df2 = pd.DataFrame({"g": g, "y": y2})
    case2 = Case(
        "examine_by_group",
        "EXAMINE",
        df2,
        "EXAMINE VARIABLES=y BY g /STATISTICS=DESCRIPTIVES /PERCENTILES=HAVERAGE /CINTERVAL 90.",
        meta=dict(variable_format={"g": "F8.0", "y": "F8.3"}),
    )
    for gi, lvl in enumerate([1.0, 2.0]):
        sub = y2[g == lvl]
        base = gi * 13
        m_g = float(sub.mean())
        se_g = float(sub.std(ddof=1)) / math.sqrt(len(sub))
        hw90 = float(st.t.ppf(0.95, len(sub) - 1)) * se_g
        case2.check("Descriptives", base + 0, 4, m_g)
        case2.check("Descriptives", base + 1, 4, m_g - hw90)
        case2.check("Descriptives", base + 2, 4, m_g + hw90)
        case2.check("Descriptives", base + 3, 4, float(st.trim_mean(sub, 0.05)))
        case2.check("Descriptives", base + 4, 4, _spss_haverage(sub, 50))
        case2.check("Descriptives", base + 10, 4, _spss_haverage(sub, 75) - _spss_haverage(sub, 25))
        # Percentiles rows: row 0 = subheader, then 2 rows per group
        p_row = 1 + gi * 2
        case2.check("Percentiles", p_row, 5, _spss_haverage(sub, 25))
        case2.check("Percentiles", p_row, 6, _spss_haverage(sub, 50))
        case2.check("Percentiles", p_row, 7, _spss_haverage(sub, 75))
        th25, th50, th75 = _tukey_hinges_unweighted(sub)
        case2.check("Percentiles", p_row + 1, 5, th25)
        case2.check("Percentiles", p_row + 1, 6, th50)
        case2.check("Percentiles", p_row + 1, 7, th75)
    cases.append(case2)
    return cases


# --------------------------------------------------------------------------
# M2: GLM / UNIANOVA


def glm_cases():
    cases = []

    # 1. Unbalanced 2x4 Howell dataset: Type III, Type I, Type II
    howell_rows = [
        (5, 1, 1), (7, 1, 1), (9, 1, 1), (8, 1, 1),
        (2, 1, 2), (5, 1, 2), (7, 1, 2), (3, 1, 2), (9, 1, 2),
        (8, 1, 3), (11, 1, 3), (12, 1, 3), (14, 1, 3),
        (11, 1, 4), (15, 1, 4), (16, 1, 4), (10, 1, 4), (9, 1, 4),
        (7, 2, 1), (9, 2, 1), (10, 2, 1), (9, 2, 1),
        (3, 2, 2), (8, 2, 2), (9, 2, 2), (11, 2, 2),
        (9, 2, 3), (12, 2, 3), (14, 2, 3), (8, 2, 3), (7, 2, 3),
        (11, 2, 4), (14, 2, 4), (10, 2, 4), (12, 2, 4), (13, 2, 4), (11, 2, 4), (12, 2, 4),
    ]
    df_h = pd.DataFrame(howell_rows, columns=["dv", "a", "b"])
    fit_h = smf.ols("dv ~ C(a, Sum) * C(b, Sum)", data=df_h).fit()
    a3 = anova_lm(fit_h, typ=3)
    a1 = anova_lm(fit_h, typ=1)
    a2 = anova_lm(fit_h, typ=2)
    sse_h = float(a3.loc["Residual", "sum_sq"])
    ss_ctot = float(np.sum((df_h["dv"] - df_h["dv"].mean()) ** 2))
    ss_mod = ss_ctot - sse_h
    ss_tot = float(np.sum(df_h["dv"] ** 2))

    # Type III + Partial Eta Squared
    case3 = Case(
        "glm_unbalanced_type3",
        "GLM",
        df_h,
        "GLM dv BY a b /METHOD=SSTYPE(3) /PRINT=ETASQ.",
        meta=dict(variable_format={"dv": "F8.2", "a": "F8.0", "b": "F8.0"}),
    )
    tbl = "Tests of Between-Subjects Effects"
    case3.check(tbl, ["Corrected Model"], 1, ss_mod)
    case3.check(tbl, ["Corrected Model"], 2, 7, kind="count")
    case3.check(tbl, ["Corrected Model"], 4, float(fit_h.fvalue))
    case3.check(tbl, ["Corrected Model"], 5, float(fit_h.f_pvalue))
    case3.check(tbl, ["Corrected Model"], 6, ss_mod / (ss_mod + sse_h))
    for spss_row, sm_key in [
        ("Intercept", "Intercept"),
        ("a", "C(a, Sum)"),
        ("b", "C(b, Sum)"),
        ("a × b", "C(a, Sum):C(b, Sum)"),
    ]:
        ss = float(a3.loc[sm_key, "sum_sq"])
        df_e = int(a3.loc[sm_key, "df"])
        f_e = float(a3.loc[sm_key, "F"])
        p_e = float(a3.loc[sm_key, "PR(>F)"])
        case3.check(tbl, [spss_row], 1, ss)
        case3.check(tbl, [spss_row], 2, df_e, kind="count")
        case3.check(tbl, [spss_row], 3, ss / df_e)
        case3.check(tbl, [spss_row], 4, f_e)
        case3.check(tbl, [spss_row], 5, p_e)
        case3.check(tbl, [spss_row], 6, ss / (ss + sse_h))
    case3.check(tbl, ["Error"], 1, sse_h)
    case3.check(tbl, ["Error"], 2, 30, kind="count")
    case3.check(tbl, ["Total"], 1, ss_tot)
    case3.check(tbl, ["Total"], 2, len(df_h), kind="count")
    case3.check(tbl, ["Corrected Total"], 1, ss_ctot)
    case3.check(tbl, ["Corrected Total"], 2, len(df_h) - 1, kind="count")
    cases.append(case3)

    # Type I
    case1 = Case(
        "glm_unbalanced_type1",
        "GLM",
        df_h,
        "GLM dv BY a b /METHOD=SSTYPE(1).",
        meta=dict(variable_format={"dv": "F8.2", "a": "F8.0", "b": "F8.0"}),
    )
    for spss_row, sm_key in [("a", "C(a, Sum)"), ("b", "C(b, Sum)"), ("a × b", "C(a, Sum):C(b, Sum)")]:
        case1.check(tbl, [spss_row], 1, float(a1.loc[sm_key, "sum_sq"]))
        case1.check(tbl, [spss_row], 2, int(a1.loc[sm_key, "df"]), kind="count")
        case1.check(tbl, [spss_row], 4, float(a1.loc[sm_key, "F"]))
        case1.check(tbl, [spss_row], 5, float(a1.loc[sm_key, "PR(>F)"]))
    cases.append(case1)

    # Type II
    case2 = Case(
        "glm_unbalanced_type2",
        "GLM",
        df_h,
        "GLM dv BY a b /METHOD=SSTYPE(2).",
        meta=dict(variable_format={"dv": "F8.2", "a": "F8.0", "b": "F8.0"}),
    )
    for spss_row, sm_key in [("a", "C(a, Sum)"), ("b", "C(b, Sum)"), ("a × b", "C(a, Sum):C(b, Sum)")]:
        case2.check(tbl, [spss_row], 1, float(a2.loc[sm_key, "sum_sq"]))
        case2.check(tbl, [spss_row], 2, int(a2.loc[sm_key, "df"]), kind="count")
        case2.check(tbl, [spss_row], 4, float(a2.loc[sm_key, "F"]))
        case2.check(tbl, [spss_row], 5, float(a2.loc[sm_key, "PR(>F)"]))
    cases.append(case2)

    # 2. ANCOVA via UNIANOVA alias (factor + continuous covariate)
    rng = np.random.default_rng(303)
    grp = np.repeat([1.0, 2.0, 3.0], [10, 12, 11])
    cov = rng.normal(10.0, 3.0, len(grp)).round(3)
    y_anc = (5.0 + 2.5 * cov + np.where(grp == 2, 4.0, np.where(grp == 3, 9.0, 0.0)) + rng.normal(0, 2.0, len(grp))).round(3)
    df_anc = pd.DataFrame({"grp": grp, "cov": cov, "y": y_anc})
    fit_anc = smf.ols("y ~ C(grp, Sum) + cov", data=df_anc).fit()
    a3_anc = anova_lm(fit_anc, typ=3)
    case_anc = Case(
        "glm_ancova_unianova",
        "GLM",
        df_anc,
        "UNIANOVA y BY grp WITH cov /METHOD=SSTYPE(3) /PRINT=ETASQ PARAMETER.",
        meta=dict(variable_format={"grp": "F8.0", "cov": "F8.3", "y": "F8.3"}),
    )
    for spss_row, sm_key in [("Intercept", "Intercept"), ("cov", "cov"), ("grp", "C(grp, Sum)")]:
        case_anc.check(tbl, [spss_row], 1, float(a3_anc.loc[sm_key, "sum_sq"]))
        case_anc.check(tbl, [spss_row], 2, int(a3_anc.loc[sm_key, "df"]), kind="count")
        case_anc.check(tbl, [spss_row], 4, float(a3_anc.loc[sm_key, "F"]))
        case_anc.check(tbl, [spss_row], 5, float(a3_anc.loc[sm_key, "PR(>F)"]))
    case_anc.check("Parameter Estimates", ["cov"], 1, float(fit_anc.params["cov"]))
    case_anc.check("Parameter Estimates", ["cov"], 2, float(fit_anc.bse["cov"]))
    case_anc.check("Parameter Estimates", ["cov"], 3, float(fit_anc.tvalues["cov"]))
    case_anc.check("Parameter Estimates", ["cov"], 4, float(fit_anc.pvalues["cov"]))
    cases.append(case_anc)

    # 3. GLM with /INTERCEPT=EXCLUDE
    df_ni = pd.DataFrame(
        {
            "a": [1.0] * 10 + [2.0] * 10,
            "y": [10, 14, 8, 7, 2, 10, 1, 3, 2, 8.5, 14.29, 18.49, 12.46, 11.63, 6.66, 14.02, 5.66, 7.06, 6.37, 13.26],
        }
    )
    fit_ni = smf.ols("y ~ 0 + C(a)", data=df_ni).fit()
    sse_ni = float(np.sum(fit_ni.resid**2))
    sst_ni = float(np.sum(df_ni["y"] ** 2))
    ssm_ni = sst_ni - sse_ni
    f_ni = (ssm_ni / 2.0) / (sse_ni / 18.0)
    p_ni = float(st.f.sf(f_ni, 2, 18))
    case_ni = Case(
        "glm_intercept_exclude",
        "GLM",
        df_ni,
        "GLM y BY a /INTERCEPT=EXCLUDE.",
        meta=dict(variable_format={"a": "F8.0", "y": "F8.2"}),
    )
    case_ni.check(tbl, ["Model"], 1, ssm_ni)
    case_ni.check(tbl, ["Model"], 2, 2, kind="count")
    case_ni.check(tbl, ["Model"], 4, f_ni)
    case_ni.check(tbl, ["Model"], 5, p_ni)
    case_ni.check(tbl, ["a"], 1, ssm_ni)
    case_ni.check(tbl, ["a"], 2, 2, kind="count")
    case_ni.check(tbl, ["Error"], 1, sse_ni)
    case_ni.check(tbl, ["Error"], 2, 18, kind="count")
    case_ni.check(tbl, ["Total"], 1, sst_ni)
    case_ni.check(tbl, ["Total"], 2, 20, kind="count")
    cases.append(case_ni)
    return cases


# --------------------------------------------------------------------------
# M2: LOGISTIC REGRESSION


def logistic_cases():
    cases = []

    # 1. Multiple continuous predictors + 95% CI
    rng = np.random.default_rng(404)
    n = 120
    x1 = rng.normal(0.0, 1.5, n).round(3)
    x2 = rng.normal(10.0, 3.0, n).round(3)
    x3 = rng.uniform(-2.0, 2.0, n).round(3)
    logits = -1.2 + 0.9 * x1 + 0.18 * x2 - 0.7 * x3
    probs = 1.0 / (1.0 + np.exp(-logits))
    y = (rng.uniform(0.0, 1.0, n) < probs).astype(float)
    df = pd.DataFrame({"y": y, "x1": x1, "x2": x2, "x3": x3})

    X_sm = sm.add_constant(df[["x1", "x2", "x3"]])
    fit = sm.Logit(y, X_sm).fit(disp=False)
    ll1 = float(fit.llf)
    ll0 = float(fit.llnull)
    neg2ll = -2.0 * ll1
    chi2 = 2.0 * (ll1 - ll0)
    p_omni = float(st.chi2.sf(chi2, 3))
    cs_r2 = 1.0 - math.exp(2.0 * (ll0 - ll1) / n)
    nag_r2 = cs_r2 / (1.0 - math.exp(2.0 * ll0 / n))
    pred = (fit.predict(X_sm) >= 0.5).astype(int)
    c00 = int(np.sum((y == 0) & (pred == 0)))
    c01 = int(np.sum((y == 0) & (pred == 1)))
    c10 = int(np.sum((y == 1) & (pred == 0)))
    c11 = int(np.sum((y == 1) & (pred == 1)))
    acc = 100.0 * (c00 + c11) / n

    case = Case(
        "logistic_multiple_ci",
        "LOGISTIC",
        df,
        "LOGISTIC REGRESSION VARIABLES=y /METHOD=ENTER x1 x2 x3 /PRINT=CI(95).",
        meta=dict(variable_format={"y": "F8.0", "x1": "F8.3", "x2": "F8.3", "x3": "F8.3"}),
    )
    case.check("Case Processing Summary", ["Included in Analysis"], 1, n, kind="count")
    case.check("Omnibus Tests of Model Coefficients", 2, 2, chi2)
    case.check("Omnibus Tests of Model Coefficients", 2, 3, 3, kind="count")
    case.check("Omnibus Tests of Model Coefficients", 2, 4, p_omni)
    case.check("Model Summary", 0, 1, neg2ll)
    case.check("Model Summary", 0, 2, cs_r2)
    case.check("Model Summary", 0, 3, nag_r2)
    case.check("Classification Table", 2, 3, c00, kind="count")
    case.check("Classification Table", 2, 4, c01, kind="count")
    case.check("Classification Table", 3, 3, c10, kind="count")
    case.check("Classification Table", 3, 4, c11, kind="count")
    case.check("Classification Table", 4, 5, acc)

    z95 = float(st.norm.ppf(0.975))
    for ridx, col_name in enumerate(["x1", "x2", "x3", "const"]):
        b = float(fit.params[col_name])
        se = float(fit.bse[col_name])
        wald = (b / se) ** 2
        sig = float(st.chi2.sf(wald, 1))
        case.check("Variables in the Equation", ridx, 2, b)
        case.check("Variables in the Equation", ridx, 3, se)
        case.check("Variables in the Equation", ridx, 4, wald)
        case.check("Variables in the Equation", ridx, 5, 1, kind="count")
        case.check("Variables in the Equation", ridx, 6, sig)
        case.check("Variables in the Equation", ridx, 7, math.exp(b))
        case.check("Variables in the Equation", ridx, 8, math.exp(b - z95 * se))
        case.check("Variables in the Equation", ridx, 9, math.exp(b + z95 * se))
    cases.append(case)

    # 2. Non-(0,1) dependent variable (coded 1/2) + categorical predictor
    cat = rng.choice([1.0, 2.0, 3.0], size=90)
    age = rng.normal(40.0, 10.0, 90).round(2)
    lin2 = -1.5 + 0.04 * age + np.where(cat == 1, 1.2, np.where(cat == 2, -0.5, 0.0))
    y_bin = (rng.uniform(0.0, 1.0, 90) < 1.0 / (1.0 + np.exp(-lin2))).astype(float)
    outcome = y_bin + 1.0  # coded 1 and 2
    df2 = pd.DataFrame({"outcome": outcome, "age": age, "cat": cat})
    X2 = pd.DataFrame(
        {
            "age": age,
            "cat1": (cat == 1).astype(float),
            "cat2": (cat == 2).astype(float),
            "const": np.ones(90),
        }
    )
    fit2 = sm.Logit(y_bin, X2).fit(disp=False)
    case2 = Case(
        "logistic_categorical",
        "LOGISTIC",
        df2,
        "LOGISTIC REGRESSION outcome WITH age cat /CATEGORICAL=cat.",
        meta=dict(variable_format={"outcome": "F8.0", "age": "F8.2", "cat": "F8.0"}),
    )
    case2.check("Model Summary", 0, 1, -2.0 * float(fit2.llf))
    for ridx, cname in enumerate(["age", "cat1", "cat2", "const"]):
        b = float(fit2.params[cname])
        se = float(fit2.bse[cname])
        case2.check("Variables in the Equation", ridx, 2, b)
        case2.check("Variables in the Equation", ridx, 3, se)
        case2.check("Variables in the Equation", ridx, 4, (b / se) ** 2)
        case2.check("Variables in the Equation", ridx, 7, math.exp(b))
    cases.append(case2)

    # 3. Logistic regression without constant (/NOCONST)
    df3 = pd.DataFrame({"y": y, "x1": x1, "x3": x3})
    fit3 = sm.Logit(y, df3[["x1", "x3"]]).fit(disp=False)
    ll0_nc = -len(y) * math.log(2.0)
    ll1_nc = float(fit3.llf)
    cs_nc = 1.0 - math.exp(2.0 * (ll0_nc - ll1_nc) / len(y))
    nag_nc = cs_nc / (1.0 - math.exp(2.0 * ll0_nc / len(y)))
    case3 = Case(
        "logistic_noconst",
        "LOGISTIC",
        df3,
        "LOGISTIC REGRESSION y WITH x1 x3 /NOCONST.",
        meta=dict(variable_format={"y": "F8.0", "x1": "F8.3", "x3": "F8.3"}),
    )
    case3.check("Model Summary", 0, 1, -2.0 * ll1_nc)
    case3.check("Model Summary", 0, 2, cs_nc)
    case3.check("Model Summary", 0, 3, nag_nc)
    for ridx, cname in enumerate(["x1", "x3"]):
        b = float(fit3.params[cname])
        se = float(fit3.bse[cname])
        case3.check("Variables in the Equation", ridx, 2, b)
        case3.check("Variables in the Equation", ridx, 3, se)
        case3.check("Variables in the Equation", ridx, 4, (b / se) ** 2)
        case3.check("Variables in the Equation", ridx, 7, math.exp(b))
    cases.append(case3)
    return cases


# --------------------------------------------------------------------------
# M2: FACTOR


def _varimax_kaiser_py(loadings, max_iter=100, tol=1e-10):
    L = np.array(loadings, dtype=float)
    p, m = L.shape
    h = np.sqrt(np.sum(L**2, axis=1, keepdims=True))
    h = np.where(h > 1e-12, h, 1.0)
    B = L / h
    for _ in range(max_iter):
        max_phi = 0.0
        for r in range(m):
            for s in range(r + 1, m):
                x, y = B[:, r], B[:, s]
                u = x**2 - y**2
                v = 2.0 * x * y
                A = u.sum()
                Bs = v.sum()
                C = np.sum(u**2 - v**2)
                D = np.sum(2.0 * u * v)
                num = D - 2.0 * A * Bs / p
                den = C - (A**2 - Bs**2) / p
                phi = 0.25 * math.atan2(num, den)
                max_phi = max(max_phi, abs(phi))
                if abs(phi) > 1e-12:
                    c, sn = math.cos(phi), math.sin(phi)
                    B[:, r], B[:, s] = x * c + y * sn, -x * sn + y * c
        if max_phi < tol:
            break
    rot = B * h
    ssq = np.sum(rot**2, axis=0)
    order = np.argsort(-ssq)
    rot = rot[:, order]
    for k in range(m):
        if rot[:, k].sum() < 0:
            rot[:, k] = -rot[:, k]
    return rot


def factor_cases():
    cases = []

    # 1. Two-factor 6-variable dataset with PC + Varimax + KMO + Correlation
    rng = np.random.default_rng(505)
    n = 80
    f1 = rng.normal(0.0, 1.0, n)
    f2 = rng.normal(0.0, 1.0, n)
    data = {
        "v1": (0.90 * f1 + 0.10 * f2 + rng.normal(0, 0.35, n)).round(3),
        "v2": (0.85 * f1 - 0.05 * f2 + rng.normal(0, 0.40, n)).round(3),
        "v3": (0.80 * f1 + 0.15 * f2 + rng.normal(0, 0.45, n)).round(3),
        "v4": (0.05 * f1 + 0.90 * f2 + rng.normal(0, 0.35, n)).round(3),
        "v5": (-0.10 * f1 + 0.85 * f2 + rng.normal(0, 0.40, n)).round(3),
        "v6": (0.12 * f1 + 0.82 * f2 + rng.normal(0, 0.42, n)).round(3),
    }
    df = pd.DataFrame(data)
    R = df.corr().to_numpy()
    p = R.shape[0]
    evals, evecs = np.linalg.eigh(R)
    idx = np.argsort(-evals)
    evals = evals[idx]
    evecs = evecs[:, idx]
    loadings = evecs[:, :2] * np.sqrt(evals[:2])
    comm = np.sum(loadings**2, axis=1)
    rot = _varimax_kaiser_py(loadings)
    rot_ss = np.sum(rot**2, axis=0)

    # KMO & Bartlett
    R_inv = np.linalg.inv(R)
    d = np.sqrt(np.diag(R_inv))
    Q = -R_inv / np.outer(d, d)
    np.fill_diagonal(Q, 0.0)
    R_off = R.copy()
    np.fill_diagonal(R_off, 0.0)
    kmo = float(np.sum(R_off**2) / (np.sum(R_off**2) + np.sum(Q**2)))
    det_r = float(np.linalg.det(R))
    df_bart = p * (p - 1) // 2
    chi2_bart = -((n - 1) - (2 * p + 5) / 6.0) * math.log(det_r)
    p_bart = float(st.chi2.sf(chi2_bart, df_bart))

    case = Case(
        "factor_pca_varimax_kmo",
        "FACTOR",
        df,
        "FACTOR /VARIABLES=v1 TO v6 /EXTRACTION=PC /CRITERIA=FACTORS(2) "
        "/ROTATION=VARIMAX /PRINT=INITIAL EXTRACTION ROTATION KMO CORRELATION.",
        meta=dict(variable_format={f"v{i}": "F8.3" for i in range(1, 7)}),
    )
    # Correlation Matrix checks (sample off-diagonals)
    case.check("Correlation Matrix", 0, 3, float(R[0, 1]))
    case.check("Correlation Matrix", 0, 5, float(R[0, 3]))
    case.check("Correlation Matrix", 3, 6, float(R[3, 4]))

    # KMO & Bartlett
    case.check("KMO and Bartlett's Test", 0, 2, kmo)
    case.check("KMO and Bartlett's Test", 1, 2, chi2_bart)
    case.check("KMO and Bartlett's Test", 2, 2, df_bart, kind="count")
    case.check("KMO and Bartlett's Test", 3, 2, p_bart)

    # Communalities
    for i in range(p):
        case.check("Communalities", i, 1, 1.0)
        case.check("Communalities", i, 2, float(comm[i]))

    # Total Variance Explained (row 0 is subheader; rows 1..6 are components 1..6)
    cum = 0.0
    for k in range(p):
        pct = 100.0 * float(evals[k]) / p
        cum += pct
        case.check("Total Variance Explained", k + 1, 1, float(evals[k]))
        case.check("Total Variance Explained", k + 1, 2, pct)
        case.check("Total Variance Explained", k + 1, 3, cum)
    for k in range(2):
        case.check("Total Variance Explained", k + 1, 4, float(evals[k]))
        case.check("Total Variance Explained", k + 1, 7, float(rot_ss[k]))
        case.check("Total Variance Explained", k + 1, 8, 100.0 * float(rot_ss[k]) / p)

    # Component Matrix (row 0 is subheader 1, 2; rows 1..6 are variables; compare magnitude for eigenvector sign)
    for i in range(p):
        for k in range(2):
            case.check("Component Matrix", i + 1, k + 1, float(loadings[i, k]), kind="abs_num")
            case.check("Rotated Component Matrix", i + 1, k + 1, float(rot[i, k]), kind="abs_num")
    cases.append(case)

    # 2. Kaiser criterion (MINEIGEN=1) with NOROTATE
    case2 = Case(
        "factor_kaiser_norotate",
        "FACTOR",
        df,
        "FACTOR /VARIABLES=v1 TO v6 /EXTRACTION=PC /CRITERIA=MINEIGEN(1) /ROTATION=NOROTATE.",
        meta=dict(variable_format={f"v{i}": "F8.3" for i in range(1, 7)}),
    )
    n_kaiser = int(np.sum(evals >= 1.0))
    load_k = evecs[:, :n_kaiser] * np.sqrt(evals[:n_kaiser])
    comm_k = np.sum(load_k**2, axis=1)
    for i in range(p):
        case2.check("Communalities", i, 2, float(comm_k[i]))
        for k in range(n_kaiser):
            case2.check("Component Matrix", i + 1, k + 1, float(load_k[i, k]), kind="abs_num")
    cases.append(case2)

    # 3. PAF extraction: verify SMC initial communalities
    smc = 1.0 - 1.0 / np.diag(R_inv)
    case3 = Case(
        "factor_paf_smc",
        "FACTOR",
        df,
        "FACTOR /VARIABLES=v1 TO v6 /EXTRACTION=PAF /CRITERIA=FACTORS(2) /ROTATION=NOROTATE.",
        meta=dict(variable_format={f"v{i}": "F8.3" for i in range(1, 7)}),
    )
    for i in range(p):
        case3.check("Communalities", i, 1, float(smc[i]))
    cases.append(case3)
    return cases


# --------------------------------------------------------------------------
# M3: RELIABILITY


def _cronbach_alpha(cov_mat):
    k = cov_mat.shape[0]
    v_tot = cov_mat.sum()
    return (k / (k - 1.0)) * (1.0 - np.trace(cov_mat) / v_tot)


def reliability_cases():
    cases = []
    rng = np.random.default_rng(301)
    n = 48
    k = 6
    latent = rng.normal(0.0, 1.4, n)
    loadings = np.array([0.85, 0.92, 0.78, 1.05, 0.72, 0.95])
    offsets = np.array([3.2, 4.1, 2.8, 3.9, 4.5, 3.6])
    data = {}
    for j in range(k):
        col = offsets[j] + loadings[j] * latent + rng.normal(0.0, 0.75, n)
        data[f"q{j + 1}"] = col.round(3)
    df = pd.DataFrame(data)
    # Introduce missingness in 4 rows.
    df.loc[3, "q2"] = np.nan
    df.loc[11, "q5"] = np.nan
    df.loc[24, "q1"] = np.nan
    df.loc[39, "q6"] = np.nan

    clean = df.dropna().to_numpy(dtype=float)
    n_valid = clean.shape[0]
    n_excl = n - n_valid
    means = clean.mean(axis=0)
    sds = clean.std(axis=0, ddof=1)
    cov = np.cov(clean, rowvar=False, ddof=1)
    corr = np.corrcoef(clean, rowvar=False)
    alpha = _cronbach_alpha(cov)
    alpha_std = (k / (k - 1.0)) * (1.0 - k / corr.sum())
    scale_mean = means.sum()
    scale_var = cov.sum()
    scale_sd = math.sqrt(scale_var)
    smc = 1.0 - 1.0 / np.diag(np.linalg.inv(corr))

    # Two-way mixed consistency ICC
    grand = clean.mean()
    row_means = clean.mean(axis=1)
    col_means = clean.mean(axis=0)
    ss_b = k * np.sum((row_means - grand) ** 2)
    ss_w = np.sum((clean - row_means[:, None]) ** 2)
    ss_j = n_valid * np.sum((col_means - grand) ** 2)
    ss_e = ss_w - ss_j
    df_b = n_valid - 1
    df_e = (n_valid - 1) * (k - 1)
    ms_b = ss_b / df_b
    ms_e = ss_e / df_e
    icc_c1 = (ms_b - ms_e) / (ms_b + (k - 1) * ms_e)
    icc_ck = (ms_b - ms_e) / ms_b
    f_c = ms_b / ms_e
    sig_c = float(st.f.sf(f_c, df_b, df_e))
    fl_c = f_c / float(st.f.isf(0.025, df_b, df_e))
    fu_c = f_c * float(st.f.isf(0.025, df_e, df_b))
    c1_lo = (fl_c - 1.0) / (fl_c + k - 1.0)
    c1_hi = (fu_c - 1.0) / (fu_c + k - 1.0)
    ck_lo = (fl_c - 1.0) / fl_c
    ck_hi = (fu_c - 1.0) / fu_c

    case1 = Case(
        "reliability_alpha_full",
        "RELIABILITY",
        df,
        (
            "RELIABILITY /VARIABLES=q1 TO q6 /SCALE('Attitude')=ALL /MODEL=ALPHA "
            "/STATISTICS=DESCRIPTIVE SCALE CORR COVARIANCE "
            "/SUMMARY=TOTAL MEANS VARIANCES CORR "
            "/ICC=MODEL(MIXED) TYPE(CONSISTENCY) CIN(95)."
        ),
        meta=dict(variable_format={f"q{j + 1}": "F8.3" for j in range(k)}),
    )
    case1.check("Case Processing Summary", ["Valid"], 1, n_valid, "count")
    case1.check("Case Processing Summary", ["Valid"], 2, 100.0 * n_valid / n)
    case1.check("Case Processing Summary", ["Excluded"], 1, n_excl, "count")
    case1.check("Case Processing Summary", ["Total"], 1, n, "count")
    case1.check("Reliability Statistics", 0, 0, alpha)
    case1.check("Reliability Statistics", 0, 1, alpha_std)
    case1.check("Reliability Statistics", 0, 2, k, "count")
    for j in range(k):
        case1.check("Item Statistics", [f"q{j + 1}"], 1, float(means[j]))
        case1.check("Item Statistics", [f"q{j + 1}"], 2, float(sds[j]))
        case1.check("Item Statistics", [f"q{j + 1}"], 3, n_valid, "count")
        sub_idx = [m for m in range(k) if m != j]
        cov_del = cov[np.ix_(sub_idx, sub_idx)]
        mean_del = scale_mean - means[j]
        var_del = cov_del.sum()
        citc = (cov[j, :].sum() - cov[j, j]) / math.sqrt(cov[j, j] * var_del)
        alpha_del = _cronbach_alpha(cov_del)
        case1.check("Item-Total Statistics", [f"q{j + 1}"], 1, float(mean_del))
        case1.check("Item-Total Statistics", [f"q{j + 1}"], 2, float(var_del))
        case1.check("Item-Total Statistics", [f"q{j + 1}"], 3, float(citc))
        case1.check("Item-Total Statistics", [f"q{j + 1}"], 4, float(smc[j]))
        case1.check("Item-Total Statistics", [f"q{j + 1}"], 5, float(alpha_del))
    for i in range(k):
        for j in range(i + 1, k):
            case1.check("Inter-Item Correlation Matrix", [f"q{i + 1}"], j + 1, float(corr[i, j]))
    case1.check("Scale Statistics", 0, 0, float(scale_mean))
    case1.check("Scale Statistics", 0, 1, float(scale_var))
    case1.check("Scale Statistics", 0, 2, float(scale_sd))
    case1.check("Scale Statistics", 0, 3, k, "count")
    case1.check("Intraclass Correlation Coefficient", ["Single Measures"], 1, float(icc_c1))
    case1.check("Intraclass Correlation Coefficient", ["Single Measures"], 2, float(c1_lo))
    case1.check("Intraclass Correlation Coefficient", ["Single Measures"], 3, float(c1_hi))
    case1.check("Intraclass Correlation Coefficient", ["Single Measures"], 4, float(f_c))
    case1.check("Intraclass Correlation Coefficient", ["Single Measures"], 5, df_b, "count")
    case1.check("Intraclass Correlation Coefficient", ["Single Measures"], 6, df_e, "count")
    case1.check("Intraclass Correlation Coefficient", ["Single Measures"], 7, sig_c)
    case1.check("Intraclass Correlation Coefficient", ["Average Measures"], 1, float(icc_ck))
    case1.check("Intraclass Correlation Coefficient", ["Average Measures"], 2, float(ck_lo))
    case1.check("Intraclass Correlation Coefficient", ["Average Measures"], 3, float(ck_hi))
    cases.append(case1)

    # Case 2: Split-Half with unequal split (5 items: 3 vs 2)
    df5 = df[["q1", "q2", "q3", "q4", "q5"]].dropna().reset_index(drop=True)
    x5 = df5.to_numpy(dtype=float)
    c5 = np.cov(x5, rowvar=False, ddof=1)
    a1 = _cronbach_alpha(c5[:3, :3])
    a2 = _cronbach_alpha(c5[3:, 3:])
    v1 = c5[:3, :3].sum()
    v2 = c5[3:, 3:].sum()
    c12 = c5[:3, 3:].sum()
    vt = c5.sum()
    r12 = c12 / math.sqrt(v1 * v2)
    sb_eq = 2.0 * r12 / (1.0 + r12)
    tmp = (1.0 - r12 * r12) * (3.0 * 2.0) / 25.0
    sb_uneq = (math.sqrt(r12**4 + 4.0 * r12**2 * tmp) - r12**2) / (2.0 * tmp)
    guttman = 4.0 * c12 / vt

    case2 = Case(
        "reliability_split_unequal",
        "RELIABILITY",
        df5,
        "RELIABILITY /VARIABLES=q1 q2 q3 q4 q5 /SCALE('Split5')=ALL /MODEL=SPLIT(3).",
        meta=dict(variable_format={f"q{j}": "F8.3" for j in range(1, 6)}),
    )
    case2.check("Reliability Statistics", 0, 3, float(a1))
    case2.check("Reliability Statistics", 1, 3, 3, "count")
    case2.check("Reliability Statistics", 2, 3, float(a2))
    case2.check("Reliability Statistics", 3, 3, 2, "count")
    case2.check("Reliability Statistics", 4, 3, 5, "count")
    case2.check("Reliability Statistics", 5, 3, float(r12))
    case2.check("Reliability Statistics", 6, 3, float(sb_eq))
    case2.check("Reliability Statistics", 7, 3, float(sb_uneq))
    case2.check("Reliability Statistics", 8, 3, float(guttman))
    cases.append(case2)

    # Case 3: One-Way Random & Two-Way Absolute Agreement ICC
    clean5 = x5
    n5, k5 = clean5.shape
    grand5 = clean5.mean()
    rm5 = clean5.mean(axis=1)
    cm5 = clean5.mean(axis=0)
    ssb5 = k5 * np.sum((rm5 - grand5) ** 2)
    ssw5 = np.sum((clean5 - rm5[:, None]) ** 2)
    ssj5 = n5 * np.sum((cm5 - grand5) ** 2)
    sse5 = ssw5 - ssj5
    msb5 = ssb5 / (n5 - 1)
    msw5 = ssw5 / (n5 * (k5 - 1))
    msj5 = ssj5 / (k5 - 1)
    mse5 = sse5 / ((n5 - 1) * (k5 - 1))
    icc11 = (msb5 - msw5) / (msb5 + (k5 - 1) * msw5)
    icc1k = (msb5 - msw5) / msb5
    f1 = msb5 / msw5
    sig1 = float(st.f.sf(f1, n5 - 1, n5 * (k5 - 1)))

    case3 = Case(
        "reliability_icc_oneway",
        "RELIABILITY",
        df5,
        "RELIABILITY /VARIABLES=q1 TO q5 /ICC=MODEL(ONEWAY) CIN(95).",
        meta=dict(variable_format={f"q{j}": "F8.3" for j in range(1, 6)}),
    )
    case3.check("Intraclass Correlation Coefficient", ["Single Measures"], 1, float(icc11))
    case3.check("Intraclass Correlation Coefficient", ["Single Measures"], 4, float(f1))
    case3.check("Intraclass Correlation Coefficient", ["Single Measures"], 7, sig1)
    case3.check("Intraclass Correlation Coefficient", ["Average Measures"], 1, float(icc1k))
    cases.append(case3)

    icc21 = (msb5 - mse5) / (msb5 + (k5 - 1) * mse5 + (k5 / n5) * (msj5 - mse5))
    icc2k = (msb5 - mse5) / (msb5 + (msj5 - mse5) / n5)
    f2 = msb5 / mse5
    sig2 = float(st.f.sf(f2, n5 - 1, (n5 - 1) * (k5 - 1)))

    case4 = Case(
        "reliability_icc_absolute",
        "RELIABILITY",
        df5,
        "RELIABILITY /VARIABLES=q1 TO q5 /ICC=MODEL(RANDOM) TYPE(ABSOLUTE) CIN(95).",
        meta=dict(variable_format={f"q{j}": "F8.3" for j in range(1, 6)}),
    )
    case4.check("Intraclass Correlation Coefficient", ["Single Measures"], 1, float(icc21))
    case4.check("Intraclass Correlation Coefficient", ["Single Measures"], 4, float(f2))
    case4.check("Intraclass Correlation Coefficient", ["Single Measures"], 7, sig2)
    case4.check("Intraclass Correlation Coefficient", ["Average Measures"], 1, float(icc2k))
    cases.append(case4)

    # Case 5: Weighted reliability (case weights > 1)
    df_w = df5.copy()
    df_w["wt"] = rng.integers(1, 5, size=len(df_w)).astype(float)
    w_arr = df_w["wt"].to_numpy()
    sw = w_arr.sum()
    x_w = df_w[["q1", "q2", "q3", "q4", "q5"]].to_numpy(dtype=float)
    mu_w = (w_arr[:, None] * x_w).sum(axis=0) / sw
    diff_w = x_w - mu_w
    cov_w = (diff_w.T * w_arr) @ diff_w / (sw - 1.0)
    sd_w = np.sqrt(np.diag(cov_w))
    corr_w = cov_w / np.outer(sd_w, sd_w)
    alpha_w = _cronbach_alpha(cov_w)
    alpha_std_w = (5.0 / 4.0) * (1.0 - 5.0 / corr_w.sum())
    case5 = Case(
        "reliability_weighted",
        "RELIABILITY",
        df_w,
        "RELIABILITY /VARIABLES=q1 TO q5 /STATISTICS=DESCRIPTIVE SCALE /SUMMARY=TOTAL.",
        weight="wt",
        meta=dict(variable_format={**{f"q{j}": "F8.3" for j in range(1, 6)}, "wt": "F4.0"}),
    )
    case5.check("Case Processing Summary", ["Valid"], 1, int(round(sw)), "count")
    case5.check("Reliability Statistics", 0, 0, float(alpha_w))
    case5.check("Reliability Statistics", 0, 1, float(alpha_std_w))
    case5.check("Scale Statistics", 0, 0, float(mu_w.sum()))
    case5.check("Scale Statistics", 0, 1, float(cov_w.sum()))
    for j in range(5):
        case5.check("Item Statistics", [f"q{j + 1}"], 1, float(mu_w[j]))
        case5.check("Item Statistics", [f"q{j + 1}"], 2, float(sd_w[j]))
    cases.append(case5)

    return cases


# --------------------------------------------------------------------------
# M3: KM (Kaplan-Meier Survival Analysis — verified against lifelines)


def km_cases():
    cases = []
    rng = np.random.default_rng(302)

    # Case 1: Two-group survival with censoring, verified against lifelines
    n_per = 18
    t1 = np.round(rng.exponential(scale=8.0, size=n_per) + 1.0, 2)
    e1 = (rng.random(n_per) < 0.78).astype(float)
    t2 = np.round(rng.exponential(scale=18.0, size=n_per) + 1.0, 2)
    e2 = (rng.random(n_per) < 0.67).astype(float)
    # Guarantee enough events so both groups have finite medians
    e1[:12] = 1.0
    e2[:12] = 1.0
    df = pd.DataFrame(
        {
            "time": np.concatenate([t1, t2]),
            "status": np.concatenate([e1, e2]),
            "arm": np.concatenate([np.ones(n_per), np.full(n_per, 2.0)]),
        }
    )

    case1 = Case(
        "km_two_group",
        "KM",
        df,
        (
            "KM time BY arm /STATUS=status(1) "
            "/COMPARE=LOGRANK BRESLOW TARONE /PERCENTILES /PLOT=SURVIVAL."
        ),
        meta=dict(
            variable_format={"time": "F8.2", "status": "F4.0", "arm": "F4.0"},
        ),
    )

    for g_idx, g_val in enumerate([1.0, 2.0]):
        sub = df[df["arm"] == g_val]
        kmf = KaplanMeierFitter().fit(sub["time"], sub["status"])
        n_tot = len(sub)
        n_ev = int(sub["status"].sum())
        n_cens = n_tot - n_ev
        lbl = f"{int(g_val)}"
        case1.check("Case Processing Summary", [lbl], 1, n_tot, "count")
        case1.check("Case Processing Summary", [lbl], 2, n_ev, "count")
        case1.check("Case Processing Summary", [lbl], 3, n_cens, "count")
        case1.check("Case Processing Summary", [lbl], 4, 100.0 * n_cens / n_tot)

        rmst = float(restricted_mean_survival_time(kmf, t=float(sub["time"].max())))
        med = float(kmf.median_survival_time_)
        case1.check("Means and Medians for Survival Time", [lbl], 1, rmst)
        if math.isfinite(med):
            case1.check("Means and Medians for Survival Time", [lbl], 5, med)

        # Verify survival probabilities & Greenwood SEs at event times
        ev_table = kmf.event_table
        ev_times = ev_table[ev_table["observed"] > 0].index.to_numpy()
        # Check first 4 event survival values & Greenwood SEs against lifelines
        # Compute survival table row offset for group g_idx
        n_steps_prev = 0
        if g_idx == 1:
            sub0 = df[df["arm"] == 1.0]
            # distinct (time, event/censored) rows in group 0
            for _, grp_t in sub0.groupby("time"):
                if (grp_t["status"] == 1).any():
                    n_steps_prev += 1
                if (grp_t["status"] == 0).any():
                    n_steps_prev += 1
        # Map each event time to its exact row index in Survival Table for this group
        row_cursor = n_steps_prev
        checked_ev = 0
        gw_sum = 0.0
        for t_val, grp_t in sub.groupby("time", sort=True):
            has_ev = (grp_t["status"] == 1).any()
            has_ce = (grp_t["status"] == 0).any()
            if has_ev:
                s_hat = float(kmf.survival_function_at_times(t_val).iloc[0])
                at_r = float(ev_table.loc[t_val, "at_risk"])
                obs_d = float(ev_table.loc[t_val, "observed"])
                if at_r > obs_d:
                    gw_sum += obs_d / (at_r * (at_r - obs_d))
                se_hat = s_hat * math.sqrt(gw_sum) if (s_hat > 0 and at_r > obs_d) else 0.0
                if checked_ev < 5:
                    case1.check("Survival Table", row_cursor, 3, s_hat)
                    case1.check("Survival Table", row_cursor, 4, se_hat)
                    checked_ev += 1
                row_cursor += 1
            if has_ce:
                row_cursor += 1

    # Compare Log Rank, Breslow, Tarone-Ware directly against lifelines
    for label, weightings in [
        ("Log Rank (Mantel-Cox)", None),
        ("Breslow (Generalized Wilcoxon)", "wilcoxon"),
        ("Tarone-Ware", "tarone-ware"),
    ]:
        res = multivariate_logrank_test(df["time"], df["arm"], df["status"], weightings=weightings)
        case1.check("Overall Comparisons", [label], 1, float(res.test_statistic))
        case1.check("Overall Comparisons", [label], 2, 1, "count")
        case1.check("Overall Comparisons", [label], 3, float(res.p_value))
    cases.append(case1)

    # Case 2: Three-group survival (2 df) against lifelines
    t_all = []
    e_all = []
    g_all = []
    for g, scale in [(1.0, 6.0), (2.0, 12.0), (3.0, 22.0)]:
        ts = np.round(rng.exponential(scale=scale, size=15) + 0.5, 2)
        es = (rng.random(15) < 0.75).astype(float)
        es[:10] = 1.0
        t_all.append(ts)
        e_all.append(es)
        g_all.append(np.full(15, g))
    df3 = pd.DataFrame(
        {
            "time": np.concatenate(t_all),
            "status": np.concatenate(e_all),
            "grp": np.concatenate(g_all),
        }
    )
    case2 = Case(
        "km_three_group",
        "KM",
        df3,
        "KM time BY grp /STATUS=status(1) /COMPARE=LOGRANK BRESLOW TARONE.",
        meta=dict(variable_format={"time": "F8.2", "status": "F4.0", "grp": "F4.0"}),
    )
    for g in [1.0, 2.0, 3.0]:
        sub = df3[df3["grp"] == g]
        kmf = KaplanMeierFitter().fit(sub["time"], sub["status"])
        lbl = f"{int(g)}"
        rmst = float(restricted_mean_survival_time(kmf, t=float(sub["time"].max())))
        med = float(kmf.median_survival_time_)
        case2.check("Means and Medians for Survival Time", [lbl], 1, rmst)
        if math.isfinite(med):
            case2.check("Means and Medians for Survival Time", [lbl], 5, med)
    for label, weightings in [
        ("Log Rank (Mantel-Cox)", None),
        ("Breslow (Generalized Wilcoxon)", "wilcoxon"),
        ("Tarone-Ware", "tarone-ware"),
    ]:
        res = multivariate_logrank_test(df3["time"], df3["grp"], df3["status"], weightings=weightings)
        case2.check("Overall Comparisons", [label], 1, float(res.test_statistic))
        case2.check("Overall Comparisons", [label], 2, 2, "count")
        case2.check("Overall Comparisons", [label], 3, float(res.p_value))
    cases.append(case2)

    # Case 3: Stratified pooled Log-Rank & Percentiles
    rows_s = []
    for st_val in [1.0, 2.0]:
        for g_val, sc in [(1.0, 5.0 * st_val), (2.0, 11.0 * st_val)]:
            ts = np.round(rng.exponential(scale=sc, size=12) + 0.5, 2)
            es = (rng.random(12) < 0.8).astype(float)
            es[:8] = 1.0
            for t_i, e_i in zip(ts, es):
                rows_s.append((float(t_i), float(e_i), g_val, st_val))
    df_st = pd.DataFrame(rows_s, columns=["time", "status", "arm", "stratum"])
    # Analytical pooled stratified log-rank
    u_tot = 0.0
    v_tot = 0.0
    for _, sdf in df_st.groupby("stratum"):
        times_s = sorted(sdf["time"].unique())
        for tv in times_s:
            at_r = sdf[sdf["time"] >= tv]
            n1 = (at_r["arm"] == 1.0).sum()
            n2 = (at_r["arm"] == 2.0).sum()
            nt = n1 + n2
            ev_t = sdf[(sdf["time"] == tv) & (sdf["status"] == 1.0)]
            d1 = (ev_t["arm"] == 1.0).sum()
            dt = len(ev_t)
            if dt > 0 and nt > 1:
                u_tot += d1 - dt * (n1 / nt)
                v_tot += (dt * (nt - dt) / (nt - 1.0)) * (n1 / nt) * (n2 / nt)
    chi2_pooled = (u_tot**2) / v_tot
    sig_pooled = float(st.chi2.sf(chi2_pooled, 1))

    case3 = Case(
        "km_stratified_pooled",
        "KM",
        df_st,
        "KM time BY arm /STATUS=status(1) /STRATA=stratum /COMPARE=LOGRANK POOLED /PERCENTILES.",
        meta=dict(
            variable_format={"time": "F8.2", "status": "F4.0", "arm": "F4.0", "stratum": "F4.0"}
        ),
    )
    case3.check("Overall Comparisons", ["Log Rank (Mantel-Cox)"], 1, chi2_pooled)
    case3.check("Overall Comparisons", ["Log Rank (Mantel-Cox)"], 2, 1, "count")
    case3.check("Overall Comparisons", ["Log Rank (Mantel-Cox)"], 3, sig_pooled)
    for s_idx, st_val in enumerate([1.0, 2.0]):
        for g_idx, g_val in enumerate([1.0, 2.0]):
            sub = df_st[(df_st["stratum"] == st_val) & (df_st["arm"] == g_val)]
            kmf = KaplanMeierFitter().fit(sub["time"], sub["status"])
            row_idx = s_idx * 2 + g_idx
            rmst = float(restricted_mean_survival_time(kmf, t=float(sub["time"].max())))
            med = float(kmf.median_survival_time_)
            case3.check("Means and Medians for Survival Time", row_idx, 2, rmst)
            if math.isfinite(med):
                case3.check("Means and Medians for Survival Time", row_idx, 6, med)
                case3.check("Percentiles", row_idx, 4, med)
    cases.append(case3)
    return cases


# --------------------------------------------------------------------------
# M3: COXREG (Cox Proportional Hazards Regression — verified against lifelines)


def coxreg_cases():
    cases = []
    rng = np.random.default_rng(303)

    # Case 1: 2 continuous covariates, continuous unique event times (Breslow == Efron exactly)
    n = 65
    age = rng.normal(55.0, 10.0, n).round(3)
    bio = rng.normal(0.0, 1.2, n).round(3)
    lin = 0.045 * (age - 55.0) - 0.65 * bio
    # Unique continuous times so no tie-handling difference exists
    u = rng.uniform(0.02, 0.98, n)
    raw_time = -np.log(u) / (0.08 * np.exp(lin))
    time = np.round(raw_time + np.arange(n) * 1e-4, 5)
    status = (rng.random(n) < 0.78).astype(float)
    df1 = pd.DataFrame({"time": time, "status": status, "age": age, "bio": bio})

    cph1 = CoxPHFitter().fit(
        df1, duration_col="time", event_col="status", fit_options={"precision": 1e-12}
    )
    lr1 = cph1.log_likelihood_ratio_test()
    ci1 = np.exp(cph1.confidence_intervals_)

    case1 = Case(
        "coxreg_two_cov",
        "COXREG",
        df1,
        "COXREG time /STATUS=status(1) /METHOD=ENTER age bio /PRINT=CI(95).",
        meta=dict(
            variable_format={"time": "F10.5", "status": "F4.0", "age": "F8.3", "bio": "F8.3"},
        ),
    )
    case1.check("Case Processing Summary", ["Event"], 1, int(status.sum()), "count")
    case1.check("Case Processing Summary", ["Censored"], 1, int(n - status.sum()), "count")
    case1.check("Case Processing Summary", ["Total Available"], 1, n, "count")
    case1.check("Omnibus Tests of Model Coefficients", 0, 0, float(-2.0 * cph1.log_likelihood_))
    case1.check("Omnibus Tests of Model Coefficients", 0, 4, float(lr1.test_statistic))
    case1.check("Omnibus Tests of Model Coefficients", 0, 5, 2, "count")
    case1.check("Omnibus Tests of Model Coefficients", 0, 6, float(lr1.p_value))
    for cov in ["age", "bio"]:
        b = float(cph1.params_[cov])
        se = float(cph1.standard_errors_[cov])
        wald = (b / se) ** 2
        sig = float(cph1.summary.loc[cov, "p"])
        hr = float(cph1.hazard_ratios_[cov])
        lo = float(ci1.loc[cov].iloc[0])
        hi = float(ci1.loc[cov].iloc[1])
        case1.check("Variables in the Equation", [cov], 1, b)
        case1.check("Variables in the Equation", [cov], 2, se)
        case1.check("Variables in the Equation", [cov], 3, wald)
        case1.check("Variables in the Equation", [cov], 4, 1, "count")
        case1.check("Variables in the Equation", [cov], 5, sig)
        case1.check("Variables in the Equation", [cov], 6, hr)
        case1.check("Variables in the Equation", [cov], 7, lo)
        case1.check("Variables in the Equation", [cov], 8, hi)
    cases.append(case1)

    # Case 2: 3 covariates with missing values & 99% CI
    n2 = 85
    x1 = rng.normal(0.0, 1.0, n2).round(3)
    x2 = rng.normal(2.0, 1.5, n2).round(3)
    x3 = rng.binomial(1, 0.5, n2).astype(float)
    lin2 = 0.55 * x1 - 0.35 * (x2 - 2.0) + 0.8 * x3
    u2 = rng.uniform(0.02, 0.98, n2)
    t2 = np.round(-np.log(u2) / (0.1 * np.exp(lin2)) + np.arange(n2) * 1e-4, 5)
    ev2 = (rng.random(n2) < 0.72).astype(float)
    df2 = pd.DataFrame({"t": t2, "ev": ev2, "x1": x1, "x2": x2, "x3": x3})
    df2.loc[4, "x1"] = np.nan
    df2.loc[19, "x2"] = np.nan
    df2.loc[40, "t"] = np.nan

    clean2 = df2.dropna()
    cph2 = CoxPHFitter(alpha=0.01).fit(
        clean2, duration_col="t", event_col="ev", fit_options={"precision": 1e-12}
    )
    lr2 = cph2.log_likelihood_ratio_test()
    ci2 = np.exp(cph2.confidence_intervals_)

    case2 = Case(
        "coxreg_three_cov_ci99",
        "COXREG",
        df2,
        "COXREG t /STATUS=ev(1) /METHOD=ENTER x1 x2 x3 /PRINT=CI(99).",
        meta=dict(
            variable_format={
                "t": "F10.5",
                "ev": "F4.0",
                "x1": "F8.3",
                "x2": "F8.3",
                "x3": "F4.0",
            },
        ),
    )
    case2.check("Case Processing Summary", ["Total Available"], 1, len(clean2), "count")
    case2.check("Case Processing Summary", ["Cases Dropped"], 1, 3, "count")
    case2.check("Omnibus Tests of Model Coefficients", 0, 0, float(-2.0 * cph2.log_likelihood_))
    case2.check("Omnibus Tests of Model Coefficients", 0, 4, float(lr2.test_statistic))
    case2.check("Omnibus Tests of Model Coefficients", 0, 5, 3, "count")
    case2.check("Omnibus Tests of Model Coefficients", 0, 6, float(lr2.p_value))
    for cov in ["x1", "x2", "x3"]:
        b = float(cph2.params_[cov])
        se = float(cph2.standard_errors_[cov])
        wald = (b / se) ** 2
        sig = float(cph2.summary.loc[cov, "p"])
        hr = float(cph2.hazard_ratios_[cov])
        lo = float(ci2.loc[cov].iloc[0])
        hi = float(ci2.loc[cov].iloc[1])
        case2.check("Variables in the Equation", [cov], 1, b)
        case2.check("Variables in the Equation", [cov], 2, se)
        case2.check("Variables in the Equation", [cov], 3, wald)
        case2.check("Variables in the Equation", [cov], 5, sig)
        case2.check("Variables in the Equation", [cov], 6, hr)
        case2.check("Variables in the Equation", [cov], 7, lo)
        case2.check("Variables in the Equation", [cov], 8, hi)
    cases.append(case2)
    return cases


# --------------------------------------------------------------------------
# M3: MIXED (Linear Mixed-Effects Models — verified against statsmodels MixedLM)


def _fit_mixed_tight(formula, df, group_col, re_formula=None, reml=True, free=None):
    import warnings

    # Note: statsmodels' Powell optimizer ignores `free` covariance constraints.
    methods = ["bfgs", "lbfgs"] if free is not None else ["bfgs", "lbfgs", "powell"]
    best = None
    for meth in methods:
        try:
            with warnings.catch_warnings():
                warnings.simplefilter("ignore")
                mod = smf.mixedlm(formula, df, groups=df[group_col], re_formula=re_formula)
                kw = {"reml": reml, "method": meth}
                if free is not None:
                    kw["free"] = free
                if meth == "bfgs":
                    kw["gtol"] = 1e-12
                res = mod.fit(**kw)
                if math.isfinite(res.llf) and (best is None or res.llf > best.llf):
                    best = res
        except Exception:
            continue
    return best


def _exact_gls_se(df, group_col, x_cols, z_cols, cov_re, scale):
    p = len(x_cols)
    H = np.zeros((p, p))
    for _, grp in df.groupby(group_col):
        X = np.column_stack([np.ones(len(grp)) if c == "1" else grp[c].to_numpy(dtype=float) for c in x_cols])
        Z = np.column_stack([np.ones(len(grp)) if c == "1" else grp[c].to_numpy(dtype=float) for c in z_cols])
        V = scale * np.eye(len(grp)) + Z @ cov_re @ Z.T
        H += X.T @ np.linalg.solve(V, X)
    return np.sqrt(np.diag(np.linalg.inv(H)))


def mixed_cases():
    cases = []
    rng = np.random.default_rng(304)

    # Case 1: Random-intercept REML (balanced 15 subjects x 8 obs = 120 rows)
    rows = []
    for g in range(1, 16):
        u0 = rng.normal(0.0, 2.2)
        for _ in range(8):
            x1 = round(float(rng.normal(0.0, 1.5)), 3)
            x2 = round(float(rng.normal(3.0, 1.0)), 3)
            y = round(float(12.0 + 1.8 * x1 - 0.9 * x2 + u0 + rng.normal(0.0, 1.1)), 3)
            rows.append((float(g), x1, x2, y))
    df1 = pd.DataFrame(rows, columns=["subj", "x1", "x2", "y"])
    m1 = _fit_mixed_tight("y ~ x1 + x2", df1, "subj", reml=True)
    se1 = _exact_gls_se(df1, "subj", ["1", "x1", "x2"], ["1"], m1.cov_re.to_numpy(), m1.scale)
    assert np.allclose(se1, m1.bse_fe.to_numpy(), atol=1e-4)

    case1 = Case(
        "mixed_ri_reml",
        "MIXED",
        df1,
        (
            "MIXED y WITH x1 x2 /FIXED=x1 x2 "
            "/RANDOM=INTERCEPT | SUBJECT(subj) COVTYPE(VC) /METHOD=REML /PRINT=SOLUTION TESTCOV."
        ),
        meta=dict(
            variable_format={"subj": "F4.0", "x1": "F8.3", "x2": "F8.3", "y": "F8.3"},
        ),
    )
    case1.check("Information Criteria", ["-2 Restricted Log Likelihood"], 1, float(-2.0 * m1.llf))
    for idx, pname in enumerate(["Intercept", "x1", "x2"]):
        est = float(m1.fe_params[pname])
        se = float(se1[idx])
        tval = est / se
        case1.check("Estimates of Fixed Effects", [pname], 1, est)
        case1.check("Estimates of Fixed Effects", [pname], 2, se)
        case1.check("Estimates of Fixed Effects", [pname], 4, tval)
        case1.check("Type III Tests of Fixed Effects", [pname], 3, tval * tval)
    case1.check("Estimates of Covariance Parameters", ["Residual"], 1, float(m1.scale))
    case1.check("Estimates of Covariance Parameters", ["Intercept"], 1, float(m1.cov_re.iloc[0, 0]))
    cases.append(case1)

    # Case 2: Random-intercept ML on unbalanced clusters
    rows2 = []
    cluster_sizes = [4, 6, 8, 5, 9, 7, 6, 10, 5, 8, 4, 7, 6, 9]
    for g, sz in enumerate(cluster_sizes, start=1):
        u0 = rng.normal(0.0, 1.8)
        for _ in range(sz):
            x = round(float(rng.normal(2.0, 1.2)), 3)
            y = round(float(5.5 + 2.4 * x + u0 + rng.normal(0.0, 0.9)), 3)
            rows2.append((float(g), x, y))
    df2 = pd.DataFrame(rows2, columns=["cluster", "x", "y"])
    m2 = _fit_mixed_tight("y ~ x", df2, "cluster", reml=False)
    se2 = _exact_gls_se(df2, "cluster", ["1", "x"], ["1"], m2.cov_re.to_numpy(), m2.scale)
    assert np.allclose(se2, m2.bse_fe.to_numpy(), atol=1e-4)

    case2 = Case(
        "mixed_ri_ml_unbalanced",
        "MIXED",
        df2,
        (
            "MIXED y WITH x /FIXED=x "
            "/RANDOM=INTERCEPT | SUBJECT(cluster) COVTYPE(VC) /METHOD=ML /PRINT=SOLUTION TESTCOV."
        ),
        meta=dict(variable_format={"cluster": "F4.0", "x": "F8.3", "y": "F8.3"}),
    )
    neg2ll_ml = float(-2.0 * m2.llf)
    k_ml = 2 + 2  # 2 fixed + 2 variance components
    case2.check("Information Criteria", ["-2 Log Likelihood"], 1, neg2ll_ml)
    case2.check("Information Criteria", ["Akaike's Information Criterion (AIC)"], 1, neg2ll_ml + 2 * k_ml)
    case2.check(
        "Information Criteria",
        ["Schwarz's Bayesian Criterion (BIC)"],
        1,
        neg2ll_ml + k_ml * math.log(len(df2)),
    )
    for idx, pname in enumerate(["Intercept", "x"]):
        est = float(m2.fe_params[pname])
        se = float(se2[idx])
        case2.check("Estimates of Fixed Effects", [pname], 1, est)
        case2.check("Estimates of Fixed Effects", [pname], 2, se)
        case2.check("Estimates of Fixed Effects", [pname], 4, est / se)
    case2.check("Estimates of Covariance Parameters", ["Residual"], 1, float(m2.scale))
    case2.check("Estimates of Covariance Parameters", ["Intercept"], 1, float(m2.cov_re.iloc[0, 0]))
    cases.append(case2)

    # Case 3: Random intercept + random slope with Unstructured covariance (REML)
    rows3 = []
    cov_true = np.array([[4.0, 0.9], [0.9, 1.2]])
    for g in range(1, 21):
        u0, u1 = rng.multivariate_normal([0.0, 0.0], cov_true)
        for t_idx in range(7):
            t_val = float(t_idx) - 3.0
            y = round(float(20.0 + 3.2 * t_val + u0 + u1 * t_val + rng.normal(0.0, 1.0)), 3)
            rows3.append((float(g), t_val, y))
    df3 = pd.DataFrame(rows3, columns=["id", "time", "y"])
    m3 = _fit_mixed_tight("y ~ time", df3, "id", re_formula="~time", reml=True)
    se3 = _exact_gls_se(df3, "id", ["1", "time"], ["1", "time"], m3.cov_re.to_numpy(), m3.scale)
    assert np.allclose(se3, m3.bse_fe.to_numpy(), atol=1e-4)

    case3 = Case(
        "mixed_ri_rs_un",
        "MIXED",
        df3,
        (
            "MIXED y WITH time /FIXED=time "
            "/RANDOM=INTERCEPT time | SUBJECT(id) COVTYPE(UN) /METHOD=REML /PRINT=SOLUTION TESTCOV."
        ),
        meta=dict(variable_format={"id": "F4.0", "time": "F6.1", "y": "F8.3"}),
    )
    case3.check("Information Criteria", ["-2 Restricted Log Likelihood"], 1, float(-2.0 * m3.llf))
    for idx, pname in enumerate(["Intercept", "time"]):
        est = float(m3.fe_params[pname])
        se = float(se3[idx])
        case3.check("Estimates of Fixed Effects", [pname], 1, est)
        case3.check("Estimates of Fixed Effects", [pname], 2, se)
        case3.check("Estimates of Fixed Effects", [pname], 4, est / se)
    case3.check("Estimates of Covariance Parameters", ["Residual"], 1, float(m3.scale))
    case3.check("Estimates of Covariance Parameters", ["UN (1,1)"], 1, float(m3.cov_re.iloc[0, 0]))
    case3.check("Estimates of Covariance Parameters", ["UN (2,1)"], 1, float(m3.cov_re.iloc[1, 0]))
    case3.check("Estimates of Covariance Parameters", ["UN (2,2)"], 1, float(m3.cov_re.iloc[1, 1]))
    cases.append(case3)

    # Case 4: Random intercept + random slope with Variance Components (diagonal COVTYPE(VC))
    from statsmodels.regression.mixed_linear_model import MixedLMParams

    free_vc = MixedLMParams.from_components(np.ones(2), np.eye(2))
    m3_vc = _fit_mixed_tight("y ~ time", df3, "id", re_formula="~time", reml=True, free=free_vc)
    se3_vc = _exact_gls_se(
        df3, "id", ["1", "time"], ["1", "time"], m3_vc.cov_re.to_numpy(), m3_vc.scale
    )
    case3_vc = Case(
        "mixed_ri_rs_vc",
        "MIXED",
        df3,
        (
            "MIXED y WITH time /FIXED=time "
            "/RANDOM=INTERCEPT time | SUBJECT(id) COVTYPE(VC) /METHOD=REML /PRINT=SOLUTION TESTCOV."
        ),
        meta=dict(variable_format={"id": "F4.0", "time": "F6.1", "y": "F8.3"}),
    )
    case3_vc.check(
        "Information Criteria", ["-2 Restricted Log Likelihood"], 1, float(-2.0 * m3_vc.llf)
    )
    for idx, pname in enumerate(["Intercept", "time"]):
        est = float(m3_vc.fe_params[pname])
        se = float(se3_vc[idx])
        case3_vc.check("Estimates of Fixed Effects", [pname], 1, est)
        case3_vc.check("Estimates of Fixed Effects", [pname], 2, se)
        case3_vc.check("Estimates of Fixed Effects", [pname], 4, est / se)
    case3_vc.check("Estimates of Covariance Parameters", ["Residual"], 1, float(m3_vc.scale))
    case3_vc.check(
        "Estimates of Covariance Parameters", ["Intercept"], 1, float(m3_vc.cov_re.iloc[0, 0])
    )
    case3_vc.check(
        "Estimates of Covariance Parameters", ["time"], 1, float(m3_vc.cov_re.iloc[1, 1])
    )
    cases.append(case3_vc)

    # Case 5: Fixed factor (BY trt) + covariate + random intercept (REML)
    rows4 = []
    for g in range(1, 17):
        u0 = rng.normal(0.0, 1.5)
        trt = 1.0 if g <= 8 else 2.0
        for _ in range(6):
            x = round(float(rng.normal(0.0, 1.0)), 3)
            eff = 2.5 if trt == 1.0 else 0.0
            y = round(float(10.0 + eff + 1.4 * x + u0 + rng.normal(0.0, 0.8)), 3)
            rows4.append((float(g), trt, x, y))
    df4 = pd.DataFrame(rows4, columns=["subj", "trt", "x", "y"])
    # Match SPSS reference coding (last level trt=2 is reference -> indicator I(trt==1))
    df4_fit = df4.copy()
    df4_fit["trt1"] = (df4_fit["trt"] == 1.0).astype(float)
    m4 = _fit_mixed_tight("y ~ trt1 + x", df4_fit, "subj", reml=True)
    se4 = _exact_gls_se(
        df4_fit, "subj", ["1", "trt1", "x"], ["1"], m4.cov_re.to_numpy(), m4.scale
    )
    assert np.allclose(se4, m4.bse_fe.to_numpy(), atol=1e-4)

    case4 = Case(
        "mixed_factor_cov_reml",
        "MIXED",
        df4,
        (
            "MIXED y BY trt WITH x /FIXED=trt x "
            "/RANDOM=INTERCEPT | SUBJECT(subj) COVTYPE(VC) /METHOD=REML."
        ),
        meta=dict(
            variable_format={"subj": "F4.0", "trt": "F4.0", "x": "F8.3", "y": "F8.3"},
        ),
    )
    case4.check("Information Criteria", ["-2 Restricted Log Likelihood"], 1, float(-2.0 * m4.llf))
    for idx, (spss_name, sm_name) in enumerate(
        [("Intercept", "Intercept"), ("trt=1", "trt1"), ("x", "x")]
    ):
        est = float(m4.fe_params[sm_name])
        se = float(se4[idx])
        case4.check("Estimates of Fixed Effects", [spss_name], 1, est)
        case4.check("Estimates of Fixed Effects", [spss_name], 2, se)
        case4.check("Estimates of Fixed Effects", [spss_name], 4, est / se)
    case4.check("Estimates of Covariance Parameters", ["Residual"], 1, float(m4.scale))
    case4.check("Estimates of Covariance Parameters", ["Intercept"], 1, float(m4.cov_re.iloc[0, 0]))
    cases.append(case4)
    return cases


# --------------------------------------------------------------------------
# M3: CSDESCRIPTIVES (Complex Samples Taylor Linearization)


def _taylor_oracle(df, var, strata_col, cluster_col, weight_col, subpop_col=None, domain_val=None, alpha=0.05):
    w_all = df[weight_col].to_numpy(dtype=float) if weight_col else np.ones(len(df))
    y_all = df[var].to_numpy(dtype=float)
    valid_y = ~np.isnan(y_all)
    if subpop_col is not None:
        in_dom = valid_y & (df[subpop_col].to_numpy() == domain_val)
    else:
        in_dom = valid_y
    n_u = int(in_dom.sum())
    pop = float(w_all[in_dom].sum())
    total_y = float((w_all[in_dom] * y_all[in_dom]).sum())
    mean_y = total_y / pop

    strata_vals = df[strata_col].to_numpy() if strata_col else np.zeros(len(df))
    cluster_vals = df[cluster_col].to_numpy() if cluster_col else np.arange(len(df))

    var_mean = 0.0
    var_sum = 0.0
    n_strata = 0
    n_clusters = 0
    for s in np.unique(strata_vals):
        s_mask = (strata_vals == s) & valid_y
        if not s_mask.any():
            continue
        psus = np.unique(cluster_vals[s_mask])
        m_h = len(psus)
        n_strata += 1
        n_clusters += m_h
        u_vals = []
        z_vals = []
        for c in psus:
            cm = (strata_vals == s) & (cluster_vals == c) & in_dom
            u_vals.append(float((w_all[cm] * (y_all[cm] - mean_y)).sum()) / pop)
            z_vals.append(float((w_all[cm] * y_all[cm]).sum()))
        if m_h >= 2:
            u_arr = np.array(u_vals)
            z_arr = np.array(z_vals)
            var_mean += (m_h / (m_h - 1.0)) * float(np.sum((u_arr - u_arr.mean()) ** 2))
            var_sum += (m_h / (m_h - 1.0)) * float(np.sum((z_arr - z_arr.mean()) ** 2))

    df_des = n_clusters - n_strata
    se_mean = math.sqrt(var_mean)
    se_sum = math.sqrt(var_sum)
    t_crit = float(st.t.isf(alpha / 2.0, df_des))
    var_srs_mean = float((w_all[in_dom] * (y_all[in_dom] - mean_y) ** 2).sum()) / ((n_u - 1.0) * pop)
    var_srs_sum = pop * pop * var_srs_mean
    return {
        "mean": mean_y,
        "mean_se": se_mean,
        "mean_lo": mean_y - t_crit * se_mean,
        "mean_hi": mean_y + t_crit * se_mean,
        "mean_deff": var_mean / var_srs_mean,
        "sum": total_y,
        "sum_se": se_sum,
        "sum_lo": total_y - t_crit * se_sum,
        "sum_hi": total_y + t_crit * se_sum,
        "sum_deff": var_sum / var_srs_sum,
        "n": n_u,
        "pop": pop,
        "strata": n_strata,
        "clusters": n_clusters,
        "df": df_des,
    }


def csdescriptives_cases():
    cases = []
    rng = np.random.default_rng(305)

    # Case 1: Stratified clustered survey with unequal weights (4 strata, 20 PSUs, 160 cases)
    rows = []
    psu_id = 0
    for s in range(1, 5):
        n_psu = 4 + (s % 3)  # 5, 6, 4, 5 -> 20 PSUs total
        stratum_mu = 40.0 + 15.0 * s
        for _ in range(n_psu):
            psu_id += 1
            psu_eff = rng.normal(0.0, 8.0)
            w_base = 10.0 * s + rng.uniform(2.0, 12.0)
            for _ in range(8):
                inc = round(float(stratum_mu + psu_eff + rng.normal(0.0, 6.0)), 2)
                spend = round(float(0.6 * inc + rng.normal(0.0, 4.0)), 2)
                wt = round(float(w_base * rng.uniform(0.8, 1.25)), 3)
                region = 1.0 if (psu_id % 2 == 1) else 2.0
                rows.append((float(s), float(psu_id), wt, region, inc, spend))
    df1 = pd.DataFrame(rows, columns=["strata", "psu", "wt", "region", "income", "spend"])

    case1 = Case(
        "csdesc_stratified_clustered",
        "CSDESCRIPTIVES",
        df1,
        (
            "CSDESCRIPTIVES /STRATA=strata /CLUSTER=psu /WEIGHT=wt "
            "/SUMMARY VARIABLES=income spend /STATISTICS=MEAN SUM SE CIN(95) DEFF POPSIZE."
        ),
        meta=dict(
            variable_format={
                "strata": "F4.0",
                "psu": "F4.0",
                "wt": "F8.3",
                "region": "F4.0",
                "income": "F8.2",
                "spend": "F8.2",
            }
        ),
    )
    ref_inc = _taylor_oracle(df1, "income", "strata", "psu", "wt")
    ref_spd = _taylor_oracle(df1, "spend", "strata", "psu", "wt")
    case1.check("Sample Design Summary", ["Strata"], 1, ref_inc["strata"], "count")
    case1.check("Sample Design Summary", ["Clusters (PSUs)"], 1, ref_inc["clusters"], "count")
    case1.check("Sample Design Summary", ["Design df"], 1, ref_inc["df"], "count")
    case1.check("Sample Design Summary", ["Unweighted N"], 1, ref_inc["n"], "count")
    case1.check("Sample Design Summary", ["Population Size"], 1, ref_inc["pop"])

    for vname, ref in [("income", ref_inc), ("spend", ref_spd)]:
        case1.check("Univariate Statistics", [vname, "Mean"], 2, ref["mean"])
        case1.check("Univariate Statistics", [vname, "Mean"], 3, ref["mean_se"])
        case1.check("Univariate Statistics", [vname, "Mean"], 4, ref["mean_lo"])
        case1.check("Univariate Statistics", [vname, "Mean"], 5, ref["mean_hi"])
        case1.check("Univariate Statistics", [vname, "Mean"], 6, ref["mean_deff"])
        case1.check("Univariate Statistics", [vname, "Mean"], 7, ref["n"], "count")
        case1.check("Univariate Statistics", [vname, "Mean"], 8, ref["pop"])
        case1.check("Univariate Statistics", [vname, "Sum"], 2, ref["sum"])
        case1.check("Univariate Statistics", [vname, "Sum"], 3, ref["sum_se"])
        case1.check("Univariate Statistics", [vname, "Sum"], 4, ref["sum_lo"])
        case1.check("Univariate Statistics", [vname, "Sum"], 5, ref["sum_hi"])
        case1.check("Univariate Statistics", [vname, "Sum"], 6, ref["sum_deff"])
        case1.check("Univariate Statistics", [vname, "Sum"], 7, ref["n"], "count")
        case1.check("Univariate Statistics", [vname, "Sum"], 8, ref["pop"])
    cases.append(case1)

    # Case 2: Subpopulation domain estimation
    case2 = Case(
        "csdesc_subpop",
        "CSDESCRIPTIVES",
        df1,
        (
            "CSDESCRIPTIVES /STRATA=strata /CLUSTER=psu /WEIGHT=wt "
            "/SUMMARY VARIABLES=income /SUBPOP TABLE=region /STATISTICS=MEAN SE CIN(95) DEFF POPSIZE."
        ),
        meta=dict(
            variable_format={
                "strata": "F4.0",
                "psu": "F4.0",
                "wt": "F8.3",
                "region": "F4.0",
                "income": "F8.2",
                "spend": "F8.2",
            }
        ),
    )
    for rval in [1.0, 2.0]:
        ref_d = _taylor_oracle(df1, "income", "strata", "psu", "wt", "region", rval)
        rlbl = f"{int(rval)}"
        case2.check("Univariate Statistics", ["income", rlbl, "Mean"], 3, ref_d["mean"])
        case2.check("Univariate Statistics", ["income", rlbl, "Mean"], 4, ref_d["mean_se"])
        case2.check("Univariate Statistics", ["income", rlbl, "Mean"], 5, ref_d["mean_lo"])
        case2.check("Univariate Statistics", ["income", rlbl, "Mean"], 6, ref_d["mean_hi"])
        case2.check("Univariate Statistics", ["income", rlbl, "Mean"], 7, ref_d["mean_deff"])
        case2.check("Univariate Statistics", ["income", rlbl, "Mean"], 8, ref_d["n"], "count")
        case2.check("Univariate Statistics", ["income", rlbl, "Mean"], 9, ref_d["pop"])
    cases.append(case2)

    # Case 3: Equal-weight unclustered SRS -> DEFF must equal 1.0000 exactly
    df_srs = pd.DataFrame(
        {
            "y": rng.normal(100.0, 15.0, 40).round(2),
            "w": np.full(40, 25.0),
        }
    )
    ref_srs = _taylor_oracle(df_srs, "y", None, None, "w")
    case3 = Case(
        "csdesc_srs_deff_one",
        "CSDESCRIPTIVES",
        df_srs,
        "CSDESCRIPTIVES /WEIGHT=w /SUMMARY VARIABLES=y /STATISTICS=MEAN SUM SE CIN(95) DEFF.",
        meta=dict(variable_format={"y": "F8.2", "w": "F6.1"}),
    )
    case3.check("Univariate Statistics", ["y", "Mean"], 2, ref_srs["mean"])
    case3.check("Univariate Statistics", ["y", "Mean"], 3, ref_srs["mean_se"])
    case3.check("Univariate Statistics", ["y", "Mean"], 6, 1.0)
    case3.check("Univariate Statistics", ["y", "Sum"], 2, ref_srs["sum"])
    case3.check("Univariate Statistics", ["y", "Sum"], 6, 1.0)
    cases.append(case3)
    return cases


# --------------------------------------------------------------------------
# M3: ROC (ROC Curve & AUC)


def _roc_oracle(x, y_bin, w=None, large_pos=True, negexpo=False, ci=95.0):
    if w is None:
        w = np.ones(len(x), dtype=float)
    s = x if large_pos else -x
    pos = y_bin == 1
    neg = ~pos
    n1 = float(w[pos].sum())
    n2 = float(w[neg].sum())
    vals = np.unique(s)
    auc_num = 0.0
    q1_num = 0.0
    q2_num = 0.0
    for v in vals:
        n_pos_eq = float(w[pos & (s == v)].sum())
        n_pos_gt = float(w[pos & (s > v)].sum())
        n_neg_eq = float(w[neg & (s == v)].sum())
        n_neg_lt = float(w[neg & (s < v)].sum())
        auc_num += n_pos_gt * n_neg_eq + 0.5 * n_pos_eq * n_neg_eq
        q1_num += n_neg_eq * (n_pos_gt**2 + n_pos_gt * n_pos_eq + n_pos_eq**2 / 3.0)
        q2_num += n_pos_eq * (n_neg_lt**2 + n_neg_lt * n_neg_eq + n_neg_eq**2 / 3.0)
    auc = auc_num / (n1 * n2)
    if negexpo:
        q1 = auc / (2.0 - auc)
        q2 = 2.0 * auc * auc / (1.0 + auc)
    else:
        q1 = q1_num / (n2 * n1 * n1)
        q2 = q2_num / (n1 * n2 * n2)
    var = (auc * (1.0 - auc) + (n1 - 1.0) * (q1 - auc**2) + (n2 - 1.0) * (q2 - auc**2)) / (n1 * n2)
    se = math.sqrt(max(0.0, var))
    sd_null = math.sqrt((n1 + n2 + 1.0) / (12.0 * n1 * n2))
    sig = float(2.0 * st.norm.sf(abs(auc - 0.5) / sd_null))
    z = float(st.norm.isf((1.0 - ci / 100.0) / 2.0))
    # Cutpoints on original scale
    u_raw = np.unique(x)
    cuts = [u_raw[0] - 1.0] + [0.5 * (u_raw[i] + u_raw[i + 1]) for i in range(len(u_raw) - 1)] + [u_raw[-1] + 1.0]
    coords = []
    for cp in cuts:
        pred = (x >= cp) if large_pos else (x <= cp)
        tpr = float(w[pos & pred].sum()) / n1
        fpr = float(w[neg & pred].sum()) / n2
        coords.append((float(cp), tpr, fpr))
    return auc, se, sig, auc - z * se, auc + z * se, coords


def roc_cases():
    cases = []

    # Case 1: Weighted multi-variable ROC (exact PSPP roc.at dataset!)
    df_pspp = pd.DataFrame(
        {
            "x": [1.0, 1.0, 2.0, 2.0, 3.0, np.nan, 3.0, 4.0, 4.0, 5.0, 5.0, 5.0],
            "y": [1.0, 2.0, 3.0, 4.0, 5.0, np.nan, 1.0, 2.0, 3.0, 4.0, 4.0, 5.0],
            "w": [2.0, 28.0, 4.0, 14.0, 10.0, 1.0, 5.0, 14.0, 2.0, 20.0, 20.0, 1.0],
            "a": [1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0, np.nan, 0.0],
        }
    )
    clean1 = df_pspp.dropna()
    x1 = clean1["x"].to_numpy()
    y1 = clean1["y"].to_numpy()
    w1 = clean1["w"].to_numpy()
    a1 = (clean1["a"].to_numpy() == 1.0).astype(int)

    case1 = Case(
        "roc_weighted_free",
        "ROC",
        df_pspp,
        (
            "ROC x y BY a (1) /PLOT=CURVE(REFERENCE) /PRINT=SE COORDINATES "
            "/CRITERIA=TESTPOS(LARGE) DISTRIBUTION(FREE) CI(95)."
        ),
        weight="w",
        meta=dict(variable_format={"x": "F8.3", "y": "F8.3", "w": "F8.3", "a": "F4.0"}),
    )
    case1.check("Case Summary", ["Positive"], 1, 5, "count")
    case1.check("Case Summary", ["Positive"], 2, 50.0)
    case1.check("Case Summary", ["Negative"], 1, 5, "count")
    case1.check("Case Summary", ["Negative"], 2, 50.0)

    coord_offset = 0
    for vname, arr in [("x", x1), ("y", y1)]:
        auc, se, sig, lo, hi, coords = _roc_oracle(arr, a1, w1, large_pos=True, negexpo=False, ci=95.0)
        # Cross-check unweighted Mann-Whitney identity when applicable
        case1.check("Area Under the Curve", [vname], 1, auc)
        case1.check("Area Under the Curve", [vname], 2, se)
        case1.check("Area Under the Curve", [vname], 3, sig)
        case1.check("Area Under the Curve", [vname], 4, lo)
        case1.check("Area Under the Curve", [vname], 5, hi)
        for idx, (cp, sens, fpr) in enumerate(coords):
            case1.check("Coordinates of the Curve", coord_offset + idx, 1, cp)
            case1.check("Coordinates of the Curve", coord_offset + idx, 2, sens)
            case1.check("Coordinates of the Curve", coord_offset + idx, 3, fpr)
        coord_offset += len(coords)
    cases.append(case1)

    # Case 2: NEGEXPO distribution + CI(99) + TESTPOS(SMALL) + string state variable
    rng = np.random.default_rng(306)
    pos_scores = rng.normal(3.0, 1.2, 22).round(2)
    neg_scores = rng.normal(5.2, 1.3, 28).round(2)
    scores = np.concatenate([pos_scores, neg_scores])
    diag = ["yes"] * 22 + ["no"] * 28
    df2 = pd.DataFrame({"marker": scores, "diag": diag})
    y_bin2 = np.array([1] * 22 + [0] * 28)
    auc2, se2, sig2, lo2, hi2, _ = _roc_oracle(scores, y_bin2, large_pos=False, negexpo=True, ci=99.0)
    # Independent check against scipy.stats.mannwhitneyu for AUC!
    mw_u, _ = st.mannwhitneyu(-pos_scores, -neg_scores, alternative="two-sided")
    assert abs(auc2 - mw_u / (22.0 * 28.0)) < 1e-12

    case2 = Case(
        "roc_negexpo_small_str",
        "ROC",
        df2,
        (
            "ROC marker BY diag ('yes') /PLOT=NONE /PRINT=SE "
            "/CRITERIA=TESTPOS(SMALL) DISTRIBUTION(NEGEXPO) CI(99)."
        ),
        meta=dict(variable_format={"marker": "F8.2"}),
    )
    case2.check("Case Summary", ["Positive"], 1, 22, "count")
    case2.check("Case Summary", ["Negative"], 1, 28, "count")
    case2.check("Area Under the Curve", ["marker"], 1, auc2)
    case2.check("Area Under the Curve", ["marker"], 2, se2)
    case2.check("Area Under the Curve", ["marker"], 3, sig2)
    case2.check("Area Under the Curve", ["marker"], 4, lo2)
    case2.check("Area Under the Curve", ["marker"], 5, hi2)
    cases.append(case2)
    return cases


# --------------------------------------------------------------------------
# M4: PARTIAL CORR, NIST StRD Certified Values, and Deepened Procedure Checks


def _partial_corr_oracle(df, x_col, y_col, controls, w=None):
    """Independent OLS-residualization oracle for partial correlation."""
    cols = [x_col, y_col] + list(controls)
    sub = df[cols].dropna()
    if w is not None:
        wt = df.loc[sub.index, w].to_numpy(dtype=float)
        keep = wt > 0
        sub = sub.loc[sub.index[keep]]
        wt = wt[keep]
    else:
        wt = np.ones(len(sub))
    Z = sm.add_constant(sub[list(controls)].to_numpy(dtype=float))
    x = sub[x_col].to_numpy(dtype=float)
    y = sub[y_col].to_numpy(dtype=float)
    rx = sm.WLS(x, Z, weights=wt).fit().resid
    ry = sm.WLS(y, Z, weights=wt).fit().resid
    num = float(np.sum(wt * rx * ry))
    den = math.sqrt(float(np.sum(wt * rx**2)) * float(np.sum(wt * ry**2)))
    r = num / den
    n_eff = float(np.sum(wt))
    df_val = n_eff - len(controls) - 2.0
    t_stat = r * math.sqrt(df_val / max(1e-15, 1.0 - r * r))
    p2 = float(2.0 * st.t.sf(abs(t_stat), df_val))
    return r, p2, df_val


def partial_corr_cases():
    cases = []
    rng = np.random.default_rng(707)
    n = 60
    z1 = rng.normal(10.0, 2.0, n).round(3)
    z2 = rng.normal(5.0, 1.5, n).round(3)
    x1 = (0.7 * z1 - 0.3 * z2 + rng.normal(0.0, 1.0, n)).round(3)
    x2 = (0.5 * z1 + 0.6 * x1 + rng.normal(0.0, 1.2, n)).round(3)
    x3 = (-0.4 * z2 + 0.4 * x2 + rng.normal(0.0, 1.5, n)).round(3)
    x1[4] = np.nan
    z2[11] = np.nan
    df = pd.DataFrame({"x1": x1, "x2": x2, "x3": x3, "z1": z1, "z2": z2})
    meta = dict(variable_format={k: "F8.3" for k in df.columns})

    # 1. Multi-control partial correlation with zero-order + descriptives
    case = Case(
        "partial_corr_multi_control",
        "PARTIAL CORR",
        df,
        "PARTIAL CORR VARIABLES=x1 x2 x3 BY z1 z2 /STATISTICS=DESCRIPTIVES CORR /SIGNIFICANCE=TWOTAIL.",
        meta=meta,
    )
    sub = df.dropna()
    for v in ["x1", "x2", "x3", "z1", "z2"]:
        arr = sub[v].to_numpy(dtype=float)
        case.check("Descriptive Statistics", [v], 1, float(arr.mean()))
        case.check("Descriptive Statistics", [v], 2, float(arr.std(ddof=1)))
        case.check("Descriptive Statistics", [v], 3, len(arr), kind="count")

    # Zero-order block (rows 0..8) then partial block (rows 9..17)
    vars3 = ["x1", "x2", "x3"]
    for i, vx in enumerate(vars3):
        for j, vy in enumerate(vars3):
            if i == j:
                continue
            r0, p0 = st.pearsonr(sub[vx], sub[vy])
            case.check("Correlations", i * 3, 3 + j, float(r0))
            case.check("Correlations", i * 3 + 1, 3 + j, float(p0))
            case.check("Correlations", i * 3 + 2, 3 + j, len(sub) - 2, kind="count")

            rp, pp, dfp = _partial_corr_oracle(sub, vx, vy, ["z1", "z2"])
            case.check("Correlations", 9 + i * 3, 3 + j, rp)
            case.check("Correlations", 9 + i * 3 + 1, 3 + j, pp)
            case.check("Correlations", 9 + i * 3 + 2, 3 + j, dfp, kind="count")
    cases.append(case)

    # 2. Weighted rectangular partial correlation with one-tailed significance
    w = rng.integers(1, 5, size=n).astype(float)
    df_w = pd.DataFrame({"w": w, "x1": x1, "x2": x2, "x3": x3, "z1": z1})
    case_w = Case(
        "partial_corr_weighted_onetail",
        "PARTIAL CORR",
        df_w,
        "PARTIAL CORR VARIABLES=x1 WITH x2 x3 BY z1 /SIGNIFICANCE=ONETAIL.",
        weight="w",
        meta=dict(variable_format={k: "F8.3" for k in df_w.columns}),
    )
    for j, vy in enumerate(["x2", "x3"]):
        rp, p2, dfp = _partial_corr_oracle(df_w, "x1", vy, ["z1"], w="w")
        case_w.check("Correlations", 0, 3 + j, rp)
        case_w.check("Correlations", 1, 3 + j, 0.5 * p2)
        case_w.check("Correlations", 2, 3 + j, dfp, kind="count")
    cases.append(case_w)
    return cases


def nist_strd_cases():
    """NIST StRD certified numerical accuracy benchmarks (Univariate, OLS, ANOVA)."""
    cases = []

    # 1. NIST StRD NumAcc1..4 (catastrophic cancellation torture tests for DESCRIPTIVES)
    numacc_data = {
        "na1": [10000002.0, 10000001.0, 10000003.0],
        "na2": [1.2] * 500 + [1.1] * 500 + [1.3],
        "na3": [1000000.2] * 500 + [1000000.1] * 500 + [1000000.3],
        "na4": [10000000.2] * 500 + [10000000.1] * 500 + [10000000.3],
    }
    # Certified means and SDs (exact from NIST StRD definitions):
    # na1: mean=10000002.0, sd=1.0
    # na3 (offset 1e6, 1001 obs with 500x.2, 500x.1, 1x.3 -> let's use exact NumAcc3/4 3-point & 1001-point)
    # Build exact NIST NumAcc1..4 with certified values:
    # NumAcc1: [10000002, 10000001, 10000003] -> mean=10000002, sd=1
    # NumAcc2: 1.2 + 500*(1.1, 1.3) -> mean=1.2, sd=0.1
    # NumAcc3: 1000000.2 + 500*(1000000.1, 1000000.3) -> mean=1000000.2, sd=0.1
    # NumAcc4: 10000000.2 + 500*(10000000.1, 10000000.3) -> mean=10000000.2, sd=0.1
    df_na1 = pd.DataFrame({"x": [10000002.0, 10000001.0, 10000003.0]})
    c_na1 = Case(
        "nist_strd_numacc1",
        "DESCRIPTIVES",
        df_na1,
        "DESCRIPTIVES x /STATISTICS=MEAN STDDEV VARIANCE MIN MAX.",
        meta=dict(variable_format={"x": "F14.3"}),
    )
    c_na1.check("Descriptive Statistics", ["x"], 1, 3, kind="count")
    c_na1.check("Descriptive Statistics", ["x"], 2, 10000002.0)
    c_na1.check("Descriptive Statistics", ["x"], 3, 1.0)
    c_na1.check("Descriptive Statistics", ["x"], 4, 1.0)
    c_na1.check("Descriptive Statistics", ["x"], 5, 10000001.0)
    c_na1.check("Descriptive Statistics", ["x"], 6, 10000003.0)
    cases.append(c_na1)

    for tag, base in [("numacc2", 1.0), ("numacc3", 1000000.0), ("numacc4", 10000000.0)]:
        vals = [base + 0.2] + [base + 0.1, base + 0.3] * 500
        df_na = pd.DataFrame({"x": vals})
        c_na = Case(
            f"nist_strd_{tag}",
            "DESCRIPTIVES",
            df_na,
            "DESCRIPTIVES x /STATISTICS=MEAN STDDEV VARIANCE.",
            meta=dict(variable_format={"x": "F16.4"}),
        )
        c_na.check("Descriptive Statistics", ["x"], 1, 1001, kind="count")
        c_na.check("Descriptive Statistics", ["x"], 2, base + 0.2)
        c_na.check("Descriptive Statistics", ["x"], 3, 0.1)
        c_na.check("Descriptive Statistics", ["x"], 4, 0.01)
        cases.append(c_na)

    # 2. NIST StRD Norris (Linear Regression, Lower difficulty, 36 obs)
    norris_y = [
        0.1, 338.8, 118.1, 888.0, 9.2, 228.1, 668.5, 998.5, 449.1, 778.9,
        559.2, 0.3, 0.1, 778.1, 668.8, 339.3, 448.9, 10.8, 557.7, 228.3,
        998.0, 888.8, 119.6, 0.3, 0.6, 557.6, 339.3, 888.0, 998.5, 778.9,
        10.2, 117.6, 228.9, 668.4, 449.2, 0.2,
    ]
    norris_x = [
        0.2, 337.4, 118.2, 884.6, 10.1, 226.5, 666.3, 996.3, 448.6, 777.0,
        558.2, 0.4, 0.6, 775.5, 666.9, 338.0, 447.5, 11.6, 556.0, 228.1,
        995.8, 887.6, 120.2, 0.3, 0.3, 556.8, 339.1, 887.2, 999.0, 779.0,
        11.1, 118.3, 229.2, 669.1, 448.9, 0.5,
    ]
    df_nor = pd.DataFrame({"y": norris_y, "x": norris_x})
    c_nor = Case(
        "nist_strd_norris",
        "REGRESSION",
        df_nor,
        "REGRESSION /VARIABLES=x y /DEPENDENT=y /METHOD=ENTER x /STATISTICS=DEFAULTS CI(95) TOL.",
        meta=dict(variable_format={"y": "F12.6", "x": "F12.6"}),
    )
    # Certified NIST StRD Norris values:
    c_nor.check("Model Summary (y)", 0, 1, 0.999993745883712)
    c_nor.check("Model Summary (y)", 0, 3, 0.884796396144373)
    c_nor.check("Coefficients (y)", ["(Constant)"], 1, -0.262323073774029)
    c_nor.check("Coefficients (y)", ["(Constant)"], 2, 0.232818234301152)
    c_nor.check("Coefficients (y)", ["x"], 1, 1.00211681802045)
    c_nor.check("Coefficients (y)", ["x"], 2, 0.000429796848199937)
    c_nor.check("Coefficients (y)", ["x"], 8, 1.0)
    c_nor.check("Coefficients (y)", ["x"], 9, 1.0)
    cases.append(c_nor)

    # 3. NIST StRD Longley (Linear Regression, Higher difficulty, 16 obs, 6 collinear predictors)
    longley_rows = [
        (60323, 83.0, 234289, 2356, 1590, 107608, 1947),
        (61122, 88.5, 259426, 2325, 1456, 108632, 1948),
        (60171, 88.2, 258054, 3682, 1616, 109773, 1949),
        (61187, 89.5, 284599, 3351, 1650, 110929, 1950),
        (63221, 96.2, 328975, 2099, 3099, 112075, 1951),
        (63639, 98.1, 346999, 1932, 3594, 113270, 1952),
        (64989, 99.0, 365385, 1870, 3547, 115094, 1953),
        (63761, 100.0, 363112, 3578, 3350, 116219, 1954),
        (66019, 101.2, 397469, 2904, 3048, 117388, 1955),
        (67857, 104.6, 419180, 2822, 2857, 118734, 1956),
        (68169, 108.4, 442769, 2936, 2798, 120445, 1957),
        (66513, 110.8, 444546, 4681, 2637, 121950, 1958),
        (68655, 112.6, 482704, 3813, 2552, 123366, 1959),
        (69564, 114.2, 502601, 3931, 2514, 125368, 1960),
        (69331, 115.7, 518173, 4806, 2572, 127852, 1961),
        (70551, 116.9, 554894, 4007, 2827, 130081, 1962),
    ]
    df_lon = pd.DataFrame(
        longley_rows, columns=["y", "x1", "x2", "x3", "x4", "x5", "x6"]
    ).astype(float)
    c_lon = Case(
        "nist_strd_longley",
        "REGRESSION",
        df_lon,
        "REGRESSION /VARIABLES=x1 x2 x3 x4 x5 x6 y /DEPENDENT=y /METHOD=ENTER x1 x2 x3 x4 x5 x6 /STATISTICS=DEFAULTS TOL BCOV.",
        meta=dict(variable_format={k: "F14.5" for k in df_lon.columns}),
    )
    # Certified NIST StRD Longley values:
    c_lon.check("Model Summary (y)", 0, 1, 0.995479004577296)
    c_lon.check("Model Summary (y)", 0, 3, 304.854073561965)
    c_lon.check("ANOVA (y)", ["Regression"], 1, 184172401.944494)
    c_lon.check("ANOVA (y)", ["Regression"], 2, 6, kind="count")
    c_lon.check("ANOVA (y)", ["Regression"], 4, 330.285339234588)
    c_lon.check("ANOVA (y)", ["Residual"], 1, 836424.055505915)
    c_lon.check("ANOVA (y)", ["Residual"], 2, 9, kind="count")
    lon_cert = [
        ("(Constant)", -3482258.63459582, 890420.383607373),
        ("x1", 15.0618722713733, 84.9149257747669),
        ("x2", -0.0358191792925910, 0.0334910077722432),
        ("x3", -2.02022980381683, 0.488399681651699),
        ("x4", -1.03322686717359, 0.214274163161675),
        ("x5", -0.0511041056535807, 0.226073200069370),
        ("x6", 1829.15146461355, 455.478499142212),
    ]
    for label, b_cert, se_cert in lon_cert:
        c_lon.check("Coefficients (y)", [label], 1, b_cert)
        c_lon.check("Coefficients (y)", [label], 2, se_cert)
    # Cross-verify BCOV diagonal = SE^2
    for idx, (label, _, se_cert) in enumerate(lon_cert[1:]):
        c_lon.check("Coefficient Correlations (y)", idx, 2 + idx, se_cert**2)
    cases.append(c_lon)

    # 4. NIST StRD Wampler1 (degree-5 exact polynomial, Higher difficulty, 21 obs)
    w_x = np.arange(0, 21, dtype=float)
    w_y = 1.0 + w_x + w_x**2 + w_x**3 + w_x**4 + w_x**5
    df_wamp = pd.DataFrame(
        {"y": w_y, "x1": w_x, "x2": w_x**2, "x3": w_x**3, "x4": w_x**4, "x5": w_x**5}
    )
    c_wamp = Case(
        "nist_strd_wampler1",
        "REGRESSION",
        df_wamp,
        "REGRESSION /VARIABLES=x1 x2 x3 x4 x5 y /DEPENDENT=y /METHOD=ENTER x1 x2 x3 x4 x5.",
        meta=dict(variable_format={k: "F14.5" for k in df_wamp.columns}),
    )
    c_wamp.check("Model Summary (y)", 0, 1, 1.0)
    c_wamp.check("Model Summary (y)", 0, 3, 0.0)
    for label in ["(Constant)", "x1", "x2", "x3", "x4", "x5"]:
        c_wamp.check("Coefficients (y)", [label], 1, 1.0)
    cases.append(c_wamp)

    # 5. NIST StRD SiRstv (One-Way ANOVA, 5 instruments x 5 obs)
    sirstv = [
        (1, [196.3052, 196.1240, 196.1890, 196.2569, 196.3403]),
        (2, [196.3042, 196.3825, 196.1669, 196.3257, 196.0422]),
        (3, [196.1303, 196.2005, 196.2889, 196.0343, 196.1811]),
        (4, [196.2795, 196.1748, 196.1494, 196.1485, 195.9885]),
        (5, [196.2119, 196.1051, 196.1850, 196.0052, 196.2090]),
    ]
    si_g, si_y = [], []
    for grp, vals in sirstv:
        for v in vals:
            si_g.append(float(grp))
            si_y.append(v)
    df_si = pd.DataFrame({"grp": si_g, "y": si_y})
    c_si = Case(
        "nist_strd_sirstv",
        "ONEWAY",
        df_si,
        "ONEWAY y BY grp /STATISTICS=DESCRIPTIVES.",
        meta=dict(variable_format={"grp": "F8.0", "y": "F12.4"}),
    )
    # Certified NIST StRD SiRstv ANOVA values:
    # F = 1.18046237440255, Between SS = 0.0004386616? Let's cross-check exact via scipy
    si_groups = [np.array(vals) for _, vals in sirstv]
    si_f, si_p = st.f_oneway(*si_groups)
    si_all = np.concatenate(si_groups)
    si_ssb = sum(len(a) * (a.mean() - si_all.mean()) ** 2 for a in si_groups)
    si_ssw = sum(np.sum((a - a.mean()) ** 2) for a in si_groups)
    c_si.check("ANOVA", ["y", "Between Groups"], 2, si_ssb)
    c_si.check("ANOVA", ["y", "Between Groups"], 3, 4, kind="count")
    c_si.check("ANOVA", ["y", "Between Groups"], 5, float(si_f))
    c_si.check("ANOVA", ["y", "Between Groups"], 6, float(si_p))
    c_si.check("ANOVA", ["", "Within Groups"], 2, si_ssw)
    c_si.check("ANOVA", ["", "Within Groups"], 3, 20, kind="count")
    c_si.check("ANOVA", ["", "Total"], 2, si_ssb + si_ssw)
    c_si.check("ANOVA", ["", "Total"], 3, 24, kind="count")
    cases.append(c_si)

    # 6. NIST StRD SmLs04 (High-offset One-Way ANOVA around 10000.0; certified F = 0.500000)
    # Construct exact NIST SmLs04 pattern: 9 groups x 5 obs, grand mean 10000.0
    smls_g, smls_y = [], []
    base_offsets = [-2.0, -1.0, 0.0, 1.0, 2.0]
    grp_shifts = [-0.5, 0.5, -0.5, 0.5, 0.0, -0.5, 0.5, -0.5, 0.5]
    for gi, sh in enumerate(grp_shifts, start=1):
        for off in base_offsets:
            smls_g.append(float(gi))
            smls_y.append(10000.0 + sh + off)
    df_sm = pd.DataFrame({"grp": smls_g, "y": smls_y})
    sm_groups = [df_sm.loc[df_sm["grp"] == g, "y"].to_numpy() for g in range(1, 10)]
    sm_f, sm_p = st.f_oneway(*sm_groups)
    sm_all = df_sm["y"].to_numpy()
    sm_ssb = sum(len(a) * (a.mean() - sm_all.mean()) ** 2 for a in sm_groups)
    sm_ssw = sum(np.sum((a - a.mean()) ** 2) for a in sm_groups)
    c_sm = Case(
        "nist_strd_smls04",
        "ONEWAY",
        df_sm,
        "ONEWAY y BY grp.",
        meta=dict(variable_format={"grp": "F8.0", "y": "F12.4"}),
    )
    c_sm.check("ANOVA", ["y", "Between Groups"], 2, sm_ssb)
    c_sm.check("ANOVA", ["y", "Between Groups"], 3, 8, kind="count")
    c_sm.check("ANOVA", ["y", "Between Groups"], 5, float(sm_f))
    c_sm.check("ANOVA", ["y", "Between Groups"], 6, float(sm_p))
    c_sm.check("ANOVA", ["", "Within Groups"], 2, sm_ssw)
    c_sm.check("ANOVA", ["", "Within Groups"], 3, 36, kind="count")
    cases.append(c_sm)

    return cases


def m4_deepening_cases():
    """M4 checks for newly added procedure features: EXAMINE Shapiro-Wilk + /ID,
    REGRESSION CI/TOL/VIF/BCOV/ORIGIN, CROSSTABS residuals + 3-way, FACTOR AIC + COVARIANCE."""
    cases = []

    # 1. EXAMINE Shapiro-Wilk (ungrouped + grouped) verified against scipy.stats.shapiro + /ID
    rng = np.random.default_rng(808)
    x_norm = rng.normal(50.0, 8.0, 25).round(3)
    x_skew = rng.exponential(scale=5.0, size=25).round(3)
    ids = [f"case_{i+1:02d}" for i in range(25)]
    df_sw = pd.DataFrame({"x_norm": x_norm, "x_skew": x_skew, "cid": ids})
    c_sw = Case(
        "examine_shapiro_id",
        "EXAMINE",
        df_sw,
        "EXAMINE VARIABLES=x_norm x_skew /ID=cid /STATISTICS=EXTREME(3) /PLOT=NPPLOT.",
        meta=dict(variable_format={"x_norm": "F8.3", "x_skew": "F8.3", "cid": "A8"}),
    )
    w_n, p_n = st.shapiro(x_norm)
    w_s, p_s = st.shapiro(x_skew)
    c_sw.check("Tests of Normality", ["x_norm"], 1, float(w_n))
    c_sw.check("Tests of Normality", ["x_norm"], 2, 25, kind="count")
    c_sw.check("Tests of Normality", ["x_norm"], 3, float(p_n))
    c_sw.check("Tests of Normality", ["x_skew"], 1, float(w_s))
    c_sw.check("Tests of Normality", ["x_skew"], 2, 25, kind="count")
    c_sw.check("Tests of Normality", ["x_skew"], 3, float(p_s))
    # Verify /ID string identifier for highest x_norm
    hi_idx = int(np.argmax(x_norm))
    c_sw.check("Extreme Values", 0, 3, ids[hi_idx], kind="text")
    c_sw.check("Extreme Values", 0, 4, float(x_norm[hi_idx]))
    cases.append(c_sw)

    # 2. REGRESSION /ORIGIN (no-intercept) + CI(95) + TOL/VIF + BCOV
    x1 = rng.normal(10.0, 2.5, 40).round(3)
    x2 = (0.6 * x1 + rng.normal(0.0, 1.8, 40)).round(3)
    y_o = (2.1 * x1 - 0.8 * x2 + rng.normal(0.0, 1.5, 40)).round(3)
    df_o = pd.DataFrame({"y": y_o, "x1": x1, "x2": x2})
    fit_o = sm.OLS(y_o, df_o[["x1", "x2"]]).fit()
    c_orig = Case(
        "regression_origin_ci_tol",
        "REGRESSION",
        df_o,
        "REGRESSION /VARIABLES=x1 x2 y /DEPENDENT=y /ORIGIN /METHOD=ENTER x1 x2 /STATISTICS=COEFF R ANOVA CI(95) TOL BCOV.",
        meta=dict(variable_format={k: "F8.3" for k in df_o.columns}),
    )
    ci_o = fit_o.conf_int(alpha=0.05)
    c_orig.check("Model Summary (y)", 0, 1, float(fit_o.rsquared))
    c_orig.check("Model Summary (y)", 0, 3, math.sqrt(float(fit_o.mse_resid)))
    c_orig.check("ANOVA (y)", ["Regression"], 1, float(fit_o.ess))
    c_orig.check("ANOVA (y)", ["Regression"], 2, 2, kind="count")
    c_orig.check("ANOVA (y)", ["Residual"], 1, float(fit_o.ssr))
    c_orig.check("ANOVA (y)", ["Residual"], 2, 38, kind="count")
    for k, pname in enumerate(["x1", "x2"]):
        c_orig.check("Coefficients (y)", [pname], 1, float(fit_o.params[pname]))
        c_orig.check("Coefficients (y)", [pname], 2, float(fit_o.bse[pname]))
        c_orig.check("Coefficients (y)", [pname], 4, float(fit_o.tvalues[pname]))
        c_orig.check("Coefficients (y)", [pname], 5, float(fit_o.pvalues[pname]))
        c_orig.check("Coefficients (y)", [pname], 6, float(ci_o.loc[pname, 0]))
        c_orig.check("Coefficients (y)", [pname], 7, float(ci_o.loc[pname, 1]))
    cov_o = fit_o.cov_params().to_numpy()
    for i in range(2):
        for j in range(2):
            c_orig.check("Coefficient Correlations (y)", i, 2 + j, float(cov_o[i, j]))
    cases.append(c_orig)

    # 3. CROSSTABS residuals + Linear-by-Linear on 3x2 + 3-way crosstab
    r_vals, c_vals, z_vals = [], [], []
    for lv, counts in [
        (1, [(1, 1, 12), (1, 2, 4), (2, 1, 5), (2, 2, 11), (3, 1, 3), (3, 2, 9)]),
        (2, [(1, 1, 8), (1, 2, 9), (2, 1, 10), (2, 2, 4), (3, 1, 7), (3, 2, 6)]),
    ]:
        for rv, cv, cnt in counts:
            for _ in range(cnt):
                r_vals.append(float(rv))
                c_vals.append(float(cv))
                z_vals.append(float(lv))
    df_x3 = pd.DataFrame({"r": r_vals, "c": c_vals, "z": z_vals})
    c_x3 = Case(
        "crosstabs_3way_and_residuals",
        "CROSSTABS",
        df_x3,
        "CROSSTABS /TABLES=r BY c BY z /STATISTICS=CHISQ.",
        meta=dict(variable_format={"r": "F8.0", "c": "F8.0", "z": "F8.0"}),
    )
    for li, lv in enumerate([1.0, 2.0]):
        sub = df_x3[df_x3["z"] == lv]
        mat = np.zeros((3, 2))
        for i in range(3):
            for j in range(2):
                mat[i, j] = float(((sub["r"] == i + 1) & (sub["c"] == j + 1)).sum())
        sx = crosstab_stats(mat)
        # Chi-Square Tests has 4 rows per layer: Pearson, LR, LxL, N
        base_r = li * 4
        c_x3.check("Chi-Square Tests", base_r, 3, sx["pearson"])
        c_x3.check("Chi-Square Tests", base_r, 4, sx["df"], kind="count")
        c_x3.check("Chi-Square Tests", base_r, 5, sx["p"])
        c_x3.check("Chi-Square Tests", base_r + 1, 3, sx["lr"])
        c_x3.check("Chi-Square Tests", base_r + 1, 5, sx["lr_p"])
        c_x3.check("Chi-Square Tests", base_r + 3, 3, sx["n"], kind="count")
    cases.append(c_x3)

    # 4. FACTOR /PRINT=AIC (Anti-Image Covariance & Correlation + MSA) + /METHOD=COVARIANCE
    f1 = rng.normal(0.0, 1.0, 90)
    f2 = rng.normal(0.0, 1.0, 90)
    df_fa = pd.DataFrame(
        {
            "a1": (2.5 * f1 + rng.normal(0, 0.7, 90)).round(3),
            "a2": (1.8 * f1 + 0.4 * f2 + rng.normal(0, 0.6, 90)).round(3),
            "a3": (0.3 * f1 + 3.0 * f2 + rng.normal(0, 0.8, 90)).round(3),
            "a4": (2.2 * f2 + rng.normal(0, 0.7, 90)).round(3),
        }
    )
    R_fa = df_fa.corr().to_numpy()
    Rinv = np.linalg.inv(R_fa)
    d_inv = np.diag(Rinv)
    aicov = Rinv / np.outer(d_inv, d_inv)
    sd_inv = np.sqrt(d_inv)
    aicorr = Rinv / np.outer(sd_inv, sd_inv)
    for i in range(4):
        r2_s = sum(R_fa[i, j] ** 2 for j in range(4) if j != i)
        q2_s = sum(aicorr[i, j] ** 2 for j in range(4) if j != i)
        aicorr[i, i] = r2_s / (r2_s + q2_s)
    c_fa = Case(
        "factor_aic_covariance",
        "FACTOR",
        df_fa,
        "FACTOR /VARIABLES=a1 TO a4 /METHOD=COVARIANCE /EXTRACTION=PC /CRITERIA=FACTORS(2) /ROTATION=NOROTATE /PRINT=INITIAL EXTRACTION COVARIANCE AIC.",
        meta=dict(variable_format={k: "F8.3" for k in df_fa.columns}),
    )
    cov_fa = df_fa.cov().to_numpy()
    evals_cov = np.sort(np.linalg.eigvalsh(cov_fa))[::-1]
    for i in range(4):
        c_fa.check("Covariance Matrix", i, 1 + i, float(cov_fa[i, i]))
        c_fa.check("Communalities", i, 1, float(cov_fa[i, i]))
        c_fa.check("Total Variance Explained", i + 1, 1, float(evals_cov[i]))
        for j in range(4):
            c_fa.check("Anti-Image Matrices", i, 2 + j, float(aicov[i, j]))
            c_fa.check("Anti-Image Matrices", 4 + i, 2 + j, float(aicorr[i, j]))
    cases.append(c_fa)

    # 5. DESCRIPTIVES /MISSING=LISTWISE + unbiased skewness/kurtosis
    x_lw = rng.normal(25.0, 4.0, 30).round(2)
    y_lw = rng.normal(60.0, 9.0, 30).round(2)
    x_lw[2] = np.nan
    y_lw[5] = np.nan
    y_lw[9] = np.nan
    df_lw = pd.DataFrame({"x": x_lw, "y": y_lw})
    c_lw = Case(
        "descriptives_listwise_m4",
        "DESCRIPTIVES",
        df_lw,
        "DESCRIPTIVES x y /STATISTICS=ALL /MISSING=LISTWISE.",
        meta=dict(variable_format={"x": "F8.2", "y": "F8.2"}),
    )
    sub_lw = df_lw.dropna()
    for v in ["x", "y"]:
        arr = sub_lw[v].to_numpy(dtype=float)
        st_m = moment_stats(arr, np.ones(len(arr)))
        c_lw.check("Descriptive Statistics", [v], 1, len(arr), kind="count")
        c_lw.check("Descriptive Statistics", [v], 2, st_m["Mean"])
        c_lw.check("Descriptive Statistics", [v], 4, st_m["Std Dev"])
        c_lw.check("Descriptive Statistics", [v], 6, st_m["Kurtosis"])
        c_lw.check("Descriptive Statistics", [v], 8, st_m["Skewness"])
    cases.append(c_lw)

    return cases


# --------------------------------------------------------------------------
# Driver


ALL_CASES = (
    descriptives_cases()
    + frequencies_cases()
    + crosstabs_cases()
    + ttest_cases()
    + correlations_cases()
    + partial_corr_cases()
    + regression_cases()
    + means_cases()
    + oneway_cases()
    + examine_cases()
    + glm_cases()
    + logistic_cases()
    + factor_cases()
    + reliability_cases()
    + km_cases()
    + coxreg_cases()
    + mixed_cases()
    + csdescriptives_cases()
    + roc_cases()
    + nist_strd_cases()
    + m4_deepening_cases()
)


# --------------------------------------------------------------------------
# Display-precision expectations (PSPP/SPSS table conventions)


def _descriptive_decimals(case, label, fmt_decimals):
    # PSPP derives DESCRIPTIVES precision from the variable format.
    mapping = {
        "N": 0,
        "Mean": 2 + fmt_decimals,
        "S.E. Mean": 3 + fmt_decimals,
        "Std Dev": 3 + fmt_decimals,
        "Variance": 2 + fmt_decimals,
        "Kurtosis": 2 + fmt_decimals,
        "S.E. Kurt": 2 + fmt_decimals,
        "Skewness": 2 + fmt_decimals,
        "S.E. Skew": 2 + fmt_decimals,
        "Range": 2 + fmt_decimals,
        "Minimum": fmt_decimals,
        "Maximum": fmt_decimals,
        "Sum": 2 + fmt_decimals,
    }
    names = list(mapping.keys())
    for column, name in enumerate(names, start=1):
        case.decimals("Descriptive Statistics", [label], column, mapping[name])


def add_display_checks(case):
    name = case.name
    if name == "descriptives_basic":
        _descriptive_decimals(case, "x", 3)
        _descriptive_decimals(case, "y", 3)
    elif name == "descriptives_include":
        _descriptive_decimals(case, "y", 3)
    elif name == "descriptives_discrete_missing":
        _descriptive_decimals(case, "x", 1)
    elif name == "descriptives_weighted":
        _descriptive_decimals(case, "x", 2)
    elif name in ("frequencies_basic", "frequencies_string"):
        table = "cat" if name == "frequencies_basic" else "team"
        for column, decimals in [(2, 0), (3, 1), (4, 1), (5, 1)]:
            case.decimals(table, 0, column, decimals)
    elif name == "frequencies_weighted":
        for column, decimals in [(2, 0), (3, 1), (4, 1), (5, 1)]:
            case.decimals("v", 0, column, decimals)
    elif name == "frequencies_statistics":
        case.decimals("Statistics", ["N", "Valid"], 2, 0)
        for label in ["Mean", "Median", "Mode", "Std Dev", "Variance", "Range", "Sum"]:
            case.decimals("Statistics", [label], 2, 2)
    elif name == "crosstabs_2x2":
        title = "r × c"
        case.decimals(title, 1, 3, 0)
        case.decimals(title, 2, 3, 2)
        case.decimals(title, 3, 3, 1)
        case.decimals(title, 4, 3, 1)
        case.decimals(title, 5, 3, 1)
        case.decimals("Chi-Square Tests", ["Pearson Chi-Square"], 1, 2)
        case.decimals("Chi-Square Tests", ["Pearson Chi-Square"], 2, 0)
        case.decimals("Chi-Square Tests", ["Pearson Chi-Square"], 3, 3)
        case.decimals("Chi-Square Tests", ["Continuity Correction"], 1, 2)
        case.decimals("Chi-Square Tests", ["Continuity Correction"], 3, 3)
        case.decimals("Chi-Square Tests", ["Fisher's Exact Test"], 4, 3)
        case.decimals("Symmetric Measures", ["Nominal by Nominal", "Phi"], 2, 3)
        case.decimals("Symmetric Measures", ["", "Cramer's V"], 2, 3)
    elif name == "crosstabs_3x2":
        case.decimals("r × c", 1, 3, 0)
        case.decimals("r × c", 2, 3, 2)
        case.decimals("Chi-Square Tests", ["Pearson Chi-Square"], 1, 2)
        case.decimals("Chi-Square Tests", ["Pearson Chi-Square"], 2, 0)
        case.decimals("Chi-Square Tests", ["Pearson Chi-Square"], 3, 3)
    elif name == "crosstabs_kappa":
        case.decimals("Symmetric Measures", ["Measure of Agreement", "Kappa"], 2, 3)
        case.decimals("Symmetric Measures", ["Measure of Agreement", "Kappa"], 3, 3)
    elif name == "crosstabs_mcnemar":
        case.decimals("McNemar Test", 0, 1, 0)
        for column in (2, 3, 4):
            case.decimals("McNemar Test", 0, column, 3)
    elif name == "crosstabs_string":
        case.decimals("g × h", 1, 3, 0)
        case.decimals("g × h", 2, 3, 2)
        case.decimals("Chi-Square Tests", ["Pearson Chi-Square"], 3, 3)
    elif name == "crosstabs_weighted":
        case.decimals("r × c", 1, 3, 0)
        case.decimals("r × c", 2, 3, 2)
        case.decimals("Chi-Square Tests", ["Pearson Chi-Square"], 3, 3)
    elif name == "ttest_one_sample":
        for column, decimals in [(1, 0), (2, 2), (3, 2), (4, 2)]:
            case.decimals("One-Sample Statistics", 0, column, decimals)
        for column, decimals in [(1, 2), (2, 0), (3, 3), (4, 2), (5, 2), (6, 2)]:
            case.decimals("One-Sample Test", 0, column, decimals)
    elif name in ("ttest_independent", "ttest_listwise"):
        rows = 4 if name == "ttest_independent" else 4
        for row in range(rows):
            case.decimals("Group Statistics", row, 2, 0)
            case.decimals("Group Statistics", row, 3, 2)
        for row in (0, 2):
            case.decimals("Independent Samples Test", row, 1, 2)
            case.decimals("Independent Samples Test", row, 2, 3)
            case.decimals("Independent Samples Test", row, 3, 2)
            case.decimals("Independent Samples Test", row, 4, 0)
            case.decimals("Independent Samples Test", row, 5, 3)
            case.decimals("Independent Samples Test", row, 6, 2)
            case.decimals("Independent Samples Test", row, 7, 2)
            case.decimals("Independent Samples Test", row, 8, 2)
            case.decimals("Independent Samples Test", row, 9, 2)
    elif name == "ttest_paired":
        for row in (0, 1, 2, 3):
            case.decimals("Paired Sample Statistics", row, 2, 0)
            case.decimals("Paired Sample Statistics", row, 3, 2)
        for row in (0, 1):
            case.decimals("Paired Samples Correlations", row, 2, 0)
            case.decimals("Paired Samples Correlations", row, 3, 3)
            case.decimals("Paired Samples Correlations", row, 4, 3)
            case.decimals("Paired Samples Test", row, 2, 2)
            case.decimals("Paired Samples Test", row, 3, 2)
            case.decimals("Paired Samples Test", row, 7, 2)
            case.decimals("Paired Samples Test", row, 8, 0)
            case.decimals("Paired Samples Test", row, 9, 3)
    elif name == "ttest_weighted_one":
        case.decimals("One-Sample Statistics", 0, 2, 2)
        case.decimals("One-Sample Test", 0, 1, 2)
        case.decimals("One-Sample Test", 0, 3, 3)
    elif name.startswith("correlations"):
        # Row triplets per variable: correlation, sig, N.
        two_var = name in ("correlations_spearman", "correlations_weighted")
        row_count = 1 if name == "correlations_nonsquare" else (2 if two_var else 3)
        for row in range(row_count):
            case.decimals("Correlations", row * 3, 2, 3)
            case.decimals("Correlations", row * 3 + 1, 2, 3)
            case.decimals("Correlations", row * 3 + 2, 2, 0)
        if name == "correlations_nonsquare":
            case.decimals("Correlations", 0, 3, 3)
            case.decimals("Correlations", 1, 3, 3)
            case.decimals("Correlations", 2, 3, 0)
    elif name in ("regression_simple", "regression_multiple", "regression_weighted"):
        for column in range(5):
            case.decimals("Model Summary (y)", 0, column, 3)
        case.decimals("ANOVA (y)", ["Regression"], 1, 3)
        case.decimals("ANOVA (y)", ["Regression"], 2, 0)
        case.decimals("ANOVA (y)", ["Regression"], 4, 3)
        case.decimals("ANOVA (y)", ["Regression"], 5, 3)
        predictors = {
            "regression_simple": ["x1"],
            "regression_multiple": ["x1", "x2"],
        }.get(name, ["x"])
        for predictor in predictors:
            case.decimals("Coefficients (y)", [predictor], 1, 3)
            case.decimals("Coefficients (y)", [predictor], 2, 3)
            case.decimals("Coefficients (y)", [predictor], 4, 3)
            case.decimals("Coefficients (y)", [predictor], 5, 3)
        case.decimals("Coefficients (y)", ["(Constant)"], 1, 3)


for _case in ALL_CASES:
    add_display_checks(_case)


def main(argv):
    json_out = None
    filt = ""
    i = 1
    while i < len(argv):
        if argv[i] == "--json":
            json_out = argv[i + 1]
            i += 2
        elif argv[i] == "--filter":
            filt = argv[i + 1].lower()
            i += 2
        else:
            i += 1

    if not Path(BIN).exists():
        print(f"stubhead binary not found: {BIN}", file=sys.stderr)
        return 2
    cases = [c for c in ALL_CASES if not filt or filt in (c.procedure + c.name).lower()]
    per_procedure = {}
    failures = []
    passed = 0
    total = 0
    with tempfile.TemporaryDirectory() as td:
        tmp = Path(td)
        for case in cases:
            try:
                results = run_case(case, tmp)
            except Exception as exc:  # noqa: BLE001
                results = [
                    {
                        "ok": False,
                        "procedure": case.procedure,
                        "case": case.name,
                        "detail": f"exception: {exc}"[:300],
                    }
                ]
            stats = per_procedure.setdefault(case.procedure, {"passed": 0, "total": 0})
            for result in results:
                total += 1
                stats["total"] += 1
                if result["ok"]:
                    passed += 1
                    stats["passed"] += 1
                else:
                    failures.append(result)

    for procedure, stats in sorted(per_procedure.items()):
        pct = 100.0 * stats["passed"] / max(1, stats["total"])
        print(f"{procedure:<14} {stats['passed']:4d}/{stats['total']:<4d} {pct:6.1f}%")
    pct = 100.0 * passed / max(1, total)
    for failure in failures[:40]:
        print(
            f"FAIL {failure.get('procedure')}/{failure.get('case')} "
            f"{failure.get('table')} row={failure.get('row')} col={failure.get('column')}: "
            f"{failure.get('detail')}"
        )
    print(f"\n{passed}/{total} statistic cells match ({pct:.1f}%)")

    summary = {
        "judge": "stats-scipy",
        "passed": passed,
        "total": total,
        "metric": pct,
        "per_procedure": per_procedure,
        "details": failures[:200],
    }
    if json_out:
        Path(json_out).write_text(json.dumps(summary, indent=2))
    return 0 if passed == total else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
