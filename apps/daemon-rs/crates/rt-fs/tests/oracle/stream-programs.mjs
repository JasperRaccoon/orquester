// Random programs run against real node:stream. Each golden entry is [program, log]; stream_test.rs runs the same
// program on the port and compares the log: every event, return value and property, in order.
// Arguments, all optional: how many, where to (RT_FS_STREAM_PROGRAMS makes the test read it), seed.
import { duplexPair, Duplex, finished, PassThrough, Readable, Transform, Writable, pipeline } from "node:stream";
import { writeFileSync } from "node:fs";

let seed = Number(process.argv[4] ?? 0x2545f491);
const rnd = (n) => {
  seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5; seed >>>= 0;
  return seed % n;
};
const pick = (a) => a[rnd(a.length)];
const hex = (c) => Buffer.from(c).toString("hex");
const err = (e) => (e ? `${e.name}/${e.code ?? "-"}/${e.message}` : "ok");
const EVENTS = ["data", "end", "readable", "pause", "resume", "drain", "finish", "error", "close", "pipe", "unpipe"];

function build(spec, i, log) {
  const pending = [];
  const opts = {};
  if (spec.hwm !== undefined) opts.highWaterMark = spec.hwm;
  if (spec.object) opts.objectMode = true;
  if (spec.noAuto) opts.autoDestroy = false;
  if (spec.noClose) opts.emitClose = false;
  if (spec.noHalf) opts.allowHalfOpen = false;
  if (spec.construct) opts.construct = (cb) => {
    log.push(`${i}:construct`);
    const e = spec.construct === "error" ? new Error("construct") : undefined;
    if (spec.construct === "manual") pending.push(cb); else cb(e);
  };
  if (spec.destroy) opts.destroy = (e, cb) => {
    log.push(`${i}:_destroy ${err(e)}`);
    if (spec.destroy === "swallow") cb(); else process.nextTick(cb, e);
  };
  const auto = [...(spec.auto ?? [])];
  const read = function (n) {
    log.push(`${i}:_read ${n}`);
    if (!spec.auto) return;
    const next = () => { const c = auto.shift(); this.push(c === undefined ? null : Buffer.from(c, "latin1")); };
    if (spec.readMode === "tick") process.nextTick(next); else next();
  };
  const settle = (cb) => {
    if (spec.writeMode === "tick") process.nextTick(cb);
    else if (spec.writeMode === "manual") pending.push(cb);
    else cb();
  };
  const write = (c, _e, cb) => { log.push(`${i}:_write ${hex(c)}`); c.includes(0x21) ? cb(new Error("bang")) : settle(cb); };
  if (spec.writev) opts.writev = (cs, cb) => { log.push(`${i}:_writev ${cs.map((c) => hex(c.chunk)).join(",")}`); settle(cb); };
  if (spec.final) opts.final = (cb) => { log.push(`${i}:_final`); spec.final === "error" ? cb(new Error("final")) : settle(cb); };
  let s;
  switch (spec.kind) {
    case "readable": s = new Readable({ ...opts, read }); break;
    case "writable": s = new Writable({ ...opts, write }); break;
    case "duplex": s = new Duplex({ ...opts, read, write }); break;
    case "pass": s = new PassThrough(opts); break;
    case "transform": s = new Transform({
      ...opts,
      transform(c, _e, cb) {
        log.push(`${i}:_transform ${hex(c)}`);
        if (c.includes(0x21)) return cb(new Error("bang"));
        if (spec.double) { this.push(c); this.push(c); return settle(cb); }
        settle(() => cb(null, c));
      },
      flush(cb) { log.push(`${i}:_flush`); spec.flushError ? cb(new Error("flush")) : cb(null, Buffer.from("F")); }
    }); break;
  }
  return { s, pending };
}

