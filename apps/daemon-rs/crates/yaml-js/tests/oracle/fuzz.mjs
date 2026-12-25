// Seeded random cases: sources assembled from YAML fragments, mutated real documents, random values, random edits.
import { PARSE_OPTIONS, STRINGIFY_OPTIONS, TEXT_OPTIONS } from "./cases.mjs";

export function fuzz(n, seed, corpus, docs, strings, encode) {
  let a = seed * 0x9e3779b1;
  const rnd = () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const int = (k) => Math.floor(rnd() * k);
  const pick = (l) => l[int(l.length)];
  const chance = (p) => rnd() < p;
  const short = strings.filter((s) => s.length < 40);

  const FRAG = [
    "a", "b", "key", "1", "null", "~", "yes", "word word", ": ", ":", ":\n", "- ", "-", "-\n", "? ", "?", ", ", ",", "[", "]", "{", "}", "&a ", "&b ", "*a", "*b", "!!str ", "!t ", "!!int ", "!!set ", "!!omap ", "'", "\"", "'x'", "\"x\"", "\"a\\n\"", "''", "|\n", ">\n", "|-\n", ">+\n", "|2\n", "# c", " # c\n", "#", "\n", "\n", "\n", "\n\n", " ", "  ", "    ", "\t", "\r\n", "---", "---\n", "...\n", "%YAML 1.1\n", "%TAG !e! x:\n", "<<: ", "<<", "\\", "%", "@", "`", "é", "😀", "2024-01-01", "1:30", ".5", "\ufeff"
  ];
  const soup = () => Array.from({ length: 1 + int(chance(0.2) ? 60 : 16) }, () => pick(FRAG)).join("");

  // A valid-looking document, with the occasional wrong indent.
  const scalar = (ind) => {
    const pad = " ".repeat(Math.max(0, ind));
    switch (int(12)) {
      case 0: return `|${pick(["", "-", "+", "2", " # c"])}\n${pad}  text\n${pick(["", "\n", `${pad}    more\n`])}${pad}  end`;
      case 1: return `>${pick(["", "-", "+"])}\n${pad}  text\n${pad}  folded\n${pick(["", "\n", `${pad}    more\n`])}${pad}  end`;
      case 2: return JSON.stringify(pick(short).toWellFormed());
      case 3: return `'${pick(short).replaceAll("'", "''").replaceAll("\n", `\n\n${pad} `)}'`;
      case 4: return pick(short).replaceAll("\n", `\n${pad}  `);
      case 5: return `"${pick(["a", "word "]).repeat(int(30))}\n${pad} more"`;
      case 6: return "";
      default: return pick(["a", "b c", "1", "2.50", "true", "null", "0x1f", "yes", "2024-01-01", "x: y", "a#b", "a\n" + pad + "  b", "https://a.b/c"]);
    }
  };
  const props = () => (chance(0.12) ? pick(["&a ", "&b ", "!!str ", "!t ", "!!map ", "!!seq ", "&a !t ", "!!set ", "!!omap ", "!!binary ", "&a\n", "!t # c\n"]) : "");
  const comment = (ind) => (chance(0.15) ? `${pick(["", "\n"])}${" ".repeat(Math.max(0, ind + (chance(0.2) ? int(3) - 1 : 0)))}#${pick([" c", "c", "", " two words"])}\n${pick(["", "\n"])}` : "");
  const flow = (d) => {
    const ws = () => (chance(0.1) ? pick(["\n ", " # c\n ", "\n", "  "]) : "");
    const item = () => props() + (d > 0 && chance(0.3) ? flow(d - 1) : pick(["a", "1", "'q'", "\"d\"", "*a", "", "a b", "null"]));
    const n2 = int(4);
    return chance(0.5)
      ? `[${ws()}${Array.from({ length: n2 }, () => (chance(0.2) ? `${item()}: ${item()}` : item()) + ws()).join(", ")}${chance(0.1) ? "," : ""}${ws()}]`
      : `{${ws()}${Array.from({ length: n2 }, (_, i) => `${chance(0.8) ? `k${i}` : item()}${chance(0.85) ? `: ${item()}` : ""}${ws()}`).join(", ")}${ws()}}`;
  };
  const block = (ind, d) => {
    let out = "";
    const pad = " ".repeat(ind);
    const seq = chance(0.4);
    for (let i = 1 + int(4); i > 0; i--) {
      out += comment(ind) + (chance(0.03) ? " ".repeat(int(ind + 3)) : pad);
      out += seq ? "-" : chance(0.08) ? `? ${pick(["a", "[x]", "|\n" + pad + "  k", "- a\n" + pad + "  - b"])}\n${pad}:` : `${props()}${pick(["a", "b", "c", "key", "'q'", "\"d\"", "1", "null", "<<", "*a ", "x y"])}:`;
      const eol = chance(0.12) ? " # c" : "";
      if (d > 0 && chance(0.45)) {
        const step = pick([2, 2, 2, 4, 1, 0]);
        if (seq && chance(0.5)) out += ` ${block(ind + 2, d - 1).trimStart()}`;
        else out += `${chance(0.1) ? " " + props().trimEnd() : ""}${eol}\n${block(ind + step, d - 1)}`;
      } else if (chance(0.2)) out += ` ${props()}${flow(2)}${eol}\n`;
      else out += ` ${props()}${chance(0.08) ? "*a" : scalar(ind)}${eol}\n`;
      if (chance(0.08)) out += "\n";
    }
    return out;
  };
  const mutate = (s) => {
    for (let i = 1 + int(3); i > 0; i--) {
      const at = int(s.length + 1);
      switch (int(5)) {
        case 0: s = s.slice(0, at) + s.slice(at + 1 + int(4)); break;
        case 1: s = s.slice(0, at) + pick(FRAG) + s.slice(at); break;
        case 2: { const l = s.split("\n"); l.splice(int(l.length), 1); s = l.join("\n"); break; }
        case 3: { const l = s.split("\n"); const j = int(l.length); l[j] = " ".repeat(int(3)) + l[j].slice(int(3)); s = l.join("\n"); break; }
        case 4: { const l = s.split("\n"); l.splice(int(l.length), 0, pick(l)); s = l.join("\n"); break; }
      }
    }
    return s.toWellFormed();
  };
  const source = () => {
    switch (int(8)) {
      case 0: case 1: return soup();
      case 2: return mutate(pick(corpus));
      case 3: return mutate(pick(docs));
      case 4: return Array.from({ length: 2 + int(3) }, () => pick(["", "---\n", "--- ", "%YAML 1.1\n---\n", "# c\n---\n"]) + block(0, 2) + pick(["", "...\n", "---\n"])).join("");
      default: return comment(0) + (chance(0.1) ? "--- " + pick(["", "# c", "&a", "!t"]) + "\n" : "") + block(chance(0.05) ? 1 : 0, 3);
    }
  };

  const text = () => {
    if (chance(0.4)) return pick(strings);
    const parts = ["a", "word", " ", " ", " ", "  ", "\n", "\n\n", ": ", "- ", "#", " #", "'", "\"", "\\", "\t", ",", "[", "]", "{", "}", "é", "😀", "longerword", "x".repeat(25), "1", ".", "&", "*", "!", "|", ">", "%", "@", "?", "\u0001", "\u2028", "\r", "---", "null"];
    return Array.from({ length: int(chance(0.3) ? 60 : 8) }, () => pick(parts)).join("");
  };
  const value = (d, pool) => {
    if (pool.length && chance(0.06)) return pick(pool);
    const k = int(d > 0 ? 14 : 8);
    if (k < 5) return text();
    if (k === 5) return pick([0, 1, -0, 1.5, -1e21, 1e-9, NaN, Infinity, 12345678, int(1e6), rnd()]);
    if (k === 6) return pick([null, true, false, null, undefined]);
    if (k === 7) return chance(0.3) ? pick([new Date(int(2e9) * 1000 + int(2) * 5), Buffer.from("bytes é")]) : text();
    let v;
    if (k < 11) {
      v = {};
      for (let i = int(5); i > 0; i--) {
        const key = chance(0.6) ? pick(["a", "b", "name", "1", "10", "x y"]) : text();
        Object.defineProperty(v, key, { value: value(d - 1, pool), enumerable: true, writable: true, configurable: true });
      }
    } else if (k < 13) v = Array.from({ length: int(5) }, () => value(d - 1, pool));
    else if (chance(0.5)) v = new Map(Array.from({ length: int(3) }, () => [value(d - 1, pool), value(d - 1, pool)]));
    else v = new Set(Array.from({ length: int(3) }, () => value(d - 1, pool)));
    pool.push(v);
    return v;
  };
  const opts = (list) => {
    if (chance(0.35)) return undefined;
    const o = { ...pick(list), ...(chance(0.3) ? pick(list) : {}) };
    // An `indent` of 0 is only an error.
    return o.indent === 0 ? undefined : o;
  };
  const path = () => Array.from({ length: int(4) }, () => pick(["a", "b", "c", "key", 0, 1, 2, "x y", "1"]));
  const op = () => {
    switch (int(11)) {
      case 0: return ["set", pick(["a", "key", 0, 1]), encode(value(2, []))];
      case 1: case 2: return ["setIn", path(), encode(value(1, []))];
      case 3: return ["setNode", path(), encode(value(2, [])), opts([{ flow: true }, { aliasDuplicateObjects: false }, {}])];
      case 4: return ["addIn", path(), encode(value(1, []))];
      case 5: return ["addPair", path(), pick(["a", "zz"]), encode(value(1, []))];
      case 6: return ["deleteIn", path()];
      case 7: return ["hasIn", path()];
      case 8: return ["alias", path(), pick([null, "a", "nm"]), path()];
      case 9: return ["comment", path(), pick(["comment", "commentBefore"]), pick([" c", "x\ny", " "])];
      default: return pick([["rename", "a", "b: c"], ["rename", 1, null], ["comment", path(), "spaceBefore", true], ["docComment", pick(["comment", "commentBefore"]), " d"]]);
    }
  };
  const list = [];
  for (let i = 0; i < n; i++) {
    list.push({ k: "doc", src: source(), o: opts(PARSE_OPTIONS), so: opts(TEXT_OPTIONS) });
    if (i % 3 === 0) list.push({ k: "all", src: source(), o: opts(PARSE_OPTIONS), so: opts(TEXT_OPTIONS) });
    list.push({ k: "stringify", v: encode(value(3, [])), o: opts(STRINGIFY_OPTIONS) });
    if (i % 3 === 1) list.push({ k: "edit", src: chance(0.5) ? block(0, 2) : pick(docs), ops: Array.from({ length: 1 + int(4) }, op), so: opts(TEXT_OPTIONS) });
  }
  return list;
}
