// Random uses of fs.ReadStream and fs.WriteStream, run on Node: node fs-streams.mjs [count] [output] [seed]
import fs from "node:fs";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";

let seed = Number(process.argv[4] ?? 5);
const rnd = (n) => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return (seed >>> 8) % n; };
const pick = (a) => a[rnd(a.length)];
const maybe = (n, f) => (rnd(n) ? undefined : f());

function scenario() {
  const read = rnd(2) === 0;
  const s = { read, via: pick(["path", "path", "fd", "handle"]), o: {} };
  s.path = read ? pick(["text", "text", "text", "text", "empty", "missing", "dir"]) : pick(["new", "new", "new", "text", "missing/x", "dir"]);
  if (s.via !== "path") s.path = pick(["text", "text", "empty", ...(read ? ["dir"] : [])]);
  s.o.start = maybe(2, () => pick([0, 5, 100, 199, 200, 10000]));
  if (read) s.o.end = maybe(2, () => pick([0, 9, 50, 198, 199, 99999]));
  s.o.highWaterMark = maybe(2, () => pick([7, 33, 64, 200]));
  // Node throws this one.
  if (s.o.end < s.o.start) s.o.end = undefined;
  if (read) s.o.encoding = maybe(3, () => "utf8");
  else s.o.flags = maybe(2, () => pick(["w", "a", "wx", "r+"])), s.o.mode = maybe(3, () => 0o600), s.o.flush = maybe(5, () => true);
  s.o.autoClose = maybe(4, () => false);
  s.o.emitClose = maybe(6, () => false);
  if (!read) { s.chunks = Array.from({ length: rnd(5) }, () => pick([0, 1, 10, 40, 90])); s.last = pick(["end", "end", "end", "endWith", "close", "none"]); }
  s.acts = Array.from({ length: pick([0, 0, 1, 1, 2]) }, () => [
    pick(read ? ["now", "ready", "data", "data", "end", "close", "error"] : ["now", "ready", "cb", "cb", "drain", "finish", "close", "error"]), rnd(3),
    pick(["destroy", "destroyErr", "close", "abort", "handleClose", "again", read ? "pause" : "write"])]);
  if (s.acts.some((a) => a[2] === "abort")) s.o.signal = true;
  return s;
}

async function run(dir, s) {
  const path = `${dir}/${s.path}`, log = [], seen = {};
  fs.writeFileSync(`${dir}/text`, "añb€c🙂".repeat(17));
  fs.writeFileSync(`${dir}/empty`, "");
  fs.mkdirSync(`${dir}/dir`);
  // How handle.close() ended: before or after the stream's own `close` is no matter.
  let over = false, closed = null;
  const say = (e, ...more) => {
    if (over) return;
    log.push([e, ...more]);
    const n = (seen[e] ?? 0); seen[e] = n + 1;
    for (const [on, nth, act] of s.acts) if (on === e && nth === n) doIt(act);
  };
  const told = (e) => (e ? [e.name, e.code ?? null, e.message.replaceAll(dir, "$")] : [null]);
  let handle = null, fd = null;
  const abort = new AbortController(), o = { ...s.o };
  if (o.signal) o.signal = abort.signal;
  if (s.via === "handle") { handle = await fs.promises.open(path, s.path === "dir" ? "r" : "r+"); handle.on("close", () => say("handle")); }
  if (s.via === "fd") fd = o.fd = fs.openSync(path, s.path === "dir" ? "r" : "r+");
  const make = s.read ? "createReadStream" : "createWriteStream";
  const st = handle ? handle[make](o) : fs[make](s.via === "fd" ? "" : path, o);
  const doIt = (act) => {
    log.push([`do ${act}`]);
    if (act === "destroy") st.destroy();
    else if (act === "destroyErr") st.destroy(new Error("mine"));
    else if (act === "close") st.close();
    else if (act === "abort") abort.abort();
    else if (act === "handleClose") void handle?.close().then(() => closed = ["closed"], (e) => closed = ["closed", ...told(e)]);
    else if (act === "pause") { st.pause(); setImmediate(() => st.resume()); }
    else if (act === "write") st.write("late", (e) => say("late", ...told(e)));
    else if (s.read) st.read(3); else st.end();
  };
  st.on("open", (n) => say("open", n === st.fd));
  st.on("ready", () => say("ready"));
  st.on("error", (e) => say("error", ...told(e)));
  st.on("close", () => say("close"));
  if (s.read) {
    st.on("data", (d) => say("data", typeof d === "string" ? d : d.toString("hex")));
    st.on("end", () => say("end"));
  } else {
    st.on("finish", () => say("finish"));
    st.on("drain", () => say("drain"));
    s.chunks.forEach((n, i) => log.push(["write", st.write(String.fromCharCode(65 + i).repeat(n), (e) => say("cb", ...told(e)))]));
  }
  say("now");
  if (s.last === "end") st.end(); else if (s.last === "endWith") st.end("last"); else if (s.last === "close") st.close();
  await new Promise((r) => setTimeout(r, 120));
  log.push(["left", st.fd === null, st.pending, st.destroyed, st.closed, s.read ? st.bytesRead : st.bytesWritten, handle ? handle.fd === -1 : null, closed]);
  over = true;
  if (fd !== null && st.fd !== null) fs.closeSync(fd);
  // Never over for a handle whose stream was told to leave it open.
  handle?.close().catch(() => {});
  const f = ["dir", "missing/x"].includes(s.path) || !fs.existsSync(path) ? null : fs.statSync(path);
  log.push(["file", f && (f.mode & 0o777).toString(8), f && fs.readFileSync(path).toString("latin1").slice(-60), f && f.size]);
  return log;
}

process.on("unhandledRejection", () => {});
const base = fs.mkdtempSync(`${tmpdir()}/rt-fs-oracle-`), out = [];
for (let i = 0, n = Number(process.argv[2] ?? 500); i < n; ) {
  const batch = [];
  for (; i < n && batch.length < 40; i++) {
    const s = JSON.parse(JSON.stringify(scenario())), dir = `${base}/${i}`;
    fs.mkdirSync(dir);
    batch.push(run(dir, s).then((log) => [s, log]));
  }
  out.push(...await Promise.all(batch));
}
fs.rmSync(base, { recursive: true });
fs.writeFileSync(process.argv[3] ?? fileURLToPath(new URL("../golden/fs-streams.json", import.meta.url)), JSON.stringify(out).replaceAll("],[{", "],\n[{") + "\n");
