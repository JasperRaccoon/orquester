import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { findInTerminal, stepMatch, type SearchableLine } from "./terminal-search";

const COLS = 10;
/** Rows as xterm holds them: `>` marks a row wrapped from the one above; 日 takes two cells. */
function buffer(rows: string[]): (index: number) => SearchableLine | undefined {
  const lines = rows.map((raw) => {
    const isWrapped = raw.startsWith(">");
    const cells: { chars: string; width: number }[] = [];
    for (const char of isWrapped ? raw.slice(1) : raw) {
      const wide = char === "日";
      cells.push({ chars: char, width: wide ? 2 : 1 });
      if (wide) cells.push({ chars: "", width: 0 });
    }
    while (cells.length < COLS) cells.push({ chars: "", width: 1 });
    return {
      isWrapped,
      length: COLS,
      getCell: (x: number) => cells[x] && { getChars: () => cells[x]!.chars, getWidth: () => cells[x]!.width },
      translateToString: () => cells.filter((cell) => cell.width > 0).map((cell) => cell.chars || " ").join("")
    };
  });
  return (index) => lines[index];
}
const find = (rows: string[], query: string, limit?: number) => findInTerminal(rows.length, COLS, buffer(rows), query, limit);

describe("terminal search", () => {
  it("finds every hit in any case, in cells even after wide characters", () => {
    assert.deepEqual(find(["ErrorERROR", "", "日日 error"], "ERROR"), [
      { row: 0, column: 0, length: 5 },
      { row: 0, column: 5, length: 5 },
      { row: 2, column: 5, length: 5 }
    ]);
    assert.deepEqual(find(["İstanbul x"], "BUL"), [{ row: 0, column: 5, length: 3 }]);
    assert.deepEqual(find(["nothing"], ""), []);
  });

  it("finds text split by a wrap, and not across two separate lines", () => {
    assert.deepEqual(find(["cat src/ap", ">p.ts"], "app.ts"), [{ row: 0, column: 8, length: 6 }]);
    assert.deepEqual(find(["cat src/ap", "p.ts"], "app.ts"), []);
  });

  it("stops at the limit", () => {
    assert.equal(find(["aaaaaaaaaa"], "a", 3).length, 3);
  });

  it("starts at the newest hit and steps both ways, round the ends", () => {
    const hits = find(["x", "x", "x"], "x");
    assert.equal(stepMatch(hits, null, -1), 2);
    assert.equal(stepMatch(hits, { row: 2, column: 0 }, -1), 1);
    assert.equal(stepMatch(hits, { row: 0, column: 0 }, -1), 2);
    assert.equal(stepMatch(hits, { row: 2, column: 0 }, 1), 0);
    assert.equal(stepMatch([], null, 1), -1);
  });
});
