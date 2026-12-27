#!/usr/bin/env node
// node run.mjs --left ts --right rs [--only <scenario>]... [--jobs N] [--rs-cmd "<cmd> <dir>"]
// --show prints what the left side recorded; --keep leaves the run's directories and recordings.
// Runs the same steps against two daemons and prints every difference. Exit 0: none, 1: some, 2: could not run.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { setPriority } from "node:os";
import { join } from "node:path";
import { parseArgs } from "node:util";
import { BASE } from "./lib/paths.mjs";
import { Run, formatResult, loadScenarios } from "./lib/runner.mjs";
import { DEFAULT_RS_CMD, daemonSpec } from "./lib/specs.mjs";

const { values } = parseArgs({
  options: {
    left: { type: "string", default: "ts" },
    right: { type: "string", default: "rs" },
    only: { type: "string", multiple: true },
    jobs: { type: "string", default: "4" },
    "rs-cmd": { type: "string", default: DEFAULT_RS_CMD },
    keep: { type: "boolean", default: false },
    list: { type: "boolean", default: false },
    show: { type: "boolean", default: false },
    help: { type: "boolean", short: "h", default: false }
  }
});
if (values.help) {
  console.log("node run.mjs --left ts --right rs [--only <scenario>[,<scenario>]] [--jobs 4] [--rs-cmd '<binary> --appdir <dir>'] [--keep] [--show] [--list]");
  process.exit(0);
}
const only = values.only?.flatMap((item) => item.split(","));
const scenarios = await loadScenarios(only);
if (values.list) {
  for (const { name, about } of scenarios) console.log(`${name.padEnd(24)} ${about}`);
  process.exit(0);
}

const summary = (value) => {
  const { status, headers, ...rest } = value ?? {};
  const text = status === undefined ? JSON.stringify(value) : `${status} ${JSON.stringify(rest.json ?? rest.body ?? rest.lines ?? rest)}`;
  return text.length > 240 ? `${text.slice(0, 240)}… (${text.length})` : text;
};

let run;
let left;
let right;
try {
  left = daemonSpec(values.left, { rsCmd: values["rs-cmd"] });
  right = daemonSpec(values.right, { rsCmd: values["rs-cmd"] });
  setPriority(10); // The machine runs other people's work: every child inherits this.
  run = new Run({ jobs: Math.max(1, Number(values.jobs) || 4), keep: values.keep });
} catch (error) {
  console.error(error.message);
  process.exit(2);
}

const started = Date.now();
const results = await Promise.all(
  scenarios.map(async (scenario) => {
    const result = await run.scenario(scenario, left, right);
    if (values.show) for (const { step, value } of result.left.recording) console.log(`    ${step}: ${summary(value)}`);
    console.log(formatResult(result));
    return result;
  })
);
// Kept beside the runs, scenario by scenario (`--only` replaces its own), for coverage.mjs and for reading later.
mkdirSync(BASE, { recursive: true });
const file = join(BASE, `last-${left.name}-${right.name}.json`);
const last = existsSync(file) ? JSON.parse(readFileSync(file, "utf8")) : {};
const cutText = (value) => { const text = JSON.stringify(value) ?? "(absent)"; return text.length > 2_000 ? `${text.slice(0, 2_000)}…` : text; };
for (const { name, left: l, right: r, failed, reach, ok } of results) {
  last[name] = {
    at: new Date().toISOString(), ok, reach, seconds: [l.seconds, r.seconds], errors: [l.error?.message ?? null, r.error?.message ?? null], refused: [l.refused, r.refused],
    failed: failed.map(({ step, diffs }) => ({ step, diffs: diffs.slice(0, 200).map((diff) => ({ ...diff, left: cutText(diff.left), right: cutText(diff.right) })) })),
    requests: [...new Set([...l.requests, ...r.requests].map(({ method, path, status, via }) => `${method} ${path} ${status} ${via}`))],
    uses: [...new Set([...l.uses, ...r.uses])].sort()
  };
}
writeFileSync(file, JSON.stringify(last, null, 1));
const bad = results.filter((result) => !result.ok);
console.log(`\n${left.name} against ${right.name}: ${results.length - bad.length}/${results.length} scenarios the same, ${results.reduce((n, r) => n + r.steps, 0)} steps, ${((Date.now() - started) / 1000).toFixed(0)}s${values.keep ? `, kept in ${run.dir}` : ""}`);
if (bad.length > 0) console.log(`different: ${bad.map((result) => result.name).join(", ")}`);
run.cleanup();
process.exit(bad.length > 0 ? 1 : 0);
