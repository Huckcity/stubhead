"""Unit and integration tests for the Stubhead Python extension bundle."""

from __future__ import annotations

import os
import tempfile
import unittest
from pathlib import Path

import stubhead
from stubhead import RunResult, StubheadError, parse_csv_tables, spss_compat

REPO_ROOT = Path(__file__).resolve().parents[3]
DEMO_SAV = REPO_ROOT / "site" / "demo" / "demo.sav"


class TestCsvTableParser(unittest.TestCase):
    def test_parses_multiple_titled_tables(self) -> None:
        raw = "\n".join(
            [
                "Table: Descriptive Statistics",
                ",N,Mean,Std Dev",
                "age,500,41.64,13.84",
                "income,500,67628.00,19676.48",
                "",
                "Table: Frequencies",
                "Region,Frequency,Percent",
                '"North, East",120,24.0',
            ]
        )
        tables = parse_csv_tables(raw)
        self.assertEqual(len(tables), 2)
        self.assertEqual(tables[0]["title"], "Descriptive Statistics")
        self.assertEqual(tables[0]["columns"], ["Variable", "N", "Mean", "Std Dev"])
        self.assertEqual(len(tables[0]["rows"]), 2)
        self.assertEqual(tables[0]["rows"][0][0], "age")
        self.assertEqual(tables[1]["title"], "Frequencies")
        self.assertEqual(tables[1]["rows"][0][0], "North, East")

    def test_parses_untitled_and_empty_csv(self) -> None:
        self.assertEqual(parse_csv_tables(""), [])
        self.assertEqual(parse_csv_tables("   \n\n"), [])
        plain = parse_csv_tables("a,b\n1,2\n3,4\n")
        self.assertEqual(len(plain), 1)
        self.assertEqual(plain[0]["title"], "Output")
        self.assertEqual(plain[0]["columns"], ["a", "b"])
        self.assertEqual(plain[0]["rows"], [["1", "2"], ["3", "4"]])


class TestStubheadIntegration(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.binary = os.environ.get(
            "STUBHEAD_BIN", str(REPO_ROOT / "target" / "release" / "stubhead")
        )
        if not Path(cls.binary).exists():
            raise unittest.SkipTest(f"stubhead binary not found at {cls.binary}")
        if not DEMO_SAV.exists():
            raise unittest.SkipTest(f"demo.sav not found at {DEMO_SAV}")

    def tearDown(self) -> None:
        spss_compat.SetDefaultData(None)

    def test_read_sav(self) -> None:
        dump = stubhead.read_sav(DEMO_SAV, binary=self.binary)
        self.assertEqual(dump["n_cases"], 500)
        var_names = [v["name"] for v in dump["variables"]]
        self.assertIn("age", var_names)
        self.assertIn("income", var_names)
        self.assertEqual(len(dump["data"]["age"]), 500)

    def test_read_sav_df_optional_pandas(self) -> None:
        try:
            import pandas as pd  # noqa: F401
        except ImportError:
            self.skipTest("pandas not installed")
        df, meta = stubhead.read_sav_df(DEMO_SAV, binary=self.binary)
        self.assertEqual(len(df), 500)
        self.assertIn("age", df.columns)
        self.assertIn("income", df.columns)
        self.assertEqual(meta["n_cases"], 500)
        self.assertIn("age", meta["variable_labels"])

    def test_run_csv_and_tables(self) -> None:
        res = stubhead.run(
            "DESCRIPTIVES VARIABLES=age income satisfaction.",
            data=DEMO_SAV,
            format="csv",
            binary=self.binary,
        )
        self.assertIsInstance(res, RunResult)
        self.assertTrue(res.ok)
        self.assertEqual(res.returncode, 0)
        self.assertGreaterEqual(len(res.tables), 1)
        t0 = res.tables[0]
        self.assertEqual(t0["title"], "Descriptive Statistics")
        self.assertIn("Mean", t0["columns"])
        row_names = [r[0] for r in t0["rows"]]
        self.assertIn("age", row_names)
        self.assertIn("income", row_names)

    def test_run_html_and_xlsx_and_spv_roundtrip(self) -> None:
        html_res = stubhead.run(
            "DESCRIPTIVES VARIABLES=age.",
            data=DEMO_SAV,
            format="html",
            binary=self.binary,
        )
        self.assertTrue(html_res.ok)
        self.assertIn("<table", html_res.stdout)

        with tempfile.TemporaryDirectory(prefix="stubhead-py-test-") as tmp:
            xlsx_path = Path(tmp) / "out.xlsx"
            spv_path = Path(tmp) / "out.spv"

            xlsx_res = stubhead.run(
                "DESCRIPTIVES VARIABLES=age income.",
                data=DEMO_SAV,
                format="xlsx",
                out_path=xlsx_path,
                binary=self.binary,
            )
            self.assertTrue(xlsx_res.ok)
            self.assertTrue(xlsx_path.exists())
            self.assertEqual(xlsx_path.read_bytes()[:2], b"PK")

            spv_res = stubhead.run(
                "DESCRIPTIVES VARIABLES=age income.",
                data=DEMO_SAV,
                format="spv",
                out_path=spv_path,
                binary=self.binary,
            )
            self.assertTrue(spv_res.ok)
            self.assertTrue(spv_path.exists())
            self.assertEqual(spv_path.read_bytes()[:2], b"PK")

            spv_tables = stubhead.read_spv(spv_path, binary=self.binary)
            self.assertGreaterEqual(len(spv_tables), 1)
            self.assertEqual(spv_tables[0]["title"], "Descriptive Statistics")

    def test_licence_status(self) -> None:
        status = stubhead.licence_status(binary=self.binary)
        self.assertIsInstance(status, str)
        self.assertTrue(len(status) > 0)

    def test_spss_compat_submit_and_helpers(self) -> None:
        spss_compat.SetDefaultData(DEMO_SAV)
        self.assertEqual(spss_compat.GetDefaultData(), str(DEMO_SAV))
        self.assertEqual(spss_compat.GetCaseCount(binary=self.binary), 500)
        self.assertGreaterEqual(spss_compat.GetVariableCount(binary=self.binary), 5)

        res = spss_compat.Submit(
            [
                "DESCRIPTIVES VARIABLES=age.",
                "FREQUENCIES VARIABLES=region.",
            ],
            binary=self.binary,
        )
        self.assertTrue(res.ok)
        self.assertIs(spss_compat.GetLastResult(), res)
        titles = [t["title"] for t in res.tables]
        self.assertIn("Descriptive Statistics", titles)

    def test_validation_and_error_handling(self) -> None:
        with self.assertRaises(ValueError):
            stubhead.run("DESCRIPTIVES VARIABLES=age.", format="bogus", binary=self.binary)
        with self.assertRaises(ValueError):
            stubhead.run("DESCRIPTIVES VARIABLES=age.", format="spv", binary=self.binary)
        with self.assertRaises(StubheadError):
            stubhead.read_sav("/nonexistent/path/missing.sav", binary=self.binary)


if __name__ == "__main__":
    unittest.main()
