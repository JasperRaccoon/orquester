// node:path over generated paths: [fn, args, result]. The working directory of both sides is /tmp.
import path from "node:path";
import { writeFileSync } from "node:fs";

process.chdir("/tmp");
let seed = 99;
const rnd = (n) => (seed = (seed * 48271) % 2147483647) % n;
const pick = (a) => a[rnd(a.length)];
const POSIX = ["/", "/", "//", ".", "..", "...", "a", "b.txt", ".git", "x.", "é", "😀.md", " ", "\\", "a.b.c", "/a/b", "tmp", "ab"];
const WIN = [...POSIX, "\\", "\\\\", "C:", "c:\\", "D:", "C:/", ":", "?", "//./", "\\\\?\\", "COM1:", "con", "NUL:", "com¹:", "LPT9", "İ", "\\\\server\\share", "\\\\server", "Σ", "ß", "x:"];
const text = (words, n) => Array.from({ length: rnd(n) }, () => pick(words)).join("");
const out = [];
for (const [name, api, words, count] of [["posix", path.posix, POSIX, 500], ["win32", path.win32, WIN, 1100]]) {
  const add = (fn, ...args) => out.push([`${name}.${fn}`, args, api[fn](...args)]);
  for (let i = 0; i < count; i++) {
    const p = text(words, 7);
    for (const fn of ["normalize", "isAbsolute", "dirname", "basename", "extname", "parse", "toNamespacedPath"]) add(fn, p);
    add("basename", p, pick([".txt", ".md", "b.txt", "a.b.c", ".", "x", "é", "😀.md", "", p, p.slice(1)]));
    const parts = Array.from({ length: rnd(4) }, () => text(words, 4));
    add("join", ...parts);
    add("resolve", ...parts);
    const base = text(words, 5);
    add("relative", base, pick([p, base + text(words, 4), text(words, 5)]));
    add("format", { root: pick(["", "", "/", "C:\\"]), dir: pick(["", "/", "/a", "C:\\"]), base: pick(["", "", "b.txt"]), name: pick(["", "n"]), ext: pick(["", ".e", "e"]) });
  }
}
const seen = new Set();
// Half an emoji cannot be a Rust string.
const lines = out.map((x) => JSON.stringify(x)).filter((l) => !/\\ud[89a-f]/.test(l) && !seen.has(l) && seen.add(l));
writeFileSync(new URL("../golden/path.json", import.meta.url), `[${lines.join("\n,")}]\n`);
