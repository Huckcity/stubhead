# Status

**Milestone:** M3 shipped (2 Dec 2026, `v0.3.0`). Live at **https://stubhead.com**
(with `www.stubhead.com` 301 → apex, Cloudflare DNS + Email Routing `support@stubhead.com`,
live Stripe on ALGD shared `acct_1UKO7rISCz7PyaP9`, ALGD LTD legal pages at `/terms`,
`/privacy`, `/refunds`, `/compare`, `/migrate`, public repo `Huckcity/stubhead`, and a mounted
persistent SQLite volume `/data/stubhead.db`).

## Scoreboard (last full run: 2026-12-02 06:56 UTC)

| Judge | Result |
|---|---|
| SAV vs pyreadstat (read & round-trip) | 186/186 files, 100.0% (10 unreadable fixtures skipped) |
| PSPP conformance | 216/373 scored checks (57.9%, up from 50.4% in M2 and 25.1% in M1) |
| Statistics vs SciPy/statsmodels/lifelines | 1,657/1,657 cells (100.0%) across 18 procedures |
| CTABLES & MRSETS vs numpy/scipy | 35/35 cases (100.0%, including MDGROUP/MCGROUP, COUNTDUPLICATES, RESPONSES, COMPARETEST) |
| SPV read/write | 62/62 checks (100.0%) |
| Charts (SVG + Chromium + SPV + XLSX) | 117/117 checks (100.0%) across Bar, Line, Histogram, Scatter, Boxplot, Normal Q-Q |
| PDF report exporter (`pdf-report`) | 37/37 checks (100.0%, pure-Rust PDF 1.4 + vector charts validated with `pypdf`) |
| Hosted workbench & billing (`web-hosted-m2`) | 28/28 checks (100.0%, SQLite durability, revocation, seats, projects, batch API, PDF export, `/compare`, `/migrate`, legal, live-guard, Python SDK) |
| End to end (real `.sav` → DESCRIPTIVES → numpy) | 65,172/65,172 cells (100.0%) across 185 files |

Corpus: 186 system files (PSPP, ReadStat, Dataverse, Zenodo, GitHub samples).

## What works

* `.sav`/`.zsav`/`.por` read & write (including `IMPORT` and `EXPORT`/`XEXPORT` syntax) + zero-dependency ODS spreadsheet import (`GET DATA /TYPE=ODS`).
* Syntax engine: tokenizer, `DATA LIST`, `GET FILE`, `GET DATA` (`TXT`, `XLSX`, `ODS`), `SAVE`, `IMPORT`/`EXPORT`, `COMPUTE`/`RECODE`/`COUNT`/`AUTORECODE`/`SELECT IF`/`DO IF`/`DO REPEAT`/`LOOP`/`INPUT PROGRAM`/`AGGREGATE`/`FLIP`/`RANK`/`MATCH FILES`/`SPLIT FILE`/`TEMPORARY`/`WEIGHT BY`/`FILTER BY`, `DEFINE`/`DISPLAY MACROS`, `APPLY DICTIONARY`, `MRSETS` (`MDGROUP`/`MCGROUP`/`DELETE`/`DISPLAY`), `MATRIX`/`MCONVERT`/`MATRIX DATA`, `NPAR TESTS`, `QUICK CLUSTER`, `VARIABLE LEVEL`. (`HOST`/`INCLUDE`/`INSERT` intentionally blocked for hosted security; parser fuzz tests across `sav`, `output`, and `syntax`.)
* Custom Tables (`crates/ctables`): full stub-and-banner engine (`/TABLE` `+`, `>`, `BY`, `$mrset` Multiple Response Sets with `MDGROUP`/`MCGROUP`, `COUNTDUPLICATES=NO|YES`, `RESPONSES`, `COLPCT.COUNT` vs `COLPCT.RESPONSES.COUNT`, `/CATEGORIES` totals/subtotals, `/PCOMPUTE` net boxes & NPS, `/PPROPERTIES`, `/SLABELS`, `/CLABELS`, `/VLABELS`, `/TITLES`, `/WEIGHT`, `/HIDESMALLCOUNTS`, `/COMPARETEST`/`/SIGTEST`, SPSS 32 AEMPIRICAL quantiles).
* Statistics (`crates/stats`): 18 judged procedures — `DESCRIPTIVES`, `FREQUENCIES`, `CROSSTABS`, `T-TEST`, `CORRELATIONS`, `REGRESSION`, `MEANS`, `ONEWAY`, `EXAMINE` (with Boxplot & Normal Q-Q charts), `GLM`/`UNIANOVA`, `LOGISTIC REGRESSION`, `FACTOR`, `RELIABILITY` (Cronbach's alpha, item-total, ICC), `KM` (Kaplan-Meier, log-rank/Breslow/Tarone-Ware), `COXREG` (Cox proportional hazards), `MIXED` (linear mixed models ML/REML), `CSDESCRIPTIVES` (Taylor-linearized stratified/clustered survey design), `ROC` (AUC, Hanley-McNeil SE, Youden), plus `GRAPH` chart emission.
* Output (`crates/output`): SVG renderer (Bar, Line, Histogram, Scatter, Boxplot, Normal Q-Q), HTML with inline SVG, `.spv` read/write including lossless chart members, XLSX workbooks with chart source sheets, pure-Rust PDF 1.4 report exporter with vector charts, CSV.
* CLI (`crates/cli`): `savdump`, `vars`, `run` (`--csv`/`--html`/`--xlsx`/`--spv`/`--pdf`/`--data`), `spv`, `licence`.
* Plugins & SDKs: Python SPSS extension bundle (`plugins/python/`), VS Code `.sps` extension (`plugins/vscode/`, v0.2.0), JetBrains IntelliJ plugin scaffold (`plugins/jetbrains/`).
* Licence & Billing: Ed25519 `SBH1` keys; live Stripe Pro/Team/Site (`ALLOW_LIVE=1` + `livemode` guard); durable SQLite store (`bun:sqlite` on `/data/stubhead.db`); webhook issuance, renewal, refund revocation (`charge.refunded`), subscription cancellation cascade revocation (`customer.subscription.deleted`), seat-limit enforcement (Team 5 seats), tenant-isolated Saved Projects (`/api/projects`), headless Batch API (`/api/batch` with Bearer or cookie auth), XLSX/SPV/PDF export (`/api/export`).

## Next actions (M4)

1. Desktop app build (Tauri) with offline licence sharing the CLI engine.
2. Corpus top-up to 300+ `.sav` files and extended fuzzing campaign.
3. Code signing certificates (macOS/Windows) on tag-only release builds and marketplace listings (VS Code / Open VSX / JetBrains).
4. Push PSPP conformance past 65%+ and add Site-tier SSO / transactional receipt email.

## Approvals / credentials owed by Adam (optional)

* `VSCE_PAT` / `OVSX_PAT` if publishing the VS Code extension to Visual Studio Marketplace / Open VSX (the `.vsix` is already attached to GitHub Releases).
* Code signing certificates (Apple Developer / Azure Trusted Signing) for signed macOS/Windows desktop installers.
