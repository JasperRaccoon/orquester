// Iterators, Readable.from, abort signals and StringDecoder on real Node, for the cases of the same name in stream_test.rs.
import { finished, pipeline } from "node:stream/promises";
import { Duplex, PassThrough, Readable, Transform, Writable, duplexPair } from "node:stream";
import { StringDecoder } from "node:string_decoder";
import { writeFileSync } from "node:fs";

const err = (e) => (e ? `${e.name}/${e.code ?? "-"}/${e.message}` : "ok");
const settle = async () => { for (let i = 0; i < 4; i++) await new Promise(setImmediate); };
const manual = () => new Readable({ read() {} });
const watch = (s, log) => { s.on("error", (e) => log.push(`error ${err(e)}`)); s.on("close", () => log.push("close")); s.on("end", () => log.push("end")); };
const state = (s) => `${s.destroyed} ${err(s.errored)} ${s.readableLength}`;

const cases = {
  async iterate(log) {
    const r = Readable.from(["a", "bc", "def"], { objectMode: false });
    watch(r, log);
    for await (const c of r) log.push(`got ${c}`);
    log.push(state(r));
  },
  async iterate_break(log) {
    const r = Readable.from(["a", "bc", "def"], { objectMode: false });
    watch(r, log);
    for await (const c of r) { log.push(`got ${c}`); break; }
    log.push(state(r));
  },
  async iterate_keep(log) {
    const r = manual();
    watch(r, log);
    r.push("one");
    for await (const c of r.iterator({ destroyOnReturn: false })) { log.push(`got ${c}`); break; }
    log.push(state(r));
    r.push("two"); r.push(null);
    for await (const c of r) log.push(`got ${c}`);
    log.push(state(r));
  },
  async iterate_error(log) {
    const r = manual();
    watch(r, log);
    r.push("one");
    setImmediate(() => r.destroy(new Error("boom")));
    try { for await (const c of r) log.push(`got ${c}`); } catch (e) { log.push(`threw ${err(e)}`); }
  },
  async iterate_closed(log) {
    const r = manual();
    watch(r, log);
    r.push("one");
    r.destroy();
    try { for await (const c of r) log.push(`got ${c}`); } catch (e) { log.push(`threw ${err(e)}`); }
  },
  async iterate_after_end(log) {
    const r = manual();
    watch(r, log);
    r.push(null);
    r.resume();
    await settle();
    for await (const c of r) log.push(`got ${c}`);
    log.push("over");
  },
  async from_failing(log) {
    const r = Readable.from((function* () { yield "a"; throw new Error("source"); })(), { objectMode: false });
    watch(r, log);
    try { for await (const c of r) log.push(`got ${c}`); } catch (e) { log.push(`threw ${err(e)}`); }
  },
  async pipeline_abort(log) {
    const ac = new AbortController();
    const [a, b] = [manual(), new PassThrough()];
    watch(a, log); b.on("error", (e) => log.push(`b ${err(e)}`));
    const p = pipeline(a, b, { signal: ac.signal });
    a.push("x");
    await settle();
    ac.abort(new Error("stop"));
    await p.catch((e) => log.push(`threw ${err(e)} ${err(e.cause)}`));
  },
  async pipeline_aborted_before(log) {
    const [a, b] = [manual(), new PassThrough()];
    watch(a, log); b.on("error", (e) => log.push(`b ${err(e)}`));
    await pipeline(a, b, { signal: AbortSignal.abort(new Error("stop")) }).catch((e) => log.push(`threw ${err(e)} ${err(e.cause)}`));
  },
  async finished_abort(log) {
    const ac = new AbortController();
    const r = manual();
    const p = finished(r, { signal: ac.signal });
    ac.abort(new Error("stop"));
    await p.catch((e) => log.push(`threw ${err(e)} ${err(e.cause)}`));
    log.push(state(r));
  },
  async option_signal(log) {
    const ac = new AbortController();
    const r = new Readable({ read() {}, signal: ac.signal });
    watch(r, log);
    ac.abort(new Error("stop"));
    await settle();
    log.push(`${state(r)} ${err(r.errored.cause)}`);
  },
  async encoding(log) {
    const r = manual();
    r.push(Buffer.from([0xe2, 0x82]));
    r.setEncoding("utf8");
    r.on("data", (s) => log.push(`${s} ${s.length}`));
    for (const part of [[0xac, 0x61, 0xf0], [0x9f, 0x98], [0x80], [0xc3]]) r.push(Buffer.from(part));
    r.push(null);
    await settle();
  },
  async collect_failing(log) {
    const r = manual();
    r.push("x");
    setImmediate(() => r.destroy(Object.assign(new Error("reset"), { code: "ECONNRESET" })));
    try { await r.toArray(); } catch (e) { log.push(`threw ${err(e)}`); }
  },
  async pair(log) {
    const [a, b] = duplexPair();
    b.setEncoding("utf8");
    b.on("data", (d) => log.push(`b ${d}`)); b.on("end", () => log.push("b end"));
    a.on("data", (d) => log.push(`a ${d}`)); a.on("end", () => log.push("a end"));
    a.on("close", () => log.push("a close")); b.on("close", () => log.push("b close"));
    a.write("hi"); b.write("yo"); a.end("bye");
    await settle();
    b.end();
    await settle();
  },
  async transform_lines(log) {
    let held = "";
    const lines = new Transform({
      transform(c, _e, done) { held += c; const at = held.lastIndexOf("\n"); if (at < 0) return done(); const out = held.slice(0, at + 1); held = held.slice(at + 1); done(null, out); },
      flush(done) { done(null, held ? `${held}.` : null); },
    });
    await pipeline(Readable.from(["a\nb", "c\nd", "e"], { objectMode: false }), lines, new Writable({ write(c, _e, done) { log.push(JSON.stringify(String(c))); done(); } }));
    log.push("done");
  },
};

const out = {};
for (const [name, run] of Object.entries(cases)) {
  const log = [];
  await run(log);
  await settle();
  out[name] = log;
}

let seed = 77;
const rnd = (n) => (seed = (seed * 48271) % 2147483647) % n;
const pieces = ["a", "é", "€", "😀", "\u{10ffff}", "\ufeff"].map((s) => [...Buffer.from(s)]);
pieces.push([0x80], [0xc3], [0xff], [0xe2, 0x82], [0xf0, 0x9f], [0xed, 0xa0, 0x80], [0xc0, 0xaf], [0xf0, 0x9f, 0x98], [0xf5], [0xe0, 0x80], [0xf4, 0x90, 0x80, 0x80]);
const decoder = [];
for (let i = 0; i < 3000; i++) {
  const bytes = Buffer.from(Array.from({ length: 1 + rnd(8) }, () => pieces[rnd(pieces.length)]).flat());
  const d = new StringDecoder("utf8");
  const parts = [], got = [];
  for (let at = 0; at < bytes.length;) { const n = 1 + rnd(5); const part = bytes.subarray(at, at + n); parts.push(part.toString("hex")); got.push(d.write(part)); at += n; }
  got.push(d.end());
  decoder.push([parts, got]);
}
writeFileSync(new URL("../golden/stream-scenarios.json", import.meta.url), JSON.stringify(out, null, 1) + "\n");
writeFileSync(new URL("../golden/string-decoder.json", import.meta.url), decoder.map((x, i) => (i ? "," : "[") + JSON.stringify(x)).join("\n") + "]\n");
