import assert from "node:assert/strict";
import { it } from "node:test";
import type { SystemProcessInfo } from "@orquester/api";
import { buildRows, type TableRow } from "./process-table";

const proc = (pid: number, name: string, cpuPercent: number): SystemProcessInfo => ({ pid, ppid: 1, name, cmdline: name, rssBytes: 1, cpuPercent });
const byCpu = { key: "cpu", direction: "desc" } as const;
const keys = (rows: TableRow[]) => rows.map((row) => row.key);
const places = (rows: TableRow[]) => new Map(rows.map((row, index) => [row.key, index]));

it("held rows keep their places while their figures change; new ones follow", () => {
  const shown = buildRows([proc(1, "a", 90), proc(2, "b", 50), proc(3, "c", 10)], "none", byCpu, new Set());
  const next = [proc(1, "a", 1), proc(3, "c", 99), proc(4, "d", 100)];
  assert.deepEqual(keys(buildRows(next, "none", byCpu, new Set())), ["p:4", "p:3", "p:1"]);
  assert.deepEqual(keys(buildRows(next, "none", byCpu, new Set(), places(shown))), ["p:1", "p:3", "p:4"]);
});

it("held name groups keep their places too, and opening one still puts its members under it", () => {
  const shown = buildRows([proc(1, "a", 90), proc(2, "a", 5), proc(3, "b", 50)], "name", byCpu, new Set());
  const next = [proc(1, "a", 1), proc(2, "a", 2), proc(3, "b", 99)];
  assert.deepEqual(keys(buildRows(next, "name", byCpu, new Set(["g:a"]), places(shown))), ["g:a", "p:2", "p:1", "p:3"]);
});
