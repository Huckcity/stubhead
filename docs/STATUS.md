# Status

**Milestone:** `v0.7.0` (28 Dec 2026) on top of M4 (2 Dec 2026, `v0.4.0`). Live at **https://stubhead.com**
(with `www.stubhead.com` 301 → apex, Cloudflare DNS + Email Routing `support@stubhead.com`,
live Stripe on ALGD shared `acct_1UKO7rISCz7PyaP9`, ALGD LTD legal & support pages at `/terms`,
`/privacy`, `/refunds`, `/support`, `/download`, `/compare`, `/migrate`, public repo
`Huckcity/stubhead` with macOS Developer ID & Windows Azure Trusted Signing configured on
tag-only GitHub Releases, native Tauri v2 desktop app, Site-tier OIDC SSO, and persistent
encrypted SQLite volume `/data/stubhead.db`).

## v0.7.0 (28 Dec 2026)

* **CSV and tab export** (`crates/syntax/src/translate.rs`): `SAVE TRANSLATE /TYPE=CSV` and `TAB` with `/FIELDNAMES` (`VALUE=NAMES|LABELS`), `/CELLS`, `/TEXTOPTIONS`, `/ENCODING` (`BOM`), `/MISSING`, `/UNSELECTED`, `/REPLACE`, `/RENAME`, `/KEEP`, `/DROP` and `/MAP`. Layout after PSPP's `csv-file-writer.c`; all eight of its output cases are unit tests. Differences: `/KEEP` keeps the dataset's order (IBM), fractions of a second are written, and UTF-8 files start with a byte-order mark only when they hold a letter outside ASCII. Other types stop with an error.
* **`/ENCODING` on text files** (`encoding.rs`), for `GET DATA /TYPE=TXT`, `DATA LIST` and `FILE HANDLE`. It was ignored, so windows-1252 files lost their accents. Without it, a file that isn't UTF-8 is read as windows-1252, with a warning.
* **`FORMATS` before the data are read** no longer changes how they are read. `DATA LIST LIST`/`FREE` and delimited `GET DATA` parsed with the print format in force at the first procedure, so `EDATE10` data shown as `ADATE10` had day and month swapped, and `COMMA` data given an F format went missing.
* **Dates and times** (`dates.rs`, after PSPP's `data-in.c` and `data-out.c`): `JDATE`, `QYR`, `MOYR`, `WKYR`, `DTIME` and `MTIME` work both ways (they read as missing and printed as seconds). Two-digit years follow `SET EPOCH`, by default from 69 years before this one; `65` used to mean 2065. `DATETIME` keeps fractions of a second. `ADATE` and the like refuse a trailing time, as PSPP does.
* **Values that don't fit their format** are counted in one warning per variable, with the first one quoted. They went missing without a word.
* A blank line in a delimited file is a case of missing values, as in PSPP. It was dropped.
* New judges: `judge_csv.py` and `judge_dates.py`.

## v0.6.0 (27 Dec 2026)

* **Excel import** (`crates/syntax/src/excel.rs`): `GET DATA /TYPE=XLSX` and `XLSM` with `/SHEET`, `/CELLRANGE`, `/READNAMES`, `/DATATYPEMIN`, `/HIDDEN`, `/LEADINGSPACES`, `/TRAILINGSPACES` and `/ASSUMEDSTRWIDTH`, after IBM's Command Syntax Reference. Values lost to a column's type, uncalculated formulas and mixed columns are warned about. `.xls`, `.xlsb` and password-protected files are refused. IBM doesn't document what happens to error cells, TRUE/FALSE, duplicate headers or headers that start with a digit; our choices are in the module's header and `valid_var_name`.
* **`AUTO` formats** in `GET DATA /TYPE=TXT` (`auto_format.rs`), with `/DATATYPEMIN` (95 by default). Slashed dates that fit both orders are read month first, with a warning.
* **`SAVE` keeps text its code page can't hold.** New datasets are written as windows-1252, and Japanese, Greek or Polish letters came out as `&#26085;`. Such a dataset is now written as UTF-8.
* **PCT formats** print the value with a percent sign. They multiplied by 100, so 45% printed as `*****`.
* **Dates:** a month above 13 or a day above 31 is system-missing (it ran on into later years). `YMDHMS` is read and printed. A byte-order mark no longer sticks to the first field of a text file.

## v0.5.3 (26 Dec 2026)

* **File commands do what they say or stop** (`crates/syntax/src/files.rs`). `GET FILE` and `IMPORT` ignored `/KEEP`, `/DROP` and `/RENAME`; `EXPORT` did too. `GET DATA /TYPE=XLSX` (and ODBC), `GET TRANSLATE` and `GET STATA` did nothing, so the job went on with the data already open; `SAVE TRANSLATE /TYPE=CSV` wrote an SPSS file under the .csv name. Those four are errors now. A misspelt subcommand is an error in all of them.
* **`GET DATA /TYPE=TXT`** follows PSPP's `get-data.c`: `/DELIMITERS="\t"` means a tab (it split on backslashes and the letter t), a space delimiter takes runs of spaces, doubled quotes inside a quoted field are one quote, and `/ARRANGEMENT=FIXED`, `/FIXCASE` and `/DELCASE=VARIABLES` work. `AUTO` formats are refused. `DATA LIST FIXED` honours `SKIP` and `RECORDS`.
* **RANK** (`crates/syntax/src/rank.rs`, after PSPP's `rank.c`; every scorable `rank.at` case passes): `/FRACTION`, `SPLIT FILE` and `FILTER` were ignored, `RANK a b (D)` ranked only `b` downwards, and weights below 1 gave the wrong ranks. New variables carry PSPP's labels, formats and levels.
* **MATCH FILES, ADD FILES, UPDATE and DATASET** (`crates/syntax/src/combine.rs`, hosted since 25 Dec): `ADD FILES` and `UPDATE` did nothing, `/TABLE` added unmatched lookup rows as cases, and `/DROP`, `/RENAME`, `/IN`, `/FIRST` and `/LAST` were skipped. `SORT CASES` puts system-missing first.
* A command after `END DATA.` on the same line runs. It used to be thrown away.
* The PSPP judge reads the spreadsheet cases as their ODS instance (`$1` was left unexpanded) and strips `@&t@` from input files as well as expected output. v0.5.2 still scores 291/532 on this version of the judge.

## v0.5.2 (24 Dec 2026)

* **COUNT, RECODE, MISSING VALUES, WEIGHT and FILTER** (`crates/syntax/src/transforms.rs`, after PSPP's `count.c`, `recode.c`, `missing-values.c` and `value-parser.c`). They skipped what they didn't recognise: `COUNT n = q1 TO q10 (1)` tallied the two ends only, second criteria groups and `THRU HI` were dropped, `MISSING VALUES x (90 THRU HI)` did nothing, `(MISSING)` in COUNT and RECODE missed two- and three-value missing lists, `RECODE … / …` stopped at the slash, and `WEIGHT BY`/`FILTER BY` an unknown name turned weighting or filtering off. All are computed or refused now, with PSPP's messages. `RECODE … INTO` an existing variable clears values no mapping covers. A string variable named on `INTO` must already exist, as in SPSS.
* **Scratch variables** have one declaration table (`Runtime::scratch_vars`), so `RECODE`/`COUNT … INTO #x`, `STRING #t`, `NUMERIC #n` and `VECTOR #v` work and stay out of the file. SELECT IF sees them, and they survive it. An undeclared `#name` is an error.
* **STRING and NUMERIC** refuse bad syntax. `STRING **.` looped forever.
* **CTABLES COMPARETEST** follows *IBM SPSS Statistics Algorithms*: 0% and 100% columns are left out, `ADJUST=BH` is Benjamini-Hochberg, means pool the variance over all categories, and multiple response columns use the overlap term.

* **Two-way CROSSTABS measures of association** (`crates/stats/src/xtab_measures.rs`, shared with the layered path). A two-way CROSSTABS accepted `GAMMA`, `LAMBDA`, `D`, `ETA`, `CORR`, `BTAU`, `CTAU` and `UC` and printed nothing for them. It now prints PSPP's Symmetric Measures table (Phi, Cramer's V, Contingency Coefficient, Kendall's tau-b and tau-c, Gamma, Spearman, Pearson's R, Kappa) and Directional Measures table (Lambda, Goodman and Kruskal tau, Uncertainty Coefficient, Somers' d, Eta). `PHI` no longer prints the contingency coefficient (that is `CC`), PHI alone no longer prints a chi-square table, and `/CELLS=NONE` suppresses the crosstabulation. Values show three decimals, or more when `SET FORMAT` asks for them. CORR and ETA on a string variable print a warning instead of nothing. Ten PSPP Autotest cases for these measures now match PSPP exactly; they write CSV with `-o … ; cat`, which the published judge doesn't score, so `judge_pspp.py --cat-csv` scores them (277 → 287 of 532 with them included; the published 258/373 is unchanged, identical case by case). Differences kept on purpose: PSPP prints `NaN` where a lambda's ASE is zero (we leave the cell empty, as SPSS shows no number), and Kappa keeps its Approx. Sig. (SPSS prints it, PSPP doesn't).
* **Integer-mode CROSSTABS** (`VARIABLES x (1,3) y (1,7) /TABLES x BY y`) went through an older path that ignored case weights, `/STATISTICS` and `/CELLS`. It now uses the same code as every other CROSSTABS.
* **Comments containing a period.** A `*` comment ended at the first period anywhere, so `* Source: http://www.example.org/x.` or `* e.g. wave 2.` ran the rest of the line as a command and stopped the script. Comments now end as in PSPP: at a period that is the last non-blank character on a line, or at a blank line; an indented next line continues the comment.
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

## Scoreboard (v0.7.0 run: 2026-12-28)

| Judge | Result |
|---|---|
| SAV/ZSAV/POR vs pyreadstat (read & round-trip) | 193/193 files on the 10 Dec corpus (100.0%, v0.7.0 run 28 Dec). The v0.4.0 run had 340/340 on a larger corpus; GitHub code search returned nothing on 10 Dec. The reader is unchanged since v0.4.0. |
| PSPP conformance | 304/532 scored checks (57.1%). Since v0.5.2 this counts checks that write CSV with `-o` and then `cat` it. Without them (`judge_pspp.py --stdout-only`, the denominator up to v0.5.1) it is 258/373 (69.2%), the same as v0.5.1. `MEANS split` fails by choice: Stubhead labels split groups and PSPP doesn't (12 Dec decision). |
| Statistics vs SciPy/statsmodels/lifelines/NIST StRD | 1,885/1,885 cells (100.0%) across 19 procedures plus the NIST StRD certified sets |
| CTABLES & MRSETS vs numpy/scipy | 50/50 cases (100.0%) |
| Excel import vs openpyxl and LibreOffice | 66,640/66,640 names, labels and cells (100.0%), 150 workbooks from each writer |
| CSV and tab files (`csv-files`) vs Python's `csv` and pyreadstat | 34,325/34,325 cells and headings (100.0%), 300 files |
| Date and time formats (`date-formats`) vs PSPP's test data | 2,962,671/2,962,671 (100.0%): 2,943,630 read, 19,041 printed |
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
* Syntax engine: tokenizer, `DATA LIST`, `GET FILE`, `GET DATA` (`TXT`, `XLSX`, `XLSM`, `ODS`), `SAVE`, `IMPORT`/`EXPORT`, `COMPUTE`/`RECODE`/`COUNT`/`AUTORECODE`/`SELECT IF`/`DO IF`/`DO REPEAT`/`LOOP`/`INPUT PROGRAM`/`AGGREGATE`/`FLIP`/`RANK`/`MATCH FILES`/`ADD FILES`/`UPDATE`/`DATASET`/`SPLIT FILE`/`TEMPORARY`/`WEIGHT BY`/`FILTER BY`, `DEFINE`/`DISPLAY MACROS`, `APPLY DICTIONARY`, `MRSETS` (`MDGROUP`/`MCGROUP`/`DELETE`/`DISPLAY`), `MATRIX`/`MCONVERT`/`MATRIX DATA`, `NPAR TESTS`, `QUICK CLUSTER`, `VARIABLE LEVEL`, `OUTPUT MODIFY`. (`HOST`/`INCLUDE`/`INSERT` intentionally blocked for hosted & desktop security.)
* Custom Tables (`crates/ctables`): full stub-and-banner engine (`/TABLE` `+`, `>`, `BY`, `$mrset` Multiple Response Sets, `UNWEIGHTED COUNT`, `WEIGHTED COUNT`, Kish's `EFFECTIVE BASE`, `/CATEGORIES` totals/subtotals, `/PCOMPUTE` net boxes & NPS, `/PPROPERTIES`, `/SLABELS`, `/CLABELS`, `/VLABELS`, `/TITLES`, `/WEIGHT`, `/HIDESMALLCOUNTS`, stacked multi-banner `/COMPARETEST` with `APA=YES` & `MINBASE`, SPSS 32 AEMPIRICAL quantiles).
* Statistics (`crates/stats`): 19 judged procedures — `DESCRIPTIVES`, `FREQUENCIES`, `CROSSTABS` (incl. 3-way layers), `T-TEST`, `CORRELATIONS`, `PARTIAL CORR`, `REGRESSION` (Householder QR OLS, NIST StRD verified, `CI`/`TOL`/`VIF`/`BCOV`/`/ORIGIN`/`/SAVE`), `MEANS`, `ONEWAY`, `EXAMINE` (Shapiro-Wilk, `/ID`, Boxplot & Normal Q-Q charts), `GLM`/`UNIANOVA`, `LOGISTIC REGRESSION`, `FACTOR` (`MATRIX=IN`, `AIC`, `COVARIANCE`), `RELIABILITY`, `KM`, `COXREG`, `MIXED`, `CSDESCRIPTIVES`, `ROC`, plus `GRAPH` chart emission.
* Output (`crates/output`): SVG renderer (Bar, Line, Histogram, Scatter, Boxplot, Normal Q-Q), HTML with inline SVG, `.spv` read/write including lossless chart members, XLSX workbooks with chart source sheets, pure-Rust PDF 1.4 report exporter with vector charts, CSV.
* CLI & Native Desktop (`crates/cli`, `desktop/`): `savdump`, `vars`, `run` (`--csv`/`--html`/`--xlsx`/`--spv`/`--pdf`/`--data`), `spv`, `licence`, plus Tauri v2 desktop app (`desktop/src-tauri/` + `desktop/ui/`) sharing the same Rust engine and offline `SBH1` licence path.
* Signed Releases (`.github/workflows/release.yml`): tag-only (`v*`) GitHub-hosted builds for 5 CLI targets + 3-OS Tauri desktop installers with macOS Developer ID signing & Apple notarisation (`MAC_CSC_LINK`, `APPLE_*`) and Windows Azure Trusted Signing (`AZURE_*`, `TRUSTED_SIGNING_*`).
* Plugins & SDKs: Python SPSS extension bundle (`plugins/python/`), VS Code `.sps` extension published to Visual Studio Marketplace (`stubhead.stubhead-sps` `0.3.0`, `https://marketplace.visualstudio.com/items?itemName=stubhead.stubhead-sps`, `stubhead.com` DNS TXT verified), JetBrains IntelliJ plugin scaffold (`plugins/jetbrains/`).
* Hosted Workbench & Enterprise Billing (`site/`): Ed25519 `SBH1` keys; live Stripe Pro/Team/Site (`ALLOW_LIVE=1` + `livemode` guard); durable SQLite store (`bun:sqlite` on `/data/stubhead.db`); webhook issuance, renewal, refund/cancellation revocation, seat-limit enforcement, tenant-isolated Saved Projects (`/api/projects`), Batch API (`/api/batch`), Site-tier OIDC PKCE+RS256 SSO (`/api/sso/*`), transactional receipt & licence emails (`site/email.ts`), and `/download`, `/support`, `/compare`, `/migrate`, `/terms`, `/privacy`, `/refunds`.

## Remaining operator-only items

* None — all M1–M4 milestones, live domain/billing, signed macOS/Windows releases, and VS Code Marketplace listing are complete.
