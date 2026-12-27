import { write, int, pick, text, pieces } from "./lib.mjs";
const list = [];
const u = (v) => (v === undefined ? null : v);
for (let i = 0; i < 700; i++) {
  const s = text(12), t = pick([pick(pieces), text(2), s.slice(int(5), int(9))]), fill = pick([" ", "0", "ab", "é", ""]);
  const a = int(20) - 8, b = int(24) - 8, n = int(20), r = pick(["$&", "$$", "[$`]", "$'", "$1", "x", "$", "$$$&", ""]);
  if (!t.isWellFormed()) continue;
  list.push([s, t, a, b, n, fill, r, {
    length: s.length, slice: s.slice(a, b), sliceFrom: s.slice(a), substring: s.substring(a, b), substringFrom: s.substring(a), substr: s.substr(a, b),
    at: u(s.at(a)), charAt: s.charAt(a), code: u(s.codePointAt(n)), unit: Number.isNaN(s.charCodeAt(n)) ? null : s.charCodeAt(n),
    indexOf: s.indexOf(t), indexOfFrom: s.indexOf(t, n), lastIndexOf: s.lastIndexOf(t), lastIndexOfFrom: s.lastIndexOf(t, n), startsWithAt: s.startsWith(t, n),
    split: s.split(t), splitLimit: s.split(t, 2), chars: s.split(""), trim: s.trim(), trimStart: s.trimStart(), trimEnd: s.trimEnd(),
    padStart: s.padStart(n, fill), padEnd: s.padEnd(n, fill), less: s < t, more: s > t, replace: s.replace(t, r), replaceAll: s.replaceAll(t, r),
    nfc: s.normalize("NFC"), nfd: s.normalize("NFD"), nfkc: s.normalize("NFKC"), nfkd: s.normalize("NFKD"), upper: s.toUpperCase(), lower: s.toLowerCase(),
  }]);
}
const words = Array.from({ length: 300 }, () => text(4));
write("str", { list, words, sorted: [...words].sort() });
