#!/usr/bin/env python3
"""Judge the Stubhead output engine: SPV write/read, XLSX and HTML export.

The judge drives `spvcli` (crates/output) as a black box:

  1. writes a multi-table document to `.spv`, then validates the Zip layout,
     structure XML and light-table headers against the format spec;
  2. reads the file back and compares headings, text, tables and footnotes;
  3. exports the same document to XLSX and re-opens it with openpyxl,
     checking cell types, values and number formats;
  4. renders HTML and checks escaping, headings and footnotes;
  5. feeds malformed zips/XML and truncated table members, requiring clean
     errors (no panics);
  6. imports PSPP's own `.spv` fixtures and round-trips them through our writer.

Output ends with a single JSON object: {judge, passed, total, metric}.
"""
from __future__ import annotations

import io
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path
from xml.etree import ElementTree as ET

BENCH = Path(__file__).resolve().parents[1]
REPO = BENCH.parent
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target-output"))
BIN = TARGET / "release" / "spvcli"

MANIFEST = "META-INF/MANIFEST.MF"
STRUCTURE_RE = re.compile(r"^outputViewer(\d+)(_heading)?\.xml$")
LIGHT_RE = re.compile(r"^\d+_lightTableData\.bin$")

checks: list[tuple[str, bool, str]] = []


def check(name: str, ok: bool, detail: str = "") -> bool:
    checks.append((name, bool(ok), detail if not ok else ""))
    return bool(ok)


def local(tag: str) -> str:
    return tag.rsplit("}", 1)[-1].rsplit(":", 1)[-1]


def run(*args: str) -> subprocess.CompletedProcess:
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
# Document fixture


MAIN_SPEC = {
    "items": [
        {
            "type": "heading",
            "label": "Descriptives & more",
            "command": "Descriptives",
            "level": 1,
        },
        {"type": "text", "text": "Table: Reading free-form data from INLINE."},
        {
            "type": "table",
            "title": "Descriptive Statistics",
            "columns": ["", "N", "Mean", "Std Dev"],
            "rows": [
                [
                    {"text": "score"},
                    {"num": 12, "decimals": 0},
                    {"num": 3.5, "decimals": 2},
                    {"num": -0.001, "decimals": 3},
                ],
                [{"text": "Valid N (listwise)"}, {"num": 12, "decimals": 0}],
                [
                    {"text": "hostile <script>alert(1)</script>"},
                    {"num": 0, "decimals": 0},
                    None,
                    None,
                ],
            ],
            "footnotes": ["a. measured in points.", "b. n = 12"],
        },
        {"type": "heading", "label": "Frequency Table", "level": 2},
        {
            "type": "table",
            "title": "Crosstab demo",
            "columns": ["A", "B", "C"],
            "rows": [
                [
                    {"num": 1, "decimals": 0},
                    {"text": "two & three"},
                    None,
                ],
                [
                    {"num": 2.5, "decimals": 1},
                    {"text": "unicode: héllo ✓"},
                    {"num": 42, "decimals": 0},
                ],
            ],
            "footnotes": [],
        },
        {"type": "pagebreak"},
        {"type": "text", "text": "after page break"},
        {"type": "heading", "label": "Second Section", "level": 1},
        {
            "type": "table",
            "title": "Ragged Table",
            "columns": ["Only"],
            "rows": [
                [{"num": 7, "decimals": 0}],
                [{"text": "six"}, {"num": 6, "decimals": 0}],
            ],
            "footnotes": ["c. last note"],
        },
        {"type": "table", "title": "Empty Table", "columns": [], "rows": []},
    ]
}


def canon_cell(cell):
    if cell is None:
        return None
    if "num" in cell:
        # JSON text round-trips through f64 parsing, which may move a value by
        # one ULP; compare at display precision (12 significant digits).
        value = float(f"{float(cell['num']):.12g}")
        return ("num", value, int(cell.get("decimals", 0)))
    if "text" in cell:
        return ("text", cell["text"])
    raise ValueError(f"bad cell {cell!r}")


def trim(row):
    end = len(row)
    while end and row[end - 1] is None:
        end -= 1
    return row[:end]


