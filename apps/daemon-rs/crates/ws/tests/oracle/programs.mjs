// WebSocket programs run against ws 8 itself: `node programs.mjs > ../golden/programs.json`, or `node programs.mjs
// <count> <seed>` for that many random ones. src/ws_test.rs runs the same ones and compares what each side saw.
import { createRequire } from "node:module";
import { createHash } from "node:crypto";
import http from "node:http";
import net from "node:net";
import { duplexPair } from "node:stream";
import zlib from "node:zlib";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";

const require = createRequire(new URL("../../../../../daemon/package.json", import.meta.url));
const { WebSocket, WebSocketServer } = require("ws");
const GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const KEY = "dGhlIHNhbXBsZSBub25jZQ==";
const TURN = 30;
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const dir = mkdtempSync(`${tmpdir()}/ws-`);
let paths = 0;

const show = (data) => {
  const hex = Buffer.from(data).toString("hex");
  return hex.length <= 400 ? hex : `${hex.length / 2}#${createHash("sha1").update(Buffer.from(data)).digest("hex").slice(0, 12)}`;
};
const err = (e) => (e ? `${e.name}/${e.code ?? "-"}/${e.message}` : "ok");
const bytes = (d) => (d.size !== undefined ? Buffer.alloc(d.size, d.fill) : d.hex !== undefined ? Buffer.from(d.hex, "hex") : d.text);

/** One WebSocket: logs its events, and does what `on` says at the first, second… of each. */
function watch(ws, log, on = {}) {
  const seen = {};
  const act = (event) => {
    const n = (seen[event] = (seen[event] ?? 0) + 1);
    for (const a of on[event]?.[n - 1] ?? []) run(ws, a, log);
  };
  const say = (...line) => log.push([...line, ws.readyState, ws.bufferedAmount]);
  ws.on("open", () => { say("open", ws.protocol, ws.extensions); act("open"); });
  ws.on("message", (data, binary) => { say("message", show(data), binary); act("message"); });
  ws.on("ping", (data) => { say("ping", show(data)); act("ping"); });
  ws.on("pong", (data) => { say("pong", show(data)); act("pong"); });
  ws.on("error", (e) => { say("error", err(e)); act("error"); });
  ws.on("close", (code, reason) => { say("close", code, show(reason)); act("close"); });
  ws.on("upgrade", (res) => { say("upgrade", res.statusCode); act("upgrade"); });
  if (on["unexpected-response"]) ws.on("unexpected-response", (req, res) => { say("unexpected-response", req.path, res.statusCode); act("unexpected-response"); });
  return ws;
}
function run(ws, a, log) {
  const label = a.do;
  const cb = a.cb ? [(e) => log.push([`${label} done`, err(e), ws.readyState])] : [];
  try {
    if (a.do === "send") ws.send(bytes(a.data), a.options ?? {}, ...cb);
    else if (a.do === "ping" || a.do === "pong") ws[a.do](bytes(a.data), undefined, ...cb);
    else if (a.do === "limit") ws._receiver._maxPayload = a.bytes;
    else if (a.do === "close") ws.close(...(a.code === undefined ? [] : [a.code, bytes(a.reason)]));
    else ws[a.do]();
    log.push([label, "ok", ws.readyState, ws.bufferedAmount]);
  } catch (e) {
    log.push([label, err(e), ws.readyState, ws.bufferedAmount]);
  }
}
/** A plain socket: what it got since the last step, and how it ended. */
function plain(socket, log) {
  let got = [];
  const flush = () => { if (got.length) log.push(["bytes", show(Buffer.concat(got))]); got = []; };
  socket.on("data", (c) => got.push(c));
  socket.on("end", () => { flush(); log.push(["end"]); });
  socket.on("error", () => {});
  socket.on("close", () => { flush(); log.push(["closed"]); });
  return flush;
}
const wsOptions = (o = {}, client) => {
  const { protocols, verify, choose, ...rest } = o;
  if (client) rest.generateMask = (m) => m.set([1, 2, 3, 4]);
  if (choose !== undefined) rest.handleProtocols = () => choose ?? false;
  if (verify)
    rest.verifyClient = ({ origin, secure, req }, done) => {
      const answer = () => (verify.ok ? done(true) : done(false, verify.code, verify.message, verify.headers));
      verify.seen?.push(["verify", origin ?? null, secure, req.url]);
      if (verify.late) setTimeout(answer, verify.late);
      else answer();
    };
  return rest;
};

