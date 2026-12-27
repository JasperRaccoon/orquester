// Runs Node's own HTTP parser over handwritten and mutated messages, split at random places.
// node --expose-internals tests/oracle/parser.mjs [count] [seed] > tests/golden/parser.json
import { createRequire } from "node:module";
const { internalBinding } = createRequire(import.meta.url)("internal/test/binding");
const { HTTPParser, allMethods } = internalBinding("http_parser");
const COUNT = Number(process.argv[2] ?? 1200);
let seed = Number(process.argv[3] ?? 7);
const rnd = (n) => ((seed = (Math.imul(seed, 1103515245) + 12345) >>> 0) >>> 8) % n;
const pick = (a) => a[rnd(a.length)];

function run(type, chunks, skip) {
  const p = new HTTPParser();
  p.initialize(type, {}, 0, 0);
  const log = [];
  let headers = [], url = "";
  p[HTTPParser.kOnMessageBegin | 0] = () => { log.push("begin"); };
  p[HTTPParser.kOnHeaders | 0] = (h, u) => { headers.push(...h); url += u; };
  p[HTTPParser.kOnHeadersComplete | 0] = (major, minor, h, method, u, status, message, upgrade, keep) => {
    if (h === undefined) { h = headers; headers = []; }
    if (u === undefined) { u = url; url = ""; }
    log.push([`${major}.${minor}`, h, type === 1 ? allMethods[method] : null, type === 1 ? u : null, status ?? null, message ?? null, upgrade, keep]);
    return skip;
  };
  let body = "";
  const flush = () => { if (body) log.push(`body ${body}`); body = ""; };
  p[HTTPParser.kOnBody | 0] = (b) => { body += b.toString("latin1"); };
  p[HTTPParser.kOnMessageComplete | 0] = () => { flush(); log.push(headers.length ? ["trailers", headers] : "complete"); headers = []; url = ""; };
  for (const c of chunks) {
    const r = p.execute(Buffer.from(c, "latin1"));
    if (r instanceof Error) { flush(); log.push(`${r.code} ${r.reason} ${r.bytesParsed}`); return log; }
    if (r !== c.length) { flush(); log.push(`upgraded ${r}`); return log; }
  }
  const f = p.finish();
  flush();
  log.push(f instanceof Error ? `finish ${f.code} ${f.reason}` : "finish");
  return log;
}

const names = ["Host", "Connection", "connection", "Proxy-Connection", "Content-Length", "content-length", "Transfer-Encoding", "Upgrade", "X-Y", "Accept", "Cookie", "contentx", "conn", "Te", "Trailer", "Expect"];
const values = ["a", "", " ", "close", "keep-alive", "Keep-Alive, Upgrade", "upgrade", "close, x", "x,close", "closed", "keep-alive ", "0", "3", "5 ", " 5", "5,5", "5 5", "0x5", "-1", "18446744073709551615", "18446744073709551616", "99999999999999999999999", "chunked", "Chunked", "gzip, chunked", "chunked, gzip", "chunked,chunked", "xchunked", "chunkedx", "identity", "websocket", "h2c", "\xe9t\xe9", "a\tb", "a b  ", "\x01", "\x7f", "\x00", "a\r\n b", "a\r\n\tb", "deflate , chunked ", "keep-alive,close", "upgrade,close", "upgrade , keep-alive"];
const urls = ["/", "/a?b=c#d", "*", "http://h/x", "http://u:p@h:80/", "h:443", "//x", "/\xe9", "/a b", "/a\tb", "x", "?a", "/a?b?c#d#e", "http:/x", "http//x", "HTTP://H", "http://", "http://h?x", "http://a@b@c/", "http://[::1]:3/x", "", "/%zz", "/#", "/?#", "ftp+x://a", "/\x7f", "/\x01", "/a\"<>`{}|\\^"];
const versions = ["HTTP/1.1", "HTTP/1.0", "HTTP/0.9", "HTTP/2.0", "HTTP/1.2", "HTTP/3.0", "HTTP/11", "HTTP/1.", "HTTP/x.1", "http/1.1", "HTTP", "RTSP/1.0", "ICE/1.0", "HTTP/1.1 ", " HTTP/1.1", "", "HTTP/1.10", "HTTP/1-1"];
const eols = ["\r\n", "\r\n", "\r\n", "\r\n", "\r\n", "\r\n", "\r\n", "\r\n", "\r\n", "\r\n", "\n", "\r", "\r\r\n", "\n\r"];
const chunkSizes = ["3\r\nabc\r\n", "3;a=b\r\nabc\r\n", "3;a=\"b c\\\"\"\r\nabc\r\n", "3;a\r\nabc\r\n", "3 \r\nabc\r\n", "3\nabc\n", "3\r\nabcd\r\n", "3\r\nabc\n", "g\r\n", "3;\r\nabc\r\n", "3;a=\r\nabc\r\n", "3;a;b=c;d=\"\"\r\nabc\r\n", "03\r\nabc\r\n", "A\r\n0123456789\r\n", "ffffffffffffffffff\r\n", ";\r\n", "\r\n", "3;a =b\r\nabc\r\n", "3;a=b c\r\nabc\r\n", "3;\"a\"\r\nabc\r\n", "3;a=\"b\"x\r\nabc\r\n", "3\r\nabc\r\r\n", "3\rxabc\r\n", "3;a\n", "3;a=b\n", "3;a=\"b\"\n", "3;a=\"\x01\"\r\nabc\r\n", "3;a=\"\\\x01\"\r\nabc\r\n"];
const eol = () => pick(eols);
const good = () => rnd(3) > 0;
const small = ["GET", "POST", "PUT", "HEAD", "CONNECT", "OPTIONS", "SOURCE", "M-SEARCH", "PATCH", "DELETE", "QUERY", "ANNOUNCE", "PLAY", "PRI"];

