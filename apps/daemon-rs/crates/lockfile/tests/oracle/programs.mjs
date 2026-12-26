// Programs over proper-lockfile itself, on a clock and a file system of their own: `node programs.mjs >
// ../golden/programs.json`, or `node programs.mjs <count> <seed>`. Every fs call and every outcome is noted with its
// time; tests/golden.rs runs the same programs.
import { createRequire } from "node:module";
const require = createRequire(new URL("../../../../../daemon/package.json", import.meta.url));
const real = { setTimeout, clearTimeout };
const NOW = 1_700_000_000_250;
let now = NOW, queue = [], order = 0;
globalThis.Date = class extends Date { constructor(...a) { a.length ? super(...a) : super(now); } static now() { return now; } };
globalThis.setTimeout = (f, ms, ...args) => {
  ms = ms >= 1 && ms <= 2 ** 31 - 1 ? Math.trunc(ms) : 1;
  const timer = { at: now + ms, order: order++, f: () => f(...args), unref: () => timer };
  queue.push(timer);
  return timer;
};
globalThis.clearTimeout = (t) => { queue = queue.filter((q) => q !== t); };
const lockfile = require("proper-lockfile");
const settle = () => new Promise((r) => setImmediate(r));

const [count = 260, seed = 1] = process.argv.slice(2).map(Number);
let s = seed;
const r = () => { s = (s + 0x6d2b79f5) >>> 0; let t = s; t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32; };
const int = (n) => Math.floor(r() * n);
const pick = (...a) => a[int(a.length)];
const maybe = (p, f) => (r() < p ? f() : undefined);
const clean = (o) => Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined));

const FILES = ["/w/a", "/w/a", "/w/a", "/w/b", "/w/link", "/w/none", "/w/../w/a", "/w/b/"];
const LINKS = { "/w/a": "/w/a", "/w/b": "/w/b", "/w/link": "/w/a", "/w/../w/a": "/w/a", "/w/b/": "/w/b" };
const place = () => clean({ realpath: maybe(0.4, () => pick(true, false, false)), lockfilePath: maybe(0.15, () => pick("/w/x.lock", "/w/a.lock", "")) });
const retries = () => pick(
  0, 1, 3, 5, { retries: 20, minTimeout: 50, maxTimeout: 500 }, { retries: 3, factor: 1.5, minTimeout: 33 }, { retries: 2, minTimeout: 900, maxTimeout: 1000 }, { minTimeout: 7, maxTimeout: 300 },
  { retries: 2, minTimeout: 100, forever: true, maxRetryTime: 5000 }, { retries: 0, forever: true, minTimeout: 700, maxRetryTime: 2500 }, { retries: 4, minTimeout: 200, maxRetryTime: 500 }, { retries: 2, maxTimeout: 10 }, { retries: 3, minTimeout: 400, factor: 0.5 },
);
const locking = () => clean({ ...place(), stale: maybe(0.6, () => pick(0, 100, 2000, 3001, 5000, 10000, 60000, -1)), update: maybe(0.35, () => pick(0, 500, 1000, 1500, 5000, 99999)), retries: maybe(0.6, retries), quiet: maybe(0.8, () => true) });
const step = (id) => {
  const k = r();
  if (k < 0.4) return { do: "lock", id, file: pick(...FILES), options: locking() };
  if (k < 0.62) return { do: "release", id: int(id + 1) };
  if (k < 0.7) return { do: "unlock", file: pick(...FILES), options: place() };
  if (k < 0.82) return { do: "check", file: pick(...FILES), options: clean({ ...place(), stale: maybe(0.5, () => pick(0, 2500, 8000)) }) };
  return { do: pick("mkdir", "rmdir", "touch"), path: pick("/w/a.lock", "/w/a.lock", "/w/b.lock", "/w/x.lock"), age: pick(0, 1, 1999, 2500, 9000, 30000) };
};
const program = () => {
  let at = 0;
  const steps = Array.from({ length: 1 + int(9) }, (_, id) => ({ at: (at += 11 + pick(int(40), int(1500), int(12000))), ...step(id) }));
  return {
    coarse: r() < 0.25, latency: pick(0, 0, 1, 3),
    faults: Array.from({ length: pick(0, 0, 1, 2, 3) }, () => ({ op: pick("mkdir", "stat", "stat", "rmdir", "utimes", "utimes", "realpath"), call: int(8), code: pick("ENOENT", "EACCES", "EIO", "ENOTEMPTY") })),
    steps, end: at + pick(100, 15000, 40000),
  };
};
const TEXT = { ENOENT: "no such file or directory", EACCES: "permission denied", EIO: "i/o error", ENOTEMPTY: "directory not empty", EEXIST: "file already exists" };

