// TZ=America/New_York node tests/oracle/zip.mjs > tests/golden/zip.json   (Node 24; yauzl from apps/daemon)
import { createRequire } from "node:module";
import { createHash } from "node:crypto";
import { mkdtempSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { Readable } from "node:stream";
import zlib from "node:zlib";
const require = createRequire(new URL("../../../../../daemon/package.json", import.meta.url));
const yauzl = require("yauzl");
const dir = mkdtempSync(`${tmpdir()}/zipjs-`);

const u16 = (n) => { const b = Buffer.alloc(2); b.writeUInt16LE(n); return b; };
const u32 = (n) => { const b = Buffer.alloc(4); b.writeUInt32LE(n >>> 0); return b; };
const u64 = (n) => { const b = Buffer.alloc(8); b.writeBigUInt64LE(BigInt(n)); return b; };
const extra = (id, data) => Buffer.concat([u16(id), u16(data.length), data]);
const B = (x) => (Buffer.isBuffer(x) ? x : Buffer.from(x ?? ""));
function zip(entries, { comment = "", junk = "", tail = "", zip64 = false, disk = 0, count, prefix = "", locator = {}, forceDirectory } = {}) {
  const parts = [B(prefix)];
  const directory = [];
  let at = parts[0].length;
  const push = (b) => { parts.push(b); at += b.length; };
  for (const e of entries) {
    const data = B(e.data);
    const method = e.method ?? 0;
    const stored = e.stored ?? (method === 8 ? zlib.deflateRawSync(data) : e.flags & 1 ? Buffer.concat([Buffer.alloc(12, 7), data]) : data);
    const crc = zlib.crc32(data);
    const c = e.csize ?? stored.length, u = e.usize ?? data.length, name = B(e.name), raw = B(e.extra), localExtra = B(e.localExtra), offset = e.offset ?? at;
    const head = [u16(e.version ?? 20), u16(e.flags ?? 0), u16(method), u16(e.time ?? 0x6c32), u16(e.date ?? 0x5a21), u32(crc), u32(c), u32(u), u16(name.length)];
    push(Buffer.concat([u32(e.localSignature ?? 0x04034b50), ...head, u16(localExtra.length), name, localExtra, stored]));
    const note = B(e.comment);
    directory.push(Buffer.concat([u32(e.signature ?? 0x02014b50), u16(e.madeBy ?? 0x031e), ...head, u16(raw.length), u16(note.length), u16(0), u16(e.internal ?? 0), u32(e.mode ?? 0o100644 << 16), u32(offset), name, raw, note]));
  }
  push(B(junk));
  const start = forceDirectory ?? at;
  for (const d of directory) push(d);
  const n = count ?? entries.length;
  if (zip64) {
    const record = at;
    push(Buffer.concat([u32(locator.signature ?? 0x06064b50), u64(44), u16(45), u16(45), u32(locator.disk ?? 0), u32(0), u64(n), u64(locator.count ?? n), u64(at - start), u64(locator.start ?? start)]));
    push(Buffer.concat([u32(0x07064b50), u32(0), u64(locator.at ?? record), u32(1)]));
  }
  const note = B(comment);
  push(Buffer.concat([u32(0x06054b50), u16(disk), u16(0), u16(zip64 ? 0xffff : n), u16(zip64 ? 0xffff : n), u32(at - start), u32(zip64 ? 0xffffffff : start), u16(note.length), note, B(tail)]));
  return Buffer.concat(parts);
}

const text = "hello, zip: ".repeat(40);
const name = B("caf\x82.txt", "latin1");
const latin = Buffer.from([0x63, 0x61, 0x66, 0x82, 0x2e, 0x74, 0x78, 0x74]);
const infozip = (old, now, version = 1) => extra(0x7075, Buffer.concat([Buffer.from([version]), u32(zlib.crc32(old)), B(now)]));
const ut = (seconds, flags = 1) => { const b = Buffer.alloc(5); b[0] = flags; b.writeInt32LE(seconds, 1); return extra(0x5455, b); };
const ntfs = (ms) => { const t = BigInt(ms + 11644473600000) * 10000n + 1234n; return extra(0x000a, Buffer.concat([u32(0), u16(1), u16(24), u64(BigInt.asUintN(64, t)), u64(0), u64(0)])); };
const every = Buffer.from(Array.from({ length: 256 }, (_, i) => i).filter((c) => c !== 0x5c && c !== 0x2f));
const mixed = [{ name: "dir/", mode: (0o40755 << 16) >>> 0 }, { name: "dir/a.txt", data: text, method: 8, comment: "a note" }, { name: "b.bin", data: Buffer.from([1, 2, 3, 0]) }, { name: "empty", data: "" }, { name: "empty8", data: "", method: 8 }];
const zips = {
  empty: zip([]),
  mixed: zip(mixed, { comment: "the comment \x01" }),
  prefixed: zip(mixed, { prefix: "#!/bin/sh\nexit\n", junk: "between" }),
  unicode: zip([{ name: "añ☃😀/ß.txt", flags: 0x800, data: "x", comment: "☃" }, { name: Buffer.from([0x61, 0xff, 0xc3, 0x62]), flags: 0x800, data: "x" }, { name: latin, data: "y", comment: latin }, { name: every, data: "all" }]),
  infozip: zip([{ name: latin, extra: infozip(latin, "café.txt"), data: "1" }, { name: latin, extra: infozip(B("other"), "stale.txt"), data: "2" }, { name: latin, extra: infozip(latin, "v2.txt", 2), data: "3" }, { name: latin, extra: extra(0x7075, Buffer.from([1, 2, 3])), data: "4" }, { name: latin, extra: Buffer.concat([infozip(B("other"), "no"), infozip(latin, "back\\slash")]), data: "5" }]),
  dates: zip([{ name: "ut", extra: ut(1700000000) }, { name: "utneg", extra: ut(-5) }, { name: "utnoflag", extra: ut(5, 2) }, { name: "utshort", extra: extra(0x5455, Buffer.from([1, 2])) }, { name: "ntfs", extra: ntfs(1600000000123) }, { name: "ntfsold", extra: ntfs(-11644473600000 + 5) }, { name: "ntfslen", extra: extra(0x000a, Buffer.alloc(31)) }, { name: "ntfstag", extra: extra(0x000a, Buffer.alloc(32)) }, { name: "zero", date: 0, time: 0 }, { name: "max", date: 0xffff, time: 0xffff }, { name: "gap", date: (46 << 9) | (3 << 5) | 8, time: (2 << 11) | (30 << 5) }, { name: "overlap", date: (46 << 9) | (11 << 5) | 1, time: (1 << 11) | (30 << 5) }, { name: "summer", date: (45 << 9) | (7 << 5) | 31, time: (23 << 11) | (59 << 5) | 29 }]),
  backslash: zip([{ name: "a\\b.txt", data: "x" }]),
  absolute: zip([{ name: "ok", data: "x" }, { name: "/etc/passwd", data: "x" }]),
  drive: zip([{ name: "C:evil", data: "x" }]),
  dotdot: zip([{ name: "a/../../b", data: "x" }]),
  dotdotname: zip([{ name: "a..b/..c/...", data: "x" }]),
  windowsdotdot: zip([{ name: "a\\..\\b", data: "x" }]),
  noname: zip([{ name: "", data: "x" }]),
  encrypted: zip([{ name: "stored", flags: 1, data: "secret" }, { name: "deflated", flags: 1, data: text, method: 8 }, { name: "badsize", flags: 1, data: "secret", stored: B("secret") }]),
  strong: zip([{ name: "x", flags: 0x41, data: "secret" }]),
  method: zip([{ name: "lzma", method: 14, stored: B("zz"), data: "x" }, { name: "deflate64", method: 9, stored: B("zz"), data: "x" }]),
  mismatch: zip([{ name: "a", data: "abc", usize: 4 }]),
  toosmall: zip([{ name: "a", data: text, method: 8, usize: 10 }, { name: "b", data: text, method: 8, usize: 1000 }, { name: "z", data: text, method: 8, usize: 0 }]),
  badinflate: zip([{ name: "a", data: text, method: 8, stored: B("garbage garbage") }, { name: "cut", data: text, method: 8, stored: zlib.deflateRawSync(text).subarray(0, 12) }, { name: "junk", data: text, method: 8, stored: Buffer.concat([zlib.deflateRawSync(text), B("junk")]) }, { name: "none", data: text, method: 8, stored: B("") }]),
  overflow: zip([{ name: "a", data: "abc", csize: 100000, usize: 100000 }]),
  localsig: zip([{ name: "a", data: "abc", localSignature: 0xdeadbeef }]),
  localextra: zip([{ name: "a", data: "abc", localExtra: "0123456789", extra: extra(0x1234, B("abc")) }]),
  centralsig: zip([{ name: "a", data: "abc" }, { name: "b", data: "abc", signature: 0x0000abcd }]),
  badextra: zip([{ name: "a", data: "abc", extra: Buffer.from([1, 0, 9, 0, 1]) }]),
  shortextra: zip([{ name: "a", data: "abc", extra: Buffer.from([1, 0, 0]) }]),
  zip64: zip(mixed, { zip64: true, comment: "six four" }),
  zip64fields: zip([{ name: "a", data: "abc", csize: 0xffffffff, usize: 0xffffffff, offset: 0xffffffff, extra: extra(1, Buffer.concat([u64(3), u64(3), u64(0)])) }]),
  zip64partial: zip([{ name: "a", data: text, method: 8, usize: 0xffffffff, extra: Buffer.concat([extra(9, B("")), extra(1, u64(text.length))]) }]),
  zip64nousize: zip([{ name: "a", data: "abc", usize: 0xffffffff, csize: 0xffffffff, extra: extra(1, B("1234567")) }]),
  zip64nocsize: zip([{ name: "a", data: "abc", usize: 0xffffffff, csize: 0xffffffff, extra: extra(1, u64(3)) }]),
  zip64nooffset: zip([{ name: "a", data: "abc", offset: 0xffffffff, extra: extra(1, B("")) }]),
  zip64noextra: zip([{ name: "a", data: "abc", offset: 0xffffffff }]),
  zip64huge: zip([{ name: "a", data: "abc", csize: 0xffffffff, usize: 0xffffffff, extra: extra(1, Buffer.concat([u64((1n << 60n) + 1n), u64((1n << 60n) + 1n)])) }]),
  zip64huger: zip([{ name: "a", data: "abc", csize: 0xffffffff, usize: 0xffffffff, extra: extra(1, Buffer.concat([u64((1n << 64n) - 1n), u64((1n << 64n) - 1n)])) }]),
  zip64unequal: zip([{ name: "a", data: "abc", csize: 0xffffffff, usize: 0xffffffff, extra: extra(1, Buffer.concat([u64((1n << 63n) + 9n), u64(3)])) }]),
  zip64faroffset: zip([{ name: "a", data: "abc", offset: 0xffffffff, extra: extra(1, u64(1n << 40n)) }]),
  zip64faroffset53: zip([{ name: "a", data: "abc", offset: 0xffffffff, extra: extra(1, u64(1n << 60n)) }]),
  zip64sig: zip(mixed, { zip64: true, locator: { signature: 5 } }),
  zip64disk: zip(mixed, { zip64: true, locator: { disk: 3 } }),
  zip64past: zip(mixed, { zip64: true, locator: { at: 1e9 } }),
  zip64past53: zip(mixed, { zip64: true, locator: { at: 1n << 63n } }),
  zip64start: zip(mixed, { zip64: true, locator: { start: 1n << 50n } }),
  zip64count: zip(mixed, { zip64: true, locator: { count: 9 } }),
  zip64countzero: zip(mixed, { zip64: true, locator: { count: 0 } }),
  disk: zip(mixed, { disk: 1 }),
  tail: zip(mixed, { tail: "trailing" }),
  pkcomment: zip(mixed, { comment: B("xxPK\x05\x06" + "y".repeat(30)) }),
  countmore: zip(mixed, { count: 6 }),
  countless: zip(mixed, { count: 2 }),
  directorypast: zip([{ name: "a", data: "abc" }], { forceDirectory: 5000 }),
  zerobytes: Buffer.alloc(0),
  tiny: B("PK\x05\x06"),
  notzip: B("not a zip file, certainly not one".repeat(10)),
  longcomment: zip(mixed, { comment: Buffer.alloc(0xffff, 0x61) }),
};
for (let cut = 1; cut < zips.mixed.length; cut += 13) zips[`cut${cut}`] = zips.mixed.subarray(0, -cut);
const big = Buffer.alloc(300000); for (let i = 0, s = 7; i < big.length; i++) { s = (s * 1103515245 + 12345) & 0x7fffffff; big[i] = i % 3 ? s >> 16 : 65; }
zips.big = zip([{ name: "big8", data: big, method: 8 }, { name: "big0", data: big }]);

const fail = (e) => ({ name: e.name, message: e.message, code: e.code ?? null });
const digest = (b) => ({ length: b.length, sha256: createHash("sha256").update(b).digest("hex") });
let uncaught = null;
process.on("uncaughtException", (e) => uncaught?.(e));
// yauzl throws some errors inside its own callbacks: whoever waits then gets them from here.
// Some corruption makes it wait for ever: `HANG`, where the port has to answer something.
const guard = (promise) => { let timer; return new Promise((resolve, reject) => { uncaught = reject; timer = setTimeout(() => reject(new Error("HANG")), 400); promise.then(resolve, reject); }).finally(() => { uncaught = null; clearTimeout(timer); }); };
class Reader extends yauzl.RandomAccessReader {
  constructor(buffer) { super(); this.buffer = buffer; }
  _readStreamForRange(start, end) {
    const chunks = []; for (let at = start; at < Math.min(end, this.buffer.length); at += 1000) chunks.push(this.buffer.subarray(at, Math.min(at + 1000, end)));
    return Readable.from(chunks);
  }
}
async function read(stream) {
  return guard(new Promise((resolve, reject) => {
    const chunks = [];
    stream.on("data", (c) => chunks.push(c)); stream.on("error", reject); stream.on("end", () => resolve(Buffer.concat(chunks)));
  }));
}
let file = 0;
async function run(buffer, mode, options = {}, streams = [{}]) {
  const out = { entries: [] };
  let zip;
  const o = { ...options, lazyEntries: true };
  try {
    if (mode === "buffer") zip = await guard(yauzl.fromBufferPromise(buffer, o));
    else if (mode === "file") { const path = `${dir}/${file++}`; writeFileSync(path, buffer); zip = await guard(yauzl.openPromise(path, { ...o, autoClose: false })); rmSync(path); }
    else zip = await guard(yauzl.fromRandomAccessReaderPromise(new Reader(buffer), buffer.length, { ...o, autoClose: false }));
  } catch (e) { return { openError: fail(e) }; }
  const str = (x) => (Buffer.isBuffer(x) ? null : x);
  Object.assign(out, { entryCount: zip.entryCount, comment: str(zip.comment), fileSize: zip.fileSize });
  try {
    const it = zip.eachEntry();
    for (;;) {
      const { value: e, done } = await guard(it.next());
      if (done) break;
      const r = { fields: [e.versionMadeBy, e.versionNeededToExtract, e.generalPurposeBitFlag, e.compressionMethod, e.lastModFileTime, e.lastModFileDate, e.crc32, e.fileNameLength, e.extraFieldLength, e.fileCommentLength, e.internalFileAttributes, e.externalFileAttributes], sizes: [e.compressedSize, e.uncompressedSize, e.relativeOffsetOfLocalHeader], name: str(e.fileName), comment: str(e.comment), raw: [e.fileNameRaw, e.extraFieldRaw, e.fileCommentRaw].map((b) => b.toString("hex")), extra: e.extraFields.map((f) => [f.id, f.data.toString("hex")]), flags: [e.isEncrypted(), e.isCompressed(), e.canDecodeFileData()], date: e.getLastModDate().getTime(), dos: e.getLastModDate({ forceDosFormat: true }).getTime(), utc: e.getLastModDate({ forceDosFormat: true, timezone: "UTC" }).getTime(), streams: [] };
      for (const s of streams) {
        try { r.streams.push(digest(await read(await guard(zip.openReadStreamPromise(e, { ...s }))))); } catch (x) { r.streams.push({ error: fail(x) }); }
      }
      try { const h = await guard(zip.readLocalFileHeaderPromise(e)); r.local = [h.fileDataStart, h.versionNeededToExtract, h.generalPurposeBitFlag, h.compressionMethod, h.lastModFileTime, h.lastModFileDate, h.crc32, h.compressedSize, h.uncompressedSize, h.fileNameLength, h.extraFieldLength, h.fileName.toString("hex"), h.extraField.toString("hex")]; } catch (x) { r.local = { error: fail(x) }; }
      out.entries.push(r);
    }
  } catch (e) { out.error = fail(e); }
  out.entriesRead = zip.entriesRead;
  if (options.closeCheck !== false) {
    zip.close(); zip.close();
    out.isOpen = zip.isOpen;
  }
  return out;
}

const every_stream = [];
for (const decodeFileData of [undefined, false, true]) for (const decrypt of [undefined, false, true]) for (const decompress of [undefined, false, true]) for (const range of [{}, { start: 1 }, { end: 2 }, { start: 1, end: 2 }, { start: 2, end: 1 }, { start: 9999 }, { end: 9999 }, { start: 0, end: 0 }]) every_stream.push({ decodeFileData, decrypt, decompress, ...range });
const results = [], index = new Map(), cases = [];
const add = (c, r) => { const k = JSON.stringify(r); if (!index.has(k)) { index.set(k, results.length); results.push(r); } cases.push({ ...c, result: index.get(k) }); };
for (const [zipName, buffer] of Object.entries(zips))
  for (const mode of ["buffer", "file", "reader"]) {
    // Past 2^53 `position + length === position`: yauzl parses uninitialised memory there.
    if (mode === "reader" && (zipName.startsWith("cut") || zipName.endsWith("53"))) continue;
    for (const options of zipName === "big" || zipName.startsWith("cut") || zipName === "longcomment" ? [{}] : [{}, { decodeStrings: false }, { validateEntrySizes: false }, { strictFileNames: true }]) add({ zip: zipName, mode, options }, await run(buffer, mode, options));
  }
for (const zipName of ["mixed", "encrypted", "method"]) for (const [i, s] of every_stream.entries()) add({ zip: zipName, mode: "buffer", options: {}, stream: i }, await run(zips[zipName], "buffer", {}, [s]));
// One byte wrong, everywhere.
const small = { flip0: zip([{ name: "d/ñ", flags: 0x800, data: "hello hello hello hello", method: 8, extra: ut(1700000000), comment: "c" }, { name: "s", data: "abc" }], { comment: "z" }), flip64: zip([{ name: "a", data: "abc", csize: 0xffffffff, usize: 0xffffffff, offset: 0xffffffff, extra: extra(1, Buffer.concat([u64(3), u64(3), u64(0)])) }], { zip64: true }) };
Object.assign(zips, small);
for (const [zipName, buffer] of Object.entries(small)) for (let at = 0; at < buffer.length; at++) for (const xor of [1, 0x40, 0x80, 0xff]) {
  const b = Buffer.from(buffer); b[at] ^= xor;
  const r = await run(b, "buffer"); add({ zip: zipName, mode: "buffer", options: {}, flip: [at, xor] }, r);
  if (at % 3 === 0) add({ zip: zipName, mode: "file", options: {}, flip: [at, xor] }, await run(b, "file"));
}
const failures = {};
for (const path of ["/nonexistent/x.zip", dir, `${dir}/a\0b`, ""]) try { await guard(yauzl.openPromise(path)); } catch (e) { failures[path.replace(dir, "$DIR")] = fail(e); }
rmSync(dir, { recursive: true });
const line = (a) => `[\n${a.map((x) => JSON.stringify(x)).join(",\n")}\n]`;
process.stdout.write(`{"zips":${JSON.stringify(Object.fromEntries(Object.entries(zips).map(([k, v]) => [k, zlib.deflateSync(v).toString("base64")])))},\n"streams":${JSON.stringify(every_stream)},\n"failures":${JSON.stringify(failures)},\n"results":${line(results)},\n"cases":${line(cases)}}\n`);
