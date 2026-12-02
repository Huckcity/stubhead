# Stubhead for JetBrains IDEs

IntelliJ Platform plugin adding `.sps` SPSS syntax highlighting and one-click
`stubhead run` execution across IntelliJ IDEA, PyCharm, DataSpell, CLion, and
other JetBrains IDEs.

* **Plugin ID:** `com.stubhead.sps`
* **Vendor:** ALGD LTD (`support@stubhead.com`, `https://stubhead.com`)
* **Engine boundary:** Contains no statistical engine code; invokes the local
  `stubhead` binary on `PATH` (or `STUBHEAD_BIN`).

## Features

* `.sps` file type registration (`SpsFileType`)
* Custom lexer & syntax highlighter (`SpsLexer`, `SpsSyntaxHighlighter`) covering
  all M1–M3 SPSS procedures (`CTABLES`, `MRSETS`, `MEANS`, `ONEWAY`, `EXAMINE`,
  `GLM`, `UNIANOVA`, `LOGISTIC`, `FACTOR`, `RELIABILITY`, `KM`, `COXREG`,
  `MIXED`, `CSDESCRIPTIVES`, `ROC`, `GRAPH`, `NPAR`, `QUICK CLUSTER`, and
  `PCOMPUTE`/`PPROPERTIES`/`COMPARETEST`/`SIGTEST`/`MDGROUP`/`MCGROUP`).
* **Run SPSS Syntax with Stubhead** (`Ctrl+Shift+R`, Tools menu, or editor
  context menu) executing `stubhead run <file.sps> --csv`.

## Build & Verify (JDK 21)

```sh
cd plugins/jetbrains
gradle buildPlugin        # produces build/distributions/stubhead-sps-jetbrains-0.2.0.zip
gradle verifyPlugin       # runs JetBrains Plugin Verifier against recommended IDEs
```

## Publish to JetBrains Marketplace

Export a permanent Marketplace upload token in `JETBRAINS_TOKEN` and run:

```sh
cd plugins/jetbrains
JETBRAINS_TOKEN="perm:..." gradle publishPlugin
```

## Licence

AGPL-3.0-or-later.