function headerBlock() {
  let s = "";
  for (let n = rnd(5); n > 0; n--) s += pick(names) + (good() || good() ? ": " : pick([":", " :", ":  ", "", "\t:", ":\t"])) + pick(values) + (good() ? "\r\n" : eol());
  return s;
}
function body() {
  let s = "";
  for (let n = rnd(4); n > 0; n--) s += good() ? "3\r\nabc\r\n" : pick(chunkSizes);
  return s + pick(["0\r\n\r\n", "0\r\n\r\n", "0\r\n\r\n", "0\r\nX: y\r\n\r\n", "0;a=b\r\nX: y\r\nZ: \r\n\r\n", "0\n\n", "", "0\r\nContent-Length: 3\r\n\r\n", "0\r\nTransfer-Encoding: chunked\r\n\r\n"]);
}
function message(type) {
  let s = pick(["", "", "", "", "\r\n", "\n", "\r", " "]);
  if (type === 1) {
    const m = good() ? pick(small) : pick([...allMethods, "GEX", "get", "", "G", "PUTX", "HTTP"]);
    s += m + (good() || good() ? " " : pick(["  ", "\t", "", "\r\n"])) + (good() ? "/" : pick(urls)) + (good() || good() ? " " : pick(["  ", "", "\t", "\r\n", "\n"])) + (good() ? "HTTP/1.1" : pick(versions));
  } else {
    s += (good() ? "HTTP/1.1" : pick(versions)) + (good() || good() ? " " : pick(["  ", "", "\t"])) + pick(["200", "200", "200", "404", "101", "100", "204", "304", "103", "99", "20", "2000", "2x0", "", "000", "1000"]) + pick([" OK", " OK", " ", "", " A b", " \xe9", "\tx", " a\x01", "x"]);
  }
  s += good() || good() ? "\r\n" : eol();
  if (!rnd(12)) s += " ";
  const kind = rnd(5);
  if (kind === 0) return s + headerBlock() + "Transfer-Encoding: chunked\r\n\r\n" + body();
  if (kind === 1) return s + "Content-Length: 3\r\n" + headerBlock() + "\r\nabc";
  if (kind === 2) return s + "Connection: Upgrade\r\nUpgrade: x\r\n" + headerBlock() + "\r\nrest";
  return s + headerBlock() + (good() ? "\r\n" : eol()) + pick(["", "", "abc", body()]);
}
function mutate(s) {
  if (rnd(3)) return s;
  const i = rnd(s.length + 1);
  switch (rnd(4)) {
    case 0: return s.slice(0, i) + s.slice(i + 1);
    case 1: return s.slice(0, i) + pick(["\r", "\n", " ", "\t", "\x00", ":", "x", "\xff", ",", ";"]) + s.slice(i);
    case 2: return s.slice(0, i);
    default: return s.slice(0, i) + pick(["\r", "\n", " ", ":", "1", "\x7f"]) + s.slice(i + 1);
  }
}
const cases = [];
const add = (type, chunks, skip = 0) => cases.push([type, chunks, skip, run(type, chunks, skip)]);
for (const m of allMethods) for (const v of ["HTTP/1.1", "RTSP/1.0", "ICE/1.0"]) add(1, [`${m} * ${v}\r\n\r\n`]);
for (const m of allMethods) add(1, [`${m.slice(0, -1)} / HTTP/1.1\r\n\r\n`]);
for (const u of urls) for (const m of ["GET", "CONNECT"]) for (const e of [" HTTP/1.1\r\n\r\n", "\r\n\r\n", "\n\n", "\r\r\n"]) add(1, [`${m} ${u}${e}`]);
// Every byte below 128, a few above.
for (let c = 0; c < 256; c += c < 128 ? 1 : 41) {
  const ch = String.fromCharCode(c);
  for (const s of [`/a${ch}b`, `/a?${ch}b`, `/a#${ch}b`, `ht${ch}p://a`, `http://a${ch}b/`, `${ch}`]) add(1, [`GET ${s} HTTP/1.1\r\n\r\n`]);
  add(1, [`GET / HTTP/1.1\r\nA${ch}b: c\r\n\r\n`]);
  add(1, [`GET / HTTP/1.1\r\n${ch}: c\r\n\r\n`]);
  for (const v of [`${ch}c`, `c${ch}d`, `c${ch}`]) add(1, [`GET / HTTP/1.1\r\nA: ${v}\r\n\r\n`]);
  add(2, [`HTTP/1.1 200 a${ch}b\r\nContent-Length: 0\r\n\r\n`]);
  for (const x of [`3${ch}`, `3;a${ch}b`, `3;a=b${ch}c`, `3;a="b${ch}c"`, `3;a="b\\${ch}c"`, `3;a="b"${ch}`]) add(2, [`HTTP/1.1 200 a\r\nTransfer-Encoding: chunked\r\n\r\n${x}\r\nabc\r\n0\r\n\r\n`]);
}
for (const name of ["Connection", "Transfer-Encoding", "Content-Length", "Upgrade", "Proxy-Connection"]) for (const v of values) for (const w of [null, ...pick([["close"], ["3"], ["chunked"], values])]) for (const type of [1, 2]) {
  const line = type === 1 ? "POST / HTTP/1.1" : "HTTP/1.1 200 OK";
  add(type, [`${line}\r\n${name}: ${v}\r\n${w === null ? "" : `${name}: ${w}\r\n`}\r\nabc`]);
}
for (const n of [16370, 16380, 16381, 16382, 16383, 16384]) {
  add(1, [`GET / HTTP/1.1\r\nA: ${"b".repeat(n)}\r\n\r\n`]);
  add(1, [`GET /${"b".repeat(n)} HTTP/1.1\r\n\r\n`]);
  if (n > 16382) add(1, [`GET / HTTP/1.1\r\n${"A: b\r\n".repeat(n >> 1)}\r\n`]);
  add(2, [`HTTP/1.1 200 ${"b".repeat(n)}\r\n\r\n`]);
  add(2, ["HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", `1;a=${"b".repeat(n)}\r\nx\r\n0\r\n\r\n`]);
  add(2, ["HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", `0\r\nA: ${"b".repeat(n)}\r\n\r\n`]);
}
for (const type of [1, 2]) for (const skip of [0, 1, 2]) for (const h of ["", "Content-Length: 3\r\n", "Transfer-Encoding: chunked\r\n", "Connection: close\r\n", "Connection: upgrade\r\nUpgrade: x\r\n", "Connection: upgrade\r\nUpgrade: x\r\nContent-Length: 3\r\n"]) for (const line of type === 1 ? ["GET / HTTP/1.1", "CONNECT a:1 HTTP/1.1", "GET / HTTP/1.0"] : ["HTTP/1.1 200 OK", "HTTP/1.1 101 S", "HTTP/1.1 204 N", "HTTP/1.1 100 C", "HTTP/1.0 200 OK"]) {
  add(type, [`${line}\r\n${h}\r\nabc${line}\r\n\r\n`], skip);
}
for (let i = 0; i < COUNT; i++) {
  const type = 1 + rnd(2);
  let s = "";
  for (let n = 1 + rnd(3); n > 0; n--) s += mutate(message(type));
  const chunks = [];
  while (s) {
    const n = rnd(3) ? s.length : 1 + rnd(Math.min(s.length, 20));
    chunks.push(s.slice(0, n));
    s = s.slice(n);
  }
  add(type, chunks, rnd(8) ? 0 : 1);
}
// A run of one text is written `\x01#<times>\x02<text>\x03`.
const squeeze = (v) => typeof v === "string" ? v.replace(/(A: b\r\n|b)\1{99,}/g, (m, t) => `\x01#${m.length / t.length}\x02${t}\x03`)
  : Array.isArray(v) ? (v.length > 5000 ? v : v.map(squeeze)) : v;
process.stdout.write(`[\n${cases.map((c) => JSON.stringify(squeeze(c))).join(",\n")}\n]\n`);
