// Golden vectors: TZ=UTC node parquet.mjs <dir of fixtures.py> → ../golden/{files/*.parquet,cases.json,mutations.json,streams.json}.
// `node parquet.mjs --show <file.parquet> [byte xor]` prints what the original reads from one file.
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { Worker, isMainThread, parentPort, workerData } from "node:worker_threads";
import zlib from "node:zlib";
import { asyncBufferFromFile, cachedAsyncBuffer, parquetMetadata, parquetMetadataAsync, parquetReadObjects, parquetSchema } from "../../../../../daemon/node_modules/hyparquet/src/node.js";
import { compressors } from "../../../../../daemon/node_modules/hyparquet-compressors/src/index.js";

const here = path.dirname(fileURLToPath(import.meta.url));
const golden = path.join(here, "../golden");
const buffer = (b) => b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength);

/** One text per value, everything told apart. */
function dump(v) {
  if (v === undefined) return "u";
  if (v === null) return "n";
  if (typeof v === "number") return Object.is(v, -0) ? "-0" : String(v);
  if (typeof v === "bigint") return `${v}n`;
  if (typeof v === "string") return JSON.stringify(v);
  if (typeof v === "boolean") return String(v);
  if (v instanceof Date) return `D${v.getTime()}`;
  if (v instanceof Uint8Array) return `x${Buffer.from(v).toString("hex")}`;
  if (Array.isArray(v)) return `[${Array.from(v, dump).join()}]`;
  if (typeof v === "object") return `{${Object.entries(v).map(([k, x]) => `${JSON.stringify(k)}:${dump(x)}`).join()}}`;
  return `?${typeof v}`;
}
const BOUNDS = new Set(["max", "min", "max_value", "min_value"]);
/** The footer without its absent fields, its integers as numbers whatever their width. */
function dumpMeta(v, key) {
  if (BOUNDS.has(key)) return dump(v);
  if (typeof v === "bigint") return String(v);
  if (key === "logical_type" && !v.type) return '{"type":""}';
  if (Array.isArray(v)) return `[${v.map((x) => dumpMeta(x)).join()}]`;
  if (v && typeof v === "object" && !(v instanceof Uint8Array)) {
    return `{${Object.entries(v).filter(([, x]) => x !== undefined).map(([k, x]) => `${JSON.stringify(k)}:${dumpMeta(x, k)}`).join()}}`;
  }
  return dump(v);
}
const hash = (s) => crypto.createHash("sha256").update(s).digest("hex").slice(0, 10);
const failure = (e) => `${e.name}: ${e.message}`;
const attempt = async (f) => {
  try {
    return await f();
  } catch (e) {
    return failure(e);
  }
};
async function rows(file, options = {}) {
  const { meta: metaOptions, ...rest } = options;
  const metadata = await parquetMetadataAsync(file, metaOptions);
  return parquetReadObjects({ file, metadata, compressors, ...rest });
}

if (!isMainThread) {
  // Reads mutations one by one; the main thread notices when one never ends.
  const { bytes, from, at } = workerData;
  // The plan reads ahead, and leaves those reads alone when something else fails first.
  process.on("unhandledRejection", () => {});
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), "parquet-oracle-"));
  const file = path.join(temp, "one.parquet");
  for (let i = from; i < at.length; i++) {
    const copy = Uint8Array.from(bytes);
    copy[at[i][0]] ^= at[i][1];
    parentPort.postMessage({ i, start: true });
    const result = await attempt(async () => `=${hash(dump(await rows((fs.writeFileSync(file, copy), await asyncBufferFromFile(file)))))}`);
    parentPort.postMessage({ i, result });
  }
  fs.rmSync(temp, { recursive: true });
  process.exit(0);
}
if (process.argv[2] === "--show") {
  const copy = new Uint8Array(buffer(fs.readFileSync(process.argv[3])));
  if (process.argv[4]) copy[Number(process.argv[4])] ^= Number(process.argv[5]);
  console.log(await attempt(async () => dumpMeta(parquetMetadata(copy.buffer))));
  console.log(await rows(copy.buffer).then(dump, (e) => e.stack));
  process.exit(0);
}

