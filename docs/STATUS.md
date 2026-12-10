# Status

**Milestone:** `v0.5.0` (10 Dec 2026) on top of M4 (2 Dec 2026, `v0.4.0`). Live at **https://stubhead.com**
(with `www.stubhead.com` 301 → apex, Cloudflare DNS + Email Routing `support@stubhead.com`,
live Stripe on ALGD shared `acct_1UKO7rISCz7PyaP9`, ALGD LTD legal & support pages at `/terms`,
`/privacy`, `/refunds`, `/support`, `/download`, `/compare`, `/migrate`, public repo
`Huckcity/stubhead` with macOS Developer ID & Windows Azure Trusted Signing configured on
tag-only GitHub Releases, native Tauri v2 desktop app, Site-tier OIDC SSO, and persistent
encrypted SQLite volume `/data/stubhead.db`).

## v0.5.0 (10 Dec 2026)

* **One file-access policy** (`Session::file_access`, `crates/syntax/src/fsio.rs`): every syntax file read and write goes through one module, enforced by a test. Hosted `--data` runs can touch only the uploaded dataset. Before this, `MSAVE`, `MCONVERT`, `SYSFILE INFO`, `APPLY DICTIONARY`, `MATCH FILES /TABLE`, `FACTOR /MATRIX=IN` and `MGET` slipped past the verb lists.
* **Licence gate in the released CLI** (`licence-gate` feature, on only in `release.yml`): `savdump`, `vars`, `spv`, `licence`, inline `DATA LIST` syntax and `run --demo` are free. Syntax that opens your own files, and `--data`, need an SBH1 key. This is the same rule as the desktop app and the hosted workbench.
* **`SAVE`/`XSAVE OUTFILE` write the file.** They used to keep it in memory only. `/RENAME`, `/KEEP`, `/DROP`, `/UNSELECTED`, `/COMPRESSED`, `/ZCOMPRESSED` and `/UNCOMPRESSED` are supported.
* **Variable lists:** `a TO b` and `ALL` now expand in FREQUENCIES, DESCRIPTIVES, CORRELATIONS, REGRESSION and T-TEST. Before, `q1 TO q3` silently meant `q1 q3`. T-TEST also accepts `GROUPS=`/`PAIRS=`/`TESTVAL=` without a leading slash.
* **PSPP judge** runs single-argument `AT_CHECK` setup steps for their side effects.

## Scoreboard (last full run: 2026-12-02 12:49 UTC)

| Judge | Result |
|---|---|
| SAV/ZSAV/POR vs pyreadstat (read & round-trip) | 340/340 files, 100.0% (10 unreadable fixtures skipped) |
| PSPP conformance | 252/373 scored checks (67.6%, up from 57.9% in M3, 50.4% in M2, 25.1% in M1 — clears ≥ 65% M4 gate) |
| Statistics vs SciPy/statsmodels/lifelines/NIST StRD | 1,885/1,885 cells (100.0%) across 19 procedures + NIST StRD certified sets |
| CTABLES & MRSETS vs numpy/scipy | 44/44 cases (100.0%, incl. multi-banner APA COMPARETEST & unweighted/weighted/effective bases) |
| SPV read/write | 62/62 checks (100.0%) |
| Charts (SVG + Chromium + SPV + XLSX) | 117/117 checks (100.0%) across Bar, Line, Histogram, Scatter, Boxplot, Normal Q-Q |
| PDF report exporter (`pdf-report`) | 37/37 checks (100.0%, pure-Rust PDF 1.4 + vector charts validated with `pypdf`) |
| Desktop Tauri v2 (`desktop-tauri`) | 22/22 checks (100.0%, native backend, offline `SBH1` gating, `.spv`/`.xlsx`/`.pdf` export, signed release workflow) |
| Hosted workbench, SSO, email & billing (`web-hosted-m2`) | 42/42 checks (100.0%, SQLite durability, revocation, seats, projects, batch API, PDF export, Site OIDC PKCE/RS256 SSO, receipt email, `/download`, `/support`, `/compare`, `/migrate`, legal, live-guard, Python SDK) |
| End to end (real `.sav` → DESCRIPTIVES → numpy) | 77,040/77,040 cells (100.0%) across 278 `.sav` files |

Corpus: 340 system/portable files (PSPP, ReadStat, Dataverse, Zenodo, GitHub samples, plus deterministic 154-file M4 edge-case matrix via `bench/generate_m4_corpus.py`).

## What works

