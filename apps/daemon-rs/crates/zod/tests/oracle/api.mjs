// What the hand-written tests of `tests/api.rs` compare with: errors, error maps, parse options, string formats, the MCP helpers.
// From apps/daemon: node ../daemon-rs/crates/zod/tests/oracle/api.mjs
import { createRequire } from "node:module";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { repo, toJsonSchemaCompat, z, zodToJsonSchema } from "./lib.mjs";

const sdk = createRequire(path.join(repo, "apps/daemon/package.json")).resolve("@modelcontextprotocol/sdk/server/mcp.js").replace("/cjs/", "/esm/");
const { objectFromShape, normalizeObjectSchema } = await import(pathToFileURL(path.join(path.dirname(sdk), "zod-compat.js")).href);
// As in any program that uses the SDK: it gives zod 4 its English texts.
await import(pathToFileURL(path.join(path.dirname(sdk), "../types.js")).href);
const out = {};
const fail = (schema, data, params) => schema.safeParse(data, params).error;
const thrown = (f) => { try { f(); } catch (e) { return `${e.name}: ${e.message}`; } };

const form = z.object({
  name: z.string().min(2),
  list: z.array(z.union([z.string(), z.object({ id: z.number() })])),
  "10": z.boolean(),
  "2": z.string()
}).strict().superRefine((_v, ctx) => ctx.addIssue({ code: "custom", message: "never seen" }));
const wrong = fail(form, { name: "x", list: ["a", 5, { id: "z" }], "10": 0, "2": 1, extra: 1, more: 2 });
Object.assign(out, {
  message: wrong.message, string: String(wrong.message), json: JSON.stringify(wrong), name: wrong.name,
  flatten: wrong.flatten(), flattenCodes: wrong.flatten((i) => i.code),
  format: wrong.format(), formatCodes: wrong.format((i) => ({ code: i.code })),
  emptyFlatten: new z.ZodError([]).flatten(), emptyMessage: new z.ZodError([]).message
});

const contextual = (issue, ctx) => ({ message: `[${issue.code} at ${issue.path.join(".")} of ${JSON.stringify(ctx.data)}] ${ctx.defaultError}` });
const mapped = z.object({ a: z.string({ errorMap: (issue, ctx) => ({ message: `own ${issue.code}: ${ctx.defaultError}` }) }), b: z.number().max(3, "at most three"), c: z.enum(["x", "y"]) });
out.schemaMap = fail(mapped, { a: 1, b: 9, c: "z" }).issues;
out.contextualMap = fail(mapped, { b: 9, c: "z" }, { path: ["root", 3], errorMap: contextual }).issues;
z.setErrorMap((issue, ctx) => ({ message: `global ${ctx.defaultError}` }));
out.globalMap = fail(mapped, { a: 1, b: 9, c: "z" }).issues;
z.setErrorMap(z.defaultErrorMap);
out.params = [
  fail(z.string({ required_error: "needed", invalid_type_error: "text only" }), undefined), fail(z.string({ required_error: "needed", invalid_type_error: "text only" }), 5),
  fail(z.enum(["a"], { message: "pick one" }), "b"), fail(z.object({}).strict("nothing else"), { a: 1 }), fail(z.number().safe("too far"), 1e300)
].map((e) => e.issues);
out.catches = [z.string().catch(({ error, input }) => `${error.issues[0].message} (${JSON.stringify(input)})`).parse(5), z.string().catch(({ error, input }) => `${error.issues[0].message} (${JSON.stringify(input)})`).parse(undefined)];
out.refineWith = fail(z.string().refine((v) => v.length < 3, (v) => ({ message: `${v} is long`, path: ["at"], params: { n: v.length } })), "long").issues;
out.discriminated = [
  thrown(() => z.discriminatedUnion("kind", [z.object({ kind: z.string() })])),
  thrown(() => z.discriminatedUnion("kind", [z.object({ kind: z.literal("a") }), z.object({ kind: z.enum(["b", "a"]) })]))
];

