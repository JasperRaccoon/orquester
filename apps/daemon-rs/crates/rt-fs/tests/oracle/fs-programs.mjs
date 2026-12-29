// Random programs over a small directory, run against real node:fs. Each golden entry is [ops, log]; fs_test.rs runs
// the same ops on the port and compares every result, every error field and what is left on disk.
// Arguments, all optional: how many, where to (RT_FS_PROGRAMS makes the test read it), seed.
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import p from "node:fs/promises";
import { tmpdir } from "node:os";
import { writeFileSync } from "node:fs";

process.umask(0o022);
let seed = Number(process.argv[4] ?? 0x2545f491);
const rnd = (n) => { seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5; seed >>>= 0; return seed % n; };
const pick = (a) => a[rnd(a.length)];
const C = fs.constants;
const FLAGS = ["r", "r+", "w", "wx", "w+", "a", "a+", "ax", "nope", C.O_RDONLY | C.O_NOFOLLOW | C.O_NONBLOCK, C.O_RDWR | C.O_CREAT | C.O_EXCL, C.O_RDONLY | C.O_DIRECTORY];
// A leading "!" marks a path used as it is, not below the root.
const PATHS = ["a", "a", "b", "b", "c", "d", "a/b", "a/b", "d/e", "d/e/f", "a/b/c", "b/a", "a/", "a/b/", "d//e", "./a", "a/../b", "é ü", "d/é ü"];
const ODD = ["!", "!a\0b", "!it's\0\"x\"", "!\n\\\0\x1b", "n".repeat(300), "a/b/c/d/e/f"];
const path = () => (rnd(25) ? pick(PATHS) : pick(ODD));
const data = () => pick(["", "x", "héllo", "line\n".repeat(rnd(9)), "\ufeffbom", { b64: "/wD+gOKC" }, "z".repeat(70000)]);

function program() {
  const ops = [["p", "mkdir", "a", {}], ["p", "writeFile", "b", "bee"]];
  if (rnd(2)) ops.push(["p", "mkdir", "d/e", { recursive: true }], ["s", "writeFile", "d/e/f", "eff"]);
  const open = { p: 0, s: 0 };
  for (let k = 4 + rnd(16); k > 0; k--) {
    const api = pick(["p", "p", "s"]);
    const at = rnd(100);
    if (at < 8) ops.push([api, "writeFile", path(), data(), pick([{}, {}, { mode: 0o600 }, { flag: "wx" }, { flag: "a" }, { flag: "r+" }, { flush: true }])]);
    else if (at < 11) ops.push([api, "appendFile", path(), data(), pick([{}, { mode: 0o600 }])]);
    else if (at < 17) ops.push([api, "readFile", path(), pick([null, "utf8", "latin1"])]);
    else if (at < 26) ops.push([api, "mkdir", path(), pick([{}, { recursive: true }, { recursive: true }, { mode: 0o700 }, { recursive: true, mode: 0o750 }])]);
    else if (at < 32) ops.push([api, "rm", path(), pick([{}, { force: true }, { recursive: true }, { recursive: true, force: true }, { recursive: true, force: true, maxRetries: 1, retryDelay: 1 }])]);
    else if (at < 34) ops.push([api, "rmdir", path()]);
    else if (at < 36) ops.push([api, "unlink", path()]);
    else if (at < 41) ops.push([api, "rename", path(), path()]);
    else if (at < 46) ops.push([api, "copyFile", path(), path(), pick([0, 0, C.COPYFILE_EXCL, C.COPYFILE_FICLONE])]);
    else if (at < 53) ops.push(["p", "cp", path(), path(), pick([{}, { recursive: true }, { recursive: true }, { recursive: true, errorOnExist: true, force: false, verbatimSymlinks: true }, { recursive: true, force: false }, { recursive: true, preserveTimestamps: true }, { recursive: true, dereference: true }, { dereference: true, verbatimSymlinks: true }])]);
    else if (at < 61) ops.push([api, pick(["stat", "lstat"]), path()]);
    else if (at < 63) ops.push(["s", pick(["statOpt", "lstatOpt"]), path()]);
    else if (at < 65) ops.push([api, "access", path(), pick([0, C.R_OK, C.W_OK, C.X_OK])]);
    else if (at < 66) ops.push(["s", "exists", path()]);
    else if (at < 71) {
      const types = !!rnd(2), recursive = !!rnd(2);
      // The port has the two together as a promise only.
      ops.push([types && recursive ? "p" : api, "readdir", pick(["", "", path()]), types, recursive]);
    }
    else if (at < 74) {
      const p = path();
      // The empty path is the working directory, which is not the same for the test.
      ops.push([api, "realpath", p === "!" ? "a" : p]);
    }
    else if (at < 76) ops.push([api, "readlink", path()]);
    else if (at < 82) ops.push([api, "symlink", pick(["a", "b", "c", "d/e", "missing", "é ü"]), path()]);
    else if (at < 84) ops.push([api, "link", path(), path()]);
    else if (at < 86) ops.push([api, "chmod", path(), pick([0o644, 0o600, 0o755, 0o700, 0o444, 0o4755])]);
    else if (at < 89) ops.push([api, "utimes", path(), pick([0, 1.5, 1700000000.123456, 1234567890.987654321, { date: 1700000000123 }, { date: -1500 }])]);
    else if (at < 90) ops.push([api, "truncate", path(), pick([0, 2, 10, -3])]);
    else if (at < 92) ops.push([api, "mkdtemp", path()]);
    else if (at < 93) ops.push(["p", "opendir", path()]);
    else if (open[api] === 0 || at < 95) { ops.push([api, "open", path(), pick(FLAGS), pick([0o666, 0o600])]); open[api]++; }
    if (open[api] && rnd(2)) for (let n = rnd(3); n >= 0; n--) ops.push([api, pick(["hRead", "hRead", "hWrite", "hWrite", "hReadFile", "hWriteFile", "hStat", "hTruncate", "hChmod", "hUtimes", "hSync", "hClose"]), rnd(open[api]), rnd(6), pick([null, null, 0, 2]), rnd(5) ? "wrt" : ""]);
  }
  return ops;
}