* `.sav`/`.zsav`/`.por` read & write (including `IMPORT` and `EXPORT`/`XEXPORT` syntax), zero-dependency ODS import (`GET DATA /TYPE=ODS`), zip-bomb/block-aliasing guards, and 2,400-iteration parser fuzzing across `.sav`/`.zsav`/`.por`.
* Syntax engine: tokenizer, `DATA LIST`, `GET FILE`, `GET DATA` (`TXT`, `XLSX`, `ODS`), `SAVE`, `IMPORT`/`EXPORT`, `COMPUTE`/`RECODE`/`COUNT`/`AUTORECODE`/`SELECT IF`/`DO IF`/`DO REPEAT`/`LOOP`/`INPUT PROGRAM`/`AGGREGATE`/`FLIP`/`RANK`/`MATCH FILES`/`SPLIT FILE`/`TEMPORARY`/`WEIGHT BY`/`FILTER BY`, `DEFINE`/`DISPLAY MACROS`, `APPLY DICTIONARY`, `MRSETS` (`MDGROUP`/`MCGROUP`/`DELETE`/`DISPLAY`), `MATRIX`/`MCONVERT`/`MATRIX DATA`, `NPAR TESTS`, `QUICK CLUSTER`, `VARIABLE LEVEL`, `OUTPUT MODIFY`. (`HOST`/`INCLUDE`/`INSERT` intentionally blocked for hosted & desktop security.)
* Custom Tables (`crates/ctables`): full stub-and-banner engine (`/TABLE` `+`, `>`, `BY`, `$mrset` Multiple Response Sets, `UNWEIGHTED COUNT`, `WEIGHTED COUNT`, Kish's `EFFECTIVE BASE`, `/CATEGORIES` totals/subtotals, `/PCOMPUTE` net boxes & NPS, `/PPROPERTIES`, `/SLABELS`, `/CLABELS`, `/VLABELS`, `/TITLES`, `/WEIGHT`, `/HIDESMALLCOUNTS`, stacked multi-banner `/COMPARETEST` with `APA=YES` & `MINBASE`, SPSS 32 AEMPIRICAL quantiles).
* Statistics (`crates/stats`): 19 judged procedures — `DESCRIPTIVES`, `FREQUENCIES`, `CROSSTABS` (incl. 3-way layers), `T-TEST`, `CORRELATIONS`, `PARTIAL CORR`, `REGRESSION` (Householder QR OLS, NIST StRD verified, `CI`/`TOL`/`VIF`/`BCOV`/`/ORIGIN`/`/SAVE`), `MEANS`, `ONEWAY`, `EXAMINE` (Shapiro-Wilk, `/ID`, Boxplot & Normal Q-Q charts), `GLM`/`UNIANOVA`, `LOGISTIC REGRESSION`, `FACTOR` (`MATRIX=IN`, `AIC`, `COVARIANCE`), `RELIABILITY`, `KM`, `COXREG`, `MIXED`, `CSDESCRIPTIVES`, `ROC`, plus `GRAPH` chart emission.
* Output (`crates/output`): SVG renderer (Bar, Line, Histogram, Scatter, Boxplot, Normal Q-Q), HTML with inline SVG, `.spv` read/write including lossless chart members, XLSX workbooks with chart source sheets, pure-Rust PDF 1.4 report exporter with vector charts, CSV.
* CLI & Native Desktop (`crates/cli`, `desktop/`): `savdump`, `vars`, `run` (`--csv`/`--html`/`--xlsx`/`--spv`/`--pdf`/`--data`), `spv`, `licence`, plus Tauri v2 desktop app (`desktop/src-tauri/` + `desktop/ui/`) sharing the same Rust engine and offline `SBH1` licence path.
* Signed Releases (`.github/workflows/release.yml`): tag-only (`v*`) GitHub-hosted builds for 5 CLI targets + 3-OS Tauri desktop installers with macOS Developer ID signing & Apple notarisation (`MAC_CSC_LINK`, `APPLE_*`) and Windows Azure Trusted Signing (`AZURE_*`, `TRUSTED_SIGNING_*`).
* Plugins & SDKs: Python SPSS extension bundle (`plugins/python/`), VS Code `.sps` extension published to Visual Studio Marketplace (`stubhead.stubhead-sps` `0.3.0`, `https://marketplace.visualstudio.com/items?itemName=stubhead.stubhead-sps`, `stubhead.com` DNS TXT verified), JetBrains IntelliJ plugin scaffold (`plugins/jetbrains/`).
* Hosted Workbench & Enterprise Billing (`site/`): Ed25519 `SBH1` keys; live Stripe Pro/Team/Site (`ALLOW_LIVE=1` + `livemode` guard); durable SQLite store (`bun:sqlite` on `/data/stubhead.db`); webhook issuance, renewal, refund/cancellation revocation, seat-limit enforcement, tenant-isolated Saved Projects (`/api/projects`), Batch API (`/api/batch`), Site-tier OIDC PKCE+RS256 SSO (`/api/sso/*`), transactional receipt & licence emails (`site/email.ts`), and `/download`, `/support`, `/compare`, `/migrate`, `/terms`, `/privacy`, `/refunds`.

## Remaining operator-only items

* None — all M1–M4 milestones, live domain/billing, signed macOS/Windows releases, and VS Code Marketplace listing are complete.
