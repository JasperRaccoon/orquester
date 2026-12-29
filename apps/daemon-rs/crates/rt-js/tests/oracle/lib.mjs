// Shared by the golden-vector generators. Run them all with `node all.mjs` (Node 24).
import fs from "node:fs";
export const write = (name, value) => fs.writeFileSync(new URL(`../golden/${name}.json`, import.meta.url), JSON.stringify(value) + "\n");
let seed = 42;
export const reseed = (n) => void (seed = n);
export const rnd = () => ((seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0) / 4294967296);
/** Deterministic randomness (mulberry32), for the generators of the other crates too. */
export const mulberry = (seed) => () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
export const int = (n) => Math.floor(rnd() * n);
export const pick = (list) => list[int(list.length)];
export const pieces = ["a", "B", "z", "é", "ß", "Ω", "ñ", "😀", "👩‍👩‍👧", "漢", "字", " ", "\n", "\t", "\u00a0", "\ufeff", "\u2028", "_", "-", ".", ",", "/", "0", "7", "42", "\"", "\\", "'", "$", "&", "(", "[", "e\u0301", "\u0000", "\u001f", "\u007f", "İ", "ſ", "ﬀ", "\ue000", "🇪🇸", "👍🏽", "ab", "The", "x=1", "%20", "+"];
export const text = (max) => Array.from({ length: int(max + 1) }, () => pick(pieces)).join("");
export const attempt = (fn) => {
  try { return { ok: fn() }; } catch (e) { return { err: `${e.name}: ${e.message}`, code: typeof e.code === "string" ? e.code : null }; }
};
export const bits = (n) => { const v = new DataView(new ArrayBuffer(8)); v.setFloat64(0, n); return v.getBigUint64(0).toString(16); };
export const randomDouble = () => {
  switch (int(6)) {
    case 0: return int(100000) / pick([1, 2, 4, 8, 10, 100, 1000, 3]);
    case 1: return (rnd() - 0.5) * 10 ** int(25);
    case 2: { const v = new DataView(new ArrayBuffer(8)); v.setUint32(0, int(2 ** 32)); v.setUint32(4, int(2 ** 32)); const n = v.getFloat64(0); return Number.isFinite(n) ? n : 1.5; }
    case 3: return -int(1000) / 1000;
    case 4: return int(2 ** 32) * int(2 ** 32);
    default: return Number((rnd() * 10).toFixed(int(8)));
  }
};
/** A piece as Rust's borrowing `split` has it: half a surrogate pair at its edge is left out, unless it is all there is. */
export const piece = (p) => (p === undefined ? "" : p && (p.replace(/^[\udc00-\udfff]|[\ud800-\udbff]$/g, "") || "\ufffd"));
