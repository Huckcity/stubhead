"""Python wrapper for the Stubhead SPSS-compatible CLI engine.

Zero required runtime dependencies. Wraps the native ``stubhead`` binary
(discovered via the ``binary`` argument, ``STUBHEAD_BIN``, or ``PATH``) and
exposes both a modern Python API and an IBM SPSS-style compatibility module
(:mod:`stubhead.spss_compat`).
"""

from __future__ import annotations

import csv
import io
import json
import os
import shutil
import subprocess
import tempfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Mapping, Sequence

__version__ = "0.3.0"

__all__ = [
    "__version__",
    "StubheadError",
    "RunResult",
    "parse_csv_tables",
    "read_sav",
    "read_sav_df",
    "run",
    "read_spv",
    "licence_status",
    "spss_compat",
]

_BINARY_OUTPUT_FORMATS = {"xlsx": "--xlsx", "spv": "--spv", "pdf": "--pdf"}
_VALID_FORMATS = {"csv", "html", "xlsx", "spv", "pdf"}


class StubheadError(RuntimeError):
    """Raised when the ``stubhead`` CLI cannot be invoked or exits non-zero."""

    def __init__(
        self,
        message: str,
        *,
        returncode: int | None = None,
        stdout: str = "",
        stderr: str = "",
    ) -> None:
        super().__init__(message)
        self.returncode = returncode
        self.stdout = stdout
        self.stderr = stderr


@dataclass
class RunResult:
    """Structured result returned by :func:`run`."""

    stdout: str
    stderr: str
    returncode: int
    format: str = "csv"
    tables: list[dict[str, Any]] = field(default_factory=list)
    out_path: str | None = None

    @property
    def ok(self) -> bool:
        """Return ``True`` when the underlying CLI exited with code 0."""
        return self.returncode == 0

    def to_dataframes(self) -> list[tuple[str, Any]]:
        """Convert parsed CSV tables into ``(title, pandas.DataFrame)`` pairs."""
        try:
            import pandas as pd
        except ImportError as exc:
            raise ImportError(
                "pandas is required for RunResult.to_dataframes(); install with `pip install stubhead[pandas]`."
            ) from exc
        frames: list[tuple[str, Any]] = []
        for table in self.tables:
            cols = list(table.get("columns") or [])
            rows = list(table.get("rows") or [])
            if cols:
                width = len(cols)
                padded = [
                    (r + [""] * (width - len(r)))[:width] for r in rows
                ]
                df = pd.DataFrame(padded, columns=cols)
            else:
                df = pd.DataFrame(rows)
            frames.append((str(table.get("title", "Output")), df))
        return frames


def _resolve_binary(binary: str | os.PathLike[str] | None = None) -> str:
    if binary is not None:
        return os.fspath(binary)
    env_bin = os.environ.get("STUBHEAD_BIN")
    if env_bin:
        return env_bin
    found = shutil.which("stubhead")
    if found:
        return found
    return "stubhead"


