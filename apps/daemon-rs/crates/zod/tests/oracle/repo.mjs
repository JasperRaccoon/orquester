// Every schema the daemon, packages/config and packages/api build at load, and every MCP tool's arguments, replayed.
// From apps/daemon: TSX_DISABLE_CACHE=1 node --import tsx ../daemon-rs/crates/zod/tests/oracle/repo.mjs
import { execSync } from "node:child_process";
import fs from "node:fs";
import { fileURLToPath } from "node:url";
import { built, childrenOf, dump, graph, inputs, jsonSchemas, load, repo, run, sample, z } from "./lib.mjs";

const files = execSync(`grep -rlE "from ['\\"]zod" apps/daemon/src packages/api/src packages/config/src`, { cwd: repo, encoding: "utf8" })
  .trim().split("\n").filter((f) => !f.endsWith(".test.ts")).sort();
const names = new Map();
const { catalogFor } = await load("apps/daemon/src/mcp/catalog/index.ts");
const { audienceSchema } = await load("apps/daemon/src/mcp/executor.ts");
for (const file of files) {
  for (const [name, value] of Object.entries(await load(file))) if (value instanceof z.ZodType && !names.has(value)) names.set(value, name);
}
for (const audience of ["chat", "external"]) for (const tool of catalogFor(audience)) names.set(audienceSchema(tool, audience), `${audience} ${tool.name}`);

// `z.object({…})` before `.strict()` is the same shape again: keep the last schema of each.
const latest = new Map();
const shapeKey = (s) => { const f = Object.entries(s.shape); return f.length ? `${f.length}/${built.indexOf(f[0][1])}/${built.indexOf(f.at(-1)[1])}` : s; };
for (const s of built) if (s instanceof z.ZodObject) latest.set(shapeKey(s), s);
const kept = built.filter((s) => names.has(s) || !(s instanceof z.ZodObject) || latest.get(shapeKey(s)) === s);
const children = new Set(kept.flatMap(childrenOf));
const composite = new Set(["ZodObject", "ZodArray", "ZodUnion", "ZodDiscriminatedUnion", "ZodRecord", "ZodTuple", "ZodEffects", "ZodPipeline"]);
const roots = kept.filter((s) => names.has(s) || (composite.has(s._def.typeName) && !children.has(s)));

for (const s of roots) dump(s);
const cases = [];
const shapes = new Set();
let passed = 0;
for (const s of roots) {
  const json = jsonSchemas(s);
  const same = JSON.stringify([s._def.typeName, json.none ?? json.root]);
  const results = [];
  for (const input of inputs(s, shapes.has(same) ? 1 : 4)) results.push(await run(s, input));
  for (let i = 0; i < 20 && !results.some((r) => r[1] === 1); i += 1) results.push(await run(s, sample(s)));
  shapes.add(same);
  if (results.some((r) => r[1] === 1)) passed += 1;
  else console.log("no accepted input:", names.get(s) ?? s._def.typeName, JSON.stringify(results.at(-1)).slice(0, 300));
  cases.push({ root: dump(s), name: names.get(s), json, results });
}
const out = fileURLToPath(new URL("../golden/repo.json", import.meta.url));
fs.writeFileSync(out, JSON.stringify({ graph: graph(), cases }));
console.log(`${cases.length} schemas (${shapes.size} distinct), ${passed} with an accepted input, ${cases.reduce((n, c) => n + c.results.length, 0)} inputs, ${fs.statSync(out).size} bytes`);
process.exit(0);
