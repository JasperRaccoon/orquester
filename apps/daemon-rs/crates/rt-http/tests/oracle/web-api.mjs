// The objects of fetch without a network, run on Node's own: ReadableStream, Headers, Request and Response.
// node web-api.mjs [random count] [out file] [seed]
import { writeFileSync } from "node:fs";
let seed = Number(process.argv[4] ?? 3);
const rnd = (n) => { seed = (seed + 0x6d2b79f5) | 0; let t = Math.imul(seed ^ (seed >>> 15), 1 | seed); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return Math.floor((((t ^ (t >>> 14)) >>> 0) / 4294967296) * n); };
const pick = (l) => l[rnd(l.length)];
const count = Number(process.argv[2] ?? 300);
const shape = (e) => (e instanceof Error || e instanceof DOMException ? [e.name, e.message, typeof e.code === "string" ? e.code : null] : ["?", String(e), null]);
const attempt = (f) => { try { return f() ?? null; } catch (e) { return { error: shape(e) }; } };
const text = (v) => (v === undefined ? null : Buffer.from(v).toString("latin1"));

// --- streams ---
const turn = async () => { for (let i = 0; i < 4; i++) await new Promise((r) => setImmediate(r)); };
async function stream(p) {
  const log = [], now = [];
  const act = (c, list) => { for (const [op, arg] of list) {
    if (op === "throw") throw new Error(arg);
    const r = attempt(() => (op === "enqueue" ? c.enqueue(new Uint8Array(Buffer.from(arg))) : op === "close" ? c.close() : op === "error" ? c.error(new Error(arg)) : c.desiredSize));
    now.push([op, r]);
  } };
  let pulls = 0, controller, readers = [];
  const source = {
    start(c) { controller = c; act(c, p.start); },
    pull(c) { const n = pulls++; now.push(["pull", n]); const list = p.pull[Math.min(n, p.pull.length - 1)]; if (!p.later) return act(c, list); return Promise.resolve().then(() => act(c, list)); },
    cancel(reason) { now.push(["cancelled", reason?.message ?? null]); if (p.cancelFails) throw new Error("cancel failed"); },
  };
  if (p.bytes) source.type = "bytes";
  const s = new ReadableStream(source, p.mark === undefined ? undefined : { highWaterMark: p.mark });
  const settle = (what, promise) => promise.then((v) => now.push([what, "done", v === undefined ? null : v.done ? null : text(v.value)]), (e) => now.push([what, "failed", shape(e)]));
  const flush = (sort) => { if (now.length) log.push(sort ? now.splice(0).map((x) => JSON.stringify(x)).sort().map((x) => JSON.parse(x)) : now.splice(0)); };
  flush();
  let n = 0;
  for (const [op, arg] of p.ops) {
    const id = `${op} ${n++}`;
    if (op === "turn") { await turn(); flush(true); continue; }
    if (op === "reader") { const r = attempt(() => { readers.push(s.getReader()); }); now.push([id, r]); }
    else if (op === "read") { const r = readers[arg]; if (r) settle(id, r.read()); }
    else if (op === "release") { readers[arg]?.releaseLock(); }
    else if (op === "cancel") { settle(id, readers[arg] ? readers[arg].cancel(new Error("enough")) : s.cancel(new Error("enough"))); }
    else if (op === "locked") now.push([id, s.locked]);
    else act(controller, [[op, arg]]);
    flush();
  }
  await turn(); flush(true);
  return log;
}
function streamProgram() {
  let n = 0;
  const chunk = () => ["enqueue", `${"abc"[rnd(3)].repeat(rnd(12) ? 1 + rnd(3) : 0)}${rnd(12) ? n++ : ""}`];
  const actions = (most) => Array.from({ length: rnd(most) }, () => (rnd(4) ? chunk() : pick([["close"], ["close"], ["error", "broken"], ["throw", "thrown"], ["desired"]])));
  const p = { start: actions(3).filter(([o]) => o !== "throw"), pull: Array.from({ length: 1 + rnd(4) }, () => actions(3)), ops: [] };
  if (p.pull.at(-1).length && rnd(4)) p.pull.push([["close"]]);
  if (rnd(3) === 0) p.bytes = true;
  if (rnd(2)) p.mark = pick([0, 1, 2, 5]);
  if (rnd(3) === 0) p.later = true;
  if (rnd(8) === 0) p.cancelFails = true;
  if (rnd(4)) p.ops.push(["turn"]);
  for (let i = 3 + rnd(12); i > 0; i--) p.ops.push(pick([["reader"], ["reader"], ["read", 0], ["read", 0], ["read", 0], ["read", 0], ["read", 1], ["turn"], ["turn"], ["turn"], ["release", 0], ["cancel", rnd(2)], ["locked"], ["desired"], chunk(), chunk(), rnd(3) ? chunk() : ["close"], rnd(3) ? ["turn"] : ["error", "late"]]));
  return p;
}

