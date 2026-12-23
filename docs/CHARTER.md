# Stubhead charter

**Stubhead is an SPSS-compatible statistics workbench.** It reads and writes
`.sav`/`.zsav`/`.por` files, runs SPSS syntax, computes the procedures those
syntax files call, and produces client-ready tables. It runs in a browser, on
Linux/macOS/Windows, and in CI, at a fraction of IBM's per-seat price.

## The incumbent and the buyers

* **Leader:** IBM SPSS Statistics. Base is about £1,160 per seat per year, the
  Standard package about £2,600; site licences run to six figures. Buyers
  grumble about annual renewals, clunky output, and the impossibility of running
  a syntax file in a pipeline without a Windows licence server.
* **Who pays:** market-research agencies that receive `.sav` from fieldwork and
  bill banner tables to clients; survey teams in universities, government and
  NGOs; analysts who inherit `.sps` syntax and `.sav` archives.
* **Pain that is paid for today:** `.sps` syntax that only SPSS can run, `.spv`
  output that only SPSS can open, `.sav` files that must round-trip exactly, and
  reviewer/CI workflows that need headless batch execution.
* **Free tools are not the moat:** PSPP is incomplete and has no usable output
  pipeline; R/Stata are different languages. The moat is five judged engines
  (files, syntax, statistics, output, app) that together run an agency's
  existing syntax and produce the same numbers, not a single free clone.

## Components and judges

| # | Component | Directory | Judge | Metric | M1 target |
|---|---|---|---|---|---|
| 1 | System files (`.sav`, `.zsav`, `.por`; read + write) | `crates/sav` | pyreadstat/ReadStat and R `haven` on the corpus | files byte- and value-identical | ≥ 98% of corpus |
| 2 | Syntax engine (tokenizer, parser, transformations, macros) | `crates/syntax` | PSPP Autotest corpus (1,364 embedded input/expected-output pairs) | checks passing | ≥ 25% |
| 3 | Statistics engine (procedures) | `crates/stats` | Recompute from the same `.sav` with SciPy/statsmodels and R; NIST StRD certified values | values/table cells matching | ≥ 90% on M1 procedures |
| 4 | Output engine (`.spv` read/write, pivot tables, charts, XLSX/HTML/PDF export) | `crates/output`, `crates/spv` | PSPP `.spv` files in the corpus; python-openpyxl; LibreOffice render | round-trip + parse + render checks | exporter round-trip green |
| 5 | Application (web workbench + CLI + batch) | `site`, `crates/cli`, `crates/wasm` | browser end-to-end checks on real files; headless CLI runs | scenario pass | demo + paid tier live |
| E2E | Whole pipeline | `bench/judges/judge_e2e.py` | Real `.sav` + real `.sps` → CSV against PSPP | full runs passing | first 10 real files |

## Milestones and gates

* **M1 — judged engine + paid slice (day 1).** SAV reader ≥ 98% against
  pyreadstat on the corpus; DESCRIPTIVES, FREQUENCIES, CROSSTABS, T-TEST,
  CORRELATIONS, REGRESSION judged against SciPy/statsmodels; CLI runs `.sps`;
  browser viewer for `.sav`; Pro tier proven in the Stripe sandbox.
  *Gate:* if SAV < 98%, stop adding procedures and fix the file engine first.
* **M2 — syntax breadth + output.** PSPP conformance ≥ 50% on the transform
  subset; `.spv` writer + viewer; XLSX/HTML export; AGGRECATE, SORT, SELECT IF,
  RECODE, DO IF, macros.
  *Gate:* no output feature ships before the procedures under it are judged.
* **M3 — professional procedures.** GLM/UNIANOVA, LOGISTIC, FACTOR, RELIABILITY,
  NONPARAMETRIC, SURVIVAL, weighting and complex samples; `.spv` import of
  existing outputs; batch/CI mode; Team tier.
  *Gate:* each procedure needs a judge row before UI work.
* **M4 — migration + platform.** Comparison and migration pages against SPSS,
  plugin/API, desktop build, site licences, published benchmarks.
  *Gate:* quotes only from a full scoreboard run of the released build.

## Prices (self-serve, published)

| Tier | Price | Includes |
|---|---|---|
| Free | £0 | browser `.sav` viewer/checker; every procedure on inline data or the 500-case demo (CLI, desktop, hosted) |
| Pro | £390 / seat / year | syntax on your own files (CLI, desktop, hosted), exports, `.spv` |
| Team | £1,500 / year (5 seats) | shared templates, batch runs, audit log |
| Site | £4,900 / year | unlimited internal seats, SSO, on-prem binary |

Paid objects: offline Ed25519 licence keys for CLI/desktop, Stripe subscriptions
for the hosted workbench. Sandbox-proven before any live object.

## Rules

1. Only the orchestrator edits `crates/core` and the workspace manifest.
2. Numbers quoted anywhere come from `bench/scoreboard.py`, never from a
   workstream's report.
3. Every component has an external judge before it grows.
4. No public release without a full scoreboard run.