async function program(spec) {
  const logs = { server: [], client: [] };
  const where = `${dir}/${paths++}`;
  let server, wss, client, flush = () => {};
  const conns = [];
  const at = (path) => (spec.unix ? `ws+unix:${where}:${path}` : `ws://127.0.0.1:${server.address().port}${path}`);
  let serve;
  if (spec.kind === "client") {
    // A plain server: answers with these bytes, then sends what the steps say.
    serve = (s) => {
      conns.push(s);
      let head = "";
      const onHead = (c) => {
        head += c.toString("latin1");
        if (!head.includes("\r\n\r\n")) return;
        s.off("data", onHead);
        const key = /Sec-WebSocket-Key: (.*)\r/.exec(head)[1];
        logs.server.push(["request", head.replace(key, "KEY").replace(/127.0.0.1:\d+/, "HOST")]);
        flush = plain(s, logs.server);
        if (spec.answer === null) return;
        const accept = createHash("sha1").update(key + GUID).digest("base64");
        s.write(Buffer.concat([Buffer.from(spec.answer.replace("$ACCEPT", accept), "latin1"), unhex(spec.head ?? "")]));
      };
      s.on("data", onHead);
      s.on("error", () => {});
    };
    server = net.createServer({ noDelay: true, allowHalfOpen: true }, serve);
  } else {
    const o = wsOptions(spec.server);
    if (spec.server?.verify) spec.server.verify.seen = logs.server;
    server = http.createServer((req, res) => { res.sendDate = false; res.end("plain"); });
    wss = new WebSocketServer({ ...o, ...(spec.noServer ? { noServer: true } : { server }) });
    if (spec.noServer) server.on("upgrade", (req, socket, head) => wss.handleUpgrade(req, socket, head, (ws) => wss.emit("connection", ws, req)));
    wss.on("connection", (ws, req) => {
      logs.server.push(["connection", req.url, ws.protocol, ws.extensions, wss.clients.size]);
      conns.push(watch(ws, logs.server, spec.onServer));
    });
    wss.on("close", () => logs.server.push(["server close"]));
  }
  await new Promise((r) => (spec.unix ? server.listen(where, r) : server.listen(0, "127.0.0.1", r)));
  if (spec.kind === "server") {
    client = spec.unix ? net.connect(where) : net.connect(server.address().port, "127.0.0.1");
    client.setNoDelay(true);
    flush = plain(client, logs.client);
    client.write(Buffer.concat([Buffer.from(spec.request, "latin1"), unhex(spec.head ?? "")]));
  } else {
    // A connection that is there already, or any stream at all.
    let over;
    if (spec.over === "net") { over = net.connect(server.address().port, "127.0.0.1"); await new Promise((r) => over.once("connect", r)); }
    if (spec.over === "pair") { const [a, b] = duplexPair(); over = a; serve(b); }
    if (over) spec.client = { ...spec.client, createConnection: () => over };
    try {
      client = watch(new WebSocket(at(spec.path ?? "/"), spec.client?.protocols ?? [], wsOptions(spec.client, spec.kind === "client")), logs.client, spec.onClient);
    } catch (e) {
      logs.client.push(["new", err(e)]);
    }
  }
  if (client) {
    await wait(TURN);
    flush();
    for (const step of spec.steps) {
      logs.server.push(["-"]);
      logs.client.push(["-"]);
      const side = step.on === "server" ? conns[0] : client;
      const log = logs[step.on];
      if (step.closeServer) {
        wss.close((e) => logs.server.push(["server closed", err(e)]));
      } else if (!side) {
        log.push(["nobody"]);
      } else if (step.bytes !== undefined) {
        if (!side.destroyed) side.write(unhex(step.bytes));
      } else if (!(side instanceof WebSocket)) side[step.do]();
      else run(side, step, log);
      await wait(TURN);
      flush();
    }
  }
  const all = [client, ...conns];
  for (const s of all) if (s) s instanceof WebSocket ? s.terminate() : s.destroy();
  wss?.close();
  server.close();
  if (spec.server?.verify) delete spec.server.verify.seen;
  if (spec.client) delete spec.client.createConnection;
  await wait(TURN);
  return logs;
}

// Frames, as the other side of a program writes them.
function frame({ op = 1, data = Buffer.alloc(0), fin = true, rsv = 0, mask = true, length, key = [9, 0, 7, 0xff] }) {
  const n = length ?? data.length;
  const size = n < 126 ? [n] : n < 65536 ? [126, n >> 8, n & 255] : [127, ...Buffer.from(BigInt(n).toString(16).padStart(16, "0"), "hex")];
  size[0] |= mask ? 128 : 0;
  const body = mask ? data.map((b, i) => b ^ key[i & 3]) : data;
  return Buffer.concat([Buffer.from([(fin ? 128 : 0) | (rsv << 4) | op, ...size]), Buffer.from(mask ? key : []), body]);
}
const hello = (extra = "", path = "/") =>
  `GET ${path} HTTP/1.1\r\nHost: h\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: ${KEY}\r\nSec-WebSocket-Version: 13\r\n${extra}\r\n`;