const empty = objectFromShape({});
out.mcp = {
  input: toJsonSchemaCompat(empty, { strictUnions: true, pipeStrategy: "input" }), output: toJsonSchemaCompat(empty, { strictUnions: true, pipeStrategy: "output" }),
  parsed: empty.safeParse({ a: 1 }).data, issue: [5, "a", null, [], true, undefined].map((v) => empty.safeParse(v).error.issues),
  full: toJsonSchemaCompat(objectFromShape({ a: z.string().describe("an a") }), { strictUnions: true, pipeStrategy: "input" }),
  normalized: [normalizeObjectSchema(z.object({ a: z.string() })) !== undefined, normalizeObjectSchema(z.object({ a: z.string() }).refine(() => true)) !== undefined, normalizeObjectSchema(z.string()) !== undefined]
};
const shared = z.string().min(1);
out.refs = [zodToJsonSchema(z.object({ a: shared, b: z.array(shared) })), zodToJsonSchema(z.object({ a: shared, b: z.array(z.string().min(1)) }))];
const parts = ["a/b", "a\nb", "a.b*c", "é", "\\d", "[x]", "a-b", "\u2028", "\t", "#$^|", "\r\u2029", "wW"];
out.patterns = parts.map((p) => [p, zodToJsonSchema(z.object({ i: z.string().includes(p), s: z.string().startsWith(p), e: z.string().endsWith(p) })).properties]);

const formats = {
  email: z.string().email(), url: z.string().url(), emoji: z.string().emoji(), uuid: z.string().uuid(), nanoid: z.string().nanoid(), cuid: z.string().cuid(), cuid2: z.string().cuid2(), ulid: z.string().ulid(),
  base64: z.string().base64(), base64url: z.string().base64url(), jwt: z.string().jwt(), jwtHs: z.string().jwt({ alg: "HS256" }), ip: z.string().ip(), ip4: z.string().ip({ version: "v4" }), ip6: z.string().ip({ version: "v6" }),
  cidr: z.string().cidr(), cidr4: z.string().cidr({ version: "v4" }), cidr6: z.string().cidr({ version: "v6" }), datetime: z.string().datetime(), offset: z.string().datetime({ offset: true }), local: z.string().datetime({ local: true }),
  precise: z.string().datetime({ precision: 3 }), whole: z.string().datetime({ precision: 0 }), date: z.string().date(), time: z.string().time(), timeMs: z.string().time({ precision: 3 }), duration: z.string().duration()
};
const jwt = (h) => `${Buffer.from(h).toString("base64url")}.e30.sig`;
const texts = [
  "", " ", "\n", "a", "a@b.co", "A.B+c@sub.example.org", ".a@b.co", "a..b@c.de", "a@b", "a@b.c", "é@b.co", "a@b.co\n", "o'neil@x.io", "a@-b.co", "a_@b.co", "a.@b.co",
  "http://a", "https://exa mple.com", "https://example.com/é?q=ü#x", "mailto:a@b.co", "javascript:alert(1)", "//x", "c:/x", "http:", "http://", "http://[::1]:80/", "http://1.2.3.256", "http://a:99999", " https://a.b ", "x:", "file:///etc", "http://a%b", "https://ex_ample.com",
  "😀", "👩‍👩‍👧", "1", "#", "🇪🇸", "👍🏽", "a😀", "❤️", "©", "0b8f3a52-9d1c-4a4e-8f0a-1c2d3e4f5a6b", "0B8F3A52-9D1C-4A4E-8F0A-1C2D3E4F5A6B", "0b8f3a529d1c4a4e8f0a1c2d3e4f5a6b", "00000000-0000-0000-0000-000000000000",
  "V1StGXR8_Z5jdHi6B-myT", "V1StGXR8_Z5jdHi6B-my", "cjld2cjxh0000qzrmn831i7rn", "Cjld2cjxh", "c1234567", "c12345678", "01ARZ3NDEKTSV4RRFFQ69G5FAV", "01ARZ3NDEKTSV4RRFFQ69G5FAU", "01arz3ndektsv4rrffq69g5fav",
  "aGVsbG8=", "aGVsbG8", "aGVsbA==", "aGVsbA", "YQ", "_-_-", "+/+/", "a===", "YWJj\n",
  jwt('{"alg":"HS256","typ":"JWT"}'), jwt('{"alg":"HS256"}'), jwt('{"alg":"none"}'), jwt('{"alg":"HS256","typ":"jwt"}'), jwt('{"alg":""}'), jwt("[]"), jwt("null"), jwt("5"), jwt("{"), jwt('{"alg":"é"}'), jwt('{"typ":null,"alg":"HS256"}'), "a.b", "a.b.c", "eyJhbGciOiJIUzI1NiJ9.x.", "eyJhbGciOiJIUzI1NiJ9..x",
  "127.0.0.1", "256.0.0.1", "01.2.3.4", "1.2.3", "::", "::1", "::ffff:1.2.3.4", "fe80::1%eth0", "2001:db8::ff00:42:8329", "1::2::3", "12345::", "1:2:3:4:5:6:7:8", "1:2:3:4:5:6:7", "10.0.0.0/8", "10.0.0.0/33", "10.0.0.0/08", "::/0", "::1/128", "::1/129", "10.0.0.0",
  "2024-02-29T00:00:00Z", "2023-02-29T00:00:00Z", "2025-01-02T03:04:05Z", "2025-01-02T03:04Z", "2025-01-02T03:04:05.678Z", "2025-01-02T03:04:05.6789Z", "2025-01-02T03:04:05+02:00", "2025-01-02T03:04:05+0200", "2025-01-02T03:04:05-02", "2025-01-02T03:04:05", "2025-01-02 03:04:05Z", "2025-01-02t03:04:05z", "2025-13-02T03:04:05Z", "2025-04-31T03:04:05Z", "2025-01-02T24:00:00Z", "2025-01-02T23:59:60Z", "٢٠٢٥-01-02T03:04:05Z",
  "2025-01-02", "1900-02-29", "2000-02-29", "0000-01-01", "20250102", "2025-1-2", "12:30", "12:30:15", "12:30:15.123", "12:30:15.1", "24:00", "7:30", "12:30:15.123.456", "12:30:15Z",
  "P1D", "P", "PT", "P1Y2M3W4DT5H6M7S", "PT0.5S", "P1.5D", "P1.5DT1H", "-P1D", "P-1D", "PT1,5H", "P1H", "p1d", "PT1M30S", "P1Y1D"
];
out.formats = { texts, accepted: Object.fromEntries(Object.entries(formats).map(([name, s]) => [name, texts.flatMap((t, i) => (s.safeParse(t).success ? [i] : []))])) };

