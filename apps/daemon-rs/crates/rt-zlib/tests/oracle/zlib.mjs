// node --no-warnings tests/oracle/zlib.mjs > tests/golden/zlib.json   (Node 24)
import z from "node:zlib";
import { createHash } from "node:crypto";
const J = (...a) => Buffer.concat(a.map((x) => (typeof x === "string" ? Buffer.from(x) : Buffer.from(x))));
const pick = (e) => ({ name: e.name, message: e.message, code: e.code ?? null, errno: e.errno ?? null });
const digest = (b) => ({ length: b.length, sha256: createHash("sha256").update(b).digest("hex") });
const cases = [];
const sync = (name, input, options = {}) => {
  const c = { name, input: input.toString("hex"), options: { ...options, ...(options.dictionary ? { dictionary: options.dictionary.toString("hex") } : {}) } };
  try {
    c.output = digest(z[`${name}Sync`](input, options));
  } catch (e) {
    c.error = pick(e);
  }
  cases.push(c);
};
// A deterministic corpus: empty, text, unicode, long runs, incompressible.
let seed = 42;
const noise = Buffer.from({ length: 40000 }, () => 0).map(() => (seed = (seed * 1103515245 + 12345) & 0x7fffffff) >> 16);
const corpus = { empty: Buffer.alloc(0), hello: Buffer.from("hello hello hello"), unicode: Buffer.from("añ☃😀".repeat(500)), run: Buffer.alloc(16384, 65), run2: Buffer.alloc(100001, 66), noise };
const pairs = [["gzip", "gunzip"], ["deflate", "inflate"], ["deflateRaw", "inflateRaw"], ["gzip", "unzip"], ["deflate", "unzip"], ["brotliCompress", "brotliDecompress"], ["zstdCompress", "zstdDecompress"]];
const magic = Buffer.from([0x28, 0xb5, 0x2f, 0xfd]);
const skippable = Buffer.from([0x50, 0x2a, 0x4d, 0x18, 3, 0, 0, 0, 1, 2, 3]);
for (const [c, d] of pairs) {
  for (const data of Object.values(corpus)) sync(d, z[`${c}Sync`](data));
  const x = z[`${c}Sync`](corpus.hello);
  const full = z[`${c}Sync`](corpus.run);
  const variants = [J(x, "junk!"), J(x, [0, 0, 0, 0, 0, 0, 0, 0, 0]), J(x, x), J(x, [0], x), J(full, "junk!"), J(full, [0]), J(full, x), J(x, magic), J(x, magic.subarray(0, 3)), J(x, magic, "zzzzzzzzzzzz"), J(x, skippable, x), J(skippable, x), skippable, Buffer.from("not a thing at all"), Buffer.alloc(30, 255), Buffer.alloc(30, 0), J(x, [0x1f]), J(x, [0x1f, 0x8b, 0xff])];
  for (let cut = 0; cut <= x.length; cut++) variants.push(x.subarray(0, cut));
  for (let at = 0; at < x.length; at++) { const y = Buffer.from(x); y[at] ^= 0x55; variants.push(y); }
  for (const v of variants) for (const options of [{}, { rejectGarbageAfterEnd: true }]) sync(d, v, options);
  sync(d, x, { maxOutputLength: 16 });
  sync(d, x, { maxOutputLength: 17 });
  sync(d, z[`${c}Sync`](corpus.run2), { maxOutputLength: 50000 });
  sync(d, x.subarray(0, x.length - 3), { finishFlush: c.startsWith("b") || c.startsWith("z") ? 1 : 2 });
}
const dictionary = Buffer.from("hello world dictionary");
const withDict = z.deflateSync("hello world", { dictionary });
sync("inflate", withDict);
sync("inflate", withDict, { dictionary });
sync("inflate", withDict, { dictionary: Buffer.from("x") });
sync("inflateRaw", z.deflateRawSync("hello world", { dictionary }), { dictionary });
const a = Buffer.from("a");
for (const [name, options] of [["deflate", { level: 10 }], ["deflate", { level: -2 }], ["gzip", { windowBits: 8 }], ["gzip", { chunkSize: 3 }], ["gzip", { memLevel: 0 }], ["gzip", { strategy: 9 }], ["gzip", { flush: 9 }], ["gzip", { finishFlush: -1 }], ["gzip", { maxOutputLength: 0 }], ["inflateRaw", { windowBits: 3 }], ["brotliCompress", { flush: 5 }], ["brotliCompress", { params: { 99: 1 } }], ["zstdCompress", { flush: 5 }], ["zstdCompress", { params: { 999: 1 } }], ["zstdCompress", { params: { 99: 1 } }], ["zstdCompress", { pledgedSrcSize: 5 }], ["zstdDecompress", { params: { 99: 1 } }]]) sync(name, a, options);

const streams = [];
const stream = async (name, chunks, options = {}) => {
  const make = `create${name[0].toUpperCase()}${name.slice(1)}`;
  const s = z[make](options);
  const lengths = [], out = [];
  s.on("data", (b) => { lengths.push(b.length); out.push(b); });
  const settled = new Promise((resolve) => { s.on("end", () => resolve(null)); s.on("error", (e) => resolve(pick(e))); });
  for (const c of chunks) if (!s.destroyed && !(await new Promise((r) => (s.write(c, () => r(s.destroyed || s.readableEnded)), s.once("end", () => r(true)), s.once("error", () => r(true)))))) continue; else break;
  if (!s.destroyed) s.end();
  const error = await settled;
  streams.push({ name, options, chunks: chunks.map((c) => Buffer.from(c).toString("hex")), lengths, output: digest(Buffer.concat(out)), error, bytesWritten: s.bytesWritten });
};
const bytewise = (b) => [...b].map((x) => Buffer.from([x]));
for (const [c, d] of pairs) {
  const x = z[`${c}Sync`](corpus.hello);
  const big = z[`${c}Sync`](corpus.run2), n = z[`${c}Sync`](noise);
  const sets = [[], bytewise(x), [x, Buffer.from("junk")], [x, x], bytewise(J(x, x)), [J(x, x.subarray(0, 1)), x.subarray(1)], [x, Buffer.from([0]), x], [x, x.subarray(0, 1)], [x.subarray(0, x.length - 2)], [big], [big.subarray(0, 10), big.subarray(10)], [n.subarray(0, 5000), n.subarray(5000, 5001), n.subarray(5001)], [x, magic.subarray(0, 3)], [x, J(magic, "zzzzzzzzzzzzzzz")], [Buffer.from("nope nope nope"), x]];
  for (const set of sets) for (const options of [{}, { rejectGarbageAfterEnd: true }, { chunkSize: 100 }]) await stream(d, set, options);
}
const crc = [["", 0], ["hello", 0], ["world", z.crc32("hello")], ["añ☃😀", 0], ["x".repeat(1000), 4294967295]].map(([s, v]) => [s, v, z.crc32(s, v)]);
process.stdout.write(JSON.stringify({ node: process.version, sync: cases, streams, crc }));
