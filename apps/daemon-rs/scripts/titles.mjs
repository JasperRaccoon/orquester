#!/usr/bin/env node
// scripts/titles.mjs [-v]: every TS test title that no Rust source mentions (titles go in the ported test's doc comment).
import fs from "node:fs"; import path from "node:path"; import { fileURLToPath } from "node:url"; import { createRequire } from "node:module";
const RS = path.join(path.dirname(fileURLToPath(import.meta.url)), ".."), REPO = path.join(RS, "../..");
const ts = createRequire(path.join(REPO, "apps/daemon/package.json"))("typescript");
const walk = d => fs.readdirSync(d, { withFileTypes: true }).flatMap(e => e.isDirectory() ? walk(path.join(d, e.name)) : /\.(rs|md)$/.test(e.name) ? [path.join(d, e.name)] : []);
const norm = s => s.toLowerCase().replace(/\\u\{([0-9a-f]+)\}/g, (_, h) => String.fromCodePoint(parseInt(h, 16))).replace(/[^\p{L}\p{N}]+/gu, "");
const units = JSON.parse(fs.readFileSync(path.join(RS, "plan/units.json"), "utf8"));
const hay = norm(walk(path.join(RS, "crates")).filter(f => /\/orq-/.test(f)).map(f => fs.readFileSync(f, "utf8").replace(/\n\s*\/\/[\/!]?/g, " ")).join("\n"));
let total = 0, miss = 0, dyn = 0; const by = {};
for (const u of units) for (const t of u.tests.filter(t => fs.existsSync(path.join(REPO, t)))) {
  const sf = ts.createSourceFile(t, fs.readFileSync(path.join(REPO, t), "utf8"), ts.ScriptTarget.Latest, true);
  const go = x => { if (ts.isCallExpression(x)) { const e = x.expression; const id = ts.isIdentifier(e) ? e.text : ts.isPropertyAccessExpression(e) && ts.isIdentifier(e.expression) && (["skip", "only"].includes(e.name.text) ? e.expression.text : e.name.text === "test" && /^(t|tt|ctx)$/.test(e.expression.text) ? "test" : null);
    if ((id === "test" || id === "it") && x.arguments.length) { const a = x.arguments[0]; total++;
      const parts = ts.isStringLiteralLike(a) ? [a.text] : ts.isTemplateExpression(a) ? [a.head.text, ...a.templateSpans.map(s => s.literal.text)] : null;
      if (!parts) dyn++; else if (!parts.every(p => norm(p).length < 3 || hay.includes(norm(p)))) { miss++; ((by[u.name] ??= {})[t] ??= []).push(parts.join("${…}")); } } }
    ts.forEachChild(x, go); }; go(sf); }
console.log(`${total} titles, ${dyn} computed, ${miss} not mentioned`);
for (const [c, fsx] of Object.entries(by)) for (const [f, l] of Object.entries(fsx)) console.log(`${c}\t${l.length}\t${f}\n${process.argv[2] === "-v" ? l.map(s => "    " + s).join("\n") + "\n" : ""}`.trimEnd());
process.exitCode = miss ? 1 : 0;
