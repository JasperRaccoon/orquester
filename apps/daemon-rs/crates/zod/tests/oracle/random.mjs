// Random schemas over every kind, check and modifier the crate has, replayed in both modes.
// From apps/daemon: node ../daemon-rs/crates/zod/tests/oracle/random.mjs
import fs from "node:fs";
import { fileURLToPath } from "node:url";
import { chance, dump, graph, inputs, int, jsonSchemas, pick, rand, run, z } from "./lib.mjs";

const size = (v) => (JSON.stringify(v) ?? "").length;
const REFINES = [
  (s) => s.refine((v) => size(v) % 3 !== 0, "not by three"),
  (s) => s.refine((v) => size(v) % 2 === 0),
  (s) => s.refine((v) => v !== undefined && size(v) < 9, { message: "too long", path: ["deep", 0] }),
  (s) => s.refine((v) => size(v) % 5 !== 0, { path: ["x"], params: { five: [5] } }),
  (s) => s.refine((v) => size(v) % 4 !== 0, (v) => ({ message: `was ${size(v)}` })),
  (s) => s.superRefine((v, ctx) => {
    for (let i = 0; i < size(v) % 3; i += 1) ctx.addIssue({ code: "custom", message: `issue ${i}`, path: [i, "k"] });
  }),
  (s) => s.superRefine((v, ctx) => {
    if (size(v) % 3 === 1) ctx.addIssue({ code: "custom", message: "fatal", fatal: true });
    if (size(v) % 6 === 1) ctx.addIssue({ code: "too_small", minimum: 3, type: "array", inclusive: false });
  }),
  (s) => s.superRefine((v, ctx) => { if (size(v) % 4 === 1) ctx.addIssue({ code: "invalid_type", expected: "string", received: "undefined", path: ["r"] }); })
];
const TRANSFORMS = [
  (s) => s.transform((v) => ({ wrapped: v })),
  (s) => s.transform((v) => v ?? undefined),
  (s) => s.transform((v) => `${size(v)}`),
  (s) => s.transform(() => undefined),
  (s) => s.transform((v, ctx) => { if (size(v) % 3 === 0) { ctx.addIssue({ code: "custom", message: "refused" }); return z.NEVER; } return v; }),
  (s) => z.preprocess((v) => (v === null ? undefined : v), s),
  (s) => z.preprocess((v) => (typeof v === "string" ? v.trim() : v), s),
  (s) => z.preprocess((v, ctx) => { if (size(v) % 4 === 0) ctx.addIssue({ code: "custom", message: "pre" }); return v; }, s),
  (s) => z.preprocess((v, ctx) => { if (size(v) % 4 === 0) ctx.addIssue({ code: "custom", message: "pre fatal", fatal: true }); return v; }, s)
];
const STRING = [
  (s) => s.min(int(5)), (s) => s.min(2, "at least two"), (s) => s.max(3 + int(20)), (s) => s.max(4, "at most four"), (s) => s.length(3), (s) => s.length(int(6), "exact"),
  (s) => s.trim(), (s) => s.toLowerCase(), (s) => s.toUpperCase(), (s) => s.nonempty(), (s) => s.includes("a"), (s) => s.includes("-", { position: 3 }),
  (s) => s.includes("/w", { message: "needs /w" }), (s) => s.startsWith("a"), (s) => s.startsWith("http.", "no http"), (s) => s.endsWith("g"), (s) => s.endsWith("é", "no é"),
  (s) => s.regex(/^[a-z]+$/), (s) => s.regex(/\d/g, "a digit"), (s) => s.regex(/^\S+\/[^/]+$/i), (s) => s.email(), (s) => s.url(), (s) => s.url("a url"), (s) => s.emoji(), (s) => s.uuid(),
  (s) => s.nanoid(), (s) => s.cuid(), (s) => s.cuid2(), (s) => s.ulid(), (s) => s.base64(), (s) => s.base64url(), (s) => s.jwt(), (s) => s.jwt({ alg: "HS256" }), (s) => s.jwt({ alg: "none" }),
  (s) => s.ip(), (s) => s.ip({ version: "v4" }), (s) => s.ip({ version: "v6" }), (s) => s.cidr(), (s) => s.cidr({ version: "v4" }), (s) => s.cidr({ version: "v6" }),
  (s) => s.datetime(), (s) => s.datetime({ offset: true }), (s) => s.datetime({ local: true }), (s) => s.datetime({ precision: 3 }), (s) => s.datetime({ precision: 0, offset: true, message: "when" }),
  (s) => s.date(), (s) => s.date("a day"), (s) => s.time(), (s) => s.time({ precision: 3 }), (s) => s.duration()
];
const NUMBER = [
  (s) => s.int(), (s) => s.int("whole"), (s) => s.min(int(10)), (s) => s.min(2.5, "low"), (s) => s.max(int(2000)), (s) => s.max(9, "high"), (s) => s.gt(1), (s) => s.lt(100),
  (s) => s.positive(), (s) => s.negative(), (s) => s.nonnegative(), (s) => s.nonpositive("no"), (s) => s.multipleOf(0.1), (s) => s.multipleOf(5), (s) => s.multipleOf(1e-7), (s) => s.finite(), (s) => s.safe(), (s) => s.safe("unsafe")
];
const some = (s, list, n) => { for (let i = int(n + 1); i > 0; i -= 1) s = pick(list)(s); return s; };
const PARAMS = [{ required_error: "needed" }, { invalid_type_error: "wrong type" }, { required_error: "needed", invalid_type_error: "wrong type" }, { message: "msg" }, { description: "described" }];
const params = () => (chance(0.1) ? pick(PARAMS) : undefined);
const JSONS = [null, 0, "d", [], {}, { a: 1 }, true, ["x"]];
const KEYS = ["a", "b", "kind", "10", "2", "long name", "é", "x"];