def canon_item(item):
    kind = item["type"]
    if kind == "heading":
        return ("heading", item["label"], item.get("command"), int(item["level"]))
    if kind == "text":
        return ("text", item["text"])
    if kind in ("page_break", "pagebreak"):
        return ("page_break",)
    if kind == "table":
        rows = [trim([canon_cell(c) for c in row]) for row in item["rows"]]
        columns = list(item["columns"])
        if rows:
            # A pivot table is rectangular: both a short header list and a
            # short row are padded to the grid width.
            width = max([len(columns), *(len(row) for row in rows)])
            columns = columns + [""] * (width - len(columns))
        return (
            "table",
            item["title"],
            tuple(columns),
            tuple(tuple(row) for row in rows),
            tuple(item.get("footnotes", [])),
        )
    raise ValueError(f"bad item type {kind!r}")


def canon(items):
    return [canon_item(item) for item in items]


def dump_spec(spec: dict, path: Path) -> None:
    path.write_text(json.dumps(spec, ensure_ascii=False), encoding="utf-8")


# ---------------------------------------------------------------------------
# SPV structural checks


def zip_is_valid(path: Path) -> tuple[bool, str, zipfile.ZipFile | None]:
    try:
        archive = zipfile.ZipFile(path)
        bad = archive.testzip()
        if bad is not None:
            return False, f"bad CRC in {bad}", None
        return True, "", archive
    except Exception as exc:  # noqa: BLE001
        return False, f"{type(exc).__name__}: {exc}", None


