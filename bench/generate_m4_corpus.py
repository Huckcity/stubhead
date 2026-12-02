#!/usr/bin/env python3
"""Deterministically generate the M4 SPSS corpus matrix in bench/corpus/sav/m4_matrix/.

Covers uncompressed .sav, bytecode-compressed .sav, zlib-compressed .zsav, and
portable .por files across shapes, encodings, long variable names, very long
strings, missing values, formats, rich metadata, weights, alignments, shared
value labels, and extreme numeric values.

Every generated file is validated with pyreadstat immediately after creation.
"""

from __future__ import annotations

import math
import shutil
import struct
import sys
import zlib
from pathlib import Path
from typing import Any

import numpy as np
import pandas as pd
import pyreadstat

ROOT = Path(__file__).resolve().parent
OUT_DIR = ROOT / "corpus" / "sav" / "m4_matrix"

# SPSS epoch 1582-10-14; 2024-06-15 12:30:45 in SPSS seconds
SPSS_2024_SEC = 13938006645.0
SPSS_1970_SEC = 12219292800.0
SPSS_1900_SEC = 10010304000.0
SPSS_SYSMIS = -sys.float_info.max
SPSS_HIGHEST = sys.float_info.max
SPSS_LOWEST = struct.unpack("<d", struct.pack("<Q", 0xFFEFFFFFFFFFFFFE))[0]

MODES = [
    ("uncomp", ".sav", {"compress": False, "row_compress": False}),
    ("bytecode", ".sav", {"compress": False, "row_compress": True}),
    ("zsav", ".zsav", {"compress": True, "row_compress": False}),
]


