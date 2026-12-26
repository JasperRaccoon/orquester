// Values, right and wrong, against every schema of types.js, and what the SDK makes of them: tests/golden/parse.json.
//   node tests/oracle/parse.mjs
import { createHash } from "node:crypto";
import { golden, sdk } from "./lib.mjs";

const T = await sdk("types.js");
let seed = 11;
const rand = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = (list) => list[Math.floor(rand() * list.length)];

function right(s) {
  const d = s._zod.def;
  const is = (what) => [d, ...(d.checks ?? []).map((c) => c._zod.def)].some((c) => c.check === what || c.format === what);
  switch (d.type) {
    case "string":
      if (is("datetime")) return pick(["2025-01-02T03:04:05Z", "2024-02-29T03:04:05.123+02:00", "2025-01-02T03:04Z"]);
      if (is("url")) return pick(["https://example.com", "HTTP://Example.com/a b", "https://e.com/x/"]);
      if (is("starts_with")) return "file:///tmp";
      if (is("custom")) return pick(["aGk=", "", "aGk"]);
      return pick(["a", "", "tools/call", "ñ😀", "2025-11-25"]);
    case "number": return pick(is("less_than") ? [0, 1, 0.5] : is("number_format") ? [0, 7, 9007199254740991] : [1, 1.5, -3]);
    case "boolean": return rand() < 0.5;
    case "null": return null;
    case "unknown": return pick([null, 1, "x", [1], { b: 1, 2: 1 }]);
    case "custom": return pick([{}, { x: 1 }, []]);
    case "literal": return pick(d.values);
    case "enum": return pick(Object.values(d.entries));
    case "optional": return rand() < 0.6 ? right(d.innerType) : undefined;
    case "default": return rand() < 0.5 ? right(d.innerType) : undefined;
    case "array": return Array.from({ length: Math.floor(rand() * 3) }, () => right(d.element));
    case "record": return { ...(rand() < 0.7 && { z: right(d.valueType) }), ...(rand() < 0.5 && { a: right(d.valueType), 3: right(d.valueType) }) };
    case "union": return right(pick(d.options));
    case "intersection": return { ...right(d.left), ...right(d.right) };
    case "pipe": return rand() < 0.2 ? pick([{}, null]) : right(d.out);
    case "object": {
      const entries = Object.entries(d.shape).map(([k, v]) => [k, right(v)]).filter(([, v]) => v !== undefined);
      if (rand() < 0.5) entries.reverse();
      if (rand() < 0.2) entries.splice(1, 0, ["zz", { q: 1 }]);
      return Object.fromEntries(entries);
    }
  }
  throw new Error(d.type);
}
const WRONG = [null, 0, 1.5, "", "nope", true, [], {}, [null], { type: "x" }, 1e300, -1e300, { length: 200 }];
function spoiled(v) {
  if (v === null || typeof v !== "object" || rand() < 0.15) return pick(WRONG);
  const keys = Object.keys(v);
  const roll = rand();
  if (Array.isArray(v)) return keys.length ? v.map((x, i) => (i === 0 ? spoiled(x) : x)) : pick([Array(101).fill("x"), [null]]);
  if (roll < 0.15 || !keys.length) return { ...v, extra: 1, "o\"2": null };
  const key = pick(keys);
  if (roll < 0.4) return Object.fromEntries(Object.entries(v).filter(([k]) => k !== key));
  return { ...v, [key]: spoiled(v[key]) };
}
const cases = [];
function put(name, value) {
  const input = JSON.stringify(value);
  const r = T[name].safeParse(JSON.parse(input));
  const text = JSON.stringify(r.success ? r.data : r.error.issues);
  const out = r.success && text === input ? "same" : text.length > 400 ? createHash("sha256").update(text).digest("hex") : JSON.parse(text);
  cases.push([name, JSON.parse(input), r.success, out]);
}
for (const [name, s] of Object.entries(T)) {
  if (!s?._zod) continue;
  for (let i = 0; i < 5; i++) put(name, right(s) ?? null);
  for (let i = 0; i < 7; i++) put(name, spoiled(right(s) ?? null));
}
for (const v of [{ constructor: 1 }, { constructor: { prototype: { isPrototypeOf: 1 } }, a: 1 }, { constructor: { prototype: {} } }, JSON.parse('{"__proto__":{"a":1},"b":2}')]) {
  put("CallToolResultSchema", { content: [], structuredContent: v });
  put("ResultSchema", v);
}
for (const length of [100, 101, "9", null]) for (const completion of [{ values: { length } }, { values: typeof length === "number" ? "x".repeat(length) : [] }]) put("CompleteResultSchema", { completion });
golden("parse", cases);

const error = (f) => {
  try { f(); } catch (e) { return { name: e.name, string: String(e), message: e.message, code: e.code, data: e.data }; }
};
const { McpError, UrlElicitationRequiredError } = T;
golden("errors", {
  parse: error(() => T.JSONRPCMessageSchema.parse({ jsonrpc: "2.0" })),
  parseOne: error(() => T.CursorSchema.parse(1)),
  mcp: error(() => { throw new McpError(-32602, "no", { a: 1 }); }),
  bare: error(() => { throw new McpError(-32000, ""); }),
  from: error(() => { throw McpError.fromError(-32042, "go", { elicitations: [{ mode: "url" }] }); }),
  fromEmpty: error(() => { throw McpError.fromError(-32042, "go", { other: 1 }); }),
  url: error(() => { throw new UrlElicitationRequiredError([{ mode: "url" }, { mode: "url" }]); }),
  codes: Object.entries(T.ErrorCode).filter(([k]) => Number.isNaN(Number(k))),
  versions: [T.LATEST_PROTOCOL_VERSION, T.DEFAULT_NEGOTIATED_PROTOCOL_VERSION, T.SUPPORTED_PROTOCOL_VERSIONS, T.RELATED_TASK_META_KEY, T.JSONRPC_VERSION]
});
