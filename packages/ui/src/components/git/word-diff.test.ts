import assert from "node:assert/strict";
import test from "node:test";

import { parseUnifiedDiff } from "./git-diff";
import { changedWords, hunkChangedWords } from "./word-diff";

const marked = (line: string, ranges: readonly (readonly [number, number])[]) => ranges.map(([from, to]) => line.slice(from, to));

test("marks the words that changed on each side, joining neighbours parted by a blank", () => {
  const before = "const delay = base * attempt;";
  const after = "const delay = base * 2 ** attempt;";
  const words = changedWords(before, after);
  assert.deepEqual(marked(before, words.before), []);
  assert.equal(marked(after, words.after).join("").replace(/\s/g, ""), "2**");

  const renamed = changedWords("return old name here;", "return new title here;");
  assert.deepEqual(marked("return old name here;", renamed.before), ["old name"]);
  assert.deepEqual(marked("return new title here;", renamed.after), ["new title"]);
});

test("leaves two unrelated lines unmarked", () => {
  assert.deepEqual(changedWords("import fs from 'node:fs';", "export class Queue {}"), { before: [], after: [] });
});

test("reads each removed line against the added line at the same place in the run", () => {
  const { hunks } = parseUnifiedDiff(
    ["--- a/a.ts", "+++ b/a.ts", "@@ -1,3 +1,4 @@", " keep", "-let one = 1;", "-let two = 2;", "+let one = 10;", "+let two = 20;", "+let three = 3;"].join("\n")
  );
  const rows = hunks[0]!.rows;
  const words = [...hunkChangedWords(rows)].map(([index, ranges]) => [rows[index]!.text, marked(rows[index]!.text, ranges)]);
  assert.deepEqual(words, [
    ["let one = 1;", ["1"]],
    ["let one = 10;", ["10"]],
    ["let two = 2;", ["2"]],
    ["let two = 20;", ["20"]]
  ]);
});