def make_indexed_str(length: int, seed_offset: int = 0) -> str:
    """Non-repeating ASCII string so any segment-stitching byte shift is caught."""
    alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
    n = len(alphabet)
    return "".join(
        alphabet[(i * 7 + (i // n) * 3 + seed_offset) % n] for i in range(length)
    )


def make_utf8_boundary_str(target_bytes: int, token: str) -> str:
    """Build a UTF-8 string whose multi-byte chars cross 252/255 byte boundaries."""
    out = []
    used = 0
    i = 0
    while True:
        piece = token if i % 2 == 0 else f"{i:03d}"
        pb = len(piece.encode("utf-8"))
        if used + pb > target_bytes:
            break
        out.append(piece)
        used += pb
        i += 1
    return "".join(out)


def verify_file(path: Path) -> None:
    if path.suffix.lower() == ".por":
        pyreadstat.read_por(str(path), disable_datetime_conversion=True)
    else:
        pyreadstat.read_sav(
            str(path),
            apply_value_formats=False,
            disable_datetime_conversion=True,
            user_missing=True,
        )


def write_sav_checked(df: pd.DataFrame, path: Path, **kwargs: Any) -> Path:
    pyreadstat.write_sav(df, str(path), **kwargs)
    verify_file(path)
    return path


def write_por_checked(df: pd.DataFrame, path: Path, **kwargs: Any) -> Path:
    pyreadstat.write_por(df, str(path), **kwargs)
    verify_file(path)
    return path


# ---------------------------------------------------------------------------
# Spec-compliant binary SAV builder for features pyreadstat.write_sav cannot
# express directly: non-UTF-8 encodings (WINDOWS-1252, ISO-8859-1, US-ASCII),
# codepage-only files, explicit alignments (left/center/right), weight_index,
# leading @/#/$ variable names, and shared multi-variable Record 3+4 labels.
# ---------------------------------------------------------------------------


def _pad(b: bytes, width: int, fill: bytes = b" ") -> bytes:
    if len(b) >= width:
        return b[:width]
    return b + fill * (width - len(b))


def _rec7(subtype: int, size: int, count: int, payload: bytes) -> bytes:
    return struct.pack("<iiii", 7, subtype, size, count) + payload


def _fmt_word(code: int, width: int, dec: int = 0) -> int:
    return ((code & 0xFF) << 16) | ((width & 0xFF) << 8) | (dec & 0xFF)


def _bytecode_encode(
    rows: list[list[Any]],
    var_specs: list[dict[str, Any]],
    enc: str,
    *,
    endian: str = "<",
    bias: float = 100.0,
) -> bytes:
    ops: list[int] = []
    lits: list[bytes] = []
    out = bytearray()

    def flush() -> None:
        if not ops and not lits:
            return
        block = bytes(ops) + b"\x00" * (8 - len(ops))
        out.extend(block)
        for lit in lits:
            out.extend(lit)
        ops.clear()
        lits.clear()

    def emit_op(op: int) -> None:
        if len(ops) == 8:
            flush()
        ops.append(op)

    def emit_lit(raw: bytes) -> None:
        emit_op(253)
        lits.append(raw)

    lo_code = 1.0 - bias
    hi_code = 251.0 - bias
    for row in rows:
        for val, spec in zip(row, var_specs):
            if spec["width"] == 0:
                if val is None or (isinstance(val, float) and math.isnan(val)):
                    emit_op(255)
                else:
                    fv = float(val)
                    if (
                        lo_code <= fv <= hi_code
                        and fv == math.trunc(fv)
                        and not (fv == 0.0 and math.copysign(1.0, fv) < 0)
                    ):
                        emit_op(int(fv + bias))
                    else:
                        emit_lit(struct.pack(endian + "d", fv))
            else:
                w = spec["width"]
                raw = _pad(str(val or "").encode(enc, errors="replace"), w, b" ")
                elems = (w + 7) // 8
                padded = _pad(raw, elems * 8, b" ")
                for e in range(elems):
                    chunk = padded[e * 8 : (e + 1) * 8]
                    if chunk == b"        ":
                        emit_op(254)
                    else:
                        emit_lit(chunk)
    emit_op(252)
    flush()
    return bytes(out)


def _wrap_zlib(stream: bytes, zstart: int, *, endian: str = "<", bias: float = 100.0) -> bytes:
    zblock = 0x3FF000
    out = bytearray(24)
    blocks = []
    for off in range(0, len(stream), zblock):
        chunk = stream[off : off + zblock]
        comp = zlib.compress(chunk)
        blocks.append((zstart + len(out), len(chunk), len(comp)))
        out.extend(comp)
    trailer_ofs = zstart + len(out)
    out.extend(struct.pack(endian + "qqii", -int(bias), 0, zblock, len(blocks)))
    uncomp_ofs = zstart
    for comp_ofs, u_sz, c_sz in blocks:
        out.extend(struct.pack(endian + "qqii", uncomp_ofs, comp_ofs, u_sz, c_sz))
        uncomp_ofs += u_sz
    trailer_len = (zstart + len(out)) - trailer_ofs
    struct.pack_into(endian + "qqq", out, 0, zstart, trailer_ofs, trailer_len)
    return bytes(out)


def build_binary_sav(
    path: Path,
    var_specs: list[dict[str, Any]],
    rows: list[list[Any]],
    *,
    compression: int = 0,
    encoding: str = "windows-1252",
    codepage: int = 1252,
    include_enc_record: bool = True,
    file_label: str = "",
    weight_var: str | None = None,
    documents: list[str] | None = None,
    shared_value_labels: list[tuple[list[int], dict[Any, str]]] | None = None,
    omit_display: bool = False,
    endian: str = "<",
    bias: float = 100.0,
    unknown_ncases: bool = False,
) -> Path:
    """Write a spec-compliant SPSS .sav / .zsav binary file and verify with pyreadstat."""
    enc_label = encoding.upper()
    py_enc = {
        "WINDOWS-1252": "cp1252",
        "ISO-8859-1": "latin-1",
        "US-ASCII": "ascii",
        "UTF-8": "utf-8",
    }[enc_label]

    def rec7(subtype: int, size: int, count: int, payload: bytes) -> bytes:
        return struct.pack(endian + "iiii", 7, subtype, size, count) + payload

    # Compute 1-based octet indices per variable
    oct_indices = []
    cur_oct = 1
    for spec in var_specs:
        oct_indices.append(cur_oct)
        elems = 1 if spec["width"] == 0 else (spec["width"] + 7) // 8
        cur_oct += elems
    total_octs = cur_oct - 1

    weight_idx = 0
    if weight_var is not None:
        for i, spec in enumerate(var_specs):
            if spec["name"] == weight_var:
                weight_idx = oct_indices[i]
                break

    out = bytearray()
    magic = b"$FL3" if compression == 2 else b"$FL2"
    out.extend(magic)
    out.extend(_pad(b"@(#) SPSS DATA FILE stubhead-m4-corpus", 60))
    hdr_ncases = -1 if unknown_ncases else len(rows)
    out.extend(
        struct.pack(
            endian + "iiiiid",
            2,  # layout
            total_octs,
            compression,
            weight_idx,
            hdr_ncases,
            bias,
        )
    )
    out.extend(b"02 Dec 26")
    out.extend(b"12:00:00")
    out.extend(_pad(file_label.encode(py_enc), 64))
    out.extend(b"\x00\x00\x00")

    # Record 2: variables
    for spec in var_specs:
        w = spec["width"]
        label_bytes = spec.get("label", "").encode(py_enc)
        has_label = 1 if label_bytes else 0
        missing_mode = spec.get("missing_mode", 0)
        missing_vals: list[bytes] = spec.get("missing_raw", [])
        fmt_code, fmt_w, fmt_d = spec.get("format", (5, 8, 2) if w == 0 else (1, w, 0))
        fw = _fmt_word(fmt_code, fmt_w, fmt_d)
        short = _pad(spec["short"].encode("ascii"), 8)
        out.extend(struct.pack(endian + "iiiiII", 2, w, has_label, missing_mode, fw, fw))
        out.extend(short)
        if has_label:
            out.extend(struct.pack(endian + "i", len(label_bytes)))
            out.extend(label_bytes)
            padded = (len(label_bytes) + 3) & ~3
            out.extend(b"\x00" * (padded - len(label_bytes)))
        for mv in missing_vals:
            out.extend(mv)
        elems = 1 if w == 0 else (w + 7) // 8
        for _ in range(1, elems):
            out.extend(struct.pack(endian + "iiiiii", 2, -1, 0, 0, 0, 0) + b"\x00" * 8)

    # Record 3 + 4: shared/individual value labels
    if shared_value_labels:
        for var_indices, mapping in shared_value_labels:
            out.extend(struct.pack(endian + "ii", 3, len(mapping)))
            first_spec = var_specs[var_indices[0]]
            for k, lbl in mapping.items():
                if first_spec["width"] == 0:
                    out.extend(struct.pack(endian + "d", float(k)))
                else:
                    out.extend(_pad(str(k).encode(py_enc), 8))
                lb = lbl.encode(py_enc)[:255]
                out.append(len(lb))
                out.extend(lb)
                tot = ((1 + len(lb) + 7) // 8) * 8
                out.extend(b"\x00" * (tot - 1 - len(lb)))
            out.extend(struct.pack(endian + "ii", 4, len(var_indices)))
            for vi in var_indices:
                out.extend(struct.pack(endian + "i", oct_indices[vi]))

    # Record 6: documents
    if documents:
        out.extend(struct.pack(endian + "ii", 6, len(documents)))
        for line in documents:
            out.extend(_pad(line.encode(py_enc), 80))

    # Record 7 subtype 3: machine integer info
    endian_code = 1 if endian == ">" else 2
    out.extend(
        rec7(
            3,
            4,
            8,
            struct.pack(endian + "8i", 21, 0, 0, -1, 1, 1, endian_code, codepage),
        )
    )
    # Record 7 subtype 4: floating point info
    out.extend(
        rec7(
            4,
            8,
            3,
            struct.pack(endian + "ddd", SPSS_SYSMIS, SPSS_HIGHEST, SPSS_LOWEST),
        )
    )
    # Record 7 subtype 11: display parameters (measure, width, alignment)
    if not omit_display:
        disp = bytearray()
        for spec in var_specs:
            measure = {"unknown": 0, "nominal": 1, "ordinal": 2, "scale": 3}[
                spec.get("measure", "scale" if spec["width"] == 0 else "nominal")
            ]
            dwidth = spec.get("display_width", 8 if spec["width"] == 0 else max(8, spec["width"]))
            align = {"left": 0, "right": 1, "center": 2}[
                spec.get("alignment", "right" if spec["width"] == 0 else "left")
            ]
            disp.extend(struct.pack(endian + "iii", measure, dwidth, align))
        out.extend(rec7(11, 4, len(var_specs) * 3, bytes(disp)))

    # Record 7 subtype 13: long variable names
    pairs = []
    for spec in var_specs:
        pairs.append(spec["short"].encode("ascii") + b"=" + spec["name"].encode(py_enc))
    ln_payload = b"\t".join(pairs)
    out.extend(rec7(13, 1, len(ln_payload), ln_payload))

    # Record 7 subtype 20: character encoding
    if include_enc_record:
        eb = enc_label.encode("ascii")
        out.extend(rec7(20, 1, len(eb), eb))

    # Record 999: end of dictionary
    out.extend(struct.pack(endian + "ii", 999, 0))

    # Data section
    if compression == 0:
        for row in rows:
            for val, spec in zip(row, var_specs):
                if spec["width"] == 0:
                    fv = SPSS_SYSMIS if (val is None or (isinstance(val, float) and math.isnan(val))) else float(val)
                    out.extend(struct.pack(endian + "d", fv))
                else:
                    w = spec["width"]
                    elems = (w + 7) // 8
                    raw = _pad(str(val or "").encode(py_enc, errors="replace"), elems * 8, b" ")
                    out.extend(raw)
    elif compression == 1:
        out.extend(_bytecode_encode(rows, var_specs, py_enc, endian=endian, bias=bias))
    elif compression == 2:
        stream = _bytecode_encode(rows, var_specs, py_enc, endian=endian, bias=bias)
        out.extend(_wrap_zlib(stream, len(out), endian=endian, bias=bias))
    else:
        raise ValueError(f"bad compression {compression}")

    path.write_bytes(bytes(out))
    verify_file(path)
    return path


# ---------------------------------------------------------------------------
# Spec-compliant portable (.por) builder for rich .por features (missing values,
# ranges, value labels, weights, documents) that pyreadstat.write_por omits.
# ---------------------------------------------------------------------------

POR_TABLE = (
    "0000000000000000000000000000000000000000000000000000000000000000"
    "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz ."
    "<(+|&[]!$*);^-/|,%_>?`:#@'=\"000000~-0000123456789000-()0{}\\00000"
    "0000000000000000000000000000000000000000000000000000000000000000"
)
assert len(POR_TABLE) == 256


def _b30_uint(n: int) -> str:
    digits = "0123456789ABCDEFGHIJKLMNOPQRST"
    if n == 0:
        return "0"
    out = []
    while n > 0:
        out.append(digits[n % 30])
        n //= 30
    return "".join(reversed(out))


def _b30_int(n: int) -> str:
    return ("-" + _b30_uint(-n)) if n < 0 else _b30_uint(n)


def _b30_float(v: float) -> str:
    if v is None or math.isnan(v) or not math.isfinite(v):
        return "*."
    if v == 0.0:
        return "0/"
    neg = v < 0.0
    a = abs(v)
    digits = "0123456789ABCDEFGHIJKLMNOPQRST"
    prefix = "-" if neg else ""
    if 1e-6 <= a < 1e12:
        ip = int(math.floor(a))
        frac = a - ip
        fdigs = []
        for _ in range(16):
            frac *= 30.0
            d = int(math.floor(frac))
            frac -= d
            fdigs.append(digits[d])
            if frac == 0.0:
                break
        while fdigs and fdigs[-1] == "0":
            fdigs.pop()
        body = _b30_uint(ip) + (("." + "".join(fdigs)) if fdigs else "")
        return prefix + body + "/"
    exp = int(math.floor(math.log(a) / math.log(30.0)))
    mant = a / (30.0**exp)
    ip = int(math.floor(mant))
    frac = mant - ip
    fdigs = []
    for _ in range(16):
        frac *= 30.0
        d = int(math.floor(frac))
        frac -= d
        fdigs.append(digits[d])
        if frac == 0.0:
            break
    while fdigs and fdigs[-1] == "0":
        fdigs.pop()
    exp_s = _b30_int(exp) if exp < 0 else ("+" + _b30_uint(exp))
    body = digits[ip] + (("." + "".join(fdigs)) if fdigs else "") + exp_s
    return prefix + body + "/"


def build_rich_por(
    path: Path,
    var_specs: list[dict[str, Any]],
    rows: list[list[Any]],
    *,
    file_label: str = "",
    weight_var: str | None = None,
    value_labels: list[tuple[list[str], dict[Any, str]]] | None = None,
    documents: list[str] | None = None,
) -> Path:
    buf = bytearray()

    def raw(b: bytes) -> None:
        buf.extend(b)

    def put_int(n: int) -> None:
        raw((_b30_int(n) + "/").encode("ascii"))

    def put_str(s: str) -> None:
        b = s.encode("ascii", errors="replace")
        put_int(len(b))
        raw(b)

    def put_f(v: float) -> None:
        raw(_b30_float(v).encode("ascii"))

    # Vanity header (5 x 40 = 200 bytes); vanity[1][20..40] holds file_label
    v0 = b"ASCII SPSS PORT FILE                    "
    v1 = b"ASCII SPSS PORT FILE" + _pad(file_label.encode("ascii", errors="replace"), 20)
    raw(v0 + v1 + v0 + v0 + v0)
    raw(POR_TABLE.encode("ascii"))
    raw(b"SPSSPORT")
    raw(b"A")
    put_str("20261202")
    put_str("120000")
    raw(b"1")
    put_str("stubhead-m4")
    raw(b"4")
    put_int(len(var_specs))
    raw(b"5")
    put_int(11)
    if weight_var:
        raw(b"6")
        put_str(weight_var)

    for spec in var_specs:
        w = spec["width"]
        raw(b"7")
        put_int(w)
        put_str(spec["name"])
        fc, fw, fd = spec.get("format", (5, 8, 2) if w == 0 else (1, w, 0))
        for _ in range(2):
            put_int(fc)
            put_int(fw)
            put_int(fd)
        # Missing specifications: range tags (9/A/B) precede discrete tag (8) per SPSS/ReadStat
        if "missing_lo" in spec:
            raw(b"9")
            put_f(float(spec["missing_lo"]))
        if "missing_hi" in spec:
            raw(b"A")
            put_f(float(spec["missing_hi"]))
        if "missing_range" in spec:
            lo, hi = spec["missing_range"]
            raw(b"B")
            put_f(float(lo))
            put_f(float(hi))
        for m in spec.get("missing_discrete", []):
            raw(b"8")
            if w == 0:
                put_f(float(m))
            else:
                put_str(str(m).ljust(min(w, 8))[: min(w, 8)])
        if spec.get("label"):
            raw(b"C")
            put_str(spec["label"])

    if value_labels:
        for names, mapping in value_labels:
            raw(b"D")
            put_int(len(names))
            for nm in names:
                put_str(nm)
            put_int(len(mapping))
            vspec = next(s for s in var_specs if s["name"] == names[0])
            for k, lbl in mapping.items():
                if vspec["width"] == 0:
                    put_f(float(k))
                else:
                    put_str(str(k).ljust(vspec["width"])[: vspec["width"]])
                put_str(lbl)

    if documents:
        raw(b"E")
        put_int(len(documents))
        for line in documents:
            put_str(line)

    raw(b"F")
    for row in rows:
        for val, spec in zip(row, var_specs):
            w = spec["width"]
            if w == 0:
                put_f(float("nan") if val is None else float(val))
            else:
                s = str(val or "").ljust(w)[:w]
                put_str(s)

    # Wrap to 80 columns with CRLF and pad last line with Z
    rem = len(buf) % 80
    pad_z = 80 - rem if rem != 0 else 80
    buf.extend(b"Z" * pad_z)
    wrapped = bytearray()
    for i in range(0, len(buf), 80):
        wrapped.extend(buf[i : i + 80])
        wrapped.extend(b"\r\n")
    path.write_bytes(bytes(wrapped))
    verify_file(path)
    return path


# ---------------------------------------------------------------------------
# Corpus matrix generators
# ---------------------------------------------------------------------------


def gen_shapes(rng: np.random.Generator, created: list[Path]) -> None:
    # 1. 0 rows across uncomp, bytecode, zsav, por
    df0 = pd.DataFrame(
        {
            "id": pd.Series([], dtype="float64"),
            "score": pd.Series([], dtype="float64"),
            "label_s": pd.Series([], dtype="object"),
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df0,
                OUT_DIR / f"01_shape_0rows_{tag}{ext}",
                file_label="Empty 0-row dataset",
                column_labels={"id": "Identifier", "score": "Score", "label_s": "Text"},
                **kw,
            )
        )
    created.append(
        write_por_checked(
            df0.rename(columns={"id": "ID", "score": "SCORE", "label_s": "LABELS"}),
            OUT_DIR / "01_shape_0rows.por",
            file_label="Empty POR",
            column_labels=["Identifier", "Score", "Text"],
        )
    )

    # 2. 1 row across uncomp, bytecode, zsav, por
    df1 = pd.DataFrame({"a": [42.5], "b": [-7.0], "c": ["single row"]})
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(df1, OUT_DIR / f"01_shape_1row_{tag}{ext}", **kw)
        )
    created.append(
        write_por_checked(
            df1.rename(columns={"a": "A", "b": "B", "c": "C"}),
            OUT_DIR / "01_shape_1row.por",
            file_label="One Row POR",
        )
    )

    # 3. 100 rows across uncomp, bytecode, zsav, por
    n = 100
    df100 = pd.DataFrame(
        {
            "id": np.arange(1, n + 1, dtype="float64"),
            "x": rng.normal(50.0, 12.5, size=n).round(4),
            "flag": rng.choice([0.0, 1.0, np.nan], size=n),
            "grp": rng.choice(["north", "south", "east", "west", ""], size=n),
            "comment": [f"row-{i:03d}-text" for i in range(n)],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(df100, OUT_DIR / f"01_shape_100rows_{tag}{ext}", **kw)
        )
    created.append(
        write_por_checked(
            df100.rename(columns={c: c.upper() for c in df100.columns}),
            OUT_DIR / "01_shape_100rows.por",
            file_label="100 Rows POR",
        )
    )

    # 4. 10,000 rows (numeric + string, across uncomp, bytecode, zsav)
    n10k = 10_000
    df10k = pd.DataFrame(
        {
            "case_id": np.arange(1, n10k + 1, dtype="float64"),
            "small_int": rng.integers(-99, 152, size=n10k).astype("float64"),
            "metric": rng.normal(0.0, 1000.0, size=n10k).round(3),
            "cat": rng.choice(["A", "B", "C", "D", ""], size=n10k),
        }
    )
    df10k.loc[df10k["case_id"] % 97 == 0, "metric"] = np.nan
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(df10k, OUT_DIR / f"01_shape_10k_{tag}{ext}", **kw)
        )

    # 5. 10,000 rows wide-ish bytecode + zsav with repeating blocks (multi-zblock stress)
    df10k_str = pd.DataFrame(
        {
            "k": np.arange(n10k, dtype="float64"),
            "s1": [f"item_{i % 200:04d}_" + "x" * 24 for i in range(n10k)],
            "s2": ["" if i % 5 == 0 else f"val_{i:05d}" for i in range(n10k)],
            "v": np.where(np.arange(n10k) % 13 == 0, np.nan, np.arange(n10k) * 0.25),
        }
    )
    for tag, ext, kw in MODES[1:]:
        created.append(
            write_sav_checked(df10k_str, OUT_DIR / f"01_shape_10k_str_{tag}{ext}", **kw)
        )

    # 6. 200+ wide variables (210, 260, 300 vars mixed numeric & string)
    for ncols in (210, 260, 300):
        cols = {}
        for j in range(ncols):
            if j % 5 == 0:
                cols[f"str_col_{j:03d}"] = [f"s{j}_{r}" for r in range(20)]
            else:
                vals = rng.normal(j, 1.0, size=20).round(2)
                vals[j % 20] = np.nan
                cols[f"num_col_{j:03d}"] = vals
        dfw = pd.DataFrame(cols)
        for tag, ext, kw in MODES:
            created.append(
                write_sav_checked(
                    dfw, OUT_DIR / f"01_shape_wide_{ncols}v_{tag}{ext}", **kw
                )
            )


def gen_encodings(created: list[Path]) -> None:
    # UTF-8 scripts across uncomp, bytecode, zsav
    utf8_sets = [
        (
            "emoji",
            "Emoji Survey 🚀📊",
            ["Hello 👋🌍", "Stats 📈📉", "Coffee ☕🍰", "Flags 🇬🇧🇯🇵", ""],
            {"mood": "Respondent mood 😊", "note_txt": "Free text 📝"},
            {"mood": {1.0: "Happy 😄", 2.0: "Neutral 😐", 3.0: "Sad 😢"}},
            ["Survey note with emoji 🎯", "Second line ✅"],
        ),
        (
            "cjk",
            "中文日本語한국어テスト",
            ["北京上海深圳", "東京大阪京都", "서울부산인천", "混合CJK文字123", ""],
            {"mood": "满意度调查", "note_txt": "自由回答欄・자유의견"},
            {"mood": {1.0: "非常满意", 2.0: "普通", 3.0: "불만족"}},
            ["日本語のノート行", "中文备注信息"],
        ),
        (
            "euro",
            "Enquête Européenne — Straße & Łódź",
            ["Café résumé naïve", "Übergrößenträger ß", "Zażółć gęślą jaźń", "Ångström øresund ç", "Şehir ğüşıöç"],
            {"mood": "Évaluation générale", "note_txt": "Commentaire détaillé"},
            {"mood": {1.0: "Très bien", 2.0: "Moyen", 3.0: "Médiocre"}},
            ["Note avec accents: éèêëàâäîïôöùûüç"],
        ),
        (
            "cyrillic",
            "Опрос пользователей — Кириллица",
            ["Привет мир", "Статистика данных", "Київ Харків Одеса", "Ёжик в тумане", ""],
            {"mood": "Оценка качества", "note_txt": "Комментарий респондента"},
            {"mood": {1.0: "Отлично", 2.0: "Хорошо", 3.0: "Плохо"}},
            ["Примечание на русском языке"],
        ),
        (
            "arabic",
            "استبيان المستخدمين بالعربية",
            ["مرحبا بالعالم", "تحليل البيانات", "القاهرة الرياض دبي", "اختبار النص 123", ""],
            {"mood": "مستوى الرضا", "note_txt": "ملاحظات إضافية"},
            {"mood": {1.0: "ممتاز", 2.0: "جيد", 3.0: "ضعيف"}},
            ["ملاحظة باللغة العربية"],
        ),
        (
            "greek",
            "Ελληνική Έρευνα Δεδομένων",
            ["Καλημέρα κόσμε", "Αθήνα Θεσσαλονίκη", "Στατιστική ανάλυση", "αβγδεζηθικλμνξοπρστυφχψω", ""],
            {"mood": "Βαθμολογία α-ω", "note_txt": "Σχόλια συμμετέχοντα"},
            {"mood": {1.0: "Άριστα", 2.0: "Καλά", 3.0: "Μέτρια"}},
            ["Σημείωση στα Ελληνικά"],
        ),
        (
            "multilingual",
            "Global 🌍 Café 東京 Привет مرحبا Ελλάδα",
            ["English + Café", "東京 + 서울", "Привет + Ελλάδα", "مرحبا + 🚀", "ÆØÅ ß ñ ç"],
            {"mood": "Global score 🌐", "note_txt": "Multilingual text 語"},
            {"mood": {1.0: "Oui / はい / Да", 2.0: "Non / いいえ / Нет", 3.0: "N/A 🤷"}},
            ["Line 1: Café 東京", "Line 2: Привет مرحبا Ελλάδα 🚀"],
        ),
    ]
    for name, flabel, texts, col_labels, vlabels, notes in utf8_sets:
        df = pd.DataFrame(
            {
                "mood": [1.0, 2.0, 3.0, np.nan, 1.0],
                "note_txt": texts,
            }
        )
        for tag, ext, kw in MODES:
            created.append(
                write_sav_checked(
                    df,
                    OUT_DIR / f"02_enc_utf8_{name}_{tag}{ext}",
                    file_label=flabel,
                    column_labels=col_labels,
                    variable_value_labels=vlabels,
                    note=notes,
                    **kw,
                )
            )

    # WINDOWS-1252 (with subtype 20 and codepage-only, across uncomp/bytecode/zsav)
    cp1252_vars = [
        {"short": "ID", "name": "respondent_id", "width": 0, "label": "Numéro d'ordre — €", "measure": "scale", "alignment": "right"},
        {"short": "CITY", "name": "city_name", "width": 24, "label": "Ville / Straße „quote“", "measure": "nominal", "alignment": "left"},
        {"short": "NOTE", "name": "short_note", "width": 32, "label": "Remarque © ™ £", "measure": "nominal", "alignment": "center"},
    ]
    cp1252_rows = [
        [1.0, "München", "Prix: 12,50 € — ok"],
        [2.0, "Zürich", "„Schön“ & naïve"],
        [3.0, "São Paulo", "Café crème £5"],
        [float("nan"), "Ålborg", "Brand™ ©2026"],
        [5.0, "", ""],
    ]
    cp1252_vl = [([0], {1.0: "Premier €", 2.0: "Deuxième —", 5.0: "Cinquième ™"})]
    for comp, tag, ext in [(0, "uncomp", ".sav"), (1, "bytecode", ".sav"), (2, "zsav", ".zsav")]:
        created.append(
            build_binary_sav(
                OUT_DIR / f"02_enc_win1252_{tag}{ext}",
                cp1252_vars,
                cp1252_rows,
                compression=comp,
                encoding="WINDOWS-1252",
                codepage=1252,
                include_enc_record=True,
                file_label="Enquête CP1252 € — „test“",
                documents=["Ligne 1: Café € ™", "Ligne 2: Straße über"],
                shared_value_labels=cp1252_vl,
            )
        )
    created.append(
        build_binary_sav(
            OUT_DIR / "02_enc_win1252_codepage_only.sav",
            cp1252_vars,
            cp1252_rows,
            compression=1,
            encoding="WINDOWS-1252",
            codepage=1252,
            include_enc_record=False,
            file_label="CP1252 codepage only €",
            shared_value_labels=cp1252_vl,
        )
    )

    # ISO-8859-1 (Latin-1)
    latin1_vars = [
        {"short": "CODE", "name": "region_code", "width": 0, "label": "Código de región §", "measure": "ordinal", "alignment": "right"},
        {"short": "TOWN", "name": "town_label", "width": 20, "label": "Población / Bær", "measure": "nominal", "alignment": "left"},
    ]
    latin1_rows = [
        [1.0, "A Coruña"],
        [2.0, "Reykjavík þ"],
        [3.0, "Malmö øresund"],
        [4.0, "Straße ß £ ¥"],
        [float("nan"), ""],
    ]
    latin1_vl = [([0], {1.0: "España", 2.0: "Ísland", 3.0: "Sverige", 4.0: "Österreich"})]
    for comp, tag, ext in [(0, "uncomp", ".sav"), (1, "bytecode", ".sav"), (2, "zsav", ".zsav")]:
        created.append(
            build_binary_sav(
                OUT_DIR / f"02_enc_iso8859_1_{tag}{ext}",
                latin1_vars,
                latin1_rows,
                compression=comp,
                encoding="ISO-8859-1",
                codepage=28591,
                include_enc_record=True,
                file_label="Latin-1 ISO-8859-1 © § £",
                documents=["Latin-1 note: àáâãäåçèéêë"],
                shared_value_labels=latin1_vl,
            )
        )
    created.append(
        build_binary_sav(
            OUT_DIR / "02_enc_iso8859_1_codepage_only.sav",
            latin1_vars,
            latin1_rows,
            compression=0,
            encoding="ISO-8859-1",
            codepage=28591,
            include_enc_record=False,
            file_label="Latin-1 codepage only £",
            shared_value_labels=latin1_vl,
        )
    )

    # US-ASCII
    ascii_vars = [
        {"short": "X", "name": "ascii_num", "width": 0, "label": "Plain ASCII numeric", "measure": "scale", "alignment": "right"},
        {"short": "S", "name": "ascii_str", "width": 16, "label": "Plain ASCII string", "measure": "nominal", "alignment": "left"},
    ]
    ascii_rows = [[1.0, "ALPHA"], [2.0, "BETA-123"], [3.0, "gamma_ok"], [float("nan"), ""]]
    for comp, tag, ext in [(0, "uncomp", ".sav"), (1, "bytecode", ".sav"), (2, "zsav", ".zsav")]:
        created.append(
            build_binary_sav(
                OUT_DIR / f"02_enc_ascii_{tag}{ext}",
                ascii_vars,
                ascii_rows,
                compression=comp,
                encoding="US-ASCII",
                codepage=20127,
                include_enc_record=True,
                file_label="US-ASCII dataset",
                documents=["Pure 7-bit ASCII document"],
            )
        )


def gen_long_names(created: list[Path]) -> None:
    # 1. Exact 64-byte names, mixed case, colliding 8-char prefixes, legal special chars
    cols: dict[str, Any] = {
        "a" * 64: [1.0, 2.0, 3.0],
        "MixedCase_Variable_Name_With_Exactly_SixtyFour_Characters_123456": [4.0, 5.0, 6.0],
        "var_at@sign": [7.0, 8.0, 9.0],
        "var_hash#tag": [10.0, 11.0, 12.0],
        "var_dollar$usd": [13.0, 14.0, 15.0],
        "var_dot.sub.1": [16.0, 17.0, 18.0],
        "q1_a#2$b@c_d": ["x", "y", "z"],
    }
    for k in range(1, 21):
        cols[f"sameprefix_long_variable_{k:02d}"] = [float(k), float(k + 1), float(k + 2)]
    df = pd.DataFrame(cols)
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(df, OUT_DIR / f"03_names_long_special_{tag}{ext}", **kw)
        )

    # 2. Unicode variable names (UTF-8 European, Greek, Cyrillic, CJK up to 64 bytes)
    df_uni = pd.DataFrame(
        {
            "café_résumé_année": [1.0, 2.0],
            "größe_straße_über": [3.0, 4.0],
            "αβγ_δελτα_1": [5.0, 6.0],
            "переменная_номер_один": [7.0, 8.0],
            "变量名称_测试_01": ["值一", "值二"],
            "日本語の変数名": ["あいう", "えお"],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(df_uni, OUT_DIR / f"03_names_unicode_{tag}{ext}", **kw)
        )

    # 3. Leading @ plus interior @ / # / $ variable names via binary builder
    lead_vars = [
        {"short": "@AT1", "name": "@leading_at_var", "width": 0, "label": "Starts with @"},
        {"short": "@AT2", "name": "@leading_at_hash#1", "width": 0, "label": "Starts with @ and has #"},
        {"short": "@AT3", "name": "@leading_at_dollar$2", "width": 0, "label": "Starts with @ and has $"},
        {"short": "@STR1", "name": "@leading_at_str_#$_3", "width": 12, "label": "String @ # $"},
    ]
    lead_rows = [[1.0, 2.0, 3.0, "hello"], [4.0, 5.0, 6.0, "world"]]
    for comp, tag, ext in [(0, "uncomp", ".sav"), (1, "bytecode", ".sav"), (2, "zsav", ".zsav")]:
        created.append(
            build_binary_sav(
                OUT_DIR / f"03_names_leading_special_{tag}{ext}",
                lead_vars,
                lead_rows,
                compression=comp,
                encoding="UTF-8",
                codepage=65001,
                file_label="Leading @ # $ names",
            )
        )


def gen_vls(created: list[Path]) -> None:
    # 1. Exact boundary widths (255, 256, 300, 504, 510, 512, 768) with non-repeating patterns
    widths_a = [255, 256, 300, 504, 510, 512, 768]
    data_a: dict[str, Any] = {"lead_num": [1.0, 2.0, 3.0, 4.0, 5.0]}
    for idx, w in enumerate(widths_a):
        data_a[f"vls_{w}"] = [
            make_indexed_str(w, idx),
            make_indexed_str(w - 1, idx + 1),
            make_indexed_str(min(252, w), idx + 2),
            "",
            make_indexed_str(w, idx + 3),
        ]
        data_a[f"num_after_{w}"] = [float(idx * 10 + r) for r in range(5)]
    df_a = pd.DataFrame(data_a)
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(df_a, OUT_DIR / f"04_vls_boundaries_{tag}{ext}", **kw)
        )

    # 2. Large VLS widths (1024, 2048, 4096) interleaved with numerics & short strings
    widths_b = [1024, 2048, 4096]
    data_b: dict[str, Any] = {"id": [10.0, 20.0, 30.0, 40.0]}
    for idx, w in enumerate(widths_b):
        data_b[f"wide_{w}"] = [
            make_indexed_str(w, idx * 5),
            make_indexed_str(w // 2 + 13, idx * 5 + 1),
            "short",
            make_indexed_str(w, idx * 5 + 2),
        ]
        data_b[f"short_after_{w}"] = ["aa", "bb", "", "dd"]
    data_b["tail_num"] = [99.5, -12.25, np.nan, 0.0]
    df_b = pd.DataFrame(data_b)
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(df_b, OUT_DIR / f"04_vls_large_{tag}{ext}", **kw)
        )

    # 3. UTF-8 multi-byte VLS crossing 252/255/504/510 byte boundaries
    df_utf8 = pd.DataFrame(
        {
            "id": [1.0, 2.0, 3.0],
            "vls_euro_300": [
                make_utf8_boundary_str(300, "éüñß"),
                make_utf8_boundary_str(255, "çöø"),
                "plain",
            ],
            "vls_cjk_600": [
                make_utf8_boundary_str(600, "日本語漢字"),
                make_utf8_boundary_str(260, "中文测试"),
                "",
            ],
            "vls_emoji_1024": [
                make_utf8_boundary_str(1024, "🚀📊🎉"),
                make_utf8_boundary_str(520, "☕🌍"),
                "ok",
            ],
            "sentinel": [111.0, 222.0, 333.0],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(df_utf8, OUT_DIR / f"04_vls_utf8_{tag}{ext}", **kw)
        )

    # 4. VLS with value labels (subtype 21) and missing values (subtype 22)
    val_a = make_indexed_str(300, 11)
    val_b = make_indexed_str(300, 22)
    val_c = make_indexed_str(600, 33)
    df_vl = pd.DataFrame(
        {
            "vls_300": [val_a, val_b, "MISS1", "MISS2", ""],
            "vls_600": [val_c, "NA", "REFUSED", "DK", val_c],
            "check_num": [1.0, 2.0, 3.0, 4.0, 5.0],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df_vl,
                OUT_DIR / f"04_vls_labels_missing_{tag}{ext}",
                variable_value_labels={
                    "vls_300": {val_a: "Pattern A", val_b: "Pattern B", "MISS1": "Missing 1"},
                    "vls_600": {val_c: "Long pattern C", "NA": "Not applicable"},
                },
                missing_ranges={
                    "vls_300": ["MISS1", "MISS2"],
                    "vls_600": ["NA", "REFUSED", "DK"],
                },
                **kw,
            )
        )

    # 5. Single VLS width 256, 512, 1024, 2048, 4096 standalone zsav/bytecode/uncomp mix
    for w, (tag, ext, kw) in zip(
        [256, 512, 1024, 2048, 4096],
        [MODES[0], MODES[1], MODES[2], MODES[1], MODES[2]],
    ):
        df_s = pd.DataFrame(
            {
                "row": [1.0, 2.0, 3.0, 4.0],
                "payload": [
                    make_indexed_str(w, w),
                    " " * 10 + make_indexed_str(w - 20, w + 1),
                    "",
                    make_indexed_str(w, w + 2),
                ],
                "after": [7.5, 8.5, 9.5, 10.5],
            }
        )
        created.append(
            write_sav_checked(df_s, OUT_DIR / f"04_vls_solo_{w}_{tag}{ext}", **kw)
        )


def gen_missing_values(created: list[Path]) -> None:
    # 1. Numeric discrete: 1, 2, 3 values (negative, zero, fractional, large)
    df_disc = pd.DataFrame(
        {
            "m1": [1.0, 2.0, -9.0, np.nan, 3.0],
            "m2": [0.0, 1.0, 98.0, 99.0, 2.0],
            "m3": [-1.0, -2.5, 0.0, 999999.0, 42.0],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df_disc,
                OUT_DIR / f"05_miss_discrete_{tag}{ext}",
                missing_ranges={
                    "m1": [-9.0],
                    "m2": [98.0, 99.0],
                    "m3": [-2.5, 0.0, 999999.0],
                },
                **kw,
            )
        )

    # 2. Numeric ranges: finite, LO THRU -1, 90 THRU HI, LO THRU 0, 0 THRU HI
    df_rng = pd.DataFrame(
        {
            "r_finite": [-50.0, -10.0, 0.0, 10.0, 50.0],
            "r_lo": [-1000.0, -1.0, -0.5, 0.0, 5.0],
            "r_hi": [10.0, 89.9, 90.0, 500.0, np.nan],
            "r_lo0": [-5.0, 0.0, 1.0, 2.0, 3.0],
            "r_hi0": [-5.0, -1.0, 0.0, 1.0, 2.0],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df_rng,
                OUT_DIR / f"05_miss_ranges_{tag}{ext}",
                missing_ranges={
                    "r_finite": [{"lo": -99.0, "hi": -1.0}],
                    "r_lo": [{"lo": -np.inf, "hi": -1.0}],
                    "r_hi": [{"lo": 90.0, "hi": np.inf}],
                    "r_lo0": [{"lo": -np.inf, "hi": 0.0}],
                    "r_hi0": [{"lo": 0.0, "hi": np.inf}],
                },
                **kw,
            )
        )

    # 3. Range + 1 discrete value (finite, LO THRU, THRU HI)
    df_rp = pd.DataFrame(
        {
            "rp_fin": [-50.0, -1.0, 5.0, 999.0, np.nan],
            "rp_lo": [-500.0, -1.0, 10.0, 99.0, 20.0],
            "rp_hi": [-9.0, 10.0, 90.0, 120.0, 50.0],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df_rp,
                OUT_DIR / f"05_miss_range_plus_{tag}{ext}",
                missing_ranges={
                    "rp_fin": [{"lo": -99.0, "hi": -1.0}, 999.0],
                    "rp_lo": [{"lo": -np.inf, "hi": -1.0}, 99.0],
                    "rp_hi": [{"lo": 90.0, "hi": np.inf}, -9.0],
                },
                **kw,
            )
        )

    # 4. String discrete missing values: short (A4, A8) and long (A16, A64) with 1, 2, 3 values
    df_str = pd.DataFrame(
        {
            "s4_1": ["ok", "NA", "yes", "no"],
            "s8_2": ["valid", "MISS", "REFUSED", ""],
            "s8_3": ["a", "X", "Y", "Z"],
            "s16_1": ["regular_value_16", "NA", "another_ok_val", ""],
            "s16_3": ["long_string_val1", "DK", "REF", "NA"],
            "s64_2": ["x" * 50, "MISSING", "UNKNOWN", "y" * 40],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df_str,
                OUT_DIR / f"05_miss_strings_{tag}{ext}",
                missing_ranges={
                    "s4_1": ["NA"],
                    "s8_2": ["MISS", "REFUSED"],
                    "s8_3": ["X", "Y", "Z"],
                    "s16_1": ["NA"],
                    "s16_3": ["DK", "REF", "NA"],
                    "s64_2": ["MISSING", "UNKNOWN"],
                },
                **kw,
            )
        )

    # 5. All-missing columns (all NaN numeric, all empty string, all user-missing)
    df_all = pd.DataFrame(
        {
            "all_sysmis": [np.nan, np.nan, np.nan, np.nan, np.nan],
            "all_usermis": [-9.0, -9.0, -8.0, -9.0, -8.0],
            "all_empty_str": ["", "", "", "", ""],
            "mixed_sysmis": [1.0, np.nan, 2.0, np.nan, 3.0],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df_all,
                OUT_DIR / f"05_miss_all_missing_{tag}{ext}",
                missing_ranges={"all_usermis": [-9.0, -8.0]},
                **kw,
            )
        )


def gen_formats(created: list[Path]) -> None:
    # 1. All numeric & string display formats
    df_num_fmt = pd.DataFrame(
        {
            "f_plain": [1.23, -456.78, 0.0, np.nan],
            "f_int": [1.0, 200.0, -300.0, 4000.0],
            "comma_v": [12345.67, -987654.32, 0.5, np.nan],
            "dot_v": [12345.67, -987654.32, 0.5, 100.0],
            "dollar_v": [99.95, 1234567.89, -42.10, 0.0],
            "pct_v": [0.125, 0.999, 1.5, 0.0],
            "sci_v": [1.234e-12, -9.876e24, 3.14159, 0.0],
            "str_a1": ["A", "B", "C", ""],
            "str_a16": ["short", "sixteen_chars_16", "", "ok"],
        }
    )
    num_fmts = {
        "f_plain": "F8.2",
        "f_int": "F10.0",
        "comma_v": "COMMA14.2",
        "dot_v": "DOT14.2",
        "dollar_v": "DOLLAR14.2",
        "pct_v": "PCT8.2",
        "sci_v": "E14.4",
        "str_a1": "A1",
        "str_a16": "A16",
    }
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df_num_fmt,
                OUT_DIR / f"06_fmt_numeric_string_{tag}{ext}",
                variable_format=num_fmts,
                **kw,
            )
        )

    # 2. All SPSS date and time formats
    dates = [SPSS_2024_SEC, SPSS_1970_SEC, SPSS_1900_SEC, np.nan]
    times = [0.0, 3661.5, 86399.0, np.nan]
    dtimes = [0.0, 90061.25, 864000.0, np.nan]
    df_dt = pd.DataFrame(
        {
            "d_date": dates,
            "d_adate": dates,
            "d_edate": dates,
            "d_sdate": dates,
            "d_jdate": dates,
            "d_qyr": dates,
            "d_moyr": dates,
            "d_wkyr": dates,
            "d_datetime": dates,
            "t_time": times,
            "t_dtime": dtimes,
        }
    )
    dt_fmts = {
        "d_date": "DATE11",
        "d_adate": "ADATE10",
        "d_edate": "EDATE10",
        "d_sdate": "SDATE10",
        "d_jdate": "JDATE7",
        "d_qyr": "QYR6",
        "d_moyr": "MOYR6",
        "d_wkyr": "WKYR8",
        "d_datetime": "DATETIME20",
        "t_time": "TIME8",
        "t_dtime": "DTIME12",
    }
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df_dt,
                OUT_DIR / f"06_fmt_datetime_{tag}{ext}",
                variable_format=dt_fmts,
                **kw,
            )
        )

    # 3. Width/decimal variations (DATE9, DATETIME23.2, TIME11.2, DTIME14.2, QYR8, MOYR8, WKYR10, JDATE5, F16.6, E18.6, COMMA16.3, PCT6.1)
    df_dt2 = pd.DataFrame(
        {
            "d9": dates,
            "dt23": dates,
            "tm11": times,
            "dtm14": dtimes,
            "q8": dates,
            "m8": dates,
            "w10": dates,
            "j5": dates,
            "f16": [1.123456, -2.654321, 0.0, 99999.999999],
            "e18": [1e-50, -2.5e50, 0.0, 1.0],
            "c16": [1234567.891, -0.005, 0.0, 42.125],
            "p6": [0.5, 0.125, 1.0, 0.0],
        }
    )
    dt2_fmts = {
        "d9": "DATE9",
        "dt23": "DATETIME23.2",
        "tm11": "TIME11.2",
        "dtm14": "DTIME14.2",
        "q8": "QYR8",
        "m8": "MOYR8",
        "w10": "WKYR10",
        "j5": "JDATE5",
        "f16": "F16.6",
        "e18": "E18.6",
        "c16": "COMMA16.3",
        "p6": "PCT6.1",
    }
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df_dt2,
                OUT_DIR / f"06_fmt_variants_{tag}{ext}",
                variable_format=dt2_fmts,
                **kw,
            )
        )


