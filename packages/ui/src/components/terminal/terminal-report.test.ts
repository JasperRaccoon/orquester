import assert from "node:assert/strict";
import { it } from "node:test";
import { isColourReport, isTerminalReport } from "./terminal-report";

it("tells xterm's own answers from what the user typed", () => {
  for (const report of ["\x1b]10;rgb:e4e4/e4e4/e7e7\x1b\\", "\x1b]11;rgb:0a0a/0a0a/0a0a\x07", "\x1b]4;1;rgb:f8f8/7171/7171\x1b\\"]) {
    assert.ok(isColourReport(report) && isTerminalReport(report), JSON.stringify(report));
  }
  for (const report of ["\x1b[?1;2c", "\x1b[>0;276;0c", "\x1b[12;40R", "\x1b[1;1R", "\x1b[1;40R", "\x1b[?1;2R", "\x1b[0n", "\x1b[I", "\x1b[O", "\x1bP>|xterm.js(6)\x1b\\"]) {
    assert.ok(isTerminalReport(report) && !isColourReport(report), JSON.stringify(report));
  }
  for (const typed of ["a", "\r", "\x1b", "\x03", "\x1b[A", "\x1b[1;5C", "\x1bOP", "\x1b[200~pasted\x1b[201~", "\x1b\r", "\x1b[15~", "\x1b]", "\x1b[1;2R", "\x1bP"]) {
    assert.equal(isTerminalReport(typed), false, JSON.stringify(typed));
  }
});
