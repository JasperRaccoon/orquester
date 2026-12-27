// Random programs run against real node:http over in-memory duplexes. Each golden entry is [program, log]; http_test.rs
// runs the same program on the port and compares the log: every event, return value and byte, in order.
// Arguments, all optional: how many, where to (RT_HTTP_PROGRAMS makes the test read it), seed.
import http from "node:http";
import { duplexPair } from "node:stream";
import { writeFileSync } from "node:fs";

let seed = Number(process.argv[4] ?? 0x2545f491);
const rnd = (n) => {
  seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5; seed >>>= 0;
  return seed % n;
};
const pick = (a) => a[rnd(a.length)];
const err = (e) => (e ? `${e.name}/${e.code ?? "-"}/${e.message}` : "ok");
const undate = (s) => s.replace(/Date: [^\r]* GMT/g, "Date: D");
const show = (c) => JSON.stringify(undate(Buffer.from(c).toString("latin1")));
const tick = () => new Promise((r) => setImmediate(r));

function watch(log, name, s, events, data) {
  for (const ev of events) s.on(ev, (x) => log.push(`${name}:${ev}${ev === "error" ? ` ${err(x)}` : ""}`));
  if (data) s.on("data", (c) => log.push(`${name}:data ${show(c)}`));
}
const attempt = (log, what, f) => {
  try { const r = f(); if (r !== undefined) log.push(`${what}=${r}`); } catch (e) { log.push(`${what} threw ${err(e)}`); }
};
const props = (m) => JSON.stringify([m.headersSent, m.finished, m.writableEnded, m.writableFinished, m.writableLength, m.writableNeedDrain, m.destroyed, m.closed, m.socket != null, m.shouldKeepAlive]);
const list = (h) => JSON.stringify(h);

/** One operation on a response or request being sent. */
function send(log, name, m, op) {
  const [what, a, b] = op;
  const cb = (e) => log.push(`${name}:cb ${err(e)}`);
  attempt(log, `${name}.${what}`, () => {
    switch (what) {
      case "status": m.statusCode = a; return;
      case "message": m.statusMessage = a; return;
      case "set": m.setHeader(a, b); return;
      case "append": m.appendHeader(a, b); return;
      case "remove": m.removeHeader(a); return;
      case "get": return list(m.getHeader(a)) ?? null;
      case "names": return list([m.getHeaderNames(), m.getRawHeaderNames(), m.getHeaders()]);
      case "head": Array.isArray(b) ? m.writeHead(a, b) : b === undefined ? m.writeHead(a) : m.writeHead(a, b); return;
      case "headWith": m.writeHead(a, b, {}); return;
      case "trailers": m.addTrailers(a); return;
      case "flush": m.flushHeaders(); return;
      case "write": return b ? m.write(a, cb) : m.write(a);
      case "bytes": return b ? m.write(Buffer.from(a), cb) : m.write(Buffer.from(a));
      case "big": return m.write("x".repeat(a));
      case "end": a === null ? (b ? m.end(cb) : m.end()) : b ? m.end(a, cb) : m.end(a); return;
      case "endBytes": m.end(Buffer.from(a)); return;
      case "destroy": m.destroy(a ? new Error(a) : undefined); return;
      case "abort": m.abort(); return;
      case "cork": m.cork(); return;
      case "uncork": m.uncork(); return;
      case "continue": m.writeContinue(); return;
      case "processing": m.writeProcessing(); return;
      case "info": m.writeInformation(a, b); return;
      case "props": return props(m);
    }
  });
}
function readReq(log, name, req, op) {
  const [what, a] = op;
  attempt(log, `${name}.${what}`, () => {
    switch (what) {
      case "data": watch(log, name, req, ["end"], true); return;
      case "resume": req.resume(); return;
      case "pause": req.pause(); return;
      case "rdestroy": req.destroy(a ? new Error(a) : undefined); return;
      case "trailersIn": return list([req.trailers, req.rawTrailers]);
      case "state": return JSON.stringify([req.complete, req.aborted, req.destroyed, req.readableEnded, req.upgrade]);
      case "distinct": return list(req.headersDistinct);
      case "forAwait": (async () => {
        try { for await (const c of req) { log.push(`${name}:chunk ${show(c)}`); if (a) break; } log.push(`${name}:over`); } catch (e) { log.push(`${name}:failed ${err(e)}`); }
      })(); return;
    }
  });
}
const READS = new Set(["data", "resume", "pause", "rdestroy", "trailersIn", "state", "distinct", "forAwait"]);

