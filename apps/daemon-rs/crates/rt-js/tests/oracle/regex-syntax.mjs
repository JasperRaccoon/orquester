import { write, int, pick, piece } from "./lib.mjs";
const bits = ["a", "b", "(", ")", "(?:", "(?=", "(?!", "(?<=", "(?<!", "(?<n>", "(?<m>", "[", "]", "[^", "{", "}", "{2}", "{1,2}", "{3,1}", "{,2}", "*", "+", "?", "|", "^", "$", ".", "\\", "\\d", "\\D", "\\w", "\\W", "\\s", "\\b", "\\B", "\\1", "\\2", "\\0", "\\07", "\\8", "\\k<n>", "\\k", "\\x41", "\\x4", "\\u0061", "\\u00", "\\u{61}", "\\u{110000}", "\\cA", "\\c", "\\c1", "\\p{L}", "\\p{Foo}", "\\p", "\\-", "\\/", "-", "a-z", "z-a", "\\d-z", "a-\\d", "0", "9", ",", "(?", "(?i:", "(?-i:", "(?x)", "(?<", "(?<1>", "é", "😀", "\\q", "\\_", ":", "=", "\\.", "\\*", "\\ud83d", "\\ude00"];
const subjects = ["", "a", "ab", "aab1", "a-z09", "bbaa", "é😀", "a\\c1{2}", "AbA", "]}{,2", "uuxxk<n>", "\u0001\u0007 aa"];
const seen = new Set();
const fixedCases = [["(", ""], ["a**", ""], ["[b-a]", ""], ["(?<n>a)(?<n>b)", ""], ["(?<n>a)|(?<n>b)", ""], ["a", "gg"], ["a", "z"], ["a", "uv"], ["", ""], ["/", ""], ["a/b", "g"], ["[", "u"], ["\\", ""], ["(?:a", "i"], ["\n", ""], ["(a*)*", ""], ["(a*)+b", ""], ["(?:a|(b))+", ""], ["(z)((a+)?(b+)?(c))*", ""], ["\\u{1F600}", "u"], ["\\u{1F600}", ""], [".", "s"], ["^b", "m"], ["(?=(a+))a*b\\1", ""], ["(?<=(\\d+)(\\d+))$", ""], ["[\\u{1F600}-\\u{1F64F}]", "u"], ["😀+", ""], ["[😀]", ""], ["\\w", "iu"], ["\\u017f", "i"], ["\\u017f", "iu"], ["[^x]", "i"], ["\\ud83d", ""], ["\\ude00", ""]];
const rows = [];
const add = (p, f) => {
  const key = `${p}/${f}`;
  if (seen.has(key) || !p.isWellFormed()) return;
  seen.add(key);
  let re;
  try { re = new RegExp(p, f); } catch (e) { return void rows.push([p, f, e.message]); }
  const all = new RegExp(p, f.includes("g") ? f : f + "g");
  rows.push([p, f, null, re.source, re.flags, subjects.map((s) => [...s.matchAll(all)].map((m) => [m.index, ...m.map((g) => g ?? null)])), subjects.map((s) => s.split(re).map(piece)), subjects.map((s) => s.replace(all, "<$1$&>"))]);
};
for (const [p, f] of fixedCases) add(p, f);
while (rows.length < 5000) add(Array.from({ length: 1 + int(6) }, () => pick(bits)).join(""), pick(["", "", "", "u", "u", "i", "iu", "s", "m"]));
write("regex-syntax", { subjects, rows });