/* A footer as a list of [id, type, value], to patch what pyarrow does not write. */
function readStruct(r) {
  const fields = [];
  for (let id = 0; ; ) {
    const byte = r.b[r.at++];
    const type = byte & 15;
    if (!type) return fields;
    id = byte >> 4 ? id + (byte >> 4) : Number(zigzag(r));
    fields.push([id, type, readValue(r, type)]);
  }
}
function varint(r) {
  let v = 0n;
  for (let shift = 0n; ; shift += 7n) {
    const byte = r.b[r.at++];
    v |= BigInt(byte & 127) << shift;
    if (byte < 128) return v;
  }
}
const zigzag = (r) => ((v) => (v & 1n ? -(v >> 1n) - 1n : v >> 1n))(varint(r));
function readValue(r, type) {
  if (type <= 2) return null;
  if (type === 3) return r.b[r.at++];
  if (type <= 6) return zigzag(r);
  if (type === 7) return r.b.subarray(r.at, (r.at += 8));
  if (type === 8) {
    const n = Number(varint(r));
    return r.b.subarray(r.at, (r.at += n));
  }
  if (type === 9) {
    const byte = r.b[r.at++];
    const item = byte & 15;
    const n = byte >> 4 === 15 ? Number(varint(r)) : byte >> 4;
    return { item, items: Array.from({ length: n }, () => (item <= 2 ? r.b[r.at++] : readValue(r, item))) };
  }
  return readStruct(r);
}
function putVarint(out, v) {
  for (; v > 127n; v >>= 7n) out.push(Number(v & 127n) | 128);
  out.push(Number(v));
}
function putValue(out, type, v) {
  if (type <= 2) return;
  if (type === 3) out.push(v);
  else if (type <= 6) putVarint(out, BigInt(v) >= 0n ? BigInt(v) << 1n : -BigInt(v) * 2n - 1n);
  else if (type === 7) out.push(...v);
  else if (type === 8) (putVarint(out, BigInt(v.length)), out.push(...v));
  else if (type === 9) {
    if (v.items.length < 15) out.push((v.items.length << 4) | v.item);
    else (out.push(0xf0 | v.item), putVarint(out, BigInt(v.items.length)));
    for (const x of v.items) v.item <= 2 ? out.push(x) : putValue(out, v.item, x);
  } else putStruct(out, v);
}
function putStruct(out, fields) {
  let last = 0;
  for (const [id, type, v] of [...fields].sort((a, b) => a[0] - b[0])) {
    if (id - last > 0 && id - last < 16) out.push(((id - last) << 4) | type);
    else (out.push(type), putVarint(out, BigInt(id) << 1n));
    last = id;
    putValue(out, type, v);
  }
  out.push(0);
}
const get = (s, id) => s.find((f) => f[0] === id)?.[2];
function set(s, id, type, v) {
  const i = s.findIndex((f) => f[0] === id);
  if (i >= 0) s.splice(i, 1);
  if (type) s.push([id, type, v]);
}
const text = (s) => Buffer.from(s);
/** An empty struct, or one with the given fields, as a logical type. */
const logical = (id, ...fields) => [[id, 12, fields]];
function patch(file, edit) {
  const b = fs.readFileSync(file);
  const length = b.readUInt32LE(b.length - 8);
  const at = b.length - 8 - length;
  const footer = readStruct({ b, at });
  const schema = get(footer, 2).items;
  const element = (name) => schema.find((e) => get(e, 4).toString() === name);
  const columns = get(footer, 4).items.flatMap((g) => get(g, 1).items.map((c) => get(c, 3)));
  edit({ footer, schema, element, columns });
  const out = [];
  putStruct(out, footer);
  const tail = Buffer.alloc(8, "\0\0\0\0PAR1");
  tail.writeUInt32LE(out.length);
  return Buffer.concat([b.subarray(0, at), Buffer.from(out), tail]);
}