def gen_metadata(created: list[Path]) -> None:
    # 1. Long variable labels (>120, >250, >400 chars), quotes, UTF-8, measures, display widths, file label, notes
    lbl_150 = "Long variable label exceeding 120 characters with 'single quotes' and \"double quotes\" — " + "detail " * 12
    lbl_300 = "Very long variable label over 250 characters: " + "segment_with_café_東京 " * 14
    df_m = pd.DataFrame(
        {
            "v_nom": [1.0, 2.0, 3.0, -1.5, 0.5],
            "v_ord": [1.0, 2.0, 3.0, 4.0, 5.0],
            "v_scl": [10.5, 20.25, 30.75, 40.0, np.nan],
            "v_str_short": ["A", "B", "C", "A", ""],
            "v_str_long": ["choice_one_long", "choice_two_long", "choice_three", "choice_one_long", ""],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df_m,
                OUT_DIR / f"07_meta_labels_measures_{tag}{ext}",
                file_label="Rich metadata test file — quotes 'a' \"b\" 2026",
                column_labels={
                    "v_nom": lbl_150,
                    "v_ord": lbl_300,
                    "v_scl": "Short scale label with \"quotes\" & 'apostrophe'",
                    "v_str_short": "Short string label",
                    "v_str_long": "Long string label (A16)",
                },
                variable_value_labels={
                    "v_nom": {
                        -1.5: "Negative fractional",
                        0.5: "Positive half",
                        1.0: "One",
                        2.0: "Two 'quoted'",
                        3.0: 'Three "quoted"',
                    },
                    "v_ord": {1.0: "Low", 2.0: "Mid-Low", 3.0: "Mid", 4.0: "Mid-High", 5.0: "High"},
                    "v_str_short": {"A": "Alpha", "B": "Beta", "C": "Gamma"},
                    "v_str_long": {
                        "choice_one_long": "First long option",
                        "choice_two_long": "Second long option",
                        "choice_three": "Third option",
                    },
                },
                variable_measure={
                    "v_nom": "nominal",
                    "v_ord": "ordinal",
                    "v_scl": "scale",
                    "v_str_short": "nominal",
                    "v_str_long": "ordinal",
                },
                variable_display_width={
                    "v_nom": 6,
                    "v_ord": 14,
                    "v_scl": 24,
                    "v_str_short": 4,
                    "v_str_long": 40,
                },
                note=[
                    "Document line 1: standard survey note",
                    "Document line 2: " + "x" * 60,
                    "Document line 3: UTF-8 café 東京 🚀",
                    "Document line 4: 'single' and \"double\" quotes",
                ],
                **kw,
            )
        )

    # 2. Large value-label set (60 labels on numeric + 30 on string)
    df_bigvl = pd.DataFrame(
        {
            "code": [float(i) for i in range(-10, 50)],
            "scode": [f"K{i:02d}" for i in range(60)],
        }
    )
    num_vl = {float(i): f"Numeric label for code {i}" for i in range(-10, 50)}
    str_vl = {f"K{i:02d}": f"String label for K{i:02d}" for i in range(30)}
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df_bigvl,
                OUT_DIR / f"07_meta_big_valuelabels_{tag}{ext}",
                variable_value_labels={"code": num_vl, "scode": str_vl},
                **kw,
            )
        )

    # 3. Shared value labels across multiple variables + explicit alignments (left/center/right) + case weight variable
    shared_vars = [
        {"short": "Q1", "name": "likert_q1", "width": 0, "label": "Question 1", "measure": "ordinal", "alignment": "left", "display_width": 10},
        {"short": "Q2", "name": "likert_q2", "width": 0, "label": "Question 2", "measure": "ordinal", "alignment": "center", "display_width": 12},
        {"short": "Q3", "name": "likert_q3", "width": 0, "label": "Question 3", "measure": "ordinal", "alignment": "right", "display_width": 14},
        {"short": "GRP", "name": "group_str", "width": 8, "label": "Group code", "measure": "nominal", "alignment": "center", "display_width": 9},
        {"short": "GRP2", "name": "group_str2", "width": 8, "label": "Group code 2", "measure": "nominal", "alignment": "right", "display_width": 11},
        {"short": "WT", "name": "sample_weight", "width": 0, "label": "Case weight", "measure": "scale", "alignment": "right", "display_width": 16},
    ]
    shared_rows = [
        [1.0, 2.0, 3.0, "G1", "G2", 1.25],
        [2.0, 3.0, 4.0, "G2", "G1", 0.75],
        [5.0, 1.0, 2.0, "G3", "G3", 2.50],
        [float("nan"), 4.0, 5.0, "G1", "", 1.00],
    ]
    shared_vl = [
        ([0, 1, 2], {1.0: "Strongly disagree", 2.0: "Disagree", 3.0: "Neutral", 4.0: "Agree", 5.0: "Strongly agree"}),
        ([3, 4], {"G1": "Control", "G2": "Treatment A", "G3": "Treatment B"}),
    ]
    for comp, tag, ext in [(0, "uncomp", ".sav"), (1, "bytecode", ".sav"), (2, "zsav", ".zsav")]:
        created.append(
            build_binary_sav(
                OUT_DIR / f"07_meta_shared_align_weight_{tag}{ext}",
                shared_vars,
                shared_rows,
                compression=comp,
                encoding="UTF-8",
                codepage=65001,
                file_label="Shared labels + alignments + weight",
                weight_var="sample_weight",
                documents=["Weighted survey with shared value labels"],
                shared_value_labels=shared_vl,
            )
        )

    # 4. Weight variable at index 0, and weight after multi-octet string variable, and omit-display (unknown measure/alignment)
    w0_vars = [
        {"short": "WT0", "name": "wt_first", "width": 0, "label": "Weight first", "measure": "scale", "alignment": "right"},
        {"short": "TXT", "name": "wide_text", "width": 40, "label": "Wide text", "measure": "nominal", "alignment": "left"},
        {"short": "VAL", "name": "outcome", "width": 0, "label": "Outcome", "measure": "scale", "alignment": "center"},
    ]
    w0_rows = [[1.5, "alpha text here", 10.0], [0.5, "beta text here", 20.0]]
    created.append(
        build_binary_sav(
            OUT_DIR / "07_meta_weight_first.sav",
            w0_vars,
            w0_rows,
            compression=1,
            encoding="UTF-8",
            codepage=65001,
            weight_var="wt_first",
        )
    )
    created.append(
        build_binary_sav(
            OUT_DIR / "07_meta_weight_after_str.zsav",
            w0_vars,
            w0_rows,
            compression=2,
            encoding="UTF-8",
            codepage=65001,
            weight_var="outcome",
        )
    )
    created.append(
        build_binary_sav(
            OUT_DIR / "07_meta_no_display_record.sav",
            w0_vars,
            w0_rows,
            compression=0,
            encoding="UTF-8",
            codepage=65001,
            omit_display=True,
        )
    )