class LightCursor:
    """Independent reader for the light table grammar (spec section 4)."""

    def __init__(self, data: bytes):
        self.data = data
        self.pos = 0

    def take(self, n: int) -> bytes:
        if self.pos + n > len(self.data):
            raise ValueError(f"truncated at {self.pos}")
        out = self.data[self.pos : self.pos + n]
        self.pos += n
        return out

    def u8(self) -> int:
        return self.take(1)[0]

    def u32(self) -> int:
        return int.from_bytes(self.take(4), "little")

    def i32(self) -> int:
        return int.from_bytes(self.take(4), "little", signed=True)

    def be32(self) -> int:
        return int.from_bytes(self.take(4), "big")

    def f32(self) -> float:
        return struct.unpack("<f", self.take(4))[0]

    def f64(self) -> float:
        return struct.unpack("<d", self.take(8))[0]

    def string(self) -> str:
        n = self.u32()
        return self.take(n).decode("utf-8", "replace")

    def bestring(self) -> str:
        n = self.be32()
        return self.take(n).decode("utf-8", "replace")

    def skip(self, n: int) -> None:
        self.take(n)

    def value_mod(self) -> None:
        tag = self.u8()
        if tag == 0x58:
            return
        if tag != 0x31:
            raise ValueError(f"bad value modifier {tag:#04x} at {self.pos - 1}")
        nrefs = self.u32()
        self.skip(2 * nrefs)
        nsubs = self.u32()
        for _ in range(nsubs):
            self.string()
        size = self.u32()
        end = self.pos + size
        if end > len(self.data):
            raise ValueError("value modifier overruns member")
        template = self.u32()
        template_end = self.pos + template
        if template:
            inner = self.u32()
            self.skip(inner)
            tag = self.u8()
            if tag == 0x31:
                self.string()
            elif tag != 0x58:
                raise ValueError("bad template id")
        self.pos = template_end
        for _ in range(2):
            tag = self.u8()
            if tag == 0x31:
                if _ == 0:
                    for __ in range(4):
                        self.u8()
                    self.string()
                    self.string()
                    self.string()
                    self.u8()
                else:
                    self.u32()
                    self.u32()
                    self.f64()
                    for __ in range(4):
                        self.skip(2)
            elif tag != 0x58:
                raise ValueError("bad style pair")
        if self.pos > end:
            raise ValueError("style overruns value modifier")
        if self.pos != end:
            self.pos = end

    def value(self):
        for _ in range(4):
            if self.pos < len(self.data) and self.data[self.pos] == 0:
                self.pos += 1
            else:
                break
        tag = self.u8()
        if tag == 1:
            self.value_mod()
            fmt = self.u32()
            return ("num", fmt, self.f64())
        if tag == 2:
            self.value_mod()
            fmt = self.u32()
            x = self.f64()
            self.string()
            self.string()
            self.u8()
            return ("num", fmt, x)
        if tag == 3:
            local = self.string()
            self.value_mod()
            self.string()
            canonical = self.string()
            self.u8()
            return ("text", local or canonical)
        if tag == 4:
            self.value_mod()
            self.u32()
            self.string()
            self.string()
            self.u8()
            return ("text", self.string())
        if tag == 5:
            self.value_mod()
            self.string()
            self.string()
            self.u8()
            return ("text", "")
        if tag == 6:
            local = self.string()
            self.value_mod()
            self.string()
            canonical = self.string()
            return ("text", local or canonical)
        raise ValueError(f"unsupported value tag {tag:#04x} at {self.pos - 1}")

    def category(self, depth: int = 0):
        if depth > 64:
            raise ValueError("category tree too deep")
        self.value()
        b0, b1, b2 = self.u8(), self.u8(), self.u8()
        if b2 == 1:
            if b1 != 0:
                raise ValueError("bad group")
            self.u32()
            if self.u32() != 0xFFFFFFFF:
                raise ValueError("bad group marker")
            leaves = []
            for _ in range(self.u32()):
                leaves.extend(self.category(depth + 1))
            return leaves
        if (b0, b1, b2) != (0, 0, 0):
            raise ValueError("bad leaf")
        if self.u32() != 2:
            raise ValueError("bad leaf type")
        index = self.u32()
        self.u32()
        return [index]

    def table(self) -> dict:
        if self.take(2) != b"\x01\x00":
            raise ValueError("bad light member magic")
        version = self.u32()
        if version != 3:
            raise ValueError(f"version {version}")
        for _ in range(5):
            self.u8()
        self.u32()
        for _ in range(4):
            self.u32()
        table_id = int.from_bytes(self.take(8), "little")

        self.value()
        if self.pos < len(self.data) and self.data[self.pos] == 1:
            self.pos += 1
        self.value()
        if self.pos < len(self.data) and self.data[self.pos] == 1:
            self.pos += 1
        if self.u8() != 0x31:
            raise ValueError("missing user title")
        self.value()
        if self.pos < len(self.data) and self.data[self.pos] == 1:
            self.pos += 1
        for _ in range(2):
            tag = self.u8()
            if tag == 0x31:
                self.value()
            elif tag != 0x58:
                raise ValueError("bad corner/caption")

        footnotes = self.u32()
        for _ in range(footnotes):
            self.value()
            tag = self.u8()
            if tag == 0x31:
                self.value()
            elif tag != 0x58:
                raise ValueError("bad footnote marker")
            self.i32()

        if self.pos < len(self.data) and self.data[self.pos] == 0:
            self.pos += 1
        for index in range(1, 9):
            if self.u8() != index:
                raise ValueError(f"area {index} out of order")
            if self.u8() != 0x31:
                raise ValueError("bad area")
            self.string()
            self.f32()
            self.u32()
            self.u8()
            self.u32()
            self.u32()
            self.string()
            self.string()
            self.u8()
            self.string()
            self.string()
            for _ in range(4):
                self.u32()

        size = self.u32()
        end = self.pos + size
        if self.be32() != 1:
            raise ValueError("borders byte order")
        n_borders = self.be32()
        if n_borders != 19:
            raise ValueError(f"{n_borders} borders")
        for _ in range(n_borders):
            self.be32()
            self.be32()
            self.be32()
        self.u8()
        self.skip(3)
        if self.pos != end:
            raise ValueError(f"borders length mismatch pos={self.pos} end={end}")

        size = self.u32()
        end = self.pos + size
        if self.be32() != 1:
            raise ValueError("print settings byte order")
        for _ in range(6):
            self.u8()
        self.be32()
        self.bestring()
        if self.pos != end:
            raise ValueError(f"print settings length mismatch pos={self.pos} end={end}")

        size = self.u32()
        end = self.pos + size
        if self.be32() != 1:
            raise ValueError("table settings byte order")
        self.be32()  # x5
        self.be32()  # current layer
        for _ in range(4):
            self.u8()
        self.u8()
        keeps = self.be32()
        self.skip(keeps)
        self.bestring()
        self.bestring()
        if any(self.take(end - self.pos)):
            raise ValueError(f"table settings padding at {self.pos}")

        self.u32()  # widths
        self.string()
        self.u32()
        for _ in range(3):
            self.u8()
        self.u32()
        self.u8()
        self.u8()
        for _ in range(self.u32()):
            self.string()
        self.skip(self.u32())  # versioned formats block

        dims = []
        for _ in range(self.u32()):
            self.value()
            x1 = self.u8()
            x2 = self.u8()
            self.u32()
            self.u8()
            self.u8()
            if self.u8() != 1:
                raise ValueError("bad dimension marker")
            self.u32()
            leaves = []
            for _ in range(self.u32()):
                leaves.extend(self.category())
            dims.append({"x1": x1, "x2": x2, "leaves": leaves})
        n_leaves = [max(leaves) + 1 if leaves else 0 for leaves in
                    (dim["leaves"] for dim in dims)]

        n_layers, n_rows, n_columns = self.u32(), self.u32(), self.u32()
        if n_layers + n_rows + n_columns != len(dims):
            raise ValueError("axes do not cover dimensions")
        axes = [self.u32() for _ in range(n_layers + n_rows + n_columns)]
        if sorted(axes) != list(range(len(dims))):
            raise ValueError("axes are not a permutation")

        cells = []
        for _ in range(self.u32()):
            index = int.from_bytes(self.take(8), "little")
            value = self.value()
            cells.append((index, value))
            if n_leaves and index >= max(1, __import__("math").prod(n_leaves)):
                raise ValueError("cell index out of range")
        trailing = self.data[self.pos :]
        if trailing not in (b"", b"\x01"):
            raise ValueError(f"{len(trailing)} trailing bytes")
        return {
            "version": version,
            "table_id": table_id,
            "dimensions": dims,
            "axes": (n_layers, n_rows, n_columns, axes),
            "n_cells": len(cells),
        }