const from = process.argv[2];
const files = {};
for (const name of fs.readdirSync(from).sort()) if (name.endsWith(".parquet")) files[name.slice(0, -8)] = fs.readFileSync(path.join(from, name));
const p = (name) => path.join(from, `${name}.parquet`);
files.routes = Buffer.from(fs.readFileSync(path.join(here, "../../../../../daemon/src/boxes/remote/fs/routes.test.ts"), "utf8").match(/PARQUET_FIXTURE =\s*"([^"]+)"/)[1], "base64");
const patched = (to, name, edit) => (files[to] = patch(p(name), edit));
patched("logical_typed", "logical", ({ element }) => {
  set(element("uuid"), 10, 12, logical(14));
  set(element("json"), 10, 12, logical(12));
  set(element("bin"), 10, 12, logical(13));
  set(element("s"), 10, 12, logical(4));
  set(element("s"), 6);
});
patched("logical_converted", "logical", ({ schema, element }) => {
  for (const e of schema) set(e, 10);
  set(element("json"), 6, 5, 19);
  set(element("bin"), 6, 5, 20);
  set(element("ls"), 6, 5, 4);
  set(element("d32"), 7);
  set(element("d64"), 7, 5, -2);
  set(element("t32"), 6, 5, 7);
  set(element("t64"), 6, 5, 8);
  set(element("t64n"), 6, 5, 14);
});
patched("logical_bare", "logical", ({ schema }) => schema.forEach((e) => (set(e, 10), set(e, 6))));
patched("logical_length", "logical", ({ element }) => set(element("fixed"), 2));
patched("bad_json", "logical", ({ element }) => set(element("s"), 6, 5, 19));
patched("numbers_bare", "numbers", ({ schema }) => schema.forEach((e) => (set(e, 10), set(e, 6))));
patched("numbers_integer", "numbers", ({ element }) => {
  set(element("i32"), 10, 12, logical(10, [1, 3, 32], [2, 2, null]));
  set(element("i64"), 10, 12, logical(10, [1, 3, 64], [2, 2, null]));
  set(element("u8"), 10, 12, logical(99));
  set(element("f16"), 10, 12, logical(11));
});
patched("numbers_stamps", "numbers", ({ element }) => {
  set(element("i64"), 6, 5, 9);
  set(element("i32"), 6, 5, 6);
  set(element("i16"), 6, 5, 99);
  set(element("u64"), 6, 5, 10);
});
patched("times_bare", "times", ({ schema }) => schema.forEach((e) => (set(e, 10), set(e, 6))));
patched("times_no_unit", "times", ({ element }) => set(element("ts_ms"), 10, 12, logical(8, [1, 1, null], [2, 12, []])));
patched("interval_typed", "interval", ({ element }) => set(element("i"), 6, 5, 21));
patched("repeated", "lists", ({ footer, schema }) => {
  const item = [[1, 5, 1], [3, 5, 2], [4, 8, text("r")]];
  get(footer, 2).items.splice(1, 3, item);
  void schema;
});
patched("repeated_group", "lists", ({ footer }) => get(footer, 2).items.splice(1, 3, [[3, 5, 2], [4, 8, text("r")], [5, 5, 1]], [[1, 5, 1], [3, 5, 0], [4, 8, text("element")]]));
patched("geo_typed", "geo", ({ footer, element }) => {
  set(footer, 5);
  set(element("g"), 10, 12, logical(17));
  set(element("h"), 10, 12, logical(18, [1, 8, text("OGC:CRS84")], [2, 5, 2]));
  set(element("p"), 10, 12, logical(18));
});
for (const name of Object.keys(files).filter((n) => /^variant/.test(n))) patched(`${name}_typed`, name, ({ element }) => set(element("v"), 10, 12, logical(16, [1, 3, 1])));
patched("codec_lz4_hadoop_id", "codec_lz4", ({ columns }) => columns.forEach((c) => set(c, 4, 5, 5)));
patched("codec_lz4_small_id", "codec_lz4_small", ({ columns }) => columns.forEach((c) => set(c, 4, 5, 5)));
patched("codec_lzo", "one", ({ columns }) => columns.forEach((c) => set(c, 4, 5, 3)));
patched("codec_unknown", "one", ({ columns }) => columns.forEach((c) => set(c, 4, 5, 42)));
patched("file_path", "one", ({ footer }) => get(footer, 4).items.forEach((g) => get(g, 1).items.forEach((c) => set(c, 1, 8, text("other.parquet")))));
patched("no_meta", "one", ({ footer }) => get(footer, 4).items.forEach((g) => get(g, 1).items.forEach((c) => set(c, 3))));
patched("no_offset", "one", ({ columns }) => columns.forEach((c) => (set(c, 9), set(c, 11))));
patched("extras", "groups", ({ footer, columns }) => {
  set(columns[0], 14, 6, 4);
  set(columns[0], 15, 5, 40);
  set(columns[0], 17, 12, [[1, 12, [1, 2, 3, 4, 5, 6, 7, 8].map((id) => [id, 7, Buffer.from(new Float64Array([id / 4]).buffer)])], [2, 9, { item: 5, items: [1, 1001] }]]);
  set(columns[1], 8, 9, { item: 12, items: [[[1, 8, text("k")], [2, 8, text("v")]], [[1, 8, text("only")]]] });
  set(columns[2], 13);
  const chunk = get(get(footer, 4).items[1], 1).items[0];
  set(chunk, 8, 12, [[2, 12, [[1, 9, { item: 8, items: [text("a"), text("b")] }], [2, 8, text("key")]]]]);
  set(chunk, 9, 8, Buffer.from([1, 2, 255]));
  set(footer, 1, 5, 7);
  set(footer, 6);
});
fs.rmSync(path.join(golden, "files"), { recursive: true, force: true });
fs.mkdirSync(path.join(golden, "files"), { recursive: true });
for (const [name, b] of Object.entries(files)) fs.writeFileSync(path.join(golden, `files/${name}.parquet`), b);