async function run(program) {
  const log = [];
  const slots = [];
  for (const [i, spec] of program.streams.entries()) {
    if (spec.kind === "pair") { const [a, b] = duplexPair(spec.hwm === undefined ? undefined : { highWaterMark: spec.hwm }); slots.push({ s: a, pending: [] }, { s: b, pending: [] }); }
    else slots.push(build(spec, i, log));
  }
  const listeners = new Map();
  const on = (i, ev) => {
    const f = (x) => {
      const what = ev === "data" ? ` ${hex(x)}` : ev === "error" ? ` ${err(x)}` : ev.includes("pipe") ? ` ${slots.findIndex((o) => o.s === x)}` : "";
      log.push(`${i}:${ev}${what}`);
    };
    const key = `${i}${ev}`;
    if (!listeners.has(key)) listeners.set(key, []);
    listeners.get(key).push(f);
    slots[i].s.on(ev, f);
  };
  // An 'error' nobody handles would end this process.
  slots.forEach((_, i) => on(i, "error"));
  for (const [op, i, a, b] of program.ops) {
    const { s, pending } = slots[i] ?? {};
    const buf = (x) => Buffer.from(x, "latin1");
    let ret;
    switch (op) {
      case "on": on(i, a); break;
      case "off": { const f = listeners.get(`${i}${a}`)?.pop(); if (f) s.off(a, f); break; }
      case "push": ret = s.push(a === null ? null : buf(a)); break;
      case "unshift": ret = s.unshift(buf(a)); break;
      case "read": { const c = a === null ? s.read() : s.read(a); ret = c === null ? null : hex(c); break; }
      case "pause": s.pause(); break;
      case "resume": s.resume(); break;
      case "encoding": s.setEncoding("utf8"); break;
      case "write": ret = b ? s.write(buf(a), (e) => log.push(`${i}:cb ${err(e)}`)) : s.write(buf(a)); break;
      case "end": b ? s.end(a === null ? undefined : buf(a), (e) => log.push(`${i}:endcb ${err(e)}`)) : s.end(a === null ? undefined : buf(a)); break;
      case "cork": s.cork(); break;
      case "uncork": s.uncork(); break;
      case "destroy": s.destroy(a ? new Error(a) : undefined); break;
      case "ack": { const cb = pending.shift(); if (cb) cb(a ? new Error(a) : undefined); break; }
      case "pipe": s.pipe(slots[a].s, { end: b }); break;
      case "unpipe": a === null ? s.unpipe() : s.unpipe(slots[a].s); break;
      case "finished": finished(s, { ...(a === null ? {} : { readable: a }), ...(b === null ? {} : { writable: b }) }, (e) => log.push(`${i}:finished ${err(e)}`)); break;
      case "pipeline": try { pipeline(i.map((x) => slots[x].s), (e) => log.push(`pipeline ${err(e)}`)); } catch (e) { log.push(`pipeline threw ${err(e)}`); } break;
      case "tick": await new Promise((r) => setImmediate(r)); break;
      case "props": {
        const r = s._readableState && [s.readable, s.readableEnded, s.readableFlowing, s.readableLength, s.isPaused(), s.readableAborted, s.readableDidRead];
        const w = s._writableState && [s.writable, s.writableEnded, s.writableFinished, s.writableLength, s.writableNeedDrain];
        ret = JSON.stringify([s.destroyed, s.closed, err(s.errored), r ?? null, w ?? null]);
        break;
      }
    }
    if (ret !== undefined) log.push(`${op}=${ret}`);
  }
  for (let i = 0; i < 3; i++) await new Promise((r) => setImmediate(r));
  return log;
}

