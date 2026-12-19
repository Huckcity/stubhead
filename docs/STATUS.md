# Status

**Milestone:** `v0.5.1` (16 Dec 2026) on top of M4 (2 Dec 2026, `v0.4.0`). Live at **https://stubhead.com**
(with `www.stubhead.com` 301 → apex, Cloudflare DNS + Email Routing `support@stubhead.com`,
live Stripe on ALGD shared `acct_1UKO7rISCz7PyaP9`, ALGD LTD legal & support pages at `/terms`,
`/privacy`, `/refunds`, `/support`, `/download`, `/compare`, `/migrate`, public repo
`Huckcity/stubhead` with macOS Developer ID & Windows Azure Trusted Signing configured on
tag-only GitHub Releases, native Tauri v2 desktop app, Site-tier OIDC SSO, and persistent
encrypted SQLite volume `/data/stubhead.db`).

## Unreleased (main)

* **Expressions name only what exists** (`crates/syntax/src/expr.rs`, `resolve`). An unknown function or variable in COMPUTE, IF, DO IF/ELSE IF, LOOP or SELECT IF evaluated to system-missing without a word; so did most standard functions. Now an unknown name is an error with PSPP's wording ("No function or vector named X.", "Unknown identifier x."), a documented function Stubhead doesn't evaluate yet (dates, NUMBER/STRING, most distributions, RV.*) is an error saying so, and argument counts and `.n` suffixes are checked as in PSPP. New, per PSPP `operations.def`: `ANY`, `RANGE`, `SD`, `VARIANCE`, `CFVAR`, `MEDIAN`, `MEAN.n`/`SUM.n`/`MIN.n`/`MAX.n`, `a TO b` inside function arguments, string `MIN`/`MAX`, `ACOS`/`ASIN`/`ATAN`, `MOD10`, `RND`/`TRUNC` with multiple and fuzz bits, `INDEX`/`RINDEX` (2 and 3 arguments), `REPLACE`, `STRUNC`, two-argument `LTRIM`/`RTRIM`/`SUBSTR`, `VALUELABEL`, `CDF.NORMAL`, `PDF.NORMAL`, `IDF.NORMAL`, `CDFNORM`, `PROBIT`, `CDF.CHISQ`, `SIG.CHISQ`, `CDF.F`, `SIG.F`, `CDF.T` (a 278-value grid matches SciPy within 1e-10).
* **VECTOR and scratch variables work.** `VECTOR v = a TO d` created a stray `v1` and `v(i)` read system-missing; vectors are now recorded and read and written (`COMPUTE v(#i) = …`, `IF (…) v(i) = …`). `COMPUTE #x = …` wrote a visible data column that `#x` never read back; scratch variables now stay out of the file, start at 0 and carry from case to case, as in PSPP. A `LOOP` over an ordinary variable now sets it.
* **Variable lists refuse unknown names.** `FREQUENCIES age nosuchvar`, `CORRELATIONS /VARIABLES=age nosuchvar` and the like ran on the known names alone; the ten everyday procedures now stop with "nosuchvar is not a variable name". `RECODE nosuchvar` was a no-op and `RECODE a TO c` expanded by name pattern; both now follow the dictionary. `SORT CASES BY a b (D)` sorted `a` ascending (PSPP applies a direction to the whole list before it) and `(X)` or an unknown variable was ignored; all fixed. PSPP Autotest is unchanged (258/373, identical case by case); stats 1,885/1,885, CTABLES 44/44, e2e 29,154/29,154.
* **Subcommand grammar for the ten everyday procedures** (`crates/syntax/src/grammar.rs`: FREQUENCIES, DESCRIPTIVES, CROSSTABS, MEANS, T-TEST, ONEWAY, CORRELATIONS, REGRESSION, EXAMINE, RELIABILITY). These procedures matched subcommands and keywords by exact name, so SPSS's three-letter abbreviations (`/STA=SEM`, `/CRI=CI(.90)`, `/POS=TUK`) and typos (`/STATISITCS=ALL`) ran the defaults silently. An 18 Dec sweep of 91 everyday spellings found 54 such misses. Abbreviations now resolve to the full name before any parser sees them. An unknown subcommand or keyword stops with an error naming the expected words, as in SPSS. A documented feature that isn't implemented yet (for example `/POSTHOC=SNK`, `RELIABILITY /MODEL=PARALLEL`, `MEANS /CELLS=NPCT`, `REGRESSION /REGWGT`, `FREQUENCIES /FORMAT=DFREQ`, `DESCRIPTIVES /SORT`) prints a warning saying it was ignored. Until now those were all dropped silently. PSPP Autotest is unchanged (258/373, identical case by case).
* **T-TEST confidence level.** `/CRITERIA=CI(.90)` computed a 90% interval but labelled it "95% CI". `CI(90)` and `CIN(90)` printed blank intervals. The header now states the level, and a value above 1 is read as a percentage. The 90% interval matches SciPy.

## v0.5.1 (16 Dec 2026)