async function runServer(p, log) {
  const server = http.createServer(p.options ?? {});
  if (p.maxRequests) server.maxRequestsPerSocket = p.maxRequests;
  if (p.listened) server.emit("listening");
  if (p.halfOpen) server.httpAllowHalfOpen = true;
  const all = [];
  const serve = (kind) => (req, res) => {
    const i = all.length, name = `r${i}`;
    all.push({ req, res });
    log.push(`${kind} ${name} ${req.method} ${JSON.stringify(req.url)} ${req.httpVersion} ${list(req.headers)} ${list(req.rawHeaders)}`);
    watch(log, name, req, ["close", "aborted", "error"]);
    watch(log, `s${i}`, res, ["finish", "close", "drain", "error"]);
    for (const op of p.handlers[i] ?? [["end", "default", false]]) READS.has(op[0]) ? readReq(log, name, req, op) : send(log, `s${i}`, res, op);
  };
  server.on("request", serve("request"));
  if (p.checkContinue) server.on("checkContinue", serve("checkContinue"));
  if (p.checkExpectation) server.on("checkExpectation", serve("checkExpectation"));
  if (p.clientError) server.on("clientError", (e, s) => { log.push(`clientError ${err(e)}`); s.end("HTTP/1.1 400 Mine\r\n\r\n"); });
  if (p.dropRequest) server.on("dropRequest", (req) => log.push(`dropRequest ${req.url}`));
  const taken = (kind) => (req, s, head) => {
    log.push(`${kind} ${req.method} ${JSON.stringify(req.url)} ${list(req.headers)} head=${show(head)}`);
    watch(log, "up", s, ["end", "close", "error"], true);
    s.write("raw:");
  };
  if (p.upgrade) server.on("upgrade", taken("upgrade"));
  if (p.connect) server.on("connect", taken("connect"));
  const [far, near] = duplexPair(p.hwm ? { highWaterMark: p.hwm } : undefined);
  watch(log, "c", far, ["end", "close", "error"], true);
  server.emit("connection", near);
  for (const op of p.ops) {
    switch (op[0]) {
      case "send": attempt(log, "c.write", () => far.write(Buffer.from(op[1], "latin1"))); break;
      case "fin": far.end(); break;
      case "gone": far.destroy(op[1] ? new Error(op[1]) : undefined); break;
      case "tick": await tick(); break;
      case "res": if (all[op[1]]) send(log, `s${op[1]}`, all[op[1]].res, op[2]); break;
      case "req": if (all[op[1]]) readReq(log, `r${op[1]}`, all[op[1]].req, op[2]); break;
      case "idle": server.closeIdleConnections(); break;
      case "all": server.closeAllConnections(); break;
    }
  }
  for (let i = 0; i < 6; i++) await tick();
  if (p.listened) server.close(() => {});
}

async function runClient(p, log) {
  const [far, near] = duplexPair(p.hwm ? { highWaterMark: p.hwm } : undefined);
  watch(log, "s", far, ["end", "close", "error"], true);
  let req, res;
  try {
    req = http.request({ ...p.options, createConnection: () => near });
  } catch (e) { log.push(`threw ${err(e)}`); return; }
  watch(log, "q", req, ["finish", "close", "drain", "error", "abort", "socket", "continue"]);
  if (p.information) req.on("information", (i) => log.push(`information ${i.statusCode} ${i.statusMessage} ${list(i.headers)}`));
  if (p.response !== null) req.on("response", (r) => {
    res = r;
    log.push(`response ${r.statusCode} ${JSON.stringify(r.statusMessage)} ${r.httpVersion} ${list(r.headers)} ${list(r.rawHeaders)}`);
    watch(log, "a", r, ["close", "aborted", "error"]);
    for (const op of p.response) readReq(log, "a", r, op);
  });
  const taken = (kind) => (r, s, head) => {
    log.push(`${kind} ${r.statusCode} ${list(r.headers)} head=${show(head)}`);
    watch(log, "up", s, ["end", "close", "error"], true);
    s.write("raw:");
  };
  if (p.upgrade) req.on("upgrade", taken("upgrade"));
  if (p.connect) req.on("connect", taken("connect"));
  for (const op of p.ops) {
    switch (op[0]) {
      case "tick": await tick(); break;
      case "answer": far.write(Buffer.from(op[1], "latin1")); break;
      case "fin": far.end(); break;
      case "gone": far.destroy(op[1] ? new Error(op[1]) : undefined); break;
      case "a": if (res) readReq(log, "a", res, op[1]); break;
      default: send(log, "q", req, op);
    }
  }
  for (let i = 0; i < 6; i++) await tick();
  log.push(`last ${props(req)} ${req.destroyed} ${req.aborted} ${req.reusedSocket}`);
}