const word = () => pick(["a", "bc", "def", "ghij", "klmnop", "", "x!"].slice(0, rnd(6) === 0 ? 7 : 6));
function spec(kind) {
  const s = { kind };
  if (rnd(2)) s.hwm = pick([0, 1, 3, 5, 8]);
  if (rnd(8) === 0) s.object = true;
  if (rnd(8) === 0) s.noAuto = true;
  if (rnd(12) === 0) s.noClose = true;
  if (kind === "duplex" && rnd(4) === 0) s.noHalf = true;
  if (rnd(8) === 0) s.construct = pick(["ok", "error", "manual"]);
  if (rnd(8) === 0) s.destroy = pick(["tick", "swallow"]);
  if (["readable", "duplex"].includes(kind) && rnd(2)) { s.auto = Array.from({ length: rnd(6) }, () => pick(["a", "bc", "def", "", "ghij"])); s.readMode = pick(["sync", "tick"]); }
  if (kind !== "readable" && kind !== "pass") s.writeMode = pick(["sync", "tick", "manual"]);
  if (["writable", "duplex"].includes(kind)) { if (rnd(5) === 0) s.writev = true; if (rnd(4) === 0) s.final = pick(["ok", "error"]); }
  if (kind === "transform") { if (rnd(3) === 0) s.double = true; if (rnd(8) === 0) s.flushError = true; }
  if (kind === "pass") delete s.construct;
  return s;
}
const can = {
  readable: { r: true }, writable: { w: true }, duplex: { r: true, w: true }, transform: { r: true, w: true }, pass: { r: true, w: true }, pair: { r: true, w: true }
};
function program() {
  const shape = pick([["readable"], ["writable"], ["duplex"], ["transform"], ["pass"], ["pair"], ["readable", "writable"], ["readable", "transform", "writable"], ["pass", "pass"], ["readable", "writable", "writable"], ["duplex", "duplex"]]);
  const streams = shape.map(spec);
  if (shape[0] === "pair") { streams[0] = { kind: "pair", ...(rnd(2) ? { hwm: 4 } : {}) }; }
  const kinds = shape[0] === "pair" ? ["pair", "pair"] : shape;
  const ops = [];
  const n = 6 + rnd(18);
  if (rnd(3) === 0 && kinds.length > 1 && shape[0] !== "pair") ops.push(["pipeline", kinds.map((_, i) => i)]);
  for (let k = 0; k < n; k++) {
    const i = rnd(kinds.length);
    const { r, w } = can[kinds[i]];
    const at = rnd(100);
    if (at < 22) ops.push(["tick"]);
    else if (at < 38) ops.push(["on", i, pick(EVENTS.filter((e) => (r || !["data", "end", "readable", "pause", "resume"].includes(e)) && (w || !["drain", "finish", "pipe", "unpipe"].includes(e))))]);
    else if (at < 41) ops.push(["off", i, pick(["data", "readable"])]);
    else if (at < 47) ops.push(["props", i]);
    else if (at < 50) ops.push(["destroy", i, pick([null, "boom"])]);
    else if (at < 54) ops.push(["finished", i, pick([null, null, true, false]), pick([null, null, true, false])]);
    else if (at < 60) ops.push(["ack", i, rnd(6) ? null : "nack"]);
    else if (at < 64 && kinds.length > 1) { const j = i + 1; if (j < kinds.length && r && can[kinds[j]].w && kinds[0] !== "pair") ops.push([pick(["pipe", "pipe", "pipe", "unpipe"]), i, j, rnd(4) !== 0]); }
    else if (r && (at < 82 || !w)) ops.push(pick([["push", i, word()], ["push", i, word()], ["push", i, word()], ["push", i, rnd(3) ? word() : null], ["unshift", i, word()], ["read", i, pick([null, 0, 1, 3, 9])], ["read", i, null], ["pause", i], ["resume", i], ["resume", i], ...(streams[i]?.object ? [] : [["encoding", i]])]));
    else if (w) ops.push(pick([["write", i, word(), !!rnd(2)], ["write", i, word(), !!rnd(2)], ["write", i, word(), false], ["write", i, word(), false], ["end", i, rnd(2) ? word() : null, !!rnd(2)], ["cork", i], ["uncork", i]]));
  }
  return { streams, ops };
}

process.on("uncaughtException", (e) => { console.error(e); process.exit(1); });
const out = [];
const count = Number(process.argv[2] ?? 1500);
for (let i = 0; i < count; i++) {
  const p = program();
  out.push([p, await run(p)]);
}
writeFileSync(process.argv[3] ?? new URL("../golden/stream-programs.json", import.meta.url), out.map((x, i) => (i ? "," : "[") + JSON.stringify(x)).join("\n") + "]\n");
