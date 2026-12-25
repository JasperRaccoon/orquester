// Writes zod schemas and their behaviour as JSON the Rust tests rebuild and replay.
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

export const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../../../../..");
const daemon = path.join(repo, "apps/daemon");
const req = createRequire(path.join(daemon, "package.json"));
export const load = (file) => import(pathToFileURL(path.join(repo, file)).href);
const esm = (name, file) => import(pathToFileURL(path.join(daemon, "node_modules", name, file)).href);
export const { z } = await esm("zod", "index.js");
export const { zodToJsonSchema } = await esm("zod-to-json-schema", "dist/esm/index.js");
const sdk = req.resolve("@modelcontextprotocol/sdk/server/mcp.js").replace("/cjs/", "/esm/");
export const { toJsonSchemaCompat } = await import(pathToFileURL(path.join(path.dirname(sdk), "zod-json-schema-compat.js")).href);

/** Every schema built after this point, in order. */
export const built = [];
Object.defineProperty(z.ZodType.prototype, "_def", {
  configurable: true,
  set(value) {
    Object.defineProperty(this, "_def", { value, writable: true, enumerable: true, configurable: true });
    built.push(this);
  }
});

let seed = Number(process.env.SEED ?? 7);
export const rand = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
export const int = (n) => Math.floor(rand() * n);
export const pick = (list) => list[int(list.length)];
export const chance = (p) => rand() < p;

const keyOf = (value) => JSON.stringify(value) ?? "undefined";
const UNDEFINED = { $undefined: true };
const orUndefined = (value) => (value === undefined ? UNDEFINED : value);

export function childrenOf(schema) {
  const d = schema._def;
  switch (d.typeName) {
    case "ZodObject": return [...Object.values(d.shape()), d.catchall];
    case "ZodArray": case "ZodBranded": return [d.type];
    case "ZodUnion": case "ZodDiscriminatedUnion": return d.options;
    case "ZodIntersection": return [d.left, d.right];
    case "ZodTuple": return [...d.items, ...(d.rest ? [d.rest] : [])];
    case "ZodRecord": return [d.keyType, d.valueType];
    case "ZodEffects": return [d.schema];
    case "ZodOptional": case "ZodNullable": case "ZodDefault": case "ZodCatch": case "ZodReadonly": return [d.innerType];
    case "ZodPipeline": return [d.in, d.out];
    case "ZodLazy": return [d.getter()];
    default: return [];
  }
}

/** Closures become tables: what each was called with, and what it did. */
const tables = new Map();
function record(schema) {
  const { effect } = schema._def;
  const name = effect.type === "refinement" ? "refinement" : "transform";
  const original = effect[name];
  const calls = {};
  schema._def.effect = {
    ...effect,
    [name]: (value, ctx) => {
      const issues = [];
      const key = keyOf(value);
      const out = original(value, {
        get path() { return ctx.path; },
        addIssue: (issue) => {
          issues.push(Object.entries(issue).map(([k, v]) => (v === undefined ? [k] : [k, v])));
          ctx.addIssue(issue);
        }
      });
      const call = JSON.stringify(effect.type === "refinement" ? [issues] : [issues, orUndefined(out)]);
      if (calls[key] !== undefined && calls[key] !== call) throw new Error(`closure answers ${key} in two ways: ${original}`);
      calls[key] = call;
      return out;
    }
  };
  return calls;
}

const ids = new Map();
const nodes = [];
export function dump(schema) {
  if (ids.has(schema)) return ids.get(schema);
  const id = nodes.length;
  ids.set(schema, id);
  const node = { t: schema._def.typeName.slice(3) };
  nodes.push(node);
  const d = schema._def;
  const inner = childrenOf(schema)[0]?._def;
  if (d.description !== undefined) node.d = d.description;
  if (d.errorMap && (d.typeName === "ZodObject" || d.errorMap !== inner?.errorMap)) {
    const ask = (code, data) => { const m = d.errorMap({ code }, { data, defaultError: "\0" }).message; return m === "\0" ? undefined : m; };
    const own = { strict: ask("unrecognized_keys", {}), required: ask("invalid_type"), type: ask("invalid_type", 1), enum: ask("invalid_enum_value", 1) };
    if (Object.values(own).some((m) => m !== undefined)) node.errors = own;
  }
  // `a.or(b)` and `a.optional()` take the error map and description along; `z.union([a, b])` and `z.optional(a)` do not.
  if (["ZodUnion", "ZodIntersection"].includes(d.typeName) && inner && d.errorMap && d.description === inner.description && (d.errorMap === inner.errorMap || !inner.errorMap)) node.method = true;
  if (["ZodOptional", "ZodNullable"].includes(d.typeName) && !d.errorMap) node.bare = true;
  switch (d.typeName) {
    case "ZodString": case "ZodNumber":
      node.checks = d.checks.map((c) => ({ ...c, ...(c.regex ? { regex: [c.regex.source, c.regex.flags] } : {}) }));
      if (d.coerce) node.coerce = true;
      break;
    case "ZodBoolean": if (d.coerce) node.coerce = true; break;
    case "ZodArray": Object.assign(node, { min: d.minLength, max: d.maxLength, exact: d.exactLength }); break;
    case "ZodObject":
      node.keys = Object.keys(d.shape());
      node.unknown = d.unknownKeys;
      break;
    case "ZodDiscriminatedUnion": node.key = d.discriminator; break;
    case "ZodTuple": node.rest = d.rest != null; break;
    case "ZodLiteral": node.value = d.value; break;
    case "ZodEnum": node.values = d.values; break;
    case "ZodNativeEnum": node.values = d.values; break;
    case "ZodDefault": node.value = orUndefined(d.defaultValue()); break;
    case "ZodCatch": node.value = orUndefined(d.catchValue({ input: undefined, error: new z.ZodError([]) })); break;
    case "ZodEffects": node.effect = d.effect.type; tables.set(id, record(schema)); break;
  }
  const children = childrenOf(schema);
  if (children.length) node.c = children.map(dump);
  return id;
}

