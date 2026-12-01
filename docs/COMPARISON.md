# Stubhead against IBM SPSS Statistics

The claim is narrow: for teams whose work is *files, syntax and tables*, Stubhead
runs the same `.sav` data and `.sps` syntax on any OS, in a browser, and in CI,
at a published self-serve price. It is not a clone of every SPSS dialog box.

| | IBM SPSS Statistics | Stubhead |
|---|---|---|
| Price | Base ≈ £1,160/seat/yr; Standard ≈ £2,600 (quote-based) | £390/seat/yr, published; Team £1,500/yr; Site £4,900/yr |
| Where it runs | Windows/macOS desktop, server add-ons | Browser, Linux/macOS/Windows, Docker, CI |
| Your `.sav` files | native | read and write, judged against ReadStat/pyreadstat over a real corpus |
| Your `.sps` syntax | native | runs command by command; coverage is published as a PSPP-conformance number |
| Batch/CI | requires the desktop or a server licence | `stubhead run analysis.sps`, one binary, exit codes |
| Output | `.spv` viewer | tables in browser/CSV; `.spv` read/write in progress |
| Scripting | Python/R integration with the desktop install | CLI + library, WASM viewer |
| Licence | proprietary, annual | AGPL engine, keys for Pro features |

## What is not claimed yet

* Full syntax coverage. The PSPP Autotest corpus (1,364 embedded cases) is the
  public judge; the pass rate is in `docs/SCOREBOARD.md`.
* Every procedure's exact SPSS edge-case conventions. The stats judge compares
  against independently computed values and lists each mismatch.
* `.spv` fidelity with SPSS's own viewer. The format is implemented from the
  published specification; import/export is being tested round-trip.

## Migration

1. Open the `.sav` archive in the workbench; the dictionary (names, labels,
   formats, missing rules, value labels) is preserved.
2. Paste the agency's `.sps` template and run it. Unsupported commands are
   named with their line number rather than silently dropped.
3. Export tables to XLSX/HTML; later, `.spv` for clients who insist on it.

Numbers quoted in public pages must come from a full `bench/scoreboard.py` run of
the released build. This file is a draft until then.