// --- headers ---
const NAMES = ["a", "A", "X-One", "x-one", "Set-Cookie", "set-cookie", "Content-Type", "bad name", "", "é", "x:y", "Cookie"];
const VALUES = ["1", "", " padded\t", "a, b", "é", "caf\u00e9", "a\nb", "\r\nx\r\n", "a\0b", "\u20ac", "x\u007f", "\ttab in\tside "];
function headers(p) {
  const out = [];
  let h;
  out.push(attempt(() => { h = new Headers(p.init); }));
  h ??= new Headers();
  for (const [op, name, value] of p.ops) {
    const r = attempt(() => { const v = h[op](name, value); return v; });
    // Asking for what cannot be a name throws there; here it is not there.
    out.push(["get", "has"].includes(op) && r?.error ? (op === "get" ? null : false) : r);
  }
  out.push([...h], h.getSetCookie());
  return out;
}
const headersProgram = () => ({ init: Array.from({ length: rnd(4) }, () => [pick(rnd(6) ? NAMES.slice(0, 7) : NAMES), pick(rnd(6) ? VALUES.slice(0, 6) : VALUES)]), ops: Array.from({ length: rnd(8) }, () => [pick(["append", "append", "set", "delete", "get", "has"]), pick(NAMES), pick(VALUES)]).map((o) => (["delete", "get", "has"].includes(o[0]) ? o.slice(0, 2) : o)) });

