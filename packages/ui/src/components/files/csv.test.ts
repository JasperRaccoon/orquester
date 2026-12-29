import assert from "node:assert/strict";
import { it } from "node:test";
import { parseCsv, sortCsvRows } from "./csv";

it("keeps delimiters, quotes and line breaks inside a quoted field, across CRLF rows", () => {
  const table = parseCsv('\ufeffname,note\r\n"Ruiz, Marta","said ""yes""\nthen left"\r\n\r\nJonas,\r\n');
  assert.deepEqual(table.columns.map((c) => c.name), ["name", "note"]);
  assert.deepEqual(table.rows, [["Ruiz, Marta", 'said "yes"\nthen left'], ["Jonas", ""]]);
});

it("reads semicolons and tabs, names extra columns and tells numbers from text", () => {
  assert.deepEqual(parseCsv("a;b\n1,5;x").rows, [["1,5", "x"]]);
  const table = parseCsv("id\tcity\n1\tLugo\n-2.5e3\tVigo\textra\n");
  assert.deepEqual(table.columns, [
    { name: "id", numeric: true },
    { name: "city", numeric: false },
    { name: "Column 3", numeric: false }
  ]);
});

it("drops the row a cut file ends in the middle of", () => {
  assert.deepEqual(parseCsv("a,b\n1,2\n3", true).rows, [["1", "2"]]);
});

it("sorts numbers by value and leaves empty cells last both ways", () => {
  const rows = [["10"], [""], ["9"]];
  assert.deepEqual(sortCsvRows(rows, 0, true, false), [["9"], ["10"], [""]]);
  assert.deepEqual(sortCsvRows(rows, 0, true, true), [["10"], ["9"], [""]]);
  assert.deepEqual(rows, [["10"], [""], ["9"]]);
});

it("keeps a numeric column in order around a value that is no number", () => {
  const rows = [["3"], ["n/a"], ["1"], [""], ["2"]];
  assert.deepEqual(sortCsvRows(rows, 0, true, false), [["1"], ["2"], ["3"], ["n/a"], [""]]);
  assert.deepEqual(sortCsvRows(rows, 0, true, true), [["3"], ["2"], ["1"], ["n/a"], [""]]);
});
