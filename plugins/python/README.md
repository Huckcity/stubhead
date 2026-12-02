# Stubhead Python Extension Bundle

A lightweight Python wrapper and IBM SPSS `spss.Submit` compatibility layer for
the [Stubhead](https://stubhead.com) CLI engine.

* **Zero required runtime dependencies** (uses Python's standard library only).
* Optional `pandas` integration (`pip install stubhead[pandas]`) via `read_sav_df()` and `RunResult.to_dataframes()`.
* Drop-in `stubhead.spss_compat.Submit(...)` helper for migrating scripts written for IBM SPSS Python.

## Install

```sh
pip install ./plugins/python
# or with optional pandas support:
pip install "./plugins/python[pandas]"
```

The wrapper invokes the native `stubhead` binary found on `PATH` or pointed to
by `STUBHEAD_BIN` (or passed explicitly via `binary="..."`).

## Quick start

```python
import stubhead

# 1. Inspect a .sav / .zsav / .por file
dump = stubhead.read_sav("survey.sav")
print(dump["n_cases"], [v["name"] for v in dump["variables"]])

# Optional pandas DataFrame + metadata
df, meta = stubhead.read_sav_df("survey.sav")

# 2. Run SPSS syntax and access structured tables
res = stubhead.run(
    "DESCRIPTIVES VARIABLES=age income satisfaction.",
    data="survey.sav",
)
for table in res.tables:
    print(table["title"], table["columns"], len(table["rows"]))

# 3. Export to .spv and read .spv back
stubhead.run(
    "FREQUENCIES VARIABLES=region.",
    data="survey.sav",
    format="spv",
    out_path="report.spv",
)
tables = stubhead.read_spv("report.spv")

# 4. Check licence status
print(stubhead.licence_status())
```

## IBM SPSS `spss.Submit` compatibility

```python
from stubhead import spss_compat as spss

spss.SetDefaultData("survey.sav")
res = spss.Submit([
    "DESCRIPTIVES VARIABLES=age income.",
    "FREQUENCIES VARIABLES=region.",
])
print(len(res.tables), "tables produced")
```

## Running tests

```sh
STUBHEAD_BIN=/path/to/stubhead PYTHONPATH=plugins/python python3 -m unittest discover -s plugins/python/tests -v
```

## Licence

AGPL-3.0-or-later. Contains no statistical engine code; all computation is
performed by the `stubhead` binary.