// --- programs --------------------------------------------------------------------------------------
const NAMES = ["X-A", "x-b", "Content-Type", "Set-Cookie", "Cookie", "Connection", "Content-Length", "Transfer-Encoding", "Date", "Keep-Alive", "Trailer", "Host", "bad name", "Expect"];
const VALUES = ["1", "text/plain", "a, b", "", "close", "keep-alive", "chunked", "5", "caf\u00e9", ["a", "b"], ["one"], "bad\nvalue", "timeout=9"];
const TEXT = ["", "a", "hello", "héllo ✓", "0123456789"];
function header() {
  const n = pick(NAMES);
  if (n === "Content-Length") return [n, pick(["5", "0", "3"])];
  if (n === "Transfer-Encoding") return [n, pick(["chunked", "chunked", "identity"])];
  if (n === "Connection") return [n, pick(["close", "keep-alive", "upgrade"])];
  if (n === "bad name") return rnd(4) ? ["X-C", "c"] : [n, "1"];
  if (n === "Trailer") return rnd(3) ? ["X-T", "t"] : ["Trailer", "X-End"];
  if (n === "Expect") return ["X-E", "e"];
  return [n, pick(VALUES)];
}
const headers = (n) => Object.fromEntries(Array.from({ length: rnd(n) }, header));
const flat = (n) => Array.from({ length: rnd(n) }, header).map(([k, v]) => [k, Array.isArray(v) ? v[0] : v]).flat();
const hasTrailer = (h) => (Array.isArray(h) ? h.some((x, i) => i % 2 === 0 && /trailer/i.test(x)) : Object.keys(h).some((k) => /trailer/i.test(k)));
const TRAILERS = [{ "X-End": "1" }, { "X-End": "1", "X-More": ["a", "b"] }, { "bad name": "1" }, { "X-End": "a\nb" }];
/** A write or an end that throws destroys the message here: no program makes one throw. */
function bodyOp(server, state) {
  const at = rnd(100);
  if (at < 9) { const h = header(); if (h[0] === "Trailer") return ["set", "X-T", "t"]; return [pick(["set", "set", "append"]), ...h]; }
  if (at < 12) return ["remove", pick(NAMES)];
  if (at < 14) return ["get", pick(NAMES)];
  if (at < 16) return ["names"];
  if (at < 18) return ["trailers", pick(TRAILERS)];
  if (at < 21) return ["flush"];
  if (at < 43) return [pick(["write", "write", "bytes"]), pick(TEXT), !!rnd(2)];
  if (at < 47) return ["big", pick([100, 5000, 20000, 70000])];
  if (at < 65) return rnd(4) ? ["end", pick([null, ...TEXT]), !!rnd(2)] : ["endBytes", pick(TEXT)];
  if (at < 69) return ["destroy", pick([null, "boom"])];
  if (at < 72) return ["cork"];
  if (at < 75) return ["uncork"];
  if (at < 80) return ["props"];
  if (!server) return at < 84 ? ["abort"] : ["write", pick(TEXT), false];
  if (at < 84) return ["status", pick([200, 201, 204, 304, 404, 500, 299])];
  if (at < 86) return ["message", pick(["Fine", "Nö", ""])];
  if (at < 95) {
    const h = pick([undefined, headers(4), flat(4)]);
    if (h && hasTrailer(h)) return ["head", 200];
    return rnd(8) ? ["head", pick([200, 200, 204, 304, 404, 700, 99, 1000]), ...(h === undefined ? [] : [h])] : ["headWith", 200, pick(["Good", ""])];
  }
  if (at < 97) return ["continue"];
  return rnd(2) ? ["processing"] : ["info", pick([103, 100, 101, 200]), pick([{}, { Link: "</a>" }])];
}
const readOp = () => pick([["data"], ["data"], ["resume"], ["pause"], ["state"], ["state"], ["trailersIn"], ["rdestroy", pick([null, "rboom"])], ["distinct"], ["forAwait", rnd(3) === 0]]);