// What the original can say of a file: its text when short, a hash when not.
const told = (s) => (s.length > 4000 ? `=${hash(s)}` : s);
const cases = [];
const variants = [{}, { utf8: false }, { rowStart: 1, rowEnd: 3 }, { rowStart: 3 }, { rowStart: 9, rowEnd: 5 }, { rowEnd: 0 }, { meta: { geoparquet: false } }];
for (const [name, b] of Object.entries(files)) {
  const whole = buffer(b);
  const metadata = await attempt(async () => told(dumpMeta(await parquetMetadataAsync(whole))));
  const schema = await attempt(async () => {
    const tree = (t) => `{${JSON.stringify(t.element.name)},${t.count},[${t.path.map((x) => JSON.stringify(x))}],[${t.children.map(tree)}]}`;
    return tree(parquetSchema(parquetMetadata(whole)));
  });
  const reads = [];
  const add = async (options) => reads.push({ options, rows: await attempt(async () => told(dump(await rows(whole, options)))) });
  for (const options of variants) await add(options);
  const names = await attempt(async () => parquetSchema(parquetMetadata(whole)).children.map((c) => c.element.name));
  if (Array.isArray(names)) {
    for (const c of names) await add({ columns: [c] });
    await add({ columns: [names.at(-1), "missing", names[0]].filter((c) => c !== undefined) });
    await add({ columns: [] });
  }
  const count = await attempt(async () => Number(parquetMetadata(whole).num_rows));
  if (count > 20) for (const [rowStart, rowEnd] of [[0, 1], [19, 21], [20, 40], [37, 38], [count - 1, count], [count - 5, count + 9], [count, count + 1]]) await add({ rowStart, rowEnd });
  // Through a file and through the cache, whose slices differ from a buffer's.
  const file = await asyncBufferFromFile(path.join(golden, `files/${name}.parquet`));
  const fromFile = await attempt(async () => told(dump(await rows(file))));
  const cached = await attempt(async () => told(dump(await rows(cachedAsyncBuffer(file, { minSize: 0 })))));
  // How the daemon's file view shows a cell, and how it sorts one.
  const cells = (date) => attempt(async () => {
    const seen = (_k, v) => (typeof v === "bigint" ? v.toString() : v instanceof Uint8Array ? `0x…(${v.length}B)` : v);
    return told((await rows(whole)).map((row) => JSON.stringify(Object.values(row).map((v) => JSON.stringify(v, seen) ?? null)) + Object.values(row).map((v) => (v instanceof Date ? date(v) : String(v))).join()).join("\n"));
  });
  cases.push({ file: name, cells: await cells((d) => String(d.getTime())), cellsInUtc: await cells(String), metadata, schema, reads, fromFile, cached });
}
/** A file of one required column and one page, with headers no writer makes. */
function onePage({ type, typeLength, codec, header, data }) {
  const page = [];
  putStruct(page, [...header, [3, 5, data.length]]);
  const chunk = Buffer.concat([Buffer.from(page), data]);
  const meta = [[1, 5, type], [2, 9, { item: 5, items: [0] }], [3, 9, { item: 8, items: [text("c")] }], [4, 5, codec], [5, 6, 1], [6, 6, chunk.length], [7, 6, chunk.length], [9, 6, 4]];
  const element = [[1, 5, type], [2, 5, typeLength], [3, 5, 0], [4, 8, text("c")]];
  const footer = [];
  putStruct(footer, [[1, 5, 1], [2, 9, { item: 12, items: [[[4, 8, text("schema")], [5, 5, 1]], element] }], [3, 6, 1], [4, 9, { item: 12, items: [[[1, 9, { item: 12, items: [[[2, 6, 4], [3, 12, meta]]] }], [2, 6, chunk.length], [3, 6, 1]]] }]]);
  const tail = Buffer.alloc(8, "\0\0\0\0PAR1");
  tail.writeUInt32LE(footer.length);
  return Buffer.concat([text("PAR1"), chunk, Buffer.from(footer), tail]);
}
// Broken files, and footers around the first fetch.
const one = files.one;
const broken = [];
for (const [what, b] of Object.entries({
  empty: Buffer.alloc(0), short: text("PAR1"), seven: Buffer.alloc(7, 1), eight: Buffer.alloc(8), magic: text("PAR1\0\0\0\0PAR1"), tooLong: Buffer.concat([one.subarray(0, -8), Buffer.from([255, 255, 0, 0]), text("PAR1")]),
  text: text("not a parquet file at all"), cutStart: one.subarray(40), cutEnd: one.subarray(0, -1), encrypted: Buffer.concat([one.subarray(0, -4), text("PARE")]),
  // A page size of 2^62, and a count and a width below zero whose product is not.
  hugeSnappy: onePage({ type: 1, typeLength: 0, codec: 1, header: [[1, 5, 0], [2, 6, 2n ** 62n], [5, 12, [[1, 5, 1], [2, 5, 0], [3, 5, 3], [4, 5, 3]]]], data: Buffer.from([4, 12, 7, 0, 0, 0]) }),
  negativeSplit: onePage({ type: 7, typeLength: -4, codec: 0, header: [[1, 5, 3], [2, 5, 4], [8, 12, [[1, 5, 0], [2, 5, 1], [3, 5, 0], [4, 5, 9], [5, 5, 0], [6, 5, 0]]]], data: Buffer.alloc(4) }),
})) {
  broken.push({ what, bytes: b.toString("base64"), async: await attempt(async () => told(dump(await rows(buffer(b))))), sync: await attempt(async () => told(dumpMeta(parquetMetadata(buffer(b))))) });
}
const fetches = [];
for (const initialFetchSize of [0, 4, 8, 9, 100, 1000, 100000]) fetches.push({ initialFetchSize, metadata: await attempt(async () => told(dumpMeta(await parquetMetadataAsync(buffer(files.groups), { initialFetchSize })))) });
fs.writeFileSync(path.join(golden, "cases.json"), JSON.stringify({ cases, broken, fetches }, null, 0).replaceAll('{"file"', '\n{"file"'));