def gen_portable(rng: np.random.Generator, created: list[Path]) -> None:
    # 1. pyreadstat.write_por: various string widths (A1, A8, A32, A100, A255)
    df_w = pd.DataFrame(
        {
            "ID": [1.0, 2.0, 3.0, 4.0],
            "S1": ["A", "B", "C", ""],
            "S8": ["abcdefgh", "xy", "", "12345678"],
            "S32": [make_indexed_str(32, 1), "mid", "", make_indexed_str(24, 2)],
            "S100": [make_indexed_str(100, 3), make_indexed_str(50, 4), "", make_indexed_str(100, 5)],
            "S255": [make_indexed_str(255, 6), make_indexed_str(128, 7), "", make_indexed_str(255, 8)],
        }
    )
    created.append(
        write_por_checked(
            df_w,
            OUT_DIR / "08_por_string_widths.por",
            file_label="POR String Widths",
            column_labels=["Row ID", "Width 1", "Width 8", "Width 32", "Width 100", "Width 255"],
        )
    )

    # 2. pyreadstat.write_por: all numeric & date/time formats
    dates = [SPSS_2024_SEC, SPSS_1970_SEC, SPSS_1900_SEC, np.nan]
    df_f = pd.DataFrame(
        {
            "VF": [1.25, -42.5, 0.0, np.nan],
            "VCOMMA": [12345.67, -9999.99, 0.0, 1.0],
            "VDOLLAR": [99.95, 1000.0, -5.5, 0.0],
            "VPCT": [0.25, 0.75, 1.0, 0.0],
            "VE": [1.5e-20, -2.5e20, 0.0, 3.14159],
            "VDATE": dates,
            "VADATE": dates,
            "VEDATE": dates,
            "VSDATE": dates,
            "VJDATE": dates,
            "VQYR": dates,
            "VMOYR": dates,
            "VWKYR": dates,
            "VDATETIM": dates,
            "VTIME": [0.0, 3661.0, 86399.0, np.nan],
            "VDTIME": [0.0, 90061.0, 864000.0, np.nan],
        }
    )
    created.append(
        write_por_checked(
            df_f,
            OUT_DIR / "08_por_formats_dates.por",
            file_label="POR Formats Dates",
            column_labels=[f"Label for {c}" for c in df_f.columns],
            variable_format={
                "VF": "F8.2",
                "VCOMMA": "COMMA12.2",
                "VDOLLAR": "DOLLAR12.2",
                "VPCT": "PCT8.2",
                "VE": "E14.4",
                "VDATE": "DATE11",
                "VADATE": "ADATE10",
                "VEDATE": "EDATE10",
                "VSDATE": "SDATE10",
                "VJDATE": "JDATE7",
                "VQYR": "QYR6",
                "VMOYR": "MOYR6",
                "VWKYR": "WKYR8",
                "VDATETIM": "DATETIME20",
                "VTIME": "TIME8",
                "VDTIME": "DTIME12",
            },
        )
    )

    # 3. pyreadstat.write_por: extreme numeric values
    df_ext = pd.DataFrame(
        {
            "ZERO": [0.0, -0.0, 1.0, -1.0, np.nan],
            "TINY": [1e-100, -1e-100, 1e-50, 1e-12, 1e-6],
            "HUGE": [1e100, -1e100, 1e50, 1e20, 1e12],
            "FRAC": [0.1, 1.0 / 3.0, math.pi, -123456.789012, 9007199254740991.0],
        }
    )
    created.append(
        write_por_checked(
            df_ext,
            OUT_DIR / "08_por_extreme_floats.por",
            file_label="POR Extreme Floats",
            column_labels=["Zeros", "Tiny values", "Huge values", "Fractions"],
        )
    )

    # 4. pyreadstat.write_por: 500 rows realistic table
    n = 500
    df_500 = pd.DataFrame(
        {
            "ID": np.arange(1, n + 1, dtype="float64"),
            "AGE": rng.integers(18, 90, size=n).astype("float64"),
            "INCOME": rng.normal(55000.0, 18000.0, size=n).round(2),
            "REGION": rng.choice(["NORTH", "SOUTH", "EAST", "WEST"], size=n),
            "COMMENT": [f"Case #{i} - ok" for i in range(n)],
        }
    )
    df_500.loc[df_500["ID"] % 25 == 0, "INCOME"] = np.nan
    created.append(
        write_por_checked(
            df_500,
            OUT_DIR / "08_por_500rows.por",
            file_label="500 Row Survey",
            column_labels=["Case ID", "Age in years", "Annual income", "Region", "Comment"],
        )
    )

    # 5. pyreadstat.write_por: long labels & quotes & punctuation
    df_lbl = pd.DataFrame(
        {
            "Q1": [1.0, 2.0, 3.0],
            "Q2": ["it's \"quoted\"", "slash/star*plus+minus-", "spaces   end"],
        }
    )
    created.append(
        write_por_checked(
            df_lbl,
            OUT_DIR / "08_por_quotes_labels.por",
            file_label="Quotes & Symbols",
            column_labels=[
                "A variable label with 'single' and \"double\" quotes and punctuation: ;:/?.,!",
                "String variable with punctuation and spaces",
            ],
        )
    )

    # 6. pyreadstat.write_por: all-missing & sparse
    df_sp = pd.DataFrame(
        {
            "ALLNAN": [np.nan, np.nan, np.nan, np.nan],
            "ALLEMP": ["", "", "", ""],
            "MIXED": [1.0, np.nan, -2.5, np.nan],
        }
    )
    created.append(
        write_por_checked(
            df_sp, OUT_DIR / "08_por_sparse_missing.por", file_label="Sparse POR"
        )
    )

    # 7. pyreadstat.write_por: wide (50 columns)
    df_pw = pd.DataFrame(
        {
            f"V{i:02d}": ([f"txt{i}_{r}" for r in range(15)] if i % 4 == 0 else [float(i + r * 0.5) for r in range(15)])
            for i in range(50)
        }
    )
    created.append(
        write_por_checked(
            df_pw, OUT_DIR / "08_por_wide_50v.por", file_label="Wide 50v POR"
        )
    )

    # 8. Rich .por files (missing values: discrete, LO THRU, THRU HI, finite range, range+discrete, string missing, value labels, weight, docs)
    created.append(
        build_rich_por(
            OUT_DIR / "08_por_rich_missing_discrete.por",
            [
                {"name": "M1", "width": 0, "label": "One discrete", "missing_discrete": [-9.0]},
                {"name": "M3", "width": 0, "label": "Three discrete", "missing_discrete": [-9.0, -8.0, 99.0]},
                {"name": "MS", "width": 6, "label": "String missing", "missing_discrete": ["NA", "DK"]},
            ],
            [
                [1.0, 2.0, "OK"],
                [-9.0, -8.0, "NA"],
                [3.0, 99.0, "DK"],
                [float("nan"), 4.0, "YES"],
            ],
            file_label="POR Discrete Miss",
        )
    )
    created.append(
        build_rich_por(
            OUT_DIR / "08_por_rich_missing_ranges.por",
            [
                {"name": "RLO", "width": 0, "label": "LO THRU -1", "missing_lo": -1.0},
                {"name": "RHI", "width": 0, "label": "90 THRU HI", "missing_hi": 90.0},
                {"name": "RFIN", "width": 0, "label": "-99 THRU -1", "missing_range": (-99.0, -1.0)},
                {"name": "RPLUS", "width": 0, "label": "Range plus discrete", "missing_range": (-99.0, -1.0), "missing_discrete": [999.0]},
            ],
            [
                [-50.0, 95.0, -10.0, -5.0],
                [-1.0, 90.0, -1.0, 999.0],
                [0.0, 89.0, 0.0, 12.0],
                [5.0, 10.0, 25.0, float("nan")],
            ],
            file_label="POR Missing Ranges",
        )
    )
    created.append(
        build_rich_por(
            OUT_DIR / "08_por_rich_labels_weight_docs.por",
            [
                {"name": "Q1", "width": 0, "label": "Item 1"},
                {"name": "Q2", "width": 0, "label": "Item 2"},
                {"name": "CAT", "width": 8, "label": "Category"},
                {"name": "WT", "width": 0, "label": "Weight"},
            ],
            [
                [1.0, 2.0, "ALPHA", 1.25],
                [2.0, 1.0, "BETA", 0.75],
                [3.0, 3.0, "GAMMA", 2.0],
            ],
            file_label="POR Labels Weight",
            weight_var="WT",
            value_labels=[
                (["Q1", "Q2"], {1.0: "Low", 2.0: "Medium", 3.0: "High"}),
                (["CAT"], {"ALPHA": "First", "BETA": "Second", "GAMMA": "Third"}),
            ],
            documents=["Portable doc line 1", "Portable doc line 2"],
        )
    )


