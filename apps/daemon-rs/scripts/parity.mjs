#!/usr/bin/env node
// scripts/parity.mjs <crate|--all> [--quiet]: what a crate lacks against its TypeScript modules: modules, exported
// names (one its NOT_PORTED.md has in backticks is explained), tests by count, stubs. --all also holds plan/units.json against the
// TypeScript files there are. A name-level check, not a behaviour one. Fewer Rust than TS tests is a gap unless the crate has a NOT_PORTED.md.
import fs from "node:fs"; import path from "node:path"; import { fileURLToPath } from "node:url"; import { createRequire } from "node:module";
const RS = path.join(path.dirname(fileURLToPath(import.meta.url)), ".."), REPO = path.join(RS, "../..");
const ts = createRequire(path.join(REPO, "apps/daemon/package.json"))("typescript");
const units = JSON.parse(fs.readFileSync(path.join(RS, "plan/units.json"), "utf8"));
const map = new Map(fs.readFileSync(path.join(RS, "plan/PORTMAP.tsv"), "utf8").split("\n").filter(l => l && l[0] !== "#").map(l => { const [f, c, r] = l.split("\t"); return [f, { c, r }]; }));
const snake = s => s.replace(/([a-z0-9])([A-Z])/g, "$1_$2").replace(/([A-Z]+)([A-Z][a-z])/g, "$1_$2").replace(/[^A-Za-z0-9]+/g, "_").toLowerCase();
const walk = d => fs.existsSync(d) ? fs.readdirSync(d, { withFileTypes: true }).flatMap(e => e.isDirectory() ? walk(path.join(d, e.name)) : e.name.endsWith(".rs") ? [path.join(d, e.name)] : []) : [];
function exportsOf(file) {
  const sf = ts.createSourceFile(file, fs.readFileSync(path.join(REPO, file), "utf8"), ts.ScriptTarget.Latest, true); const out = [];
  for (const n of sf.statements) {
    if (!n.modifiers?.some(m => m.kind === ts.SyntaxKind.ExportKeyword)) continue;
    if (ts.isVariableStatement(n)) for (const d of n.declarationList.declarations) { if (ts.isIdentifier(d.name)) out.push(d.name.text); }
    else if (n.name) out.push(n.name.text);
  }
  return [...new Set(out)];
}
function titles(file) {
  const sf = ts.createSourceFile(file, fs.readFileSync(path.join(REPO, file), "utf8"), ts.ScriptTarget.Latest, true); let n = 0;
  const go = x => { if (ts.isCallExpression(x)) { const e = x.expression, id = ts.isIdentifier(e) ? e.text : ts.isPropertyAccessExpression(e) && ts.isIdentifier(e.expression) && ["skip", "only", "test"].includes(e.name.text) ? e.expression.text : null; if ((id === "test" || id === "it" || (ts.isPropertyAccessExpression(e) && e.name.text === "test" && ts.isIdentifier(e.expression) && /^(t|tt|ctx|context)$/.test(e.expression.text))) && x.arguments.length) n++; } ts.forEachChild(x, go); };
  go(sf); return n;
}
const sources = d => fs.readdirSync(path.join(REPO, d), { withFileTypes: true }).flatMap(e => e.isDirectory() ? sources(`${d}/${e.name}`) : /(?<!\.d)\.m?ts$/.test(e.name) ? [`${d}/${e.name}`] : []);
const quiet = process.argv.includes("--quiet"), want = process.argv[2]; let bad = 0;
if (want === "--all") {
  const there = new Set(["apps/daemon/src", "packages/api/src", "packages/config/src", "packages/registry/src"].flatMap(sources)), listed = new Set(units.flatMap(u => [...u.files, ...u.tests]));
  const say = (what, l) => { if (l.length) { bad++; console.log(`${what}:\n${l.map(f => "  - " + f).join("\n")}`); } };
  say("TypeScript files not in plan/units.json", [...there].filter(f => !listed.has(f)));
  say("in plan/units.json, gone from TypeScript", [...listed].filter(f => !there.has(f)));
  say("in plan/units.json, not in plan/PORTMAP.tsv", units.filter(u => u.name !== "typescript-only").flatMap(u => u.files).filter(f => !map.has(f)));
}
const exists = f => fs.existsSync(path.join(REPO, f));
for (const u of units.filter(u => u.name !== "typescript-only").filter(u => want === "--all" || u.name === want)) {
  const dir = path.join(RS, "crates", u.name), files = walk(dir), all = files.map(f => fs.readFileSync(f, "utf8")).join("\n");
  const notes = path.join(dir, "NOT_PORTED.md"), notPorted = fs.existsSync(notes) ? fs.readFileSync(notes, "utf8") : "";
  const words = new Set([...(all.match(/[A-Za-z_][A-Za-z0-9_]*/g) ?? []), ...[...notPorted.matchAll(/`([A-Za-z_][A-Za-z0-9_]*)`/g)].map(m => m[1])]), lower = new Set([...words].map(w => w.toLowerCase())); const rep = [];
  for (const f of u.files.filter(f => exists(f) && map.has(f))) {
    const r = map.get(f).r, p = path.join(dir, r);
    if (!fs.existsSync(p) && !fs.existsSync(p.replace(/\/mod\.rs$/, ".rs")) && !fs.existsSync(p.replace(/\.rs$/, "/mod.rs"))) rep.push(`module missing: ${r}  (${f})`);
    const miss = exportsOf(f).filter(n => !words.has(n) && !words.has(snake(n)) && !lower.has(n.toLowerCase()) && !lower.has(snake(n)));
    if (miss.length) rep.push(`exports missing from ${f}: ${miss.join(", ")}`);
  }
  const tests = u.tests.filter(exists);
  const tsTests = tests.reduce((s, f) => s + titles(f), 0), rsTests = (all.match(/#\[(rt::|tokio::)?test(\([^\]]*\))?\]/g) ?? []).length;
  if (rsTests < tsTests && !notPorted) rep.push(`tests: ${rsTests} Rust test fns for ${tsTests} TS test() calls, and no NOT_PORTED.md explains it`);
  const noTest = tests.filter(t => { const b = path.basename(t).replace(/\.(test|check)\.ts$/, "").replace(/[-.]/g, "_"); return !files.some(f => path.basename(f).startsWith(b) && /test|check/.test(f)); });
  if (noTest.length) rep.push(`test files with no Rust counterpart by name: ${noTest.join(", ")}`);
  const stubs = files.flatMap(f => fs.readFileSync(f, "utf8").split("\n").flatMap((l, i) => /\b(todo!|unimplemented!)\s*\(|#\[ignore(?! = "needs ORQUESTER_)/.test(l) ? [`${path.relative(RS, f)}:${i + 1}`] : []));
  if (stubs.length) rep.push(`stubs/ignored: ${stubs.length}: ${stubs.slice(0, 12).join(", ")}`);
  const loc = files.reduce((s, f) => s + fs.readFileSync(f, "utf8").split("\n").length, 0);
  if (rep.length) bad++;
  if (!quiet || rep.length) console.log(`${u.name}: ${loc} lines, tests ${rsTests}/${tsTests}${rep.length ? "" : "  OK"}`);
  if (!quiet) for (const r of rep) console.log("  - " + r);
}
console.log(`${bad} crate(s) with gaps`); process.exitCode = bad ? 1 : 0;