/** Every result of a file with one byte changed, `HANG` where the original does not come back or dies. */
function mutate(bytes, at) {
  return new Promise((resolve) => {
    const results = [];
    const run = (from) => {
      if (from >= at.length) return resolve(results);
      const worker = new Worker(fileURLToPath(import.meta.url), { workerData: { bytes, from, at }, resourceLimits: { maxOldGenerationSizeMb: 1500 }, stderr: true });
      let current = from;
      let done = false;
      let timer;
      const dead = () => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        void worker.terminate();
        results[current] = "HANG";
        run(current + 1);
      };
      worker.on("message", ({ i, start, result }) => {
        if (done) return;
        clearTimeout(timer);
        current = i;
        if (start) timer = setTimeout(dead, 4000);
        else {
          results[i] = result;
          if (i + 1 === at.length) ((done = true), resolve(results));
        }
      });
      worker.on("error", dead);
      worker.on("exit", dead);
    };
    run(0);
  });
}
const mutations = [];
const XORS = [0x01, 0x80, 0xff, 0x10, 0x04, 0x7f, 0x42];
const picked = Object.keys(files).filter((n) => files[n].length < 16000 && !/^(times|geo_bad|variant_bad|names|empty|no_|.*_deep)/.test(n));
await Promise.all(Array.from({ length: 6 }, async () => {
  for (let name; (name = picked.shift()); ) {
    const b = files[name];
    const count = Math.min(b.length, 260);
    const at = Array.from({ length: count }, (_, i) => [Math.floor((i * b.length) / count), XORS[i % XORS.length]]);
    const results = await mutate(b, at);
    mutations.push({ file: name, at, results });
    console.error(name, results.filter((r) => r === "HANG").length, "hangs");
  }
}));
mutations.sort((a, b) => (a.file < b.file ? -1 : 1));
fs.writeFileSync(path.join(golden, "mutations.json"), `[\n${mutations.map((m) => JSON.stringify(m)).join(",\n")}\n]\n`);