def gen_extreme_numerics(created: list[Path]) -> None:
    # 1. Exact compression bias boundary integers (-105..155)
    vals = [float(i) for i in range(-105, 156)]
    df_bias = pd.DataFrame(
        {
            "bias_int": vals,
            "bias_half": [v + 0.5 for v in vals],
            "bias_neg": [-v for v in vals],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(df_bias, OUT_DIR / f"09_num_bias_boundary_{tag}{ext}", **kw)
        )

    # 2. Negative zero, very small, very large, subnormal-adjacent, precision boundaries
    df_ext = pd.DataFrame(
        {
            "zeros": [0.0, -0.0, 0.0, -0.0, 1.0, -1.0],
            "tiny": [1e-100, -1e-100, 1e-200, -1e-200, 1e-300, -1e-300],
            "huge": [1e100, -1e100, 1e200, -1e200, 1e300, -1e300],
            "max_safe": [
                9007199254740991.0,
                -9007199254740991.0,
                1e307,
                -1e307,
                2.2250738585072014e-308,
                -2.2250738585072014e-308,
            ],
            "frac": [
                0.1,
                0.2,
                0.3,
                1.0 / 3.0,
                math.pi,
                -math.e,
            ],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(df_ext, OUT_DIR / f"09_num_extremes_{tag}{ext}", **kw)
        )

    # 3. Interleaved NaN + bias boundary + extremes + strings in one stress file
    df_mix = pd.DataFrame(
        {
            "v1": [-100.0, -99.0, 0.0, -0.0, 151.0, 152.0, np.nan, 1e-100, 1e100, -1e100],
            "s1": ["", "        ", "a", "12345678", "123456789", "        x", "x        ", "café", "🚀", ""],
            "v2": [np.nan, 1.0 / 7.0, -99.5, 151.5, 251.0, -251.0, 1e-300, 1e300, 42.0, -42.0],
        }
    )
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(df_mix, OUT_DIR / f"09_num_mixed_stress_{tag}{ext}", **kw)
        )


def gen_advanced_edge_cases(rng: np.random.Generator, created: list[Path]) -> None:
    # 1. Big-endian uncompressed, bytecode, and zsav with labels, missing, docs, weight
    be_vars = [
        {"short": "ID", "name": "big_endian_id", "width": 0, "label": "Big-endian ID", "measure": "scale", "alignment": "right"},
        {"short": "SCORE", "name": "big_endian_score", "width": 0, "label": "Big-endian score", "measure": "ordinal", "alignment": "center"},
        {"short": "TXT", "name": "big_endian_text", "width": 20, "label": "Big-endian string", "measure": "nominal", "alignment": "left"},
    ]
    be_rows = [
        [1.0, 10.5, "big endian one"],
        [2.0, float("nan"), "café BE"],
        [3.0, -50.0, ""],
        [4.0, 151.0, "boundary"],
    ]
    be_vl = [([0], {1.0: "First", 2.0: "Second", 3.0: "Third", 4.0: "Fourth"})]
    for comp, tag, ext in [(0, "uncomp", ".sav"), (1, "bytecode", ".sav"), (2, "zsav", ".zsav")]:
        created.append(
            build_binary_sav(
                OUT_DIR / f"10_adv_big_endian_{tag}{ext}",
                be_vars,
                be_rows,
                compression=comp,
                encoding="UTF-8",
                codepage=65001,
                file_label=f"Big-endian {tag}",
                weight_var="big_endian_id",
                documents=["Big-endian doc 1", "Big-endian doc 2"],
                shared_value_labels=be_vl,
                endian=">",
            )
        )

    # 2. Non-100 compression bias (bias=50 and bias=200)
    bias_vars = [
        {"short": "A", "name": "alpha", "width": 0},
        {"short": "B", "name": "beta", "width": 12},
    ]
    bias_rows = [[float(i), f"row_{i}"] for i in range(-60, 60, 5)] + [[float("nan"), ""]]
    for bias in (50.0, 200.0):
        created.append(
            build_binary_sav(
                OUT_DIR / f"10_adv_bias_{int(bias)}_bytecode.sav",
                bias_vars,
                bias_rows,
                compression=1,
                encoding="UTF-8",
                codepage=65001,
                bias=bias,
                file_label=f"Bias {int(bias)}",
            )
        )

    # 3. Unknown header ncases = -1 across uncomp, bytecode, zsav
    for comp, tag, ext in [(0, "uncomp", ".sav"), (1, "bytecode", ".sav"), (2, "zsav", ".zsav")]:
        created.append(
            build_binary_sav(
                OUT_DIR / f"10_adv_unknown_ncases_{tag}{ext}",
                bias_vars,
                bias_rows,
                compression=comp,
                encoding="UTF-8",
                codepage=65001,
                unknown_ncases=True,
                file_label=f"Unknown ncases {tag}",
            )
        )

    # 4. Open-ended RangePlus in .por (LO THRU -1 + discrete 99; 90 THRU HI + discrete -9)
    created.append(
        build_rich_por(
            OUT_DIR / "10_adv_por_open_range_plus.por",
            [
                {"name": "LOPLUS", "width": 0, "label": "LO THRU -1 plus 99", "missing_lo": -1.0, "missing_discrete": [99.0]},
                {"name": "HIPLUS", "width": 0, "label": "90 THRU HI plus -9", "missing_hi": 90.0, "missing_discrete": [-9.0]},
                {"name": "S16", "width": 16, "label": "16-byte string"},
            ],
            [
                [-50.0, 95.0, "alpha"],
                [99.0, -9.0, "beta"],
                [10.0, 20.0, "gamma"],
                [float("nan"), 0.0, ""],
            ],
            file_label="POR Open RangePlus",
        )
    )

    # 5. 1,000-row .por
    n1k = 1000
    df1k = pd.DataFrame(
        {
            "ID": np.arange(1, n1k + 1, dtype="float64"),
            "VAL": rng.normal(100.0, 25.0, size=n1k).round(3),
            "TAG": rng.choice(["T1", "T2", "T3", "T4", ""], size=n1k),
        }
    )
    created.append(
        write_por_checked(df1k, OUT_DIR / "10_adv_por_1000rows.por", file_label="POR 1000 Rows")
    )

    # 6. 500 wide variables (.sav bytecode + .zsav)
    cols500 = {f"v_{i:03d}": [float(i + r) for r in range(10)] for i in range(500)}
    df500 = pd.DataFrame(cols500)
    for tag, ext, kw in MODES[1:]:
        created.append(
            write_sav_checked(df500, OUT_DIR / f"10_adv_wide_500v_{tag}{ext}", **kw)
        )

    # 7. 64-byte variable name + long string (width 24) + value labels + missing + 20 document lines
    long_col = "long_string_var_with_exact_64_byte_identifier_for_subtypes_21_22"
    assert len(long_col) == 64
    df64 = pd.DataFrame(
        {
            long_col: ["choice_alpha_24_bytes_ok", "choice_beta_24_bytes__ok", "MISS_VAL", "NA", ""],
            "score": [1.0, 2.0, 3.0, 4.0, np.nan],
        }
    )
    docs20 = [f"Document line {k:02d}: " + ("abcde" * 10) for k in range(1, 21)]
    for tag, ext, kw in MODES:
        created.append(
            write_sav_checked(
                df64,
                OUT_DIR / f"10_adv_64b_longstr_docs20_{tag}{ext}",
                file_label="64-byte long string + 20 docs",
                variable_value_labels={
                    long_col: {
                        "choice_alpha_24_bytes_ok": "Alpha 24",
                        "choice_beta_24_bytes__ok": "Beta 24",
                    }
                },
                missing_ranges={long_col: ["MISS_VAL", "NA"]},
                note=docs20,
                **kw,
            )
        )


def main() -> int:
    if OUT_DIR.exists():
        shutil.rmtree(OUT_DIR)
    OUT_DIR.mkdir(parents=True, exist_ok=True)

    rng = np.random.default_rng(20261202)
    created: list[Path] = []

    gen_shapes(rng, created)
    gen_encodings(created)
    gen_long_names(created)
    gen_vls(created)
    gen_missing_values(created)
    gen_formats(created)
    gen_metadata(created)
    gen_portable(rng, created)
    gen_extreme_numerics(created)
    gen_advanced_edge_cases(rng, created)

    by_ext: dict[str, int] = {}
    for p in created:
        ext = p.suffix.lower()
        by_ext[ext] = by_ext.get(ext, 0) + 1
    print(f"Generated and verified {len(created)} files in {OUT_DIR}: {dict(sorted(by_ext.items()))}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