const agree = (extra = "") => `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: $ACCEPT\r\n${extra}\r\n`;
const text = (t) => Buffer.from(t);
const closing = (code, reason = "") => { const b = Buffer.alloc(2 + Buffer.byteLength(reason)); b.writeUInt16BE(code); b.write(reason, 2); return b; };
const squeeze = (data) => zlib.deflateRawSync(data, { finishFlush: zlib.constants.Z_SYNC_FLUSH }).subarray(0, -4);
/** Hex, where four bytes that repeat are written once: `12*01020304`. */
const hex = (...b) => {
  const t = Buffer.concat(b).toString("hex");
  return t.length < 200 ? t : t.replace(/([0-9a-f]{8})\1{4,}/g, (m, unit, at) => (at % 2 ? m : `,${m.length / 8}*${unit},`)).replace(/,+/g, ",").replace(/^,|,$/g, "");
};
const unhex = (t) => Buffer.concat(t.split(",").map((p) => { const [n, unit] = p.split("*"); return unit ? Buffer.concat(Array(+n).fill(Buffer.from(unit, "hex"))) : Buffer.from(p, "hex"); }));
const EXT = "Sec-WebSocket-Extensions: permessage-deflate";

function named() {
  const all = {};
  const server = (name, spec) => (all[name] = { kind: "server", request: hello(), steps: [], ...spec });
  const client = (name, spec) => (all[name] = { kind: "client", answer: agree(), steps: [], ...spec });
  const pair = (name, spec) => (all[name] = { kind: "pair", steps: [], ...spec });
  const say = (on, data, more = {}) => ({ on, do: "send", data: { text: data }, cb: true, ...more });

  // Handshakes a server gets.
  server("handshake", { head: hex(frame({ data: text("early") })) });
  server("handshake over unix", { unix: true, noServer: true });
  server("post", { request: hello().replace("GET", "POST") });
  server("no upgrade header", { request: hello().replace("Upgrade: websocket\r\n", "Upgrade: other\r\n") });
  server("upgrade in capitals", { request: hello().replace("Upgrade: websocket", "Upgrade: WebSocket") });
  server("no key", { request: hello().replace(/Sec-WebSocket-Key.*\r\n/, "") });
  server("short key", { request: hello().replace(KEY, "YWJj") });
  server("no version", { request: hello().replace(/Sec-WebSocket-Version.*\r\n/, "") });
  server("version 12", { request: hello().replace("Version: 13", "Version: 12") });
  server("version 8", { request: hello("Origin: a\r\nSec-WebSocket-Origin: b\r\n").replace("Version: 13", "Version: 8"), server: { verify: { ok: true } } });
  server("version 0x0d", { request: hello().replace("Version: 13", "Version: 0x0d") });
  server("path", { request: hello("", "/a?b=1"), server: { path: "/a" } });
  server("other path", { request: hello("", "/b"), server: { path: "/a" } });
  server("no upgrade at all", { request: "GET / HTTP/1.1\r\nHost: h\r\n\r\n" });
  server("protocols", { request: hello("Sec-WebSocket-Protocol: one, two\r\n") });
  server("chosen protocol", { request: hello("Sec-WebSocket-Protocol: one, two\r\n"), server: { choose: "two" } });
  server("no protocol chosen", { request: hello("Sec-WebSocket-Protocol: one, two\r\n"), server: { choose: null } });
  server("bad protocols", { request: hello("Sec-WebSocket-Protocol: one,, two\r\n") });
  server("repeated protocol", { request: hello("Sec-WebSocket-Protocol: one, one\r\n") });
  server("nothing offered to choose from", { server: { choose: "two" } });
  server("verified", { request: hello("Origin: http://o\r\n"), server: { verify: { ok: true } } });
  server("verified late", { server: { verify: { ok: true, late: 10 } }, head: hex(frame({ data: text("early") })) });
  server("refused", { server: { verify: { ok: false } } });
  server("refused with a code", { server: { verify: { ok: false, code: 403 } } });
  server("refused with a message", { server: { verify: { ok: false, code: 404, message: "né", headers: { "X-Why": "x", Connection: "keep" } } } });
  server("gone while verified", { server: { verify: { ok: true, late: 40 } }, steps: [{ on: "client", do: "destroy" }, { on: "client", do: "destroy" }] });
  server("deflate", { request: hello(`${EXT}; client_max_window_bits\r\n`), server: { perMessageDeflate: true }, steps: [say("server", "a text that is a text"), say("server", "a text that is a text"), { on: "client", bytes: hex(frame({ rsv: 4, data: squeeze(text("hi hi hi hi")) })) }] });
  server("deflate declined", { request: hello(`${EXT}\r\n`) });
  server("deflate with options", { request: hello(`${EXT}; server_max_window_bits=10; client_max_window_bits\r\n`), server: { perMessageDeflate: { serverNoContextTakeover: true, clientNoContextTakeover: true, clientMaxWindowBits: 9, threshold: 4 } }, steps: [say("server", "abc"), say("server", "abcabcabcabc"), say("server", "abcabcabcabc")] });
  server("bad extensions", { request: hello("Sec-WebSocket-Extensions: a b\r\n"), server: { perMessageDeflate: true } });
  server("bad deflate offer", { request: hello(`${EXT}; server_max_window_bits=99\r\n`), server: { perMessageDeflate: true } });
  server("other extension", { request: hello("Sec-WebSocket-Extensions: foo; a=1\r\n"), server: { perMessageDeflate: true } });
  server("server closing", { steps: [{ on: "server", closeServer: true }, { on: "client", do: "end" }] });
  server("server closed twice", { request: "GET / HTTP/1.1\r\nHost: h\r\n\r\n", steps: [{ on: "server", closeServer: true }, { on: "server", closeServer: true }] });

  // Frames a server gets.
  const frames = (name, list, more = {}) => server(name, { steps: list.map((f) => ({ on: "client", bytes: Buffer.isBuffer(f) ? hex(f) : hex(...f) })), ...more });
  frames("messages", [frame({ data: text("one") }), frame({ op: 2, data: Buffer.from([0, 255]) }), frame({}), frame({ op: 2 })]);
  frames("many in one read", [[frame({ data: text("one") }), frame({ op: 9, data: text("p") }), frame({ data: text("two") }), frame({ op: 8, data: closing(1000, "bye") }), frame({ data: text("late") })]]);
  frames("many in one read, each in its turn", [[frame({ data: text("one") }), frame({ op: 9, data: text("p") }), frame({ op: 2, data: text("two") }), frame({ op: 10 }), frame({ op: 8, data: closing(1000, "bye") }), frame({ data: text("late") })]], { server: { allowSynchronousEvents: false } });
  frames("fragments", [frame({ data: text("one "), fin: false }), frame({ op: 0, fin: false }), frame({ op: 9, data: text("between") }), frame({ op: 0, data: text("two") })]);
  frames("a read at a time", [...frame({ data: text("slow"), key: [1, 2, 3, 4] })].map((b) => Buffer.from([b])));
  frames("medium and large", [frame({ op: 2, data: Buffer.alloc(300, 7) }), frame({ op: 2, data: Buffer.alloc(70000, 8) })]);
  frames("no mask", [frame({ data: text("x"), mask: false })]);
  frames("a mask of zeros", [frame({ data: text("x"), key: [0, 0, 0, 0] })]);
  for (const rsv of [1, 2, 4]) frames(`rsv ${rsv}`, [frame({ data: text("x"), rsv })]);
  for (const op of [0, 3, 7, 11, 15]) frames(`opcode ${op}`, [frame({ op })]);
  frames("text within a message", [[frame({ fin: false }), frame({ op: 1 })]]);
  frames("ping without fin", [frame({ op: 9, fin: false })]);
  frames("ping with rsv1", [frame({ op: 9, rsv: 4 })], { request: hello(`${EXT}\r\n`), server: { perMessageDeflate: true } });
  frames("long ping", [frame({ op: 9, data: Buffer.alloc(126) })]);
  frames("close with one byte", [frame({ op: 8, data: Buffer.from([3]) })]);
  frames("close without a code", [frame({ op: 8 })]);
  for (const code of [999, 1000, 1004, 1005, 1006, 1014, 1015, 2999, 3000, 4999, 5000]) frames(`close ${code}`, [frame({ op: 8, data: closing(code) })]);
  frames("close with a reason", [frame({ op: 8, data: closing(4001, "por qué") })]);
  frames("close with a bad reason", [frame({ op: 8, data: Buffer.from([3, 232, 0xff]) })]);
  frames("bad utf-8", [frame({ data: Buffer.from([0x61, 0xc0, 0x80]) })]);
  frames("bad utf-8 let through", [frame({ data: Buffer.from([0x61, 0xc0, 0x80]) })], { server: { skipUTF8Validation: true } });
  frames("half a character in each fragment", [[frame({ data: Buffer.from([0xc3]), fin: false }), frame({ op: 0, data: Buffer.from([0xa9]) })]]);
  frames("too long", [frame({ data: text("12345") }), frame({ data: text("123456") })], { server: { maxPayload: 5 } });
  frames("too long in fragments", [[frame({ data: text("123"), fin: false }), frame({ op: 0, data: text("456") })]], { server: { maxPayload: 5 } });
  frames("too long a length", [frame({ length: 2 ** 53 })]);
  frames("the longest length", [frame({ length: 2 ** 53 - 1 })], { server: { maxPayload: 0 } });
  frames("too many fragments", [[frame({ data: text("1"), fin: false }), frame({ op: 0, data: text("2"), fin: false }), frame({ op: 0, data: text("3") })]], { server: { maxFragments: 2 } });
  frames("too many chunks", [frame({ data: text("1234567") }).subarray(0, 7), Buffer.from([1]), Buffer.from([2]), Buffer.from([3])], { server: { maxBufferedChunks: 2 } });
  const D = { request: hello(`${EXT}\r\n`), server: { perMessageDeflate: true } };
  frames("inflated in fragments", [[frame({ rsv: 4, data: squeeze(text("one ")), fin: false }), frame({ op: 0, data: text("") })], frame({ data: text("plain") })], D);
  frames("bad deflate data", [frame({ rsv: 4, data: Buffer.from([0x07, 0xff, 1, 2, 3]) })], D);
  frames("a final block", [frame({ rsv: 4, data: zlib.deflateRawSync("done") }), frame({ rsv: 4, data: squeeze(text("again")) })], D);
  frames("inflated too long", [frame({ rsv: 4, data: squeeze(Buffer.alloc(100000)) })], { ...D, server: { perMessageDeflate: true, maxPayload: 1000 } });
  frames("inflated too long in fragments", [[frame({ rsv: 4, op: 2, data: squeeze(Buffer.alloc(700)), fin: false }), frame({ op: 0, data: squeeze(Buffer.alloc(700)) })]], { ...D, server: { perMessageDeflate: true, maxPayload: 1000 } });
  frames("inflated and in turn", [[frame({ rsv: 4, op: 2, data: squeeze(text("one")) }), frame({ rsv: 4, data: squeeze(text("two")) }), frame({ op: 8, data: closing(1000) })]], { ...D, server: { perMessageDeflate: true, allowSynchronousEvents: false } });
  frames("empty and compressed", [[frame({ rsv: 4, data: Buffer.from([0]) }), frame({ rsv: 4, data: Buffer.from([0]) })]], D);
  frames("no pong by itself", [frame({ op: 9, data: text("p") })], { server: { autoPong: false } });
  frames("ended", [frame({ data: text("one") })], {});
  all.ended.steps.push({ on: "client", do: "end" });
  frames("destroyed", [frame({ data: text("one") }).subarray(0, 4)]);
  all.destroyed.steps.push({ on: "client", do: "destroy" });
  frames("no answer to close", [], { server: { closeTimeout: 15 } });
  all["no answer to close"].steps.push({ on: "server", do: "close", code: 1001, reason: { text: "off" } });

  frames("a limit that changes", [frame({ data: text("123456") }), frame({ data: text("12345") }), frame({ data: text("123456") })], { server: { maxPayload: 10 }, onServer: { message: [[{ do: "limit", bytes: 5 }]] } });
  frames("a limit put when open", [frame({ data: text("123456") })], { onServer: { open: [[{ do: "limit", bytes: 5 }]] } });
  frames("a limit taken away", [frame({ data: text("123456") })], { server: { maxPayload: 5 }, onServer: { open: [[{ do: "limit", bytes: 0 }]] } });

  // What it does in its events.
  const three = [frame({ data: text("1") }), frame({ data: text("2") }), frame({ data: text("3") })];
  for (const act of ["close", "terminate", "pause"]) {
    frames(`${act} at the first message`, [three], { onServer: { message: [[{ do: act }]] } });
    frames(`${act} at the first message, in turns`, [three], { onServer: { message: [[{ do: act }]] }, server: { allowSynchronousEvents: false } });
  }
  frames("pause and resume", [three[0], three[1], three[2]], { onServer: { message: [[{ do: "pause" }]] } });
  all["pause and resume"].steps.push({ on: "server", do: "resume" }, { on: "server", do: "pause" }, { on: "client", bytes: hex(three[0]) }, { on: "client", do: "destroy" });
  frames("terminate when open", [], { head: hex(...three), onServer: { open: [[{ do: "terminate" }]] } });
  frames("close at the close", [frame({ op: 8, data: closing(1000) })], { onServer: { close: [[{ do: "close" }, { do: "terminate" }, { do: "send", data: { text: "x" }, cb: true }]] } });
  frames("send and close at the ping", [frame({ op: 9 })], { onServer: { ping: [[{ do: "send", data: { text: "x" }, cb: true }, { do: "close", code: 1000, reason: { text: "enough" } }, { do: "send", data: { text: "yy" }, cb: true }]] } });

  // Actions, by a client whose bytes a plain server sees.
  client("client", { steps: [say("client", "text"), { on: "client", do: "send", data: { hex: "00ff" }, cb: true }, { on: "client", do: "send", data: { hex: "6869" }, options: { binary: false } }, say("client", "bytes", { options: { binary: true } }), say("client", ""), { on: "client", do: "ping", data: { text: "p" }, cb: true }, { on: "client", do: "pong", data: { hex: "" } }, { on: "client", do: "close" }] });
  client("client over unix", { unix: true, path: "/a?b=1", steps: [say("client", "text")] });
  client("fragments sent", { steps: [say("client", "one", { options: { fin: false } }), say("client", "two", { options: { fin: false, binary: true } }), { on: "client", do: "ping", data: { text: "" } }, say("client", "three"), say("client", "next")] });
  client("sizes", { steps: [125, 126, 65535, 65536].map((size) => ({ on: "client", do: "send", data: { size, fill: 5 }, cb: true })) });
  client("long ping sent", { steps: [{ on: "client", do: "ping", data: { size: 126, fill: 1 } }, { on: "client", do: "pong", data: { size: 125, fill: 1 } }] });
  for (const code of [999, 1000, 1005, 1006, 1015, 4000]) client(`close sent ${code}`, { steps: [{ on: "client", do: "close", code, reason: { text: "why" } }, { on: "client", do: "close" }, { on: "server", bytes: hex(frame({ op: 8, mask: false, data: closing(1000) })) }] });
  client("close with a long reason", { steps: [{ on: "client", do: "close", code: 1000, reason: { size: 124, fill: 65 } }, { on: "client", do: "send", data: { text: "x" }, cb: true }] });
  client("closed by the server", { steps: [{ on: "server", bytes: hex(frame({ op: 8, mask: false, data: closing(1001, "going") })) }, { on: "server", do: "end" }, say("client", "late")] });
  client("masked frames", { steps: [{ on: "server", bytes: hex(frame({ data: text("x") })) }] });
  client("ended by the server", { steps: [{ on: "server", do: "end" }, { on: "client", do: "close" }] });
  client("destroyed by the server", { steps: [{ on: "server", do: "destroy" }] });
  for (const over of ["net", "pair"]) {
    client(`over a ${over}`, { over, steps: [say("client", "text"), { on: "server", bytes: hex(frame({ mask: false, data: text("back") })) }, { on: "client", do: "close", code: 1000, reason: { text: "" } }, { on: "server", bytes: hex(frame({ op: 8, mask: false, data: closing(1000) })) }, { on: "server", do: "end" }] });
    client(`over a ${over} that is destroyed`, { over, steps: [{ on: "server", do: "destroy" }] });
    client(`over a ${over}, refused`, { over, answer: "HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\n\r\nno" });
    client(`over a ${over}, terminated`, { over, steps: [{ on: "client", do: "terminate" }] });
    client(`over a ${over}, without an answer`, { over, answer: null, client: { handshakeTimeout: 12 } });
  }
  client("no answer", { answer: null, client: { handshakeTimeout: 12 } });
  client("closed before the answer", { answer: null, steps: [{ on: "client", do: "send", data: { text: "x" } }, { on: "client", do: "ping", data: { text: "x" } }, { on: "client", do: "pause" }, { on: "client", do: "close" }] });
  client("terminated before the answer", { answer: null, steps: [{ on: "client", do: "terminate" }] });
  client("closed while connecting and then", { answer: null, steps: [{ on: "client", do: "terminate" }, { on: "client", do: "terminate" }, { on: "client", do: "send", data: { text: "x" }, cb: true }] });
  client("hung up on", { answer: null, steps: [{ on: "server", do: "destroy" }] });
  client("head", { head: hex(frame({ mask: false, data: text("early") }), frame({ mask: false, op: 8, data: closing(1000) })) });

  // Answers a client gets.
  for (const status of ["401 Unauthorized", "404 Not Found", "200 OK", "302 Found\r\nLocation: /b", "500 Oops"]) client(`answer ${status.slice(0, 3)}`, { answer: `HTTP/1.1 ${status}\r\nContent-Length: 2\r\n\r\nno` });
  client("answer listened to", { answer: "HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\n\r\nno", onClient: { "unexpected-response": [[]] }, steps: [{ on: "client", do: "terminate" }] });
  client("answer terminated", { answer: "HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\n\r\nno", onClient: { "unexpected-response": [[{ do: "terminate" }]] } });
  client("answer that is no http", { answer: "hello\r\n\r\n" });
  client("no accept", { answer: agree().replace(/Sec-WebSocket-Accept.*\r\n/, "") });
  client("wrong accept", { answer: agree().replace("$ACCEPT", "x") });
  client("wrong upgrade", { answer: agree().replace("Upgrade: websocket", "Upgrade: h2c") });
  client("terminated at the upgrade", { onClient: { upgrade: [[{ do: "terminate" }]] } });
  client("closed at the upgrade", { onClient: { upgrade: [[{ do: "close" }]] } });
  client("closed when open", { onClient: { open: [[{ do: "close", code: 1000, reason: { text: "" } }]] } });
  client("protocol agreed", { client: { protocols: ["a", "b"] }, answer: agree("Sec-WebSocket-Protocol: b\r\n") });
  client("protocol not asked for", { answer: agree("Sec-WebSocket-Protocol: b\r\n") });
  client("another protocol", { client: { protocols: ["a"] }, answer: agree("Sec-WebSocket-Protocol: b\r\n") });
  client("no protocol", { client: { protocols: ["a"] } });
  client("bad protocol", { client: { protocols: ["a b"] } });
  client("repeated", { client: { protocols: ["a", "a"] } });
  client("extension not asked for", { client: { perMessageDeflate: false }, answer: agree(`${EXT}\r\n`) });
  client("extension agreed", { answer: agree(`${EXT}\r\n`), steps: [say("client", "aaaaaaaaaaaaaaaa"), say("client", ""), say("client", "raw", { options: { compress: false } }), { on: "server", bytes: hex(frame({ mask: false, rsv: 4, data: squeeze(text("aaaaaaaa")) })) }] });
  client("extension without contexts", { client: { perMessageDeflate: { clientNoContextTakeover: true, serverMaxWindowBits: 9, clientMaxWindowBits: 10 } }, answer: agree(`${EXT}; client_no_context_takeover; server_max_window_bits=9\r\n`), steps: [{ on: "client", do: "send", data: { size: 1023, fill: 1 } }, { on: "client", do: "send", data: { size: 1024, fill: 1 } }] });
  client("unknown extension", { answer: agree("Sec-WebSocket-Extensions: foo\r\n") });
  client("bad extension", { answer: agree("Sec-WebSocket-Extensions: ;\r\n") });
  client("bad extension parameter", { answer: agree(`${EXT}; client_max_window_bits\r\n`) });
  client("headers", { path: "/p", client: { headers: { "X-A": "1", origin: "http://a", "Sec-WebSocket-Version": "9", upgrade: "x" }, origin: "http://o", perMessageDeflate: false } });
  client("host header", { client: { headers: { Host: "other", Authorization: "Bearer x" }, perMessageDeflate: false } });
  client("bad header", { client: { headers: { "X-A": "a\nb" } } });
  client("many sends while deflating", { answer: agree(`${EXT}\r\n`), onClient: { open: [[{ do: "send", data: { text: "one one one" }, cb: true }, { do: "ping", data: { text: "p" }, cb: true }, { do: "send", data: { text: "two two two" }, cb: true }, { do: "close", code: 1000, reason: { text: "" } }]] } });
  client("terminated while deflating", { answer: agree(`${EXT}\r\n`), onClient: { open: [[{ do: "send", data: { text: "one one one" }, cb: true }, { do: "send", data: { text: "two two two" }, cb: true }, { do: "terminate" }]] } });

  // Both of them ws.
  pair("pair", { steps: [say("client", "to the server"), say("server", "to the client"), { on: "client", do: "ping", data: { text: "x" } }, { on: "server", do: "close", code: 4000, reason: { text: "end" } }] });
  pair("pair refused", { server: { verify: { ok: false } } });
  pair("pair deflated", { server: { perMessageDeflate: true }, steps: [{ on: "client", do: "send", data: { size: 70000, fill: 3 }, cb: true }, { on: "server", do: "send", data: { size: 200000, fill: 4 }, cb: true }, { on: "client", do: "close" }] });
  pair("pair of protocols", { client: { protocols: ["x", "y"] }, server: { choose: "y" } });
  pair("pair without the protocol", { client: { protocols: ["x", "y"] }, server: { choose: null } });
  pair("pair terminated", { steps: [{ on: "server", do: "terminate" }] });
  pair("pair and the server closes", { steps: [{ on: "server", closeServer: true }, { on: "client", do: "close" }] });
  pair("pair over unix", { unix: true, noServer: true, path: "/a/b?c", steps: [{ on: "client", do: "close", code: 1000, reason: { text: "" } }] });
  return all;
}