// The codecs alone: whole streams, cut, changed, asked for another length.
const { payloads: encoded, ...streams } = JSON.parse(fs.readFileSync(path.join(from, "streams.json"), "utf8"));
const payloads = encoded.map((b) => Buffer.from(b, "base64"));
const Z = zlib.constants;
const quality = (q, extra) => ({ params: { [Z.BROTLI_PARAM_QUALITY]: q, ...extra } });
const inputs = { SNAPPY: streams.snappy, LZ4_RAW: streams.lz4_raw, LZ4: [...streams.lz4, ...streams.lz4_raw], GZIP: [], BROTLI: [], ZSTD: [] };
inputs.LZ4.push(...payloads.slice(1, 4).map((b, i) => {
  // Hadoop's frame: both lengths, big endian.
  const raw = Buffer.from(streams.lz4_raw[i + 1], "base64");
  const head = Buffer.alloc(8);
  head.writeUInt32BE(b.length);
  head.writeUInt32BE(raw.length, 4);
  return Buffer.concat([head, raw]).toString("base64");
}));
const push = (codec, b) => inputs[codec].push(b.toString("base64"));
for (const b of payloads) {
  for (const level of [0, 1, 9]) push("GZIP", zlib.gzipSync(b, { level }));
  push("GZIP", zlib.gzipSync(b, { strategy: Z.Z_FIXED }));
  for (const [q, extra] of [[0], [1], [5, { [Z.BROTLI_PARAM_LGWIN]: 10 }], [9], [11, { [Z.BROTLI_PARAM_MODE]: Z.BROTLI_MODE_TEXT }], [11, { [Z.BROTLI_PARAM_MODE]: Z.BROTLI_MODE_FONT, [Z.BROTLI_PARAM_LGWIN]: 16 }], [6, { [Z.BROTLI_PARAM_NPOSTFIX]: 2, [Z.BROTLI_PARAM_NDIRECT]: 24 }]]) push("BROTLI", zlib.brotliCompressSync(b, quality(q, extra)));
  for (const level of [-5, 1, 3, 9, 19]) push("ZSTD", zlib.zstdCompressSync(b, { params: { [Z.ZSTD_c_compressionLevel]: level, [Z.ZSTD_c_checksumFlag]: level === 3 ? 1 : 0 } }));
}
const [, , hello, , noise, words, squares] = payloads;
const english = text("The quick brown fox jumps over the lazy dog, because of the government and the international information about it. ".repeat(3) + '<a href="http://www.example.com/">Their Department OF THE University</a> 1234567890 время первый');
push("BROTLI", zlib.brotliCompressSync(english, quality(11)));
push("GZIP", Buffer.concat([zlib.gzipSync(hello), zlib.gzipSync(words)]));
push("GZIP", Buffer.concat([zlib.gzipSync(hello), Buffer.from("trailing")]));
const named = zlib.gzipSync(hello);
named[3] = 0x1e;
push("GZIP", Buffer.concat([named.subarray(0, 10), Buffer.from([3, 0, 1, 2, 3]), text("name\0comment\0"), Buffer.from([0, 0]), named.subarray(10)]));
push("ZSTD", Buffer.concat([zlib.zstdCompressSync(hello), zlib.zstdCompressSync(words)]));
push("ZSTD", Buffer.concat([Buffer.from([0x50, 0x2a, 0x4d, 0x18, 3, 0, 0, 0, 1, 2, 3]), zlib.zstdCompressSync(hello)]));
const flushed = async (create, ...parts) => {
  const s = create();
  const chunks = [];
  s.on("data", (c) => chunks.push(c));
  for (const part of parts) await new Promise((r) => (s.write(part), s.flush(r)));
  await new Promise((r) => (s.on("end", r), s.end()));
  return Buffer.concat(chunks);
};
push("BROTLI", await flushed(() => zlib.createBrotliCompress(quality(5)), hello, noise, words, squares));
push("BROTLI", await flushed(() => zlib.createBrotliCompress(quality(11)), words, squares.subarray(0, 9000), noise));
push("GZIP", await flushed(() => zlib.createGzip(), hello, noise, words));
push("ZSTD", await flushed(() => zlib.createZstdCompress(), hello, noise, words, squares));
for (const codec of Object.keys(inputs)) for (const b of [[], [0], [0xff, 0xff, 0xff, 0xff], [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]]) push(codec, Buffer.from(b));

