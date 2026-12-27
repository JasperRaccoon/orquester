// Where the oracles find the original: the daemon's own copy of @modelcontextprotocol/sdk, its ES modules.
import { mkdirSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
export const repo = path.resolve(here, "../../../../../..");
const require = createRequire(path.join(repo, "apps/daemon/package.json"));
const root = require.resolve("@modelcontextprotocol/sdk/types.js").replace(/cjs\/types\.js$/, "esm/");
/** An SDK module, by its path under `dist/esm`. */
export const sdk = (name) => import(pathToFileURL(path.join(root, name)).href);
/** A package the SDK depends on, as it sees it. */
export const dependency = (name) => import(pathToFileURL(createRequire(path.join(root, "types.js")).resolve(name)).href);
export const zod = () => import(pathToFileURL(require.resolve("zod")).href);
/** Writes `tests/golden/<name>.json`, a line for each entry of a top-level list. */
export function golden(name, value) {
  mkdirSync(path.join(here, "../golden"), { recursive: true });
  const text = Array.isArray(value) ? `[\n${value.map((v) => JSON.stringify(v)).join(",\n")}\n]\n` : `${JSON.stringify(value, null, 1)}\n`;
  writeFileSync(path.join(here, "../golden", `${name}.json`), text);
}