// --- responses and requests ---
const bodyOf = (b) => (b === null || typeof b === "string" ? b : b.params ? new URLSearchParams(b.params) : b.bytes !== undefined ? Buffer.from(b.bytes, "latin1") : new ReadableStream({ start(c) { b.chunks.forEach((x) => c.enqueue(new Uint8Array(Buffer.from(x, "latin1")))); b.error ? c.error(new Error(b.error)) : c.close(); } }));
const facts = (r) => ({ status: r.status, ok: r.ok, text: r.statusText, type: r.type, url: r.url, redirected: r.redirected, headers: [...r.headers], none: r.body === null, used: r.bodyUsed });
async function reads(r, ops) {
  const out = [], all = [r];
  for (const [op, at] of ops) {
    const x = all[at ?? 0] ?? all[0];
    // Half of a cloned body is cancelled once both are.
    const r = await Promise.race([one(x, op).catch((e) => ({ error: shape(e) })), turn().then(() => "pending")]);
    if (r !== undefined) out.push(r);
  }
  return out;
  async function one(x, op) {
    if (op === "clone") { all.push(x.clone()); return "cloned"; }
    if (op === "bytes") return [...new Uint8Array(await x.arrayBuffer())];
    if (op === "cancel") { await x.body?.cancel(); return "cancelled"; }
    if (op === "reader") { x.body?.getReader(); return "taken"; }
    if (op === "first") { const g = x.body?.getReader(); if (!g) return; const v = await g.read(); g.releaseLock(); return text(v.value); }
    if (op === "used") return [x.bodyUsed, x.body?.locked ?? null];
    return x[op]();
  }
}
async function response(p) {
  let r;
  try {
    if (p.kind === "json") r = Response.json(p.value, p.init);
    else if (p.kind === "redirect") r = Response.redirect(p.url, p.status);
    else if (p.kind === "error") r = Response.error();
    else r = new Response(bodyOf(p.body), p.init);
  } catch (e) { return { error: shape(e) }; }
  return [facts(r), await reads(r, p.ops), facts(r)];
}
const requestFacts = (r) => ({ url: r.url, method: r.method, headers: [...r.headers], redirect: r.redirect, none: r.body === null, used: r.bodyUsed });
async function request(p) {
  let r;
  const init = { ...p.init };
  if (p.body !== undefined) { init.body = bodyOf(p.body); init.duplex = "half"; }
  try { r = new Request(p.url, init); } catch (e) { return { error: shape(e) }; }
  return [requestFacts(r), await reads(r, p.ops), requestFacts(r)];
}
const BODIES = [null, "", "text", "caf\u00e9 \u{1f600}", '{"a":[1,null]}', "\ufeff{}", { params: [["a", "1 2"], ["b", "\u00e9&"]] }, { bytes: "\xff\xfe\x00" }, { bytes: "" }, { chunks: ["a", "bc"] }, { chunks: [] }, { chunks: ["{", "}"] }, { chunks: ["\xe2\x82", "\xac"] }, { chunks: ["a"], error: "cut" }];
const readOps = () => Array.from({ length: rnd(5) }, () => [pick(["text", "text", "json", "bytes", "clone", "clone", "cancel", "reader", "first", "used"]), rnd(3)]);
function responseProgram() {
  const kind = pick(["body", "body", "body", "body", "json", "redirect", "error"]);
  if (kind === "redirect") return { kind, url: pick(["http://a.test/x y", "https://a.test", "nope", "http://a.test/caf\u00e9?q=\u00e9#f"]), status: pick([301, 302, 303, 307, 308, 200, 404]), ops: readOps() };
  if (kind === "error") return { kind, ops: readOps() };
  const init = {};
  if (rnd(2)) init.status = pick([200, 201, 204, 205, 304, 404, 500, 599, 600, 199, 101, 0]);
  if (rnd(3) === 0) init.statusText = pick(["OK", "Not Found", "", "\u00e9", "a\nb", "\u20ac"]);
  if (rnd(2)) init.headers = Array.from({ length: rnd(3) }, () => [pick(NAMES), pick(VALUES)]);
  if (kind === "json") return { kind, value: pick([null, 1, "a", { b: [1, "\u00e9"], a: 1.5 }, []]), init, ops: readOps() };
  return { kind, body: pick(BODIES), init, ops: readOps() };
}
function requestProgram() {
  const p = { url: pick(["http://a.test/x?y#z", "https://a.test:443/", "http://u:p@a.test/", "nope", "http://a.test/caf\u00e9", "data:,x"]), init: {}, ops: readOps() };
  if (rnd(3)) p.init.method = pick(["GET", "get", "post", "POST", "patch", "PATCH", "PUT", "delete", "HEAD", "TRACE", "connect", "a b", "", "Custom"]);
  if (rnd(2)) p.init.headers = Array.from({ length: rnd(3) }, () => [pick([...NAMES, "Host", "Content-Length"]), pick(VALUES)]);
  if (rnd(3) === 0) p.init.redirect = pick(["follow", "error", "manual"]);
  if (rnd(2)) p.body = pick(BODIES);
  return p;
}

const kinds = { stream: [stream, streamProgram], headers: [headers, headersProgram], response: [response, responseProgram], request: [request, requestProgram] };
const out = [];
for (const [name, [run, make]] of Object.entries(kinds)) for (let i = 0; i < count; i++) { const p = make(); out.push([name, p, await run(structuredClone(p))]); }
writeFileSync(process.argv[3] ?? new URL("../golden/web-api.json", import.meta.url), out.map((x, i) => (i ? "," : "[") + JSON.stringify(x)).join("\n") + "]\n");
