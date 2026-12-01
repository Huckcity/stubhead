# Roadmap

Each item names its judge before it is built. Order is by revenue impact, not
by elegance.

## M1 (current)

* Deploy the workbench, prove the sandbox purchase → licence → run path.
* PSPP conformance ≥ 25% (gate).
* Public repo + `v0.1.0` release binaries.

## M2 — what agencies actually buy

| Work | Judge | Target |
|---|---|---|
| CTABLES (custom stub-and-banner tables, the market-research deliverable) | PSPP `.at` CTABLES expectations + hand-built banner specs computed with numpy | first 20 table types |
| MEANS, ONEWAY/UNIANOVA, EXAMINE | statsmodels/anova + PSPP expectations | 100% cells |
| Charts (bar, line, histogram, scatter) as SVG and `.spv` chart members | render with resvg/Chromium; values compared to the table | every chart matches its table |
| `.por` writer, `.sav`/`.spv` byte round-trip | pyreadstat + PSPP file suite | ≥ 99% files |
| Durable licence store, Stripe webhook revocation, Team seats | scripted sandbox purchases, refund, seat change | all flows |
| Accounts, saved projects, batch API (team tier) | end-to-end API tests | 5 scenarios |

## M3 — the professional core

LOGISTIC, FACTOR, RELIABILITY, NONPARAMETRIC, SURVIVAL, MIXED, weight and
complex samples; each judged against statsmodels/R before any UI.

Editor plugins: JetBrains file type + run, SPSS Python extension bundle.
Desktop build (Tauri) with offline licence, sharing the CLI engine.

## M4 — take the category

Migration guide from SPSS (`.sps` gaps, `.spv` import), comparison page with
same-input benchmarks, site licences, published SLA-free support policy.

## Never

* GUI or hosted features before the procedure under them is judged.
* Numbers from an agent report instead of `bench/scoreboard.py`.
* Live Stripe objects without Adam's explicit approval.