const numbers = [0, -0, 0.1 + 0.2, 0.3, 1e-7, 3e-7, 1.0000001, 1e21, 9007199254740991, 9007199254740992, -9007199254740992, 5e-324, 1.7976931348623157e308, 123456.789, 1e-10];
const checks = { tenth: z.number().multipleOf(0.1), seven: z.number().multipleOf(1e-7), three: z.number().step(3), thousandth: z.number().multipleOf(0.001), safe: z.number().safe(), int: z.number().int(), positive: z.number().positive(), nonnegative: z.number().nonnegative() };
out.numbers = { numbers, issues: Object.fromEntries(Object.entries(checks).map(([name, s]) => [name, numbers.map((n) => s.safeParse(n).error?.issues ?? null)])) };
const coerced = [null, true, false, "", " ", " 12 ", "0x1f", "1e3", "1_000", "Infinity", "abc", 5, 1e21, 1e-7, [], [5], ["a", "b"], [1, [2, 3]], {}, { a: 1 }, "false", 0];
out.coerce = [undefined, ...coerced].map((v) => [z.coerce.string(), z.coerce.number().finite(), z.coerce.boolean()].map((s) => { const r = s.safeParse(v); return r.success ? { ok: r.data } : { issues: r.error.issues }; }));
out.coerced = coerced;

const tree = z.lazy(() => z.object({ v: z.number(), next: tree.optional() }));
let deep = { v: "bad" };
for (let i = 0; i < 200; i += 1) deep = { v: i, next: deep };
const e = fail(tree, deep);
out.deep = { count: e.issues.length, depth: e.issues[0].path.length, last: e.issues[0].path.slice(-2) };
out.treeSchema = zodToJsonSchema(tree);

const file = fileURLToPath(new URL("../golden/api.json", import.meta.url));
fs.writeFileSync(file, `${JSON.stringify(out)}\n`);
console.log(`${fs.statSync(file).size} bytes`);