const result = (r) => (r.success ? [1, orUndefined(r.data)] : [0, r.error.issues]);
export async function run(schema, input) {
  const sync = result(schema.safeParse(input));
  const later = result(await schema.safeParseAsync(input));
  const out = [orUndefined(input), ...sync];
  if (JSON.stringify(later) !== JSON.stringify(sync)) {
    if (later[0] !== sync[0]) throw new Error("async and sync disagree");
    out.push(later[1]);
  }
  return out;
}
export function jsonSchemas(schema) {
  const ref = zodToJsonSchema(schema);
  const out = {
    root: ref,
    none: zodToJsonSchema(schema, { $refStrategy: "none" }),
    relative: zodToJsonSchema(schema, { $refStrategy: "relative" }),
    seen: zodToJsonSchema(schema, { $refStrategy: "seen" }),
    input: toJsonSchemaCompat(schema, { strictUnions: true, pipeStrategy: "input" }),
    output: toJsonSchemaCompat(schema, { strictUnions: true, pipeStrategy: "output" })
  };
  const text = JSON.stringify(ref);
  for (const k of Object.keys(out)) if (k !== "root" && JSON.stringify(out[k]) === text) delete out[k];
  return out;
}
/** The schema graph, with the closure tables as they are after every run. */
export const graph = () => nodes.map((node, id) => {
  const calls = tables.get(id);
  return calls ? { ...node, calls: Object.fromEntries(Object.entries(calls).map(([k, v]) => [k, JSON.parse(v)])) } : node;
});

// ------------------------------------------------------------------ inputs

const POOL = [
  "a", "abc", "main", "x y", "Hello world", "codex", "claude", "2025", "2025-01-02", "2025-01-02T03:04:05.678Z", "2025-01-02T03:04:05+02:00",
  "0b8f3a52-9d1c-4a4e-8f0a-1c2d3e4f5a6b", "/abs/path", "rel/path.txt", "a/b", "#aabbcc", "#AABBCC", "FOO_BAR", "foo-bar", "foo_bar", "1.2.3", "v1.2.3",
  "https://example.com/x?y=1", "http://127.0.0.1:8080", "a@b.co", "127.0.0.1", "::1", "::1/64", "https://github.com/a/b", "github.com/a/b", "10.0.0.0/8", "aGVsbG8=", "aGVsbG8", "P1DT2H", "12:30", "12:30:15.123",
  "kl_0123456789abcdef", "ke_abcdef012345", "kg_abcdef0123", "kc_abcdef0123", "v_abcdef01", "cmd_abcdef01", "sec_abcdef01", "ABCDEFGHIJKLMNOP", "vectors-1.bin", "case:3", "outcome:done", "0x3a", "0123456789abcdef0123456789abcdef01234567", "a".repeat(64), "0".repeat(32), "0".repeat(64),
  "chart-1", "@e1", "e12", "icon.png", `${"a".repeat(32)}.png`, `${"0".repeat(16)}.svg`, "true", "0", "1", "10", "42", "-5", "1.5", "node_1", "abcdefgh", "cjld2cjxh0000qzrmn831i7rn",
  "01ARZ3NDEKTSV4RRFFQ69G5FAV", "V1StGXR8_Z5jdHi6B-myT", "😀", "😀👍", "é", "ß", "sessions", "text/plain", "image/png", "aa:bb:cc:dd:ee:ff", "AA:BB:CC:DD:EE:FF",
  "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxIn0.sig", "abc123def456", "deadbeef", "a1b2c3d4e5f6", "* * * * *", "0 9 * * 1", "Europe/Madrid", "refs/heads/main"
];
const JUNK = [null, true, false, 0, -1, 1.5, 7, 1e21, 0.1 + 0.2, 123456789012, "", " ", " x ", "é😀", "x".repeat(70), "a\nb", "NaN", [], {}, [1, "a"], [null], { a: 1 }, { "2": 1, b: 2, "1": 3 }];
const text = (value) => JSON.parse(JSON.stringify(value));