def check_spv_structure(spv: Path, spec: dict) -> None:
    ok, detail, archive = zip_is_valid(spv)
    check("spv: zip is readable and CRCs are valid", ok, detail)
    if archive is None:
        return
    names = archive.namelist()
    check("spv: member names are unique", len(names) == len(set(names)))
    check(
        "spv: manifest is the final member",
        bool(names) and names[-1] == MANIFEST,
        f"last={names[-1] if names else '<empty>'}",
    )
    manifest = archive.read(MANIFEST) if MANIFEST in names else b""
    check(
        "spv: manifest is allowPivoting=true",
        manifest == b"allowPivoting=true",
        repr(manifest[:60]),
    )

    structures = [n for n in names if STRUCTURE_RE.match(n)]
    lights = [n for n in names if LIGHT_RE.match(n)]
    check("spv: structure members exist", bool(structures), f"names={names[:5]}")
    check("spv: light table members exist", len(lights) == 4, f"light={lights}")

    referenced: list[str] = []
    tables_seen = 0
    xml_ok = True
    xml_detail = ""
    for name in structures:
        data = archive.read(name)
        try:
            root = ET.fromstring(data)
        except ET.ParseError as exc:
            xml_ok = False
            xml_detail = f"{name}: {exc}"
            continue
        if local(root.tag) != "heading":
            xml_ok = False
            xml_detail = f"{name}: root <{local(root.tag)}>"
            continue
        content = [
            child
            for child in root
            if local(child.tag) not in ("label", "pageSetup")
        ]
        if len(content) != 1:
            xml_ok = False
            xml_detail = f"{name}: {len(content)} root children"
            continue
        want_heading = STRUCTURE_RE.match(name).group(2) is not None
        if want_heading != (local(content[0].tag) == "heading"):
            xml_ok = False
            xml_detail = f"{name}: member suffix disagrees with root child"
    check("spv: structure XML parses and has one root child", xml_ok, xml_detail)

    for name in structures:
        root = ET.fromstring(archive.read(name))
        for table in root.iter():
            if local(table.tag) != "table":
                continue
            tables_seen += 1
            subtype = table.get("subType")
            table_id = table.get("tableId")
            if not subtype or table_id is None:
                xml_ok = False
                xml_detail = f"{name}: table lacks subType/tableId"
                continue
            paths = [
                el
                for el in table.iter()
                if local(el.tag) == "dataPath" and (el.text or "").strip()
            ]
            if len(paths) != 1:
                xml_ok = False
                xml_detail = f"{name}: table has {len(paths)} dataPath elements"
                continue
            member = paths[0].text.strip()
            referenced.append(member)
            if member not in names:
                xml_ok = False
                xml_detail = f"{name}: missing member {member}"
    check("spv: table references resolve to zip members", xml_ok, xml_detail)
    check("spv: one table element per table", tables_seen == 4, f"tables={tables_seen}")
    check(
        "spv: every light member is referenced once",
        sorted(referenced) == sorted(lights),
        f"referenced={sorted(referenced)} members={sorted(lights)}",
    )

    # Header check: 01 00, version 3, table id matching the XML attribute.
    header_ok = True
    header_detail = ""
    for name in structures:
        root = ET.fromstring(archive.read(name))
        for table in root.iter():
            if local(table.tag) != "table":
                continue
            path = next(
                el.text.strip()
                for el in table.iter()
                if local(el.tag) == "dataPath" and (el.text or "").strip()
            )
            data = archive.read(path)
            if data[:2] != b"\x01\x00":
                header_ok = False
                header_detail = f"{path}: bad magic {data[:2]!r}"
                continue
            version = int.from_bytes(data[2:6], "little")
            if version != 3:
                header_ok = False
                header_detail = f"{path}: version {version}"
            table_id = int.from_bytes(data[31:39], "little")
            if table_id != int(table.get("tableId")):
                header_ok = False
                header_detail = f"{path}: header id {table_id} != attr {table.get('tableId')}"
            if data[-1:] != b"\x01":
                header_ok = False
                header_detail = f"{path}: missing terminating 01"
    check("spv: light headers declare version 3 and matching table ids", header_ok, header_detail)

    # The document must contain exactly the tables the spec described.
    titles = []
    for name in structures:
        root = ET.fromstring(archive.read(name))
        for table in root.iter():
            if local(table.tag) == "table":
                titles.append(table.get("subType"))
    expected_titles = [i["title"] for i in spec["items"] if i["type"] == "table"]
    check("spv: subType carries every table title", titles == expected_titles, f"{titles}")

    # Parse every light member with an independent implementation of the
    # binary grammar, then check its dimensions against the source table.
    spec_tables = [i for i in spec["items"] if i["type"] == "table"]
    light_ok = True
    light_detail = ""
    counts_ok = True
    counts_detail = ""
    table_index = 0
    for name in structures:
        root = ET.fromstring(archive.read(name))
        for table in root.iter():
            if local(table.tag) != "table":
                continue
            path = next(
                el.text.strip()
                for el in table.iter()
                if local(el.tag) == "dataPath" and (el.text or "").strip()
            )
            data = archive.read(path)
            try:
                parsed = LightCursor(data).table()
            except Exception as exc:  # noqa: BLE001
                light_ok = False
                light_detail = f"{path}: {exc}"
                table_index += 1
                continue
            if parsed["table_id"] != int(table.get("tableId")):
                light_ok = False
                light_detail = f"{path}: id {parsed['table_id']}"
            expected = spec_tables[table_index] if table_index < len(spec_tables) else None
            table_index += 1
            if expected is None:
                continue
            expected_cells = sum(
                1 for row in expected["rows"] for cell in row if cell is not None
            )
            if parsed["n_cells"] != expected_cells:
                counts_ok = False
                counts_detail = f"{path}: {parsed['n_cells']} != {expected_cells} cells"
                continue
            axes = parsed["axes"]
            dimensions = parsed["dimensions"]
            if axes[:3] != (0, 1, 1) or len(dimensions) != 2:
                counts_ok = False
                counts_detail = f"{path}: axes {axes}"
                continue
            width = max(
                [len(expected["columns"])]
                + [len(row) for row in expected["rows"]]
            )
            row_leaves = len(dimensions[axes[3][0]]["leaves"])
            col_leaves = len(dimensions[axes[3][1]]["leaves"])
            if row_leaves != len(expected["rows"]) or col_leaves != width:
                counts_ok = False
                counts_detail = (
                    f"{path}: {row_leaves}x{col_leaves} leaves, "
                    f"expected {len(expected['rows'])}x{width}"
                )
    check("spv: light members parse per the binary grammar", light_ok, light_detail)
    check("spv: light dimensions and cell counts match the tables", counts_ok, counts_detail)


