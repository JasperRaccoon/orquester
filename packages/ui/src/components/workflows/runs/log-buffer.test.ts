import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { appendLog, EMPTY_LOG, visibleLogLines } from "./log-buffer.ts";

const ESC = "\u001b";

// Failure modes: terminal controls leak into output, split chunks lose text,
// or CR progress is duplicated.
describe("the log buffer", () => {
  it("drops colours, cursor moves, OSC titles and links", () => {
    const state = appendLog(EMPTY_LOG, [
      `${ESC}[1;32mok${ESC}[0m done`,
      `${ESC}[2K${ESC}[1Gprogress`,
      `${ESC}]0;title${ESC}\\text`,
      `${ESC}]8;;https://x.dev\u0007link${ESC}]8;;\u0007`,
      `${ESC}(Bplain`,
      "a\u0007b\u0000c",
      "tabs\tand",
      "nothing to do"
    ].join("\n"));
    assert.deepEqual(visibleLogLines(state), ["ok done", "progress", "text", "link", "plain", "abc", "tabs\tand", "nothing to do"]);
  });

  it("carries an escape sequence split across chunks", () => {
    let state = appendLog(EMPTY_LOG, `${ESC}[3`);
    state = appendLog(state, `1mred${ESC}[0m\n`);
    assert.deepEqual(visibleLogLines(state), ["red"]);
  });

  it("carries an OSC or DCS string split inside its terminator", () => {
    for (const opening of ["]0;title", "]8;;https://x.dev", "Pq\u0007data"]) {
      const state = appendLog(appendLog(EMPTY_LOG, `a${ESC}${opening}${ESC}`), "\\text\n");
      assert.deepEqual(visibleLogLines(state), ["atext"], opening);
    }
  });

  it("keeps what a terminal would show", () => {
    let state = appendLog(EMPTY_LOG, "10%\r");
    state = appendLog(state, "60%\r");
    assert.deepEqual(visibleLogLines(state), ["60%"]);
    state = appendLog(state, "100%\nnext\r\n");
    assert.deepEqual(visibleLogLines(state), ["100%", "next"]);
  });

  it("splits chunks into lines and keeps the line in progress", () => {
    let state = appendLog(EMPTY_LOG, "one\ntw");
    assert.deepEqual(visibleLogLines(state), ["one", "tw"]);
    state = appendLog(state, "o\nthree\n");
    assert.deepEqual(visibleLogLines(state), ["one", "two", "three"]);
  });
});