const BODIES = ["", "a", "hello world", "x".repeat(40)];
const chunk = (b) => (b ? `${b.length.toString(16)}\r\n${b}\r\n` : "");
function requestText(i) {
  const method = pick(["GET", "GET", "POST", "POST", "PUT", "HEAD", "DELETE", "OPTIONS"]);
  const lines = [`${method} /${i}?q=${rnd(9)} HTTP/${rnd(8) ? "1.1" : "1.0"}`];
  if (rnd(14)) lines.push("Host: h.test");
  if (rnd(3) === 0) lines.push(`X-Multi: a`, `x-multi: b`);
  if (rnd(6) === 0) lines.push(`Cookie: a=1`, `Cookie: b=2`, "Accept: x");
  if (rnd(5) === 0) lines.push(`Connection: ${pick(["close", "keep-alive"])}`);
  if (rnd(9) === 0) lines.push(`Expect: ${pick(["100-continue", "100-continue", "magic"])}`);
  if (rnd(9) === 0) lines.push(`TE: chunked`);
  let body = "";
  const b = pick(BODIES);
  if (["POST", "PUT"].includes(method) || rnd(7) === 0) {
    if (rnd(2)) { lines.push("Transfer-Encoding: chunked"); body = chunk(b) + chunk(pick(BODIES)) + "0\r\n" + (rnd(4) ? "" : "X-Tr: 1\r\nx-tr: 2\r\n") + "\r\n"; }
    else { lines.push(`Content-Length: ${b.length}`); body = b; }
  }
  return lines.join("\r\n") + "\r\n\r\n" + body;
}
/** The text cut into pieces, now and then broken or cut short. */
function pieces(text, op) {
  if (rnd(9) === 0) text = text.slice(0, rnd(text.length));
  if (rnd(12) === 0) text = pick(["garbage\r\n\r\n", "GET / HTTP/9.9\r\n\r\n", text + "zz\r\n", "\r\n\r\n" + text]);
  const out = [];
  let n = pick([1, 1, 2, 3]);
  while (text && n-- > 0) { const at = n ? rnd(text.length + 1) : text.length; if (at) out.push([op, text.slice(0, at)]); text = text.slice(at); if (rnd(3) === 0) out.push(["tick"]); }
  return out;
}
function serverProgram() {
  const p = { kind: "server", handlers: [], ops: [] };
  if (rnd(5) === 0) p.options = pick([{ requireHostHeader: false }, { maxHeaderSize: 90 }, { joinDuplicateHeaders: true }, { keepAliveTimeout: 0 }, { keepAliveTimeout: 7000 }]);
  if (rnd(4) === 0) p.hwm = pick([1, 16, 200]);
  if (rnd(8) === 0) p.maxRequests = 1 + rnd(2);
  if (rnd(3)) p.listened = true;
  if (rnd(8) === 0) p.halfOpen = true;
  for (const k of ["checkContinue", "checkExpectation", "clientError", "dropRequest", "upgrade", "connect"]) if (rnd(3) === 0) p[k] = true;
  const n = 1 + rnd(3);
  for (let i = 0; i < n; i++) {
    const ops = [];
    for (let k = rnd(6); k > 0; k--) ops.push(rnd(4) ? bodyOp(true) : readOp());
    if (rnd(3)) ops.push(["end", pick([null, ...TEXT]), !!rnd(2)]);
    p.handlers.push(ops);
  }
  let text = "";
  for (let i = 0; i < n; i++) {
    if (rnd(12) === 0) { text += pick(["GET /up HTTP/1.1\r\nHost: h\r\nConnection: Upgrade\r\nUpgrade: ws\r\n\r\nextra", "CONNECT h:1 HTTP/1.1\r\nHost: h\r\n\r\nextra"]); break; }
    text += requestText(i);
    if (rnd(2)) { p.ops.push(...pieces(text, "send")); text = ""; }
  }
  if (text) p.ops.push(...pieces(text, "send"));
  for (let k = rnd(8); k > 0; k--) {
    const i = rnd(n), at = rnd(20);
    p.ops.push(at < 5 ? ["tick"] : at < 12 ? ["res", i, bodyOp(true)] : at < 16 ? ["req", i, readOp()] : at < 17 ? ["fin"] : at < 18 ? ["gone", pick([null, "reset"])] : at < 19 ? [pick(["idle", "all"])] : ["send", "more"]);
  }
  return p;
}
function responseText() {
  const status = pick(["200 OK", "200 OK", "404 Not Found", "204 No Content", "304 Not Modified", "500", "302 Found"]);
  const lines = [`HTTP/${rnd(8) ? "1.1" : "1.0"} ${status}`, "X-One: 1"];
  if (rnd(4) === 0) lines.push("Set-Cookie: a", "Set-Cookie: b", "X-One: 2");
  if (rnd(4) === 0) lines.push(`Connection: ${pick(["close", "keep-alive"])}`);
  const b = pick(BODIES), how = rnd(5);
  let body = b;
  if (how < 2) lines.push(`Content-Length: ${b.length}`);
  else if (how < 4) { lines.push("Transfer-Encoding: chunked"); body = chunk(b) + "0\r\n" + (rnd(3) ? "" : "X-Tr: 1\r\n") + "\r\n"; }
  return lines.join("\r\n") + "\r\n\r\n" + body;
}
function clientProgram() {
  const p = { kind: "client", options: {}, response: rnd(8) ? Array.from({ length: rnd(3) }, readOp) : null, ops: [] };
  if (p.response && rnd(2)) p.response.push(["data"]);
  if (rnd(3)) p.options.method = pick(["GET", "POST", "post", "PUT", "HEAD", "DELETE", "CONNECT", "A B", ""]);
  if (rnd(3) === 0) p.options.path = pick(["/a?b=c", "/caf\u00e9", "/a b", ""]);
  if (rnd(3) === 0) p.options.host = pick(["h.test", "::1", "[::1]"]);
  if (rnd(4) === 0) p.options.port = pick([80, 8080]);
  if (rnd(6) === 0) p.options.auth = "u:p\u00e9";
  if (rnd(9) === 0) p.options.setHost = false;
  if (rnd(9) === 0) p.options.setDefaultHeaders = false;
  if (rnd(3) === 0) { const h = pick([headers(4), headers(4), flat(4)]); if (!hasTrailer(h)) p.options.headers = h; }
  if (rnd(12) === 0) p.options.headers = { Expect: "100-continue" };
  if (rnd(4) === 0) p.hwm = pick([1, 16, 200]);
  for (const k of ["information", "upgrade", "connect"]) if (rnd(2)) p[k] = true;
  for (let k = rnd(6); k > 0; k--) p.ops.push(rnd(4) ? bodyOp(false) : ["tick"]);
  if (rnd(4)) p.ops.push(["end", pick([null, ...TEXT]), !!rnd(2)]);
  if (rnd(4)) p.ops.push(["tick"]);
  let text = "";
  if (rnd(6) === 0) text += pick(["HTTP/1.1 100 Continue\r\n\r\n", "HTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\n"]);
  text += rnd(8) ? responseText() : "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: ws\r\n\r\nextra";
  if (rnd(10) === 0) text += responseText();
  p.ops.push(...pieces(text, "answer"));
  for (let k = rnd(6); k > 0; k--) { const at = rnd(12); p.ops.push(at < 3 ? ["tick"] : at < 6 ? bodyOp(false) : at < 9 ? ["a", readOp()] : at < 11 ? ["fin"] : ["gone", pick([null, "reset"])]); }
  return p;
}

