// TZ=UTC node gen.mjs                     → ../golden/*.json, the vectors checked in
// TZ=UTC node gen.mjs --fuzz N SEED DIR   → DIR/fuzz-SEED.json, N random cases of each kind (run them with YAML_JS_GOLDEN_DIR=DIR)
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { RUN, encode } from "./run.mjs";
import { cases, DOCS, STRINGS } from "./cases.mjs";
import { fuzz } from "./fuzz.mjs";
process.removeAllListeners("warning");
process.on("warning", () => {});

const corpus = JSON.parse(readFileSync(new URL("corpus.json", import.meta.url)));
const LONE = /\\\\u[dD][89a-fA-F]/;
const write = (dir, name, list) => {
  mkdirSync(dir, { recursive: true });
  // Left out: the value of an aliased `<<` key is a Symbol, and a lone surrogate is not text; the port has neither.
  const lines = list.map((c) => JSON.stringify({ ...c, out: RUN[c.k](c) })).filter((l) => !l.includes("Symbol(<<)") && !LONE.test(l.replaceAll("\\\\ud83d\\\\ude00", "")));
  writeFileSync(join(dir, `${name}.json`), `[\n${lines.join(",\n")}\n]\n`);
  console.log(name, lines.length);
};
const [flag, n, seed, dir] = process.argv.slice(2);
if (flag === "--fuzz") {
  write(dir, `fuzz-${seed}`, fuzz(Number(n), Number(seed), corpus.map((c) => c.src).filter((s) => s.length < 3000), DOCS, STRINGS, encode));
} else {
  const golden = new URL("../golden", import.meta.url).pathname;
  const all = cases(corpus, encode);
  for (const name of Object.keys(all)) write(golden, name, all[name]);
  write(golden, "fuzz", fuzz(500, 1, corpus.map((c) => c.src).filter((s) => s.length < 700), DOCS, STRINGS, encode));
}