const made = [];
function leaf() {
  switch (int(14)) {
    case 0: case 1: case 2: case 3: return some(z.string(params()), STRING, 3);
    case 4: case 5: case 6: return some(z.number(params()), NUMBER, 3);
    case 7: return z.boolean(params());
    case 8: return z.literal(pick(["a", 1, true, null, "it's", 1.5]), params());
    case 9: return z.enum(pick([["a", "b", "c"], ["main"], ["x", "a", "10"]]), params());
    case 10: return z.nativeEnum(pick([{ A: "a", B: "b" }, { 0: "Up", 1: "Down", Up: 0, Down: 1 }, { N: 3, S: "s", 3: "N" }]), params());
    case 11: return pick([z.unknown, z.any, z.null, z.undefined, z.never, z.void])();
    case 12: return pick([() => some(z.coerce.number(), NUMBER, 2), () => some(z.coerce.string(), STRING, 2), () => z.coerce.boolean()])();
    default: return z.custom((v) => size(v) % 2 === 1, pick(["odd one", { message: "odd", path: ["o"] }]));
  }
}
function shape(depth) {
  const out = {};
  for (let i = int(5); i > 0; i -= 1) out[pick(KEYS)] = schema(depth - 1);
  return out;
}
function object(depth) {
  let s = z.object(shape(depth), params());
  if (chance(0.15)) s = s.extend(shape(depth));
  if (chance(0.1)) s = s.merge(pick([(x) => x, (x) => x.strict(), (x) => x.passthrough()])(z.object(shape(depth))));
  if (chance(0.1)) s = s.pick(Object.fromEntries(KEYS.slice(int(4)).reverse().map((k) => [k, true])));
  if (chance(0.1)) s = s.omit({ a: true, x: true });
  if (chance(0.1)) s = chance(0.5) ? s.partial() : s.partial({ a: true, b: true });
  if (chance(0.1)) s = chance(0.5) ? s.required() : s.required({ a: true, x: true });
  return pick([(x) => x, (x) => x, (x) => x.strict(), (x) => x.strict("unknown field"), (x) => x.passthrough(), (x) => x.catchall(schema(0)), (x) => x.passthrough().strip()])(s);
}
function schema(depth) {
  if (made.length && chance(0.12)) return pick(made);
  let s = depth <= 0 || chance(0.25) ? leaf() : composite(depth);
  for (let i = 0; i < 3 && chance(0.4); i += 1) {
    s = pick([
      (x) => x.optional(), (x) => x.nullable(), (x) => x.nullish(), (x) => x.default(pick(JSONS)), (x) => x.catch(pick([undefined, ...JSONS])), (x) => x.describe(pick(["one", "two", ""])),
      (x) => x.brand(), (x) => x.readonly(), (x) => x.pipe(leaf()), (x) => x.or(leaf()), (x) => x.and(schema(0)), (x) => z.optional(x), (x) => z.nullable(x), (x) => x.array(),
      (x) => pick(REFINES)(x), (x) => pick(REFINES)(x), (x) => pick(TRANSFORMS)(x), (x) => pick(TRANSFORMS)(x)
    ])(s);
  }
  if (chance(0.3)) made.push(s);
  if (made.length > 12) made.shift();
  return s;
}
function composite(depth) {
  switch (int(13)) {
    case 0: case 1: case 2: case 3: return object(depth);
    case 4: case 5: return some(z.array(schema(depth - 1), params()), [(s) => s.min(1), (s) => s.max(2, "two at most"), (s) => s.length(2), (s) => s.min(int(3), "few"), (s) => s.nonempty("empty"), (s) => s.length(1, "one")], 2);
    case 6: case 7: return z.union(Array.from({ length: 1 + int(4) }, () => schema(depth - 1)), params());
    case 8: {
      const tag = () => pick([z.literal, (v) => z.literal(v).describe("tag"), (v) => z.enum([v, `${v}2`]), (v) => z.literal(v).optional().default(v)]);
      const options = ["a", "b", "c"].slice(0, 1 + int(3)).map((v, i) => {
        const s = z.object({ ...shape(depth), kind: i === 0 ? tag()(v) : pick([z.literal, (x) => z.enum([x, `${x}2`])])(v) });
        return pick([(x) => x, (x) => x.strict(), (x) => x.passthrough()])(s);
      });
      return z.discriminatedUnion("kind", options, params());
    }
    case 9: return z.intersection(object(depth), chance(0.7) ? object(depth) : schema(depth - 1), params());
    case 10: { const s = z.tuple(Array.from({ length: int(4) }, () => schema(depth - 1))); return chance(0.4) ? s.rest(schema(0)) : s; }
    case 11: return z.record(pick([() => z.string(), () => some(z.string(), STRING, 2), () => z.enum(["a", "b", "10"]), () => z.string().min(2).brand(), () => z.string().transform((k) => `<${k}>`), () => leaf()])(), schema(depth - 1));
    default: { const inner = schema(depth - 1); return z.lazy(() => inner); }
  }
}
const tree = z.lazy(() => z.object({ name: z.string(), children: z.array(tree).optional() }).strict());
const roots = [tree];
const count = Number(process.argv[2] ?? 220);
while (roots.length < count) {
  try { roots.push(schema(1 + int(4))); } catch (error) { if (!/discriminator|Discriminator|shape/.test(error.message)) throw error; }
}
for (const s of roots) dump(s);
// A `Value` cannot hold a key whose value is `undefined`, which an intersection does not take for a missing one.
let present = false;
const merge = z.ParseStatus.mergeObjectSync;
z.ParseStatus.mergeObjectSync = (status, pairs) => {
  present ||= pairs.some((p) => p.value.value === undefined && p.alwaysSet);
  return merge(status, pairs);
};
let skipped = 0;
const cases = [];
console.warn = () => {};
for (const s of roots) {
  const results = [];
  for (const input of [...inputs(s, 4), ...(chance(0.3) ? [JSON.parse('{"__proto__":1,"b":" x ","10":null,"2":[]}')] : [])]) {
    present = false;
    const result = await run(s, input);
    if (present && JSON.stringify(result).includes("invalid_intersection_types")) skipped += 1;
    else results.push(result);
  }
  cases.push({ root: dump(s), json: jsonSchemas(s), results });
}
const out = fileURLToPath(new URL("../golden/random.json", import.meta.url));
fs.writeFileSync(process.argv[3] ?? out, JSON.stringify({ graph: graph(), cases }));
const all = cases.flatMap((c) => c.results);
console.log(`${cases.length} schemas, ${all.length} inputs, ${all.filter((r) => r[1]).length} accepted, ${all.filter((r) => r.length > 3).length} ordered otherwise in async mode, ${skipped} skipped, ${fs.statSync(process.argv[3] ?? out).size} bytes`);
