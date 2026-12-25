// What fs.watch tells about random changes, run on Node: node fs-watch.mjs [count] [output] [seed]
import fs from "node:fs";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";

let seed = Number(process.argv[4] ?? 5);
const rnd = (n) => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return (seed >>> 8) % n; };
const pick = (a) => a[rnd(a.length)];
const PATHS = ["a", "a", "b", "d", "d", "d/f", "d/f", "d/g", "d/e", "d/e/x", "d/e/x", "n", "n/m", "é"];
const OPS = ["write", "write", "write", "append", "append", "unlink", "mkdir", "mkdirp", "rmdir", "rm", "rename", "rename", "symlink", "chmod", "utimes", "watch", "close"];

function scenario() {
  const watch = () => [pick(["", "", "", "", "d", "d", "d/", "a", "d/f", "missing", "l"]), rnd(3) > 0];
  const op = () => {
    const name = pick(OPS);
    if (name === "watch") return [name, ...watch()];
    return [name, pick(PATHS), ...(name === "rename" ? [pick(PATHS)] : name === "symlink" ? [pick(["a", "d", "d/e", "nothing"])] : [])];
  };
  return [["watch", ...watch()], ...Array.from({ length: 2 + rnd(6) }, () => (rnd(3) ? [op()] : [op(), op(), op()])).flatMap((group) => [...group, ["wait"]])];
}

async function run(root, ops) {
  fs.mkdirSync(`${root}/d/e`, { recursive: true });
  for (const f of ["a", "d/f", "d/e/x"]) fs.writeFileSync(`${root}/${f}`, f);
  fs.symlinkSync("d", `${root}/l`);
  const log = [];
  logs.set(root, log);
  const watchers = [], full = (p) => (p ? `${root}/${p}` : root);
  for (const [op, x, y] of ops) {
    const f = x === undefined ? "" : full(x);
    let done = null;
    try {
      if (op === "write") fs.writeFileSync(f, "text");
      else if (op === "append") fs.appendFileSync(f, "more");
      else if (op === "unlink") fs.unlinkSync(f);
      else if (op === "mkdir") fs.mkdirSync(f);
      else if (op === "mkdirp") fs.mkdirSync(`${f}/p/q`, { recursive: true });
      else if (op === "rmdir") fs.rmdirSync(f);
      else if (op === "rm") fs.rmSync(f, { recursive: true, force: true });
      else if (op === "rename") fs.renameSync(f, full(y));
      else if (op === "symlink") fs.symlinkSync(y, f);
      else if (op === "chmod") fs.chmodSync(f, 0o750);
      else if (op === "utimes") fs.utimesSync(f, 1, 1);
      else if (op === "wait") await new Promise((r) => setTimeout(r, 40));
      else if (op === "close") {
        const w = watchers.findLast((w) => !w.over);
        if (w) { w.over = true; w.close(); }
      } else {
        const n = watchers.length;
        const w = fs.watch(f, { recursive: y }, (type, name) => log.push([n, type, name]));
        w.on("close", () => log.push([n, "close"]));
        w.on("error", (e) => log.push([n, "error", e.message.replaceAll(root, "$")]));
        watchers.push(w);
      }
    } catch (e) { done = op === "watch" ? [e.code, e.message, e.syscall, e.path, e.filename, e.errno].map((v) => (typeof v === "string" ? v.replaceAll(root, "$") : v ?? null)) : e.code; }
    log.push([`${op}:`, done]);
  }
  for (const w of watchers) if (!w.over) { w.over = true; w.close(); }
  await new Promise((r) => setTimeout(r, 40));
  return log;
}

// Node's recursive watch throws out of its callbacks when something goes away under it.
const logs = new Map();
process.on("uncaughtException", (e) => {
  for (const [root, log] of logs) if (e.path?.startsWith(`${root}/`)) return log.push(["uncaught", e.message.replaceAll(root, "$")]);
  throw e;
});
const base = fs.mkdtempSync(`${tmpdir()}/rt-fs-oracle-`), out = [];
for (let i = 0, n = Number(process.argv[2] ?? 300); i < n; ) {
  const batch = [];
  for (; i < n && batch.length < 30; i++) {
    const ops = scenario(), root = `${base}/${i}`;
    batch.push(run(root, ops).then((log) => [ops, log]));
  }
  out.push(...await Promise.all(batch));
}
fs.rmSync(base, { recursive: true });
fs.writeFileSync(process.argv[3] ?? fileURLToPath(new URL("../golden/fs-watch.json", import.meta.url)), JSON.stringify(out).replaceAll("]]],[[", "]]],\n[[") + "\n");
