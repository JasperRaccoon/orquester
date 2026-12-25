// What `i` makes equal: for every BMP letter with a case mapping, the letters `c`, `[c]` and `[^c]` match, without and with `u`.
import { write } from "./lib.mjs";
const all = [];
for (let i = 0; i < 0x10000; i++) {
  const c = String.fromCharCode(i);
  if (i < 0x80 || c.toUpperCase() !== c || c.toLowerCase() !== c || /[\p{Lu}\p{Ll}\p{Lt}]/u.test(c)) if (i < 0xd800 || i >= 0xe000) all.push(c);
}
const subject = all.join("");
const hits = (source, flags) => [...subject.matchAll(new RegExp(source, `${flags}g`))].map((m) => m.index);
// `[^c]` is given by what it leaves out.
const misses = (source, flags) => { const on = new Set(hits(source, flags)); return all.flatMap((_, i) => (on.has(i) ? [] : [i])); };
const u = (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`;
const rows = ["i", "iu"].map((flags) => all.flatMap((c, i) => {
  const row = [hits(u(c), flags), hits(`[${u(c)}]`, flags), misses(`[^${u(c)}]`, flags)];
  // Only itself, everywhere: not worth a line.
  return row.every((r) => r.length === 1 && r[0] === i) ? [] : [[i, ...row]];
}));
const classes = ["[a-z]", "[^a-z]", "[A-Z]", "[^A-Z]", "[^a-z0-9_-]", "[\\u00e0-\\u00ff]", "[^\\u00e0-\\u00ff]", "[\\u0400-\\u04ff]", "\\w", "\\W", "[\\w]", "[^\\w]", "[\\W]", "[^\\W]", "\\bs", "[^\\s\\S]", "[\\d\\D]", "[^k\\d]", "[a-z\\u00e5]", "[^\\W_]"];
write("regex-case", { subject, rows, classes: classes.flatMap((c) => ["i", "iu"].map((f) => [c, f, hits(c, f)])) });