# ---------------------------------------------------------------------------
# XLSX checks


def sheet_name(title: str) -> str:
    out = "".join("_" if c in "[]:*?/\\" else (" " if ord(c) < 32 else c) for c in title)
    out = out.strip().strip("'")[:31]
    return out or "Table"


def check_xlsx(xlsx: Path, spec: dict) -> None:
    try:
        ok, detail, archive = zip_is_valid(xlsx)
        check("xlsx: zip is readable", ok, detail)
        if archive is not None:
            for part in (
                "[Content_Types].xml",
                "_rels/.rels",
                "xl/workbook.xml",
                "xl/styles.xml",
            ):
                check(f"xlsx: has {part}", part in archive.namelist())
            for name in archive.namelist():
                if name.endswith(".xml") or name.endswith(".rels"):
                    try:
                        ET.fromstring(archive.read(name))
                    except ET.ParseError as exc:
                        check(f"xlsx: {name} is well-formed XML", False, str(exc))
                        break
            else:
                check("xlsx: all XML parts are well-formed", True)

        from openpyxl import load_workbook

        workbook = load_workbook(xlsx)
    except Exception as exc:  # noqa: BLE001
        check("xlsx: openpyxl can open the workbook", False, f"{type(exc).__name__}: {exc}")
        return
    check("xlsx: openpyxl can open the workbook", True)

    tables = [i for i in spec["items"] if i["type"] == "table"]
    expected_names = [sheet_name(t["title"]) for t in tables]
    check(
        "xlsx: one worksheet per table, in order",
        workbook.sheetnames == expected_names,
        f"{workbook.sheetnames} != {expected_names}",
    )

    cells_ok = True
    cells_detail = ""
    for table, name in zip(tables, workbook.sheetnames):
        ws = workbook[name]
        title_cell = ws.cell(row=1, column=1).value
        if title_cell != table["title"]:
            cells_ok = False
            cells_detail = f"{name}: title {title_cell!r}"
        if table["columns"]:
            headers = [
                ws.cell(row=2, column=1 + c).value
                for c in range(len(table["columns"]))
            ]
            if headers != table["columns"]:
                cells_ok = False
                cells_detail = f"{name}: headers {headers!r}"
        for r, row in enumerate(table["rows"]):
            for c, cell in enumerate(row):
                if cell is None:
                    continue
                got = ws.cell(row=3 + r, column=1 + c)
                if "num" in cell:
                    want = float(cell["num"])
                    decimals = int(cell.get("decimals", 0))
                    if not isinstance(got.value, (int, float)) or isinstance(got.value, bool):
                        cells_ok = False
                        cells_detail = f"{name}!R{3 + r}C{1 + c}: not numeric ({got.value!r})"
                    elif abs(float(got.value) - want) > 1e-12 * max(1.0, abs(want)):
                        cells_ok = False
                        cells_detail = f"{name}!R{3 + r}C{1 + c}: {got.value} != {want}"
                    want_format = "0" if decimals == 0 else "0." + "0" * decimals
                    if got.number_format != want_format:
                        cells_ok = False
                        cells_detail = (
                            f"{name}!R{3 + r}C{1 + c}: format "
                            f"{got.number_format!r} != {want_format!r}"
                        )
                else:
                    if got.value != cell["text"]:
                        cells_ok = False
                        cells_detail = f"{name}!R{3 + r}C{1 + c}: {got.value!r}"
        values = [
            str(cell.value)
            for row in ws.iter_rows()
            for cell in row
            if cell.value is not None
        ]
        for note in table.get("footnotes", []):
            if note not in values:
                cells_ok = False
                cells_detail = f"{name}: missing footnote {note!r}"
    check("xlsx: cell values, types and number formats match", cells_ok, cells_detail)