const declared = (b) => {
  let n = 0;
  for (let i = 0; i < 5; i++) {
    n += (b[i] & 127) * 2 ** (7 * i);
    if (b[i] < 128) break;
  }
  return n;
};
const out = [];
for (const [codec, list] of Object.entries(inputs)) {
  for (const input of list) {
    const bytes = Buffer.from(input, "base64");
    const one = (b, length) => {
      try {
        const page = compressors[codec](new Uint8Array(b), length);
        // Past what the stream declares the original shows whatever its wasm memory held.
        if (codec === "SNAPPY" && declared(b) < length) return `${page.length}=?`;
        return page === undefined ? "undefined" : `${page.length}=${hash(page)}`;
      } catch (e) {
        return failure(e);
      }
    };
    // The page's length as the header would give it: what the stream holds, when that is known.
    const known = [...payloads, english, Buffer.concat([hello, words]), Buffer.concat([hello, noise, words, squares]), Buffer.concat([words, squares.subarray(0, 9000), noise]), Buffer.concat([hello, noise, words])];
    const whole = known.map((b) => b.length).find((n) => { const r = one(bytes, n); return r === `${n}=${hash(known.find((b) => b.length === n))}`; }) ?? 100;
    const runs = [[whole, 0, 0, bytes.length]];
    for (const length of [0, 1, whole - 1, whole + 1, whole + 1000]) if (length >= 0) runs.push([length, 0, 0, bytes.length]);
    const stride = Math.max(1, Math.floor(bytes.length / 40));
    for (let i = 0, k = 0; i < bytes.length; i += stride, k++) {
      runs.push([whole, i, XORS[k % XORS.length], bytes.length]);
      if (k % 3 === 0) runs.push([whole, 0, 0, i]);
    }
    out.push({ codec, input, runs: runs.map(([length, at, xor, end]) => {
      const b = Uint8Array.from(bytes.subarray(0, end));
      if (xor) b[at] ^= xor;
      return [length, at, xor, end, one(b, length)];
    }) });
  }
}
fs.writeFileSync(path.join(golden, "streams.json"), `[\n${out.map((m) => JSON.stringify(m)).join(",\n")}\n]\n`);
process.exit(0);