/** A value the schema probably accepts. */
export function sample(schema, depth = 0) {
  const d = schema._def;
  const inner = (s) => sample(s, depth + 1);
  const attempt = (make) => {
    for (let i = depth > 2 ? 2 : 12; i > 0; i -= 1) { const v = make(); try { if (schema.safeParse(v).success) return v; } catch {} }
    return make();
  };
  switch (d.typeName) {
    case "ZodString": {
      const min = schema.minLength ?? 0;
      const start = int(POOL.length);
      const all = POOL.map((_, i) => POOL[(start + i) % POOL.length]).map((s) => (s.length < min ? s.repeat(Math.ceil(min / s.length)) : s));
      return all.find((s) => schema.safeParse(s).success) ?? all[0];
    }
    case "ZodNumber": return attempt(() => pick([0, 1, 2, 5, 10, 60, 100, 1024, 65535, 1_000_000, 0.5, 12.25, -3, schema.minValue ?? 0, schema.maxValue ?? 9, (schema.minValue ?? 0) + int(50)]));
    case "ZodBoolean": return chance(0.5);
    case "ZodNull": return null;
    case "ZodUndefined": case "ZodVoid": return undefined;
    case "ZodNever": return undefined;
    case "ZodAny": case "ZodUnknown": return text(pick(JUNK));
    case "ZodLiteral": return d.value;
    case "ZodEnum": return pick(d.values.length ? d.values : [""]);
    case "ZodNativeEnum": return pick(Object.values(d.values));
    case "ZodArray": {
      const n = d.exactLength?.value ?? Math.min(Math.max(d.minLength?.value ?? 0, int(3)), d.maxLength?.value ?? 3);
      return Array.from({ length: n }, () => inner(d.type) ?? null);
    }
    case "ZodObject": {
      const out = [];
      for (const [k, s] of Object.entries(d.shape())) {
        if (s.isOptional() && chance(depth > 2 ? 0.8 : 0.45)) continue;
        const v = inner(s);
        if (v !== undefined) out.push([k, v]);
      }
      if (chance(0.15)) out.reverse();
      return Object.fromEntries(out);
    }
    case "ZodUnion": case "ZodDiscriminatedUnion": return inner(pick(d.options));
    case "ZodIntersection": { const [a, b] = [inner(d.left), inner(d.right)]; return a && b && typeof a === "object" && typeof b === "object" && !Array.isArray(a) ? { ...a, ...b } : a; }
    case "ZodTuple": return [...d.items.map((s) => inner(s) ?? null), ...(d.rest && chance(0.5) ? [inner(d.rest) ?? null] : [])];
    case "ZodRecord": return Object.fromEntries(Array.from({ length: int(3) }, () => [String(inner(d.keyType)), inner(d.valueType) ?? null]));
    case "ZodOptional": return chance(0.2) ? undefined : inner(d.innerType);
    case "ZodNullable": return chance(0.25) ? null : inner(d.innerType);
    case "ZodDefault": return chance(0.3) ? undefined : inner(d.innerType);
    case "ZodCatch": case "ZodReadonly": return inner(d.innerType);
    case "ZodBranded": return inner(d.type);
    case "ZodPipeline": return inner(d.in);
    case "ZodEffects": return attempt(() => inner(d.schema));
    case "ZodLazy": return depth > 4 ? null : inner(d.getter());
    default: throw new Error(d.typeName);
  }
}
/** Breaks one place of a value. */
export function spoil(value) {
  if (value === null || typeof value !== "object" || chance(0.12)) {
    if (typeof value === "string" && chance(0.4)) return pick([` ${value} `, value.toUpperCase(), value + "\n", value.slice(1), value + "x".repeat(300), value + "/../"]);
    if (typeof value === "number" && chance(0.4)) return pick([-value, value + 0.5, value * 1e9, String(value)]);
    return text(pick(JUNK));
  }
  if (Array.isArray(value)) {
    if (!value.length || chance(0.15)) return [...value, ...text(pick([[null], ["x", "y"], [1, 2, 3], [{}]])), ...value];
    const i = int(value.length);
    return value.map((v, n) => (n === i ? spoil(v) : v));
  }
  const keys = Object.keys(value);
  if (!keys.length || chance(0.3)) return { ...value, [pick(["extra", "zz", "1", "a.b"])]: text(pick(JUNK)) };
  const key = pick(keys);
  if (chance(0.25)) { const { [key]: _, ...rest } = value; return rest; }
  return { ...value, [key]: spoil(value[key]) };
}
export function inputs(schema, count) {
  const seen = new Set();
  const out = [];
  const add = (v) => { const v2 = v === undefined ? undefined : text(v); const k = keyOf(v2); if (k.length < 6000 && !seen.has(k)) { seen.add(k); out.push(v2); } };
  add(undefined);
  add(pick([null, "x", 5, [], true]));
  add({});
  for (let i = 0; i < count; i += 1) {
    const good = sample(schema);
    add(good);
    if (good === undefined) continue;
    let bad = spoil(good);
    add(bad);
    if (chance(0.5)) { bad = spoil(spoil(bad)); add(bad); }
  }
  return out;
}
