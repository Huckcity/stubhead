# Status

**Milestone:** M2 shipped (2 Dec 2026, `v0.2.0`). Live at **https://stubhead.com**
(with `www.stubhead.com` 301 → apex, Cloudflare DNS + Email Routing `support@stubhead.com`,
live Stripe on ALGD shared `acct_1UKO7rISCz7PyaP9`, ALGD LTD legal pages at `/terms`,
`/privacy`, `/refunds`, and a mounted persistent SQLite volume `/data/stubhead.db`).

## Scoreboard (last full run: 2026-12-02 01:03 UTC)

| Judge | Result |
|---|---|
| SAV vs pyreadstat (read & round-trip) | 186/186 files, 100.0% (10 unreadable fixtures skipped) |
| PSPP conformance | 188/373 scored checks (50.4%, up from 25.1% in M1 — clears ≥ 50% M2 gate) |
| Statistics vs SciPy/statsmodels | 1,252/1,252 cells (100.0%) across 12 procedures |
| CTABLES stub-and-banner vs numpy/scipy | 24/24 cases (100.0%, 22 table types + 2 PSPP CSV cases) |
| SPV read/write | 62/62 checks (100.0%) |
| Charts (SVG + Chromium + SPV + XLSX) | 90/90 checks (100.0%) across Bar, Line, Histogram, Scatter |
| Hosted workbench & billing (`web-hosted-m2`) | 20/20 checks (100.0%, SQLite durability, revocation, seats, projects, batch API) |
| End to end (real `.sav` → DESCRIPTIVES → numpy) | 65,172/65,172 cells (100.0%) across 185 files |

Corpus: 186 system files (PSPP, ReadStat, Dataverse, Zenodo, GitHub samples).

## What works

* `.sav`/`.zsav`/`.por` read & write (including `IMPORT` and `EXPORT`/`XEXPORT` syntax).
* Syntax engine: tokenizer, `DATA LIST`, `GET FILE`, `GET DATA /TYPE=TXT`, `SAVE`, `IMPORT`/`EXPORT`, `COMPUTE`/`RECODE`/`COUNT`/`AUTORECODE`/`SELECT IF`/`DO IF`/`DO REPEAT`/`LOOP`/`AGGREGATE`/`FLIP`/`RANK`/`MATCH FILES`/`SPLIT FILE`/`TEMPORARY`/`WEIGHT BY`/`FILTER BY`, `DEFINE` macros, `MATRIX`/`MCONVERT`/`MATRIX DATA`, `NPAR TESTS`, `QUICK CLUSTER`, `VARIABLE LEVEL`. (`HOST`/`INCLUDE`/`INSERT` intentionally blocked for hosted security.)
* Custom Tables (`crates/ctables`): full stub-and-banner engine (`/TABLE` `+`, `>`, `BY`, `/CATEGORIES` totals/subtotals, `/PCOMPUTE` net boxes & NPS, `/PPROPERTIES`, `/SLABELS`, `/CLABELS`, `/VLABELS`, `/TITLES`, `/WEIGHT`, `/HIDESMALLCOUNTS`, `/COMPARETEST`/`/SIGTEST`, SPSS 32 AEMPIRICAL quantiles).
* Statistics (`crates/stats`): 12 judged procedures — `DESCRIPTIVES`, `FREQUENCIES` (including `/PERCENTILES`, `/NTILES`, `/FORMAT=LIMIT`, `/BARCHART`, `/HISTOGRAM`), `CROSSTABS`, `T-TEST`, `CORRELATIONS`, `REGRESSION`, `MEANS`, `ONEWAY` (Descriptives, Levene, Welch, Contrasts, LSD/Bonferroni/Šidák/Scheffé/Tukey/Games-Howell), `EXAMINE`, `GLM`/`UNIANOVA` (Type I/II/III SS, covariates, interactions), `LOGISTIC REGRESSION`, `FACTOR` (PC/PAF, KMO/Bartlett, Varimax), plus `GRAPH` chart emission.
* Output (`crates/output`): SVG renderer (Bar, Line, Histogram, Scatter), HTML with inline SVG, `.spv` read/write including lossless chart members, XLSX workbooks with chart source sheets, CSV.
* CLI (`crates/cli`): `savdump`, `vars`, `run` (`--csv`/`--html`/`--xlsx`/`--spv`/`--data`), `spv`, `licence`.
* Licence & Billing: Ed25519 `SBH1` keys; Stripe sandbox Pro/Team/Site; durable SQLite store (`bun:sqlite`); webhook issuance, renewal, refund revocation (`charge.refunded`), subscription cancellation cascade revocation (`customer.subscription.deleted`), seat-limit enforcement (Team 5 seats), tenant-isolated Saved Projects (`/api/projects`), headless Batch API (`/api/batch` with Bearer or cookie auth), XLSX/SPV export (`/api/export`).

## Next actions (M3)

1. Remaining M3 procedures: `RELIABILITY`, `SURVIVAL` (Kaplan-Meier / Cox), `MIXED`, complex samples / full `CSDESCRIPTIVES`, each judged against R/statsmodels before UI.
2. Editor & ecosystem plugins: JetBrains plugin, SPSS Python extension bundle, VS Code marketplace publication (awaiting publisher account).
3. Desktop app build (Tauri) with offline licence sharing the CLI engine.
4. Corpus top-up to 300+ `.sav` files and fuzzing campaign (1h per parser before public release).

## Approvals owed by Adam

* Domain (`stubhead.com`) and DNS wiring
* Live Stripe products/prices/payment links/webhook (sandbox only today)
* Code signing certificates (macOS/Windows) and VS Code / JetBrains marketplace accounts
* Making `Huckcity/stubhead` public when ready