* **`+`/`-` command prefixes run the command.** Batch syntax may start a command with `+` or `-`. `+FREQUENCIES VARIABLES=r.` used to print nothing and exit 0, because the sign was taken as the command name and an empty name was skipped. The sign is now dropped before the name is read, and anything left that is neither data nor a named command (`1 + 2.`) stops with "expecting command name" instead of being skipped. PSPP Autotest is unchanged (258/373, identical case by case).
* **CROSSTABS `/COUNT`.** ASIS|CASE|CELL with ROUND|TRUNCATE, as SPSS's Crosstabs dialog pastes (`/COUNT ROUND CELL`). Before, the subcommand was ignored, so pasted syntax printed unrounded weighted counts. An omitted `/COUNT` means ASIS (PSPP's documented default and its own Autotest). The 3-way path no longer applies CASE ROUND to every weighted table.
* **One-tailed Fisher exact test** follows SPSS Algorithms Appendix 5. It used to sum the lower tail of cell a every time, which was wrong in 5 of the 8 one-tailed cells in PSPP's crosstabs tests.
* **Split Values tables show value labels** (`region, North`, not `1.00`).
* **Site:** `/run-spss-syntax-online` guide with two worked examples checked against SciPy and pandas; `recode` and `inline` workbench presets, loadable with `/?try=<preset>#workbench`.
* **Hosted runs refuse commands by verb only.** `stubhead run --data` used to refuse any script with FILE, GET, SAVE, HOST, IMPORT, EXPORT or INSERT *anywhere* in it, so `SPLIT FILE`, a label like 'file a claim', a variable called `save` or a `TITLE` mentioning "host" never ran on stubhead.com. The CLI now reads the script with the engine's tokenizer and refuses only a command whose verb is a file or shell command. The server's own copy of the word list is gone. The engine still refuses HOST/INCLUDE/INSERT in every build, and the FileAccess policy still refuses every file except the dataset (tests cover commands built by DEFINE macros and DO REPEAT).
* **SPLIT FILE output names each group.** With `SPLIT FILE BY` (LAYERED, the default), procedures whose tables can't be layered (DESCRIPTIVES, CROSSTABS, MEANS, T-TEST, CORRELATIONS, REGRESSION and more) printed one table per group with nothing to say which group it was for. Each group now follows a Split Values table, as SEPARATE does. This parts from PSPP in one Autotest check, `MEANS split`, where PSPP itself prints unlabelled groups; PSPP is 258/373 on this build for that reason only.
* **VALUE LABELS replaces, ADD VALUE LABELS relabels.** Both used to append, and lookups took the first match, so relabelling a category (including one from the `.sav`) silently did nothing.

## v0.5.0 (10 Dec 2026)

* **One file-access policy** (`Session::file_access`, `crates/syntax/src/fsio.rs`): every syntax file read and write goes through one module, enforced by a test. Hosted `--data` runs can touch only the uploaded dataset. Before this, `MSAVE`, `MCONVERT`, `SYSFILE INFO`, `APPLY DICTIONARY`, `MATCH FILES /TABLE`, `FACTOR /MATRIX=IN` and `MGET` slipped past the verb lists.
* **Licence gate in the released CLI** (`licence-gate` feature, on only in `release.yml`): `savdump`, `vars`, `spv`, `licence`, inline `DATA LIST` syntax and `run --demo` are free. Syntax that opens your own files, and `--data`, need an SBH1 key. This is the same rule as the desktop app and the hosted workbench.
* **`SAVE`/`XSAVE OUTFILE` write the file.** They used to keep it in memory only. `/RENAME`, `/KEEP`, `/DROP`, `/UNSELECTED`, `/COMPRESSED`, `/ZCOMPRESSED` and `/UNCOMPRESSED` are supported.
* **Variable lists:** `a TO b` and `ALL` now expand in FREQUENCIES, DESCRIPTIVES, CORRELATIONS, REGRESSION and T-TEST. Before, `q1 TO q3` silently meant `q1 q3`. T-TEST also accepts `GROUPS=`/`PAIRS=`/`TESTVAL=` without a leading slash.
* **PSPP judge** runs single-argument `AT_CHECK` setup steps for their side effects.

## Scoreboard (v0.5.1 run: 2026-12-16)

| Judge | Result |
|---|---|
| SAV/ZSAV/POR vs pyreadstat (read & round-trip) | 193/193 files on the 10 Dec corpus (100.0%, v0.5.1 run 16 Dec). The v0.4.0 run had 340/340 on a larger corpus; GitHub code search returned nothing on 10 Dec. The reader is unchanged since v0.4.0. |
| PSPP conformance | 258/373 scored checks (69.2%; v0.5.0 had 259, and the one check lost is `MEANS split`, where Stubhead labels split groups and PSPP doesn't (12 Dec decision); 67.6% in v0.4.0, 57.9% in M3, 50.4% in M2 and 25.1% in M1) |
| Statistics vs SciPy/statsmodels/lifelines/NIST StRD | 1,885/1,885 cells (100.0%) across 19 procedures plus the NIST StRD certified sets |
| CTABLES & MRSETS vs numpy/scipy | 44/44 cases (100.0%) |
| SPV read/write | 62/62 checks (100.0%) |
| Charts (SVG + Chromium + SPV + XLSX) | 117/117 checks (100.0%) |
| PDF report exporter (`pdf-report`) | 37/37 checks (100.0%) |
| Desktop Tauri v2 (`desktop-tauri`) | 22/22 checks (100.0%) |
| Hosted workbench, SSO, email & billing (`web-hosted-m2`) | 42/42 checks (100.0%) |
| End to end (real `.sav` → DESCRIPTIVES → numpy) | 29,154/29,154 cells (100.0%) on the 10 Dec corpus. The v0.4.0 run had 77,040/77,040 across 278 files. |

Judge environment: `uv run --no-project --with pyreadstat --with numpy --with scipy --with statsmodels --with pandas --with lifelines --with pypdf --with cryptography --with openpyxl --with lxml python -I bench/scoreboard.py`. Without `openpyxl` the spv and charts judges fail on their XLSX checks.

Corpus: `bench/fetch_corpus.sh`, plus the deterministic 154-file M4 edge-case matrix from `bench/generate_m4_corpus.py`. The GitHub code-search step silently gets nothing when rate-limited (`2>/dev/null … || true`), so the corpus size varies from run to run.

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