def check_html(html: Path, spec: dict) -> None:
    try:
        text = html.read_text(encoding="utf-8")
    except OSError as exc:
        check("html: file was written", False, str(exc))
        return
    check("html: file was written", True)
    tables = [i for i in spec["items"] if i["type"] == "table"]
    check(
        "html: one table element per table",
        text.count('<table class="sh-table">') == len(tables),
        f"count={text.count('<table class=\"sh-table\">')}",
    )
    headings = [i for i in spec["items"] if i["type"] == "heading"]
    check(
        "html: headings are rendered",
        all(f"<h{i['level'] + 1}>" in text for i in headings),
    )
    notes = [n for t in tables for n in t.get("footnotes", [])]
    check(
        "html: footnotes are rendered",
        all(n.replace("&", "&amp;") in text for n in notes),
        f"{notes}",
    )
    check(
        "html: hostile text is escaped",
        "&lt;script&gt;alert(1)&lt;/script&gt;" in text and "<script>alert(1)</script>" not in text,
    )
    check(
        "html: text item survives",
        "Table: Reading free-form data from INLINE." in text,
    )


# ---------------------------------------------------------------------------
# Malformed input


def zip_bytes(entries: list[tuple[str, bytes]]) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as archive:
        for name, data in entries:
            archive.writestr(name, data)
    return buf.getvalue()


def expect_clean_error(path: Path, label: str) -> None:
    proc = run("read-spv", str(path), str(path.with_suffix(".out.json")))
    panicked = "panicked" in (proc.stderr or "") or "RUST_BACKTRACE" in (proc.stderr or "")
    check(
        f"malformed: {label} returns a clean error",
        proc.returncode != 0 and not panicked,
        f"rc={proc.returncode} stderr={proc.stderr.strip()[:200]!r}",
    )


