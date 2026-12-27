// What node:net does in the scenarios of ../net.rs: node net.mjs > ../golden/net.json
import * as net from "node:net";
import { mkdtempSync, rmSync, writeFileSync, existsSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { once } from "node:events";

const dir = mkdtempSync(join(tmpdir(), "net-"));
const at = (n) => join(dir, n);
let port = 0;
const clean = (v) => JSON.parse(JSON.stringify(v).replaceAll(dir, "<dir>").replaceAll(new RegExp(`(?<=:)${port || "none"}\\b`, "g"), port ? '"<port>"' : "none").replaceAll(/:"<port>"(?=[^,}]*")/g, ":<port>"));
function shown(e) {
  const out = { name: e.name, message: e.message, code: e.code ?? null };
  for (const k of ["errno", "syscall", "address", "port"]) if (e[k] !== undefined) out[k] = e[k];
  if (e.errors) out.errors = e.errors.map((x) => x.message);
  return out;
}
const listenError = (o) =>
  new Promise((resolve) => {
    const s = net.createServer();
    s.once("error", (e) => resolve(shown(e)));
    try {
      s.listen(o, () => { s.close(); resolve("listening"); });
    } catch (e) { resolve(shown(e)); }
  });
const connectError = (o) =>
  new Promise((resolve) => {
    let s;
    try { s = net.connect(o); } catch (e) { return resolve(shown(e)); }
    const log = [];
    s.on("connect", () => { log.push("connect"); s.destroy(); });
    s.on("error", (e) => log.push(shown(e)));
    s.on("close", (had) => { log.push(["close", had]); resolve(log); });
  });

const out = {};
const long = `/tmp/${"x".repeat(120)}`;
writeFileSync(at("file"), "");
out.listenMissingDir = await listenError({ path: at("no/a.sock") });
out.listenTaken = await listenError({ path: at("file") });
out.listenLong = await listenError({ path: long });
out.listenForeign = await listenError({ port: 0, host: "8.8.8.8" });
out.connectMissing = await connectError(at("nope.sock"));
out.connectNotASocket = await connectError(at("file"));
out.connectLong = await connectError(long);
out.connectPortZero = await connectError({ port: 0, host: "127.0.0.1" });
{
  // A socket file whose server is gone.
  const s = net.createServer();
  s.listen(0, "127.0.0.1");
  await once(s, "listening");
  port = s.address().port;
  out.listenInUse = clean(await listenError({ port, host: "127.0.0.1" }));
  out.address = clean({ ...s.address(), listening: s.listening });
  s.close();
  await once(s, "close");
  out.afterClose = [s.address(), s.listening];
  out.closeTwice = await new Promise((r) => s.close((e) => r(shown(e))));
  out.connectRefused = clean(await connectError({ port, host: "127.0.0.1" }));
  out.connectRefusedBoth = clean(await connectError({ port, host: "localhost" , lookup: (h, o, cb) => cb(null, [{ address: "::1", family: 6 }, { address: "127.0.0.1", family: 4 }]) }));
  port = 0;
}
const mode = async (o, mask) => {
  const old = process.umask(mask);
  const s = net.createServer();
  s.listen(o);
  process.umask(old);
  await once(s, "listening");
  const m = statSync(o.path).mode & 0o777;
  const address = s.address();
  s.close();
  await once(s, "close");
  return clean([m, address, existsSync(o.path)]);
};
out.unixServer = [await mode({ path: at("m.sock") }, 0o177), await mode({ path: at("m.sock") }, 0o022)];

async function pair(serverOptions, clientOptions) {
  const s = net.createServer(serverOptions);
  s.listen(at("p.sock"));
  await once(s, "listening");
  const c = net.connect({ path: at("p.sock"), ...clientOptions });
  const [a] = await once(s, "connection");
  const log = [];
  for (const [n, x] of [["client", c], ["server", a]]) {
    let text = "";
    x.setEncoding("utf8");
    x.on("data", (d) => (text += d));
    x.on("end", () => log.push(`${n} end ${text}`));
    x.on("finish", () => log.push(`${n} finish`));
    x.on("error", (e) => log.push(`${n} error ${e.message}`));
    x.on("close", (had) => log.push(`${n} close ${had}`));
  }
  if (c.connecting) await once(c, "connect");
  return { s, c, a, log, both: () => Promise.all([c, a].map((x) => x.closed ? null : new Promise((r) => x.once("close", r)))) };
}
const states = (x) => [x.readyState, x.readable, x.writable, x.destroyed];
{
  const { s, c, a, log, both } = await pair({}, {});
  a.end("bye");
  const before = states(c);
  await both();
  out.serverEnds = [before, log.sort(), states(c), c.bytesRead, a.bytesWritten];
  s.close(); await once(s, "close");
}
{
  const { s, c, a, log, both } = await pair({ allowHalfOpen: true }, { allowHalfOpen: true });
  c.end("question");
  await once(a, "end");
  const mid = [states(c), states(a)];
  a.end("answer");
  await both();
  out.halfOpen = [mid, log.sort()];
  s.close(); await once(s, "close");
}
{
  // Writing to a peer that destroyed its end.
  const { s, c, a, log, both } = await pair({}, {});
  a.destroy();
  c.on("end", () => log.push(`wrote ${c.write("late", (e) => log.push(`callback ${e?.code ?? "ok"}`))}`));
  await both();
  out.writeAfterEnd = log.sort();
  s.close(); await once(s, "close");
}
{
  // close() waits for the open connections.
  const { s, c, log } = await pair({}, {});
  s.close(() => log.push("server closed"));
  const refused = await connectError(at("p.sock"));
  const during = [s.listening, clean(refused)];
  c.destroy();
  if (s._connections) await once(s, "close");
  out.closeWaits = [during, log.includes("server closed")];
}
{
  const { s, c, log, both } = await pair({}, { timeout: 30 });
  c.on("timeout", () => { log.push(`timeout ${c.destroyed}`); c.destroy(); });
  await both();
  out.timeout = log.sort();
  s.close(); await once(s, "close");
}
{
  const ac = new AbortController();
  const c = net.connect({ path: at("nope.sock"), signal: ac.signal });
  ac.abort(new Error("why"));
  const [e] = await once(c, "error").catch((e) => [e]);
  out.abort = shown(e);
}
out.badPort = (() => { try { net.connect({ port: 99999 }); } catch (e) { return shown(e); } })();
rmSync(dir, { recursive: true });
process.stdout.write(`${JSON.stringify(out, null, 1).replaceAll(dir, "<dir>")}\n`);
