// Writes src/schemas.json: every zod v4 schema of the SDK's types.js as data, for src/zod4.rs to read.
//   node tests/oracle/schemas.mjs
import { writeFileSync } from "node:fs";
import { sdk } from "./lib.mjs";

const T = await sdk("types.js");
const nodes = [];
const seen = new Map();

function check(c) {
  const d = c._zod.def;
  switch (d.check) {
    case "greater_than": return { is: "min", n: d.value };
    case "less_than": return { is: "max", n: d.value };
    case "max_length": return { is: "max_length", n: d.maximum };
    case "number_format": return { is: "int" };
    case "custom": return { is: "base64", message: d.error() };
    case "string_format":
      if (d.format === "starts_with") return { is: "starts_with", prefix: d.prefix };
      if (d.format === "url") return { is: "url" };
      if (d.format === "datetime") return { is: "datetime", pattern: d.pattern.source };
  }
  throw new Error(`unknown check ${JSON.stringify(d)}`);
}
function kind(s, top) {
  const d = s._zod.def;
  const go = (x) => add(x, top);
  switch (d.type) {
    case "string": case "number": case "boolean": case "null": case "unknown": return {};
    case "literal": return { values: d.values };
    case "enum": return { kind: "literal", values: Object.values(d.entries) };
    case "optional": return { of: go(d.innerType) };
    case "default": return { of: go(d.innerType), value: d.defaultValue };
    case "array": return { of: go(d.element) };
    case "record": return { of: go(d.valueType) };
    case "union": return { of: d.options.map(go), ...(d.discriminator && { on: d.discriminator }) };
    case "intersection": return { of: [go(d.left), go(d.right)] };
    case "pipe": return { of: [go(d.in), go(d.out)] };
    case "transform": return { fn: d.transform.toString().includes("form: {}") ? "empty_elicitation" : "null_as_undefined" };
    case "custom": return { kind: "assert_object" };
    case "object": {
      const shape = Object.fromEntries(Object.entries(d.shape).map(([k, v]) => [k, go(v)]));
      const rest = { undefined: "strip", unknown: "loose", never: "strict" }[d.catchall?._zod.def.type];
      return { shape, ...(rest !== "strip" && { rest }) };
    }
  }
  throw new Error(`unknown kind ${d.type}`);
}
/** Equal schemas are one node. */
const same = new Map();
function add(s, top) {
  if (seen.has(s)) return seen.get(s);
  const d = s._zod.def;
  const own = s._zod.traits.has("$ZodCheck") && d.type !== "custom" ? [check(s)] : [];
  const checks = [...own, ...(d.checks ?? []).map(check)];
  const node = { kind: d.type, ...kind(s, top), ...(checks.length && { checks }) };
  const key = JSON.stringify(node);
  if (!same.has(key)) same.set(key, nodes.push(key) - 1);
  seen.set(s, same.get(key));
  return same.get(key);
}
const names = {};
for (const [name, s] of Object.entries(T)) if (s?._zod) names[name] = add(s, name);
const file = new URL("../../src/schemas.json", import.meta.url);
writeFileSync(file, `{"names":${JSON.stringify(names)},\n"nodes":[\n${nodes.join(",\n")}\n]}\n`);
console.log(`${Object.keys(names).length} schemas, ${nodes.length} nodes`);