async function run({ coarse, latency, faults, steps, end }) {
  now = NOW; queue = [];
  const log = [], dirs = new Map(), calls = {}, releases = [];
  const note = (...what) => log.push([now - NOW, ...what]);
  const failure = (e) => ({ error: [e.name, e.message, e.code ?? null, e.file ?? null] });
  const call = (op, path, extra, act) => {
    const done = () => {
      calls[op] = (calls[op] ?? 0) + 1;
      let code = faults.find((f) => f.op === op && f.call === calls[op] - 1)?.code, value;
      if (!code) { value = act(); if (typeof value === "string" && value[0] === "!") code = value.slice(1); }
      note(op, path, extra, code ?? "ok");
      return code ? [Object.assign(new Error(`${code}: ${TEXT[code]}, ${op} '${path}'`), { code })] : [null, value];
    };
    return (callback) => {
      const answer = done();
      if (latency) setTimeout(() => callback(...answer), latency);
      else callback(...answer);
    };
  };
  const keep = (ms) => (coarse ? Math.floor(ms / 1000) * 1000 : ms);
  const fs = {
    mkdir: (p, cb) => call("mkdir", p, null, () => (dirs.has(p) ? "!EEXIST" : void dirs.set(p, keep(now))))(cb),
    rmdir: (p, cb) => call("rmdir", p, null, () => (dirs.delete(p) ? undefined : "!ENOENT"))(cb),
    stat: (p, cb) => call("stat", p, null, () => (dirs.has(p) ? { mtime: new Date(dirs.get(p)) } : "!ENOENT"))(cb),
    utimes: (p, a, m, cb) => call("utimes", p, m.getTime() - NOW, () => (dirs.has(p) ? void dirs.set(p, keep(m.getTime())) : "!ENOENT"))(cb),
    realpath: (p, cb) => call("realpath", p, null, () => LINKS[p] ?? "!ENOENT")(cb),
  };
  const told = (what, promise) => promise.then((v) => note(what, v ?? null), (e) => note(what, failure(e)));
  for (const step of steps) setTimeout(() => {
    const { quiet, ...options } = { ...step.options, fs };
    if (quiet) options.onCompromised = (e) => note(`compromised ${step.id}`, failure(e));
    if (step.do === "lock") told(`lock ${step.id}`, lockfile.lock(step.file, options).then((release) => { releases[step.id] = release; return "held"; }));
    if (step.do === "release" && releases[step.id]) told(`release ${step.id}`, releases[step.id]());
    if (step.do === "unlock") told(`unlock ${step.file}`, lockfile.unlock(step.file, options));
    if (step.do === "check") told(`check ${step.file}`, lockfile.check(step.file, options));
    if (step.do === "mkdir") dirs.set(step.path, keep(now - step.age));
    if (step.do === "rmdir") dirs.delete(step.path);
    if (step.do === "touch" && dirs.has(step.path)) dirs.set(step.path, keep(now - step.age));
  }, step.at);
  for (;;) {
    await settle();
    queue.sort((a, b) => a.at - b.at || a.order - b.order);
    if (!queue.length || queue[0].at > NOW + end) break;
    const next = queue.shift();
    now = next.at;
    try { next.f(); } catch (e) { note("uncaught", failure(e)); }
  }
  // Nothing held stays for the next program.
  for (const file of ["/w/a", "/w/b", "/w/link", "/w/none"]) await new Promise((done) => { lockfile.unlock(file, { fs: { ...fs, rmdir: (_, cb) => cb(null) }, realpath: false }).then(done, done); });
  return log;
}
const out = [];
for (let i = 0; i < count; i++) { const p = program(); out.push([p, await run(p)]); }
process.stdout.write(`[\n${out.map((x) => JSON.stringify(x)).join(",\n")}\n]\n`);
process.exit();
