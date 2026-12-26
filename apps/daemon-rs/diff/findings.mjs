#!/usr/bin/env node
// Writes FINDINGS.md: the differences of the last `ts` against `rs` run, grouped by the crate that owns the
// TypeScript code behind them. `findings-notes.mjs` says for a step (and path) which function that is; the
// crate comes from plan/PORTMAP.tsv. A difference without a note is listed under "unassigned".
//
// node findings.mjs [<result>.json …]   default: last-ts-rs.json. Of several runs the findings are joined.
import { existsSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { BASE, DIFF_DIR } from "./lib/paths.mjs";
import { RS_TARGET } from "./lib/specs.mjs";
import { NOTES } from "./findings-notes.mjs";

const sources = process.argv.length > 2 ? process.argv.slice(2) : [join(BASE, "last-ts-rs.json")];
const results = sources.map((source) => JSON.parse(readFileSync(source, "utf8")));
const scenarios = [...new Set(results.flatMap((runs) => Object.keys(runs)))];
const crates = new Map(readFileSync(join(DIFF_DIR, "../plan/PORTMAP.tsv"), "utf8").split("\n").filter((line) => line && !line.startsWith("#")).map((line) => { const [ts, crate, rust] = line.split("\t"); return [ts, { crate, rust }]; }));
const plain = (value) => { try { const parsed = JSON.parse(value); return typeof parsed === "string" ? parsed : value; } catch { return value ?? ""; } };
/** Two long texts from a little before the place where they part. */
const apart = (left, right) => { let at = 0; while (at < left.length && left[at] === right[at]) at++; const from = at > 120 ? at - 60 : 0; return [left, right].map((text) => (from > 0 ? "…" : "") + text.slice(from)); };
const short = (value, limit = 220) => { const text = String(value); return `\`${(text.length > limit ? `${text.slice(0, limit)}…` : text).replaceAll("`", "'").replaceAll("\n", "\\n")}\``; };

/** One finding per note (or per unexplained step), with every place it shows. */
const findings = new Map();
const owner = (note) => (note?.file && crates.get(note.file)?.crate) || note?.crate || (note ? "unknown crate" : "unassigned");
for (const [at, runs] of results.entries()) for (const [scenario, run] of Object.entries(runs)) {
  const add = (step, raw) => {
    const diff = { ...raw, left: plain(raw.left), right: plain(raw.right) };
    const fits = (item) => (item.keys ? diff.why === "key order" && item.keys.test(diff.left)
      : diff.why !== "key order" && (!item.scenario || item.scenario.test(scenario)) && item.step.test(step) && (!item.path || item.path.test(diff.path ?? "")) && (!item.right || item.right.test(diff.right)));
    const note = NOTES.find(fits);
    const key = note ? note.what : `${scenario}: ${step}`;
    if (!findings.has(key)) findings.set(key, { what: key, note, crate: owner(note), kind: note?.kind ?? "unexplained", places: new Set(), runs: new Set(), example: { scenario, step, ...diff } });
    findings.get(key).places.add(`${scenario}: ${step}`);
    findings.get(key).runs.add(at);
  };
  for (const { step, diffs } of run.failed) for (const diff of diffs) add(step, diff);
  if (run.errors[1] && !run.errors[0]) add("the scenario did not finish", { path: "", why: "failed", left: "(finished)", right: run.errors[1] });
  for (const line of run.reach) add("reaches out", { path: "", why: "connection", left: "", right: line });
}
for (const note of NOTES) if (note.example && !findings.has(note.what)) findings.set(note.what, { what: note.what, note, crate: owner(note), kind: note.kind, places: new Set(), runs: new Set(), example: note.example });

const all = [...findings.values()];
const KINDS = { behaviour: "behaviour", timing: "timing", text: "wording", unexplained: "unexplained", order: "key order" };
const kinds = Object.keys(KINDS).filter((kind) => all.some((finding) => finding.kind === kind));
const count = (crate, kind) => all.filter((finding) => finding.crate === crate && (!kind || finding.kind === kind)).length;
const names = [...new Set(all.map(({ crate }) => crate))].sort((a, b) => kinds.map((kind) => count(b, kind) - count(a, kind)).find((n) => n !== 0) ?? (a < b ? -1 : 1));
const every = (test) => scenarios.filter((scenario) => results.every((runs) => !runs[scenario] || test(runs[scenario]))).length;
const same = every((run) => run.ok);
const orderOnly = every((run) => run.ok || (!run.errors.some(Boolean) && run.reach.length === 0 && run.failed.every(({ diffs }) => diffs.every((diff) => diff.why === "key order")))) - same;
const binary = join(RS_TARGET, "orquester-daemon");
const commitFile = join(RS_TARGET, "commit"); // written by whoever copied the binary there
const madeIn = (note) => (note?.file ? `\`${note.file}\`${note.fn ? `, ${note.fn}` : ""}${crates.get(note.file) ? `; Rust \`${crates.get(note.file).rust}\`` : ""}` : note?.fn ?? "");
const out = [
  "# Differences between the TypeScript and the Rust daemon", "",
  `Written by \`node findings.mjs\` from ${sources.length === 1 ? "one run" : `${sources.length} runs`} of every scenario, \`ts\` (expected) against \`rs\` (got). Of ${scenarios.length} scenarios ${same} are the same, ${orderOnly} differ in nothing but the order of JSON keys, ${scenarios.length - same - orderOnly} in more.`,
  `Rust binary of ${statSync(binary).mtime.toISOString()}${existsSync(commitFile) ? `, built from the working tree at ${readFileSync(commitFile, "utf8").trim()}` : ""}. A finding is one likely cause and lists the steps it shows in; reproduce it with \`node run.mjs --only <scenario>\`. The causes are in \`findings-notes.mjs\`.`, "",
  `| crate | ${kinds.map((kind) => KINDS[kind]).join(" | ")} |`, `| --- |${kinds.map(() => " ---: |").join("")}`,
  ...names.map((crate) => `| ${crate} | ${kinds.map((kind) => count(crate, kind) || "").join(" | ")} |`), `| **all** | ${kinds.map((kind) => all.filter((finding) => finding.kind === kind).length).join(" | ")} |`, ""
];
for (const crate of names.filter((name) => all.some((finding) => finding.crate === name && finding.kind !== "order"))) {
  out.push(`## ${crate}`, "");
  for (const { what, note, kind, places, runs, example } of all.filter((finding) => finding.crate === crate && finding.kind !== "order")) {
    const [left, right] = apart(example.left, example.right);
    out.push(`### ${what}`, "", `- Kind: ${KINDS[kind]}${runs.size === 0 ? ", seen in an earlier run only" : sources.length > 1 && runs.size < sources.length ? `, seen in ${runs.size} of ${sources.length} runs` : ""}`);
    if (note) out.push(`- TypeScript: ${madeIn(note)}`, `- ${note.why}`);
    out.push(`- Scenario \`${example.scenario}\`, step \`${example.step}\`${example.path ? `, at \`${example.path}\`` : ""} (${example.why})`, `- Expected ${short(left)}`, `- Got ${short(right)}`);
    const others = [...places].filter((place) => place !== `${example.scenario}: ${example.step}`);
    if (others.length > 0) out.push(`- Also in ${others.length} more: ${others.slice(0, 6).map((place) => short(place, 90)).join(", ")}${others.length > 6 ? ", …" : ""}`);
    out.push("");
  }
}
const orders = all.filter((finding) => finding.kind === "order");
if (orders.length > 0) {
  out.push("## Key order", "", "The keys and values are the same, their order is not: TypeScript writes the order in which the object was put together, the port the order of the declaration (PORTING.md). A client that parses the JSON does not notice; files on disk and texts made with JSON.stringify do. One example each; optional fields move the same way.", "", "| crate | object | made in | expected | got | steps |", "| --- | --- | --- | --- | --- | ---: |");
  for (const { what, note, crate, places, example } of orders.sort((a, b) => (a.crate < b.crate ? -1 : 1))) out.push(`| ${crate} | ${what.replace("Key order of ", "")}${note?.why ? ` (${note.why})` : ""} | \`${note?.file.replace("apps/daemon/src/", "") ?? ""}\` | ${short(example.left, 170)} | ${short(example.right, 170)} | ${places.size} |`);
}
writeFileSync(join(DIFF_DIR, "FINDINGS.md"), `${out.join("\n").trimEnd()}\n`);
console.log(`${all.length} findings; scenarios: ${same} the same, ${orderOnly} key order only, ${scenarios.length - same - orderOnly} more`);
for (const crate of names) console.log(`  ${crate.padEnd(40)} ${kinds.map((kind) => (count(crate, kind) ? `${count(crate, kind)} ${KINDS[kind]}` : "")).filter(Boolean).join(", ")}`);
