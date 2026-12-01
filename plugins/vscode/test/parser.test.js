"use strict";
const assert = require("node:assert");
const { parseCsv, tablesFromCsv } = require("../src/csv.js");

const csv = [
  "Table: Descriptive Statistics",
  ",N,Mean,Std Dev",
  "age,500,41.64,13.84",
  "Valid N (listwise),500,,",
  "",
  "Table: Correlations",
  ",r,p",
  "age,1.00,.",
].join("\n");

const rows = parseCsv(csv);
assert.deepStrictEqual(rows[0], ["Table: Descriptive Statistics"]);
assert.deepStrictEqual(rows[1], ["", "N", "Mean", "Std Dev"]);
assert.deepStrictEqual(rows[2], ["age", "500", "41.64", "13.84"]);

const tables = tablesFromCsv(csv);
assert.strictEqual(tables.length, 2);
assert.strictEqual(tables[0].title, "Descriptive Statistics");
assert.deepStrictEqual(tables[0].headers, ["Variable", "N", "Mean", "Std Dev"]);
assert.strictEqual(tables[0].rows.length, 2);
assert.deepStrictEqual(tables[0].rows[0], ["age", "500", "41.64", "13.84"]);
assert.strictEqual(tables[1].title, "Correlations");

const quoted = parseCsv('a,"b,c","d""e"\n');
assert.deepStrictEqual(quoted[0], ["a", "b,c", 'd"e']);

const plain = tablesFromCsv("a,b\n1,2\n");
assert.deepStrictEqual(plain[0].headers, ["a", "b"]);
assert.deepStrictEqual(plain[0].rows, [["1", "2"]]);

console.log("csv parser tests passed");