export async function run(p) {
  const log = [];
  const uncaught = (e) => log.push(`uncaught ${err(e)}`);
  process.on("uncaughtException", uncaught);
  await (p.kind === "server" ? runServer(p, log) : runClient(p, log));
  process.off("uncaughtException", uncaught);
  return [...log];
}
if (process.argv[2] === "one") {
  const { readFileSync } = await import("node:fs");
  console.log((await run(JSON.parse(readFileSync(process.argv[3], "utf8")))).join("\n"));
  process.exit();
}
const out = [];
const count = Number(process.argv[2] ?? 1000);
for (let i = 0; i < count; i++) {
  let p = rnd(5) < 3 ? serverProgram() : clientProgram();
  // Two readers of one body: what each gets hangs on how promises and ticks take turns,
  // and so does whether a loop is done before the connection goes.
  const text = JSON.stringify(p);
  if (/\["(fin|gone|destroy|rdestroy|abort|all|idle)"/.test(text) || text.split('"forAwait"').length > 2 || p.kind === "client" && text.includes('["forAwait",true]')) p = JSON.parse(text.replace(/\["forAwait",\w+\]/g, '["resume"]'));
  else if (text.includes('"forAwait"') && text.includes('["data"]')) p = JSON.parse(text.replaceAll('["data"]', '["state"]'));
  // A list given as a header is kept and changed by later calls.
  out.push([p, await run(structuredClone(p))]);
}
writeFileSync(process.argv[3] ?? new URL("../golden/http-programs.json", import.meta.url), out.map((x, i) => (i ? "," : "[") + JSON.stringify(x)).join("\n") + "]\n");
process.exit();
