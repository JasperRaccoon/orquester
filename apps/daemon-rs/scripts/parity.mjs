#!/usr/bin/env node
// scripts/parity.mjs <crate|--all> [--quiet]: what a crate still lacks against its TypeScript modules:
// modules, exported names, tests by title count, stubs. A name-level check, not a behaviour one.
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
const quiet = process.argv.includes("--quiet"), want = process.argv[2]; let bad = 0;
for (const u of units.filter(u => want === "--all" || u.name === want)) {
  const dir = path.join(RS, "crates", u.name), files = walk(dir), all = files.map(f => fs.readFileSync(f, "utf8")).join("\n");
  const words = new Set(all.match(/[A-Za-z_][A-Za-z0-9_]*/g) ?? []), lower = new Set([...words].map(w => w.toLowerCase())); const rep = [];
  for (const f of u.files) {
    if (f.startsWith("CONTRACTS")) continue;
    const r = map.get(f).r, p = path.join(dir, r);
    if (!fs.existsSync(p) && !fs.existsSync(p.replace(/\/mod\.rs$/, ".rs")) && !fs.existsSync(p.replace(/\.rs$/, "/mod.rs"))) rep.push(`module missing: ${r}  (${f})`);
    const miss = exportsOf(f).filter(n => !words.has(n) && !words.has(snake(n)) && !lower.has(n.toLowerCase()) && !lower.has(snake(n)));
    if (miss.length) rep.push(`exports missing from ${f}: ${miss.join(", ")}`);
  }
  const tsTests = u.tests.reduce((s, f) => s + titles(f), 0), rsTests = (all.match(/#\[(rt::|tokio::)?test(\([^\]]*\))?\]/g) ?? []).length;
  if (rsTests < tsTests) rep.push(`tests: ${rsTests} Rust test fns for ${tsTests} TS test() calls (NOT_PORTED.md must explain the difference)`);
  const noTest = u.tests.filter(t => { const b = path.basename(t).replace(/\.(test|check)\.ts$/, "").replace(/[-.]/g, "_"); return !files.some(f => path.basename(f).startsWith(b) && /test|check/.test(f)); });
  if (noTest.length) rep.push(`test files with no Rust counterpart by name: ${noTest.join(", ")}`);
  const stubs = files.flatMap(f => fs.readFileSync(f, "utf8").split("\n").flatMap((l, i) => /\b(todo!|unimplemented!)\s*\(|#\[ignore/.test(l) ? [`${path.relative(RS, f)}:${i + 1}`] : []));
  if (stubs.length) rep.push(`stubs/ignored: ${stubs.length}: ${stubs.slice(0, 12).join(", ")}`);
  const loc = files.reduce((s, f) => s + fs.readFileSync(f, "utf8").split("\n").length, 0);
  if (rep.length) bad++;
  if (!quiet || rep.length) console.log(`${u.name}: ts ${u.loc}+${u.testLoc} rs ${loc} tests ${rsTests}/${tsTests}${rep.length ? "" : "  OK"}`);
  if (!quiet) for (const r of rep) console.log("  - " + r);
}
console.log(`${bad} crate(s) with gaps`); process.exitCode = bad ? 1 : 0;
