"""IBM SPSS Python (``import spss``) compatibility helpers for Stubhead.

Allows legacy Python scripts written around ``spss.Submit(...)`` to run
directly on the Stubhead CLI engine with minimal changes:

    from stubhead import spss_compat as spss

    spss.SetDefaultData("survey.sav")
    result = spss.Submit("DESCRIPTIVES VARIABLES=age income.")
"""

from __future__ import annotations

import os
from typing import Iterable

from . import RunResult, read_sav, run

__all__ = [
    "Submit",
    "SetDefaultData",
    "GetDefaultData",
    "GetLastResult",
    "GetVariableCount",
    "GetCaseCount",
]

_default_data: str | None = None
_last_result: RunResult | None = None


def SetDefaultData(path: str | os.PathLike[str] | None) -> None:
    """Set (or clear with ``None``) the default dataset passed to ``Submit``."""
    global _default_data
    _default_data = os.fspath(path) if path is not None else None


def GetDefaultData() -> str | None:
    """Return the currently configured default dataset path, or ``None``."""
    return _default_data


def GetLastResult() -> RunResult | None:
    """Return the :class:`~stubhead.RunResult` produced by the most recent ``Submit`` call."""
    return _last_result


def _normalize_syntax(cmdText: str | Iterable[str]) -> str:
    if isinstance(cmdText, str):
        return cmdText
    if isinstance(cmdText, Iterable):
        parts = [str(line) for line in cmdText]
        return "\n".join(parts)
    raise TypeError("cmdText must be a string or an iterable of syntax strings.")


def Submit(
    cmdText: str | Iterable[str],
    *,
    data: str | os.PathLike[str] | None = None,
    format: str = "csv",
    out_path: str | os.PathLike[str] | None = None,
    binary: str | os.PathLike[str] | None = None,
    licence: str | None = None,
    cwd: str | os.PathLike[str] | None = None,
    timeout: float | None = 120.0,
) -> RunResult:
    """Submit one or more SPSS syntax commands to Stubhead, mimicking ``spss.Submit``.

    ``cmdText`` may be either a single syntax string or a list/iterable of syntax
    lines, matching IBM SPSS Statistics' ``spss.Submit`` calling convention.
    """
    global _last_result
    syntax = _normalize_syntax(cmdText)
    dataset = data if data is not None else _default_data
    result = run(
        syntax,
        data=dataset,
        format=format,
        out_path=out_path,
        binary=binary,
        licence=licence,
        cwd=cwd,
        timeout=timeout,
        check=True,
    )
    _last_result = result
    return result


def GetVariableCount(
    data: str | os.PathLike[str] | None = None,
    *,
    binary: str | os.PathLike[str] | None = None,
) -> int:
    """Return the number of variables in ``data`` (or the active default dataset)."""
    target = data if data is not None else _default_data
    if target is None:
        raise ValueError("No dataset specified; pass data=... or call SetDefaultData(path).")
    dump = read_sav(target, binary=binary)
    return len(dump.get("variables") or [])


def GetCaseCount(
    data: str | os.PathLike[str] | None = None,
    *,
    binary: str | os.PathLike[str] | None = None,
) -> int:
    """Return the number of cases in ``data`` (or the active default dataset)."""
    target = data if data is not None else _default_data
    if target is None:
        raise ValueError("No dataset specified; pass data=... or call SetDefaultData(path).")
    dump = read_sav(target, binary=binary)
    return int(dump.get("n_cases", 0))