def check_malformed(tmp: Path, valid_spv: bytes) -> None:
    garbage = tmp / "garbage.spv"
    garbage.write_bytes(b"this is not a zip archive")
    expect_clean_error(garbage, "garbage bytes")

    truncated = tmp / "truncated.spv"
    truncated.write_bytes(valid_spv[: len(valid_spv) // 2])
    expect_clean_error(truncated, "truncated zip")

    bad_xml = tmp / "bad-xml.spv"
    bad_xml.write_bytes(
        zip_bytes(
            [
                ("outputViewer0000000000.xml", b"<heading><label>x</label>"),
                (MANIFEST, b"allowPivoting=true"),
            ]
        )
    )
    expect_clean_error(bad_xml, "unclosed xml")

    wrong_root = tmp / "wrong-root.spv"
    wrong_root.write_bytes(
        zip_bytes(
            [
                ("outputViewer0000000000.xml", b"<table><label>x</label></table>"),
                (MANIFEST, b"allowPivoting=true"),
            ]
        )
    )
    expect_clean_error(wrong_root, "non-heading root")

    no_members = tmp / "no-members.spv"
    no_members.write_bytes(zip_bytes([(MANIFEST, b"allowPivoting=true")]))
    expect_clean_error(no_members, "no structure members")

    missing_table_xml = (
        b'<heading><label>Output</label><container><label>T</label>'
        b'<table type="table" tableId="1" subType="T"><tableStructure>'
        b"<dataPath>0000000001_lightTableData.bin</dataPath>"
        b"</tableStructure></table></container></heading>"
    )
    missing_table = tmp / "missing-table.spv"
    missing_table.write_bytes(
        zip_bytes(
            [
                ("outputViewer0000000000.xml", missing_table_xml),
                (MANIFEST, b"allowPivoting=true"),
            ]
        )
    )
    expect_clean_error(missing_table, "missing table member")

    corrupt_table = tmp / "corrupt-table.spv"
    with zipfile.ZipFile(io.BytesIO(valid_spv)) as archive:
        entries = [(name, archive.read(name)) for name in archive.namelist()]
    entries = [
        (name, b"\x01\x00\x03\x00" if LIGHT_RE.match(name) else data)
        for name, data in entries
    ]
    corrupt_table.write_bytes(zip_bytes(entries))
    expect_clean_error(corrupt_table, "truncated light table")

    encrypted = REPO / "bench/tools/pspp/tests/data/test-encrypted.spv"
    if encrypted.exists():
        expect_clean_error(encrypted, "SPSS-encrypted container")


# ---------------------------------------------------------------------------
# Importing foreign files


REAL_FILES = [
    REPO / "bench/tools/pspp/tests/data/test-decrypted.spv",
    REPO / "bench/tools/pspp/tests/utilities/regress.spv",
]


def check_real_import(tmp: Path) -> None:
    for source in REAL_FILES:
        if not source.exists():
            continue
        first = tmp / (source.stem + ".json")
        proc = run("read-spv", str(source), str(first))
        label = source.name
        if not check(
            f"import: {label} reads",
            proc.returncode == 0,
            proc.stderr.strip()[:300],
        ):
            continue
        data = json.loads(first.read_text(encoding="utf-8"))
        tables = [i for i in data["items"] if i["type"] == "table"]
        headings = [i for i in data["items"] if i["type"] == "heading"]
        numeric = any(
            isinstance(cell, dict) and "num" in cell
            for table in tables
            for row in table["rows"]
            for cell in row
        )
        text = any(
            isinstance(cell, dict) and "text" in cell
            for table in tables
            for row in table["rows"]
            for cell in row
        )
        check(f"import: {label} yields headings", bool(headings), f"{headings[:3]}")
        check(f"import: {label} yields tables", len(tables) >= 3, f"{len(tables)} tables")
        check(f"import: {label} has numeric cells", numeric)
        check(f"import: {label} has text cells", text)

        # Round-trip file -> IR -> our .spv -> IR.
        second = tmp / (source.stem + ".spv")
        third = tmp / (source.stem + ".roundtrip.json")
        proc = run("write-spv", str(first), str(second))
        if not check(
            f"import: {label} re-writes",
            proc.returncode == 0 and second.exists(),
            proc.stderr.strip()[:300],
        ):
            continue
        proc = run("read-spv", str(second), str(third))
        if not check(
            f"import: {label} round-trips",
            proc.returncode == 0,
            proc.stderr.strip()[:300],
        ):
            continue
        again = json.loads(third.read_text(encoding="utf-8"))
        check(
            f"import: {label} round-trip is lossless",
            canon(again["items"]) == canon(data["items"]),
            describe_first_difference(canon(data["items"]), canon(again["items"])),
        )

        # Imported tables must export to a workbook openpyxl can read.
        xlsx = tmp / (source.stem + ".xlsx")
        proc = run("write-xlsx", str(first), str(xlsx))
        opened = proc.returncode == 0
        sheet_count = 0
        if opened:
            try:
                from openpyxl import load_workbook

                book = load_workbook(xlsx)
                sheet_count = len(book.worksheets)
            except Exception:  # noqa: BLE001
                opened = False
        check(
            f"import: {label} exports to a readable workbook",
            opened and sheet_count == len(tables),
            f"sheets={sheet_count} tables={len(tables)}",
        )


def describe_first_difference(expected, actual) -> str:
    if len(expected) != len(actual):
        return f"item count {len(expected)} != {len(actual)}"
    for index, (want, got) in enumerate(zip(expected, actual)):
        if want != got:
            return f"item {index}: expected {want!r} got {got!r}"
    return ""


# ---------------------------------------------------------------------------


def main(argv: list[str]) -> int:
    json_out = None
    if "--json" in argv:
        index = argv.index("--json")
        if index + 1 < len(argv):
            json_out = Path(argv[index + 1])

    error = build()
    if error:
        result = {
            "judge": "spv-output",
            "passed": 0,
            "total": 1,
            "metric": 0.0,
            "error": f"build failed: {error}",
        }
        emit(result, json_out)
        return 1

    with tempfile.TemporaryDirectory(prefix="judge-spv-") as temp:
        tmp = Path(temp)
        spec_path = tmp / "spec.json"
        dump_spec(MAIN_SPEC, spec_path)

        spv = tmp / "document.spv"
        proc = run("write-spv", str(spec_path), str(spv))
        if not check("spv: document writes", proc.returncode == 0 and spv.exists(), proc.stderr.strip()[:500]):
            for name, ok, detail in checks:
                print(f"{'ok  ' if ok else 'FAIL'} {name}" + (f" — {detail}" if detail else ""))
            return finish(json_out)

        valid_spv = spv.read_bytes()
        check_spv_structure(spv, MAIN_SPEC)

        read_path = tmp / "read.json"
        proc = run("read-spv", str(spv), str(read_path))
        if check("spv: document reads back", proc.returncode == 0, proc.stderr.strip()[:500]):
            dumped = json.loads(read_path.read_text(encoding="utf-8"))["items"]
            check(
                "spv: round-trip preserves headings, text, tables and footnotes",
                canon(dumped) == canon(MAIN_SPEC["items"]),
                describe_first_difference(canon(MAIN_SPEC["items"]), canon(dumped)),
            )

        xlsx = tmp / "document.xlsx"
        proc = run("write-xlsx", str(spec_path), str(xlsx))
        if check("xlsx: workbook writes", proc.returncode == 0 and xlsx.exists(), proc.stderr.strip()[:500]):
            check_xlsx(xlsx, MAIN_SPEC)

        html = tmp / "document.html"
        proc = run("write-html", str(spec_path), str(html))
        if check("html: document writes", proc.returncode == 0 and html.exists(), proc.stderr.strip()[:500]):
            check_html(html, MAIN_SPEC)

        check_malformed(tmp, valid_spv)
        check_real_import(tmp)

        # Optional: render the HTML sample with LibreOffice when available.
        soffice = shutil.which("soffice") or shutil.which("libreoffice")
        if soffice:
            outdir = tmp / "render"
            outdir.mkdir()
            proc = subprocess.run(
                [soffice, "--headless", "--convert-to", "pdf", "--outdir", str(outdir), str(html)],
                capture_output=True,
                text=True,
                timeout=180,
            )
            rendered = list(outdir.glob("*.pdf"))
            check(
                "html: LibreOffice renders the sample",
                proc.returncode == 0 and bool(rendered),
                (proc.stderr or proc.stdout).strip()[:300],
            )
            if xlsx.exists():
                subprocess.run(
                    [
                        soffice,
                        "--headless",
                        "--convert-to",
                        "pdf",
                        "--outdir",
                        str(outdir),
                        str(xlsx),
                    ],
                    capture_output=True,
                    text=True,
                    timeout=180,
                )
                check(
                    "xlsx: LibreOffice renders the workbook",
                    (outdir / (xlsx.stem + ".pdf")).exists(),
                )

    return finish(json_out)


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
        "judge": "spv-output",
        "passed": passed,
        "total": total,
        "metric": round(100.0 * passed / max(1, total), 2),
    }
    emit(result, json_out)
    return 0 if passed == total else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