def _exec_cli(
    args: Sequence[str],
    *,
    binary: str | os.PathLike[str] | None = None,
    licence: str | None = None,
    cwd: str | os.PathLike[str] | None = None,
    timeout: float | None = 120.0,
) -> subprocess.CompletedProcess[str]:
    exe = _resolve_binary(binary)
    env = dict(os.environ)
    if licence is not None:
        env["STUBHEAD_LICENCE"] = licence
    try:
        return subprocess.run(
            [exe, *args],
            cwd=os.fspath(cwd) if cwd is not None else None,
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
    except FileNotFoundError as exc:
        raise StubheadError(
            f"stubhead binary not found at {exe!r}; install stubhead or set STUBHEAD_BIN."
        ) from exc
    except subprocess.TimeoutExpired as exc:
        raise StubheadError(
            f"stubhead command timed out after {timeout}s.",
            stdout=exc.stdout if isinstance(exc.stdout, str) else "",
            stderr=exc.stderr if isinstance(exc.stderr, str) else "",
        ) from exc


def parse_csv_tables(csv_text: str) -> list[dict[str, Any]]:
    """Parse Stubhead CSV output into a list of ``{title, columns, rows}`` dicts.

    Stubhead emits tables prefixed with a single-cell ``Table: <title>`` row,
    followed by a header row and data rows. If no ``Table: `` marker is present,
    all non-empty rows are returned as a single ``Output`` table.
    """
    if not csv_text or not csv_text.strip():
        return []

    parsed_rows = [
        row
        for row in csv.reader(io.StringIO(csv_text))
        if any(cell != "" for cell in row)
    ]
    if not parsed_rows:
        return []

    has_titles = any(
        len(row) == 1 and row[0].startswith("Table: ") for row in parsed_rows
    )
    if not has_titles:
        return [
            {
                "title": "Output",
                "columns": parsed_rows[0],
                "rows": parsed_rows[1:],
            }
        ]

    tables: list[dict[str, Any]] = []
    current: dict[str, Any] | None = None
    for row in parsed_rows:
        if len(row) == 1 and row[0].startswith("Table: "):
            if current is not None:
                tables.append(current)
            current = {
                "title": row[0][len("Table: ") :].strip(),
                "columns": [],
                "rows": [],
            }
        elif current is None:
            current = {"title": "Output", "columns": row, "rows": []}
        elif not current["columns"]:
            current["columns"] = [
                ("Variable" if idx == 0 and cell == "" else cell)
                for idx, cell in enumerate(row)
            ]
        else:
            current["rows"].append(row)

    if current is not None:
        tables.append(current)
    return tables


def read_sav(
    path: str | os.PathLike[str],
    *,
    binary: str | os.PathLike[str] | None = None,
    timeout: float | None = 120.0,
) -> dict[str, Any]:
    """Read a ``.sav``, ``.zsav``, or ``.por`` file via ``stubhead savdump``.

    Returns the decoded dictionary containing ``file_label``, ``n_cases``,
    ``variables``, and ``data`` (columnar mapping of variable name to values).
    """
    sav_path = os.fspath(path)
    proc = _exec_cli(["savdump", sav_path], binary=binary, timeout=timeout)
    if proc.returncode != 0:
        raise StubheadError(
            proc.stderr.strip() or f"stubhead savdump failed for {sav_path!r}",
            returncode=proc.returncode,
            stdout=proc.stdout,
            stderr=proc.stderr,
        )
    try:
        payload = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        raise StubheadError(
            f"stubhead savdump returned invalid JSON: {exc}",
            returncode=proc.returncode,
            stdout=proc.stdout,
            stderr=proc.stderr,
        ) from exc
    if not isinstance(payload, dict):
        raise StubheadError("stubhead savdump returned unexpected top-level JSON type.")
    return payload


def read_sav_df(
    path: str | os.PathLike[str],
    *,
    binary: str | os.PathLike[str] | None = None,
    timeout: float | None = 120.0,
) -> tuple[Any, dict[str, Any]]:
    """Read a ``.sav``/``.zsav``/``.por`` file as ``(pandas.DataFrame, metadata)``.

    Requires the optional ``pandas`` dependency (``pip install stubhead[pandas]``).
    """
    try:
        import pandas as pd
    except ImportError as exc:
        raise ImportError(
            "pandas is required for read_sav_df(); install with `pip install stubhead[pandas]`."
        ) from exc

    dump = read_sav(path, binary=binary, timeout=timeout)
    variables: list[dict[str, Any]] = list(dump.get("variables") or [])
    raw_data: Mapping[str, Any] = dump.get("data") or {}
    columns: dict[str, Any] = {}
    for var in variables:
        name = var.get("name")
        if isinstance(name, str) and name in raw_data:
            columns[name] = raw_data[name]
    for name, values in raw_data.items():
        if name not in columns:
            columns[name] = values

    df = pd.DataFrame(columns)
    meta = {
        "file_label": dump.get("file_label", ""),
        "n_cases": dump.get("n_cases", len(df)),
        "variables": variables,
        "variable_labels": {
            var["name"]: var.get("label", "")
            for var in variables
            if isinstance(var, dict) and "name" in var
        },
        "value_labels": {
            var["name"]: var.get("value_labels")
            for var in variables
            if isinstance(var, dict) and "name" in var and var.get("value_labels")
        },
    }
    return df, meta


def run(
    syntax: str | os.PathLike[str],
    data: str | os.PathLike[str] | None = None,
    format: str = "csv",
    out_path: str | os.PathLike[str] | None = None,
    binary: str | os.PathLike[str] | None = None,
    *,
    licence: str | None = None,
    cwd: str | os.PathLike[str] | None = None,
    timeout: float | None = 120.0,
    check: bool = True,
) -> RunResult:
    """Execute SPSS syntax with ``stubhead run``.

    Parameters
    ----------
    syntax:
        SPSS syntax string, or a :class:`pathlib.Path` pointing to an ``.sps`` file.
    data:
        Optional path to a ``.sav``/``.zsav``/``.por`` dataset passed via ``--data``.
    format:
        Output format: ``"csv"`` (default), ``"html"``, ``"xlsx"``, ``"spv"``, or ``"pdf"``.
    out_path:
        Destination file path. Required for binary formats (``xlsx``, ``spv``, ``pdf``);
        optional for ``csv`` and ``html`` (writes stdout to ``out_path`` when given).
    binary:
        Optional explicit path to the ``stubhead`` executable.
    licence:
        Optional ``SBH1`` licence key passed via ``STUBHEAD_LICENCE``.
    cwd:
        Working directory for the child process.
    timeout:
        Subprocess timeout in seconds.
    check:
        When ``True`` (default), raise :class:`StubheadError` on non-zero exit code.
    """
    fmt = format.lower().strip()
    if fmt not in _VALID_FORMATS:
        raise ValueError(
            f"Unsupported format {format!r}; expected one of {sorted(_VALID_FORMATS)}."
        )
    if fmt in _BINARY_OUTPUT_FORMATS and out_path is None:
        raise ValueError(f"out_path is required when format={fmt!r}.")

    temp_script: str | None = None
    try:
        if isinstance(syntax, os.PathLike):
            script_path = os.fspath(syntax)
        else:
            fd, temp_script = tempfile.mkstemp(prefix="stubhead-", suffix=".sps")
            with os.fdopen(fd, "w", encoding="utf-8") as fh:
                fh.write(syntax)
            script_path = temp_script

        args: list[str] = ["run", script_path]
        if data is not None:
            args.extend(["--data", os.fspath(data)])

        resolved_out: str | None = os.fspath(out_path) if out_path is not None else None
        if fmt == "csv":
            args.append("--csv")
        elif fmt == "html":
            args.append("--html")
        else:
            assert resolved_out is not None
            args.extend([_BINARY_OUTPUT_FORMATS[fmt], resolved_out])

        proc = _exec_cli(args, binary=binary, licence=licence, cwd=cwd, timeout=timeout)
        if check and proc.returncode != 0:
            raise StubheadError(
                proc.stderr.strip() or f"stubhead run failed (exit code {proc.returncode})",
                returncode=proc.returncode,
                stdout=proc.stdout,
                stderr=proc.stderr,
            )

        if resolved_out is not None and fmt in {"csv", "html"} and proc.returncode == 0:
            Path(resolved_out).write_text(proc.stdout, encoding="utf-8")

        tables = parse_csv_tables(proc.stdout) if fmt == "csv" else []
        return RunResult(
            stdout=proc.stdout,
            stderr=proc.stderr,
            returncode=proc.returncode,
            format=fmt,
            tables=tables,
            out_path=resolved_out,
        )
    finally:
        if temp_script is not None:
            try:
                os.unlink(temp_script)
            except OSError:
                pass


def read_spv(
    path: str | os.PathLike[str],
    *,
    binary: str | os.PathLike[str] | None = None,
    timeout: float | None = 120.0,
) -> list[dict[str, Any]]:
    """Read an SPSS ``.spv`` output archive via ``stubhead spv`` into parsed tables."""
    spv_path = os.fspath(path)
    proc = _exec_cli(["spv", spv_path], binary=binary, timeout=timeout)
    if proc.returncode != 0:
        raise StubheadError(
            proc.stderr.strip() or f"stubhead spv failed for {spv_path!r}",
            returncode=proc.returncode,
            stdout=proc.stdout,
            stderr=proc.stderr,
        )
    return parse_csv_tables(proc.stdout)


def licence_status(
    *,
    binary: str | os.PathLike[str] | None = None,
    licence: str | None = None,
    timeout: float | None = 30.0,
) -> str:
    """Return the human-readable output of ``stubhead licence status``."""
    proc = _exec_cli(["licence", "status"], binary=binary, licence=licence, timeout=timeout)
    text = (proc.stdout or proc.stderr).strip()
    if proc.returncode != 0 and not text:
        raise StubheadError(
            f"stubhead licence status failed (exit code {proc.returncode})",
            returncode=proc.returncode,
            stdout=proc.stdout,
            stderr=proc.stderr,
        )
    return text


from . import spss_compat as spss_compat  # noqa: E402