const kind = (s) => ["isFile", "isDirectory", "isSymbolicLink", "isFIFO", "isSocket"].find((k) => s[k]()) ?? "other";
const stats = (s) => (s === undefined ? null : [kind(s), s.mode.toString(8), ...(s.isDirectory() ? [] : [s.isSymbolicLink() ? 0 : s.size, s.nlink])]);
const bytes = (d) => (typeof d === "string" ? d : Buffer.from(d.b64, "base64"));
const time = (t) => (typeof t === "object" ? new Date(t.date) : t);

async function run(root, ops) {
  const log = [], handles = [], fds = [];
  const full = (x) => (x.startsWith("!") ? x.slice(1) : `${root}/${x}`);
  const close = async () => { for (const h of handles) await h.close(); for (const fd of fds) if (fd !== null) fs.closeSync(fd); };
  const norm = (x) => JSON.parse(JSON.stringify(x ?? null).replaceAll(root, "$"));
  const dir = (list, types) => (types ? list.map((e) => [e.parentPath, e.name, ["isFile", "isDirectory", "isSymbolicLink"].find((k) => e[k]())]) : list);
  for (const [api, op, x, y, z, w] of ops) {
    const f = api === "p" ? p : new Proxy(fs, { get: (t, k) => t[`${String(k)}Sync`] });
    const go = async () => {
      switch (op) {
        case "writeFile": case "appendFile": return f[op](full(x), bytes(y), z);
        case "readFile": { const r = await f.readFile(full(x), y ?? undefined); return y ? r : r.toString("hex"); }
        case "mkdir": case "rm": return f[op](full(x), y);
        case "rename": case "link": return f[op](full(x), full(y));
        case "copyFile": case "cp": return f[op](full(x), full(y), z);
        case "stat": case "lstat": return stats(await f[op](full(x)));
        case "statOpt": case "lstatOpt": return stats(fs[`${op.slice(0, -3)}Sync`](full(x), { throwIfNoEntry: false }));
        case "exists": return fs.existsSync(full(x));
        case "access": case "chmod": case "truncate": return f[op](full(x), y);
        case "readdir": return dir(await f.readdir(full(x), { withFileTypes: y, recursive: z }), y);
        case "symlink": return f.symlink(x, full(y));
        case "utimes": { await f.utimes(full(x), time(y), time(y)); const s = fs.statSync(full(x)); return [s.mtimeMs, s.atimeMs, s.mtime.getTime()]; }
        case "mkdtemp": { const r = await f.mkdtemp(full(x)); fs.rmdirSync(r); return [r.slice(0, -6), r.length - full(x).length]; }
        case "opendir": { const d = await p.opendir(full(x)); const all = []; for await (const e of d) all.push(e.name); await d.close().catch((e) => all.push(`~${e.code}: ${e.message}`)); return all.sort(); }
        case "open": { const h = await f.open(full(x), y, z); if (api === "p") handles.push(h); else fds.push(h); return typeof h; }
      }
      if (!op.startsWith("h")) return f[op](full(x));
      const [len, pos, text] = [y, z, w], buf = Buffer.alloc(len);
      if (api === "p") {
        const h = handles[x];
        if (!h) return "none";
        switch (op) {
          case "hRead": return [(await h.read(buf, 0, len, pos)).bytesRead, buf.toString("hex")];
          case "hWrite": return (await h.write(Buffer.from(text), 0, text.length, pos)).bytesWritten;
          case "hReadFile": return (await h.readFile()).toString("hex");
          case "hWriteFile": return h.writeFile(text);
          case "hStat": return stats(await h.stat());
          case "hTruncate": return h.truncate(len);
          case "hChmod": return h.chmod(0o640);
          case "hUtimes": await h.utimes(len, len); return (await h.stat()).mtimeMs;
          case "hSync": return h.sync();
          case "hClose": return h.close();
        }
      }
      const fd = fds[x];
      if (fd === undefined || fd === null) return "none";
      switch (op) {
        case "hRead": return [fs.readSync(fd, buf, 0, len, pos), buf.toString("hex")];
        case "hWrite": return fs.writeSync(fd, Buffer.from(text), 0, text.length, pos);
        case "hReadFile": return fs.readFileSync(fd).toString("hex");
        case "hWriteFile": return fs.writeFileSync(fd, text);
        case "hStat": return stats(fs.fstatSync(fd));
        case "hTruncate": return fs.ftruncateSync(fd, len);
        case "hChmod": return fs.fchmodSync(fd, 0o640);
        case "hUtimes": fs.futimesSync(fd, len, len); return fs.fstatSync(fd).mtimeMs;
        case "hSync": return fs.fsyncSync(fd);
        case "hClose": fs.closeSync(fd); fds[x] = null; return;
      }
    };
    try {
      log.push(norm(await go()));
    } catch (e) {
      // How far a copy got depends on the order the file system lists entries in.
      if (op === "cp" && e.path !== full(x) && e.path !== full(y)) { await close(); return null; }
      // `cp` looks at both at once: with both in error, either may come first.
      const lost = (f) => { try { return void fs[e.syscall + "Sync"](f); } catch { return true; } };
      if (op === "cp" && e.syscall?.endsWith("stat") && lost(full(x)) && lost(full(y))) { await close(); return null; }
      if (op === "mkdtemp" && e.path) { e.message = e.message.replace(e.path, `${full(x)}XXXXXX`); e.path = `${full(x)}XXXXXX`; }
      const { name, code, message, errno, syscall, path, dest } = e;
      log.push({ error: norm([name, code, message, errno, syscall, path, dest]) });
    }
  }
  await close();
  const tree = [];
  const walk = (d) => { for (const n of fs.readdirSync(d)) { const f = `${d}/${n}`, s = fs.lstatSync(f); tree.push([f, ...stats(s).slice(0, 3), s.isSymbolicLink() ? fs.readlinkSync(f) : s.isFile() ? fs.readFileSync(f).subarray(0, 40).toString("hex") : null]); if (s.isDirectory()) { fs.chmodSync(f, 0o755); walk(f); } } };
  walk(root);
  log.push(norm(tree));
  return log;
}

const out = [];
const base = fs.mkdtempSync(`${tmpdir()}/rt-fs-oracle-`);
for (let i = 0, n = Number(process.argv[2] ?? 1500); i < n; i++) {
  const root = `${base}/${i}/x/y`;
  fs.mkdirSync(root, { recursive: true });
  const ops = program();
  const log = await run(root, ops);
  if (log) out.push([ops, log]);
  execFileSync("chmod", ["-R", "u+rwx", `${base}/${i}`]);
  fs.rmSync(`${base}/${i}`, { recursive: true, force: true });
}
fs.rmSync(base, { recursive: true, force: true });
const short = (s) => s.replaceAll("z".repeat(70000), "@Z").replaceAll("7a".repeat(70000), "@H").replaceAll("n".repeat(300), "@N");
writeFileSync(process.argv[3] ?? new URL("../golden/fs-programs.json", import.meta.url), out.map((x, i) => (i ? "," : "[") + short(JSON.stringify(x))).join("\n") + "]\n");