// Random ones.
function rng(seed) {
  let s = seed >>> 0;
  return () => { s = (s + 0x6d2b79f5) >>> 0; let t = s; t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32; };
}
function random(r) {
  const int = (n) => Math.floor(r() * n);
  const pick = (...a) => a[int(a.length)];
  const p = (x) => r() < x;
  const words = ["", "a", "hola", "ñandú", "abcabcabcabcabcabc", "x".repeat(130)];
  const deflate = p(0.45);
  const kind = pick("server", "server", "client", "pair");
  const data = () => (p(0.6) ? { text: pick(...words) } : p(0.8) ? { hex: Buffer.from(Array.from({ length: int(12) }, () => int(256))).toString("hex") } : { size: pick(125, 126, 1024, 5000, 5000, 66000), fill: int(256) });
  const action = () => {
    const d = pick("send", "send", "send", "ping", "pong", "close", "close", "terminate", "pause", "resume");
    if (d === "send") return { do: d, data: data(), cb: p(0.7), ...(p(0.3) ? { options: { ...(p(0.5) ? { binary: p(0.5) } : {}), ...(p(0.4) ? { fin: p(0.5) } : {}), ...(p(0.3) ? { compress: p(0.5) } : {}) } } : {}) };
    if (d === "ping" || d === "pong") return { do: d, data: { text: pick("", "p", "x".repeat(pick(125, 126))) }, cb: p(0.5) };
    if (d === "close" && p(0.6)) return { do: d, code: pick(1000, 1001, 1005, 1011, 3000, 4999, 999), reason: { text: pick("", "why", "ñ", "x".repeat(pick(123, 124))) } };
    return { do: d };
  };
  const options = () => ({
    ...(p(0.3) ? { allowSynchronousEvents: false } : {}), ...(p(0.2) ? { maxPayload: pick(0, 5, 100, 2000) } : {}), ...(p(0.1) ? { autoPong: false } : {}),
    ...(p(0.1) ? { maxFragments: pick(1, 2) } : {}), ...(p(0.1) ? { skipUTF8Validation: true } : {}), ...(p(0.3) ? { closeTimeout: 12 } : {}),
  });
  const on = () => { const o = {}; for (const e of ["open", "message", "message", "ping", "pong", "error", "close"]) if (p(0.15)) (o[e] ??= []).push(Array.from({ length: 1 + int(2) }, action)); return o; };
  const mask = kind === "server";
  const body = () => { const d = data(); return d.text !== undefined ? Buffer.from(d.text) : d.hex !== undefined ? Buffer.from(d.hex, "hex") : Buffer.alloc(d.size, d.fill); };
  const some = () => {
    const k = r();
    if (k < 0.05) return [frame({ op: int(16), fin: p(0.7), rsv: int(8), data: body(), mask: p(0.9) === mask })];
    if (k < 0.1) return [frame({ op: 1, data: Buffer.from([0xc3, 0x28]), mask })];
    if (k < 0.2) return [frame({ op: pick(9, 10), data: body().subarray(0, 125), mask })];
    if (k < 0.3) return [frame({ op: 8, data: p(0.2) ? Buffer.alloc(0) : closing(pick(1000, 1001, 1005, 3000, 1016), pick("", "bye")), mask })];
    const squeezed = deflate && p(0.6);
    const parts = p(0.3) ? [body(), body(), ...(p(0.4) ? [body()] : [])] : [body()];
    const op = pick(1, 2, 2);
    const whole = Buffer.concat(parts);
    const cut = squeezed ? (() => { const z = squeeze(whole); const m = parts.length === 1 ? z.length : int(z.length); return parts.length === 1 ? [z] : [z.subarray(0, m), z.subarray(m)]; })() : parts;
    return cut.flatMap((d, i) => [frame({ op: i ? 0 : op, rsv: squeezed && !i ? 4 : 0, fin: i === cut.length - 1, data: d, mask }), ...(p(0.1) ? [frame({ op: 9, data: Buffer.from("m"), mask })] : [])]);
  };
  const cut = (b) => { if (p(0.8) || b.length < 2) return [b]; const at = 1 + int(b.length - 1); return [b.subarray(0, at), b.subarray(at)]; };
  const pmd = deflate ? pick(true, true, { serverNoContextTakeover: true, threshold: pick(0, 100) }, { clientNoContextTakeover: true }, { serverMaxWindowBits: 9, clientMaxWindowBits: 10 }) : false;
  const spec = { kind, unix: p(0.4), noServer: p(0.3), steps: [] };
  const ws = kind === "server" ? "server" : "client";
  for (let n = 1 + int(4); n > 0; n--) {
    if (kind === "pair") spec.steps.push({ on: pick("server", "client"), ...action() });
    else if (p(0.4)) spec.steps.push({ on: ws, ...action() });
    else for (const b of cut(Buffer.concat(Array.from({ length: 1 + int(3) }, some).flat()))) spec.steps.push({ on: ws === "server" ? "client" : "server", bytes: hex(b) });
  }
  if (kind !== "pair" && p(0.4)) spec.steps.push({ on: ws === "server" ? "client" : "server", do: pick("end", "destroy") });
  if (kind !== "client") { spec.server = { ...options(), perMessageDeflate: pmd }; spec.onServer = on(); }
  if (kind !== "server") { spec.client = { ...options(), perMessageDeflate: deflate ? pmd : p(0.5) }; spec.onClient = on(); }
  if (kind === "server") spec.request = hello(deflate ? `${EXT}${pick("", "; client_max_window_bits", "; server_no_context_takeover", "; client_no_context_takeover")}\r\n` : "");
  if (kind === "client") spec.answer = agree(deflate ? `${EXT}${pick("", "; server_no_context_takeover", "; client_no_context_takeover", "; server_max_window_bits=9")}\r\n` : "");
  if (p(0.2) && kind !== "pair") spec.head = hex(...some());
  return spec;
}

const [count = 150, seed = 1, width = 12] = process.argv.slice(2).map(Number);
const list = process.argv[2] ? [] : Object.entries(named()).map(([name, spec]) => ({ name, spec }));
const r = rng(seed);
for (let i = 0; i < count; i++) list.push({ name: `random ${seed}.${i}`, spec: random(r) });
// The first ones pay for the compiling.
for (const spec of Object.values(named()).slice(0, 12)) await program(spec);
let next = 0;
await Promise.all(Array.from({ length: width }, async () => {
  while (next < list.length) { const one = list[next++]; one.log = await program(one.spec); }
}));
process.stdout.write(`[\n${list.map((l) => JSON.stringify(l)).join(",\n")}\n]\n`);
rmSync(dir, { recursive: true });
process.exit(0);
