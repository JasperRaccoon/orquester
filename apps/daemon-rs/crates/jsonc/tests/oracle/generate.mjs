// Golden vectors from the real jsonc-parser: node generate.mjs [fuzz documents = 80] [out = ../golden/oracle.json]
// A larger run: SEED=7 node generate.mjs 6000 /tmp/x.json, then JSONC_GOLDEN=/tmp/x.json scripts/x test -p jsonc.
// Each document goes through every function; one JSON line per document. Lone surrogates in results are made well formed, as Rust's are.
import { createRequire } from "node:module";
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const require = createRequire(new URL("../../../../../daemon/package.json", import.meta.url));
const j = require("jsonc-parser");
if (require("jsonc-parser/package.json").version !== "3.3.1") throw new Error("expected jsonc-parser 3.3.1");
const count = Number(process.argv[2] ?? 80);
const out = process.argv[3] ?? fileURLToPath(new URL("../golden/oracle.json", import.meta.url));

// Deterministic randomness (mulberry32).
let seed = Number(process.env.SEED ?? 1);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const int = (n) => Math.floor(random() * n);
const pick = (list) => list[int(list.length)];

const wellFormed = (v) =>
  typeof v === "string" ? v.toWellFormed()
  : Array.isArray(v) ? v.map(wellFormed)
  : v !== null && typeof v === "object" ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, wellFormed(x)]))
  : v;
/** `JSON.stringify` of a parsed value; `null` for undefined (a parsed `null` is the string "null"). */
const text = (v) => (v === undefined ? null : JSON.stringify(v).replace(/\\ud[89a-f][0-9a-f]{2}/g, "\ufffd"));
const attempt = (f) => {
  try {
    return f();
  } catch (e) {
    return { throws: `${e.name}: ${e.message}` };
  }
};
const edits = (doc, f) =>
  attempt(() => {
    const list = f();
    // An edit whose content is undefined (the 200-character indent bug) reads as "undefined" once applied.
    return { edits: list.map((e) => [e.offset, e.length, String(e.content)]), applied: attempt(() => j.applyEdits(doc, list)) };
  });

const FIXED = [
  "", " ", "\n", "\ufeff{}", "{}", "[]", "{ }", "[ ]", "null", "true", "false", "nul", "1", "-1", "-", "--1", "+1", "-0", "0", "00", "01", "1.", "1.5", "1.5e3",
  "1e", "1e+", "1e-", "1E5", "1e5", "1e999", "-1e999", "1.0", "0.1", "1e21", "1e-7", "123456789012345678901234567890", "9007199254740993", ".5", "NaN", "Infinity",
  '"', '"a', '"a"', '"a\\', '"\\u12', '"\\u12"', '"\\u00e9\\n\\t\\r\\b\\f\\/\\\\\\""', '"\\x"', '"\\ud83d\\ude00"', '"\\ud800"', '"😀é漢"', '"a\tb"', '"a\nb"', '"\u0001\u007f\u2028"',
  '["\\u0001\\u001f\\u007f\\u2028"]',
  "//", "// x", "// x\n1", "/* x */1", "/*", "/* x", "/*/", "/**/", "1/*", "1 // x", "/", "1 / 2", "/* a\r\nb\rc\nd */ {}", "{\r\n  /* a\r\n */ \"a\": 1\r\n}",
  "{", "[", "}", "]", ",", ":", "{]", "[}", "[1", "[1,", "[1 2", "[1 2]", '["a"2', "[1,]", "[,1]", "[,]", "[1,,2]", "[1,2]", "[1, 2]", "[1,2,3]", "[\n  1,\n  2\n]", "[[1],[2,[3]]]", "[[[[", "[1]]", "[1] x", "{} {}",
  '{"a"', '{"a"}', '{"a":', '{"a":}', '{"a":1', '{"a":1,', '{"a":1,}', '{"a" 1}', '{"a",}', '{"a":,"b":2}', '{,}', '{,"a":1}', '{"a":1,,"b":2}', '{"a":1 "b":2}', '{a:1}', "{'a':1}", '{1:2}',
  '{"a":[1,{"b":2}],"c":{"d":{}}}', '{"a": x "b": 2}', '{"a":{"b":1} 5}', '{"a":[1 2 {"x":3}', '{"a":1,"b":2,"a":3}', '{"a":{"x":1},"b":2,"a":{"y":2}}', '{"b":1,"10":1,"9":2,"01":3,"4294967294":4,"4294967295":5}',
  '{"__proto__":{"x":1},"y":2}', '{"__proto__":1}', '{"__proto__":null,"a":1,"__proto__":2}', '{"__proto__":{"__proto__":null},"__proto__":[3]}', '{"__proto__":1e999,"__proto__":2}', '{"__proto__":[],"__proto__":2}', '{"constructor":1,"toString":2}', '{"":1}', '{"a.b":{"*":1}}',
  '{"é😀":"😀","z":"漢字"}', '// 😀\n{\n\t"é": 1, // 漢\n\t"b": [ 1,2 ]\n}\n', '{ "a": 1, /* note */ "b": 2 // end\n}', '{\n  // first\n  "a": 1,\n  // second\n  "b": 2,\n}\n',
  '{\r\n  "a": 1,\r\n\r\n\r\n  "b": [\r\n    1\r\n  ]\r\n}\r\n', '{\r  "a": 1\r}\r', '\t\t{ "a":1,\n\t\t"b":2 }', '      { "a":1 }', '{ "a":\n\n 1 , "b"\n:2, "c": // x\n 3, "d": /* y */ 4 }',
  '{"a":1}\n\n\n', '\n\n\n{"a":1}', '{"a":1}//x', '{"a":1,//x\n"b":2}', '{"a":/*x*/1/*y*/,/*z*/"b":2}', '{\n  "$schema": "https://opencode.ai/config.json",\n  "mcp": {\n    "fs": { "type": "local", "command": ["npx", "-y", "server"], "enabled": true }, // keep\n  },\n  /* model */\n  "model": "anthropic/claude",\n  "provider": {}\n}\n',
  "[".repeat(110) + '{"a":[1,2]}' + "]".repeat(110), "[".repeat(50) + "\n" + "]".repeat(50), '{"a":'.repeat(45) + "[]" + "}".repeat(45),
  " ".repeat(200) + "[1]", " ".repeat(196) + '{"a":1}', "\t".repeat(199) + "[1]", "\t".repeat(200) + "{\"a\":1}",
];

const KEYS = ["a", "b", "c", "mcp", "é", "😀", "", "0", "10", "a b", "__proto__", "x/y", "*"];
const blank = () => pick(["", "", "", " ", "  ", "\n", "\r\n", "\t", "\n\n  ", " // c\n", " /* c */ ", "/* 漢\n */", "\n    "]);
const scalar = () => pick(["1", "0", "-2.50", "1e3", "true", "false", "null", '"s"', '"é\\n"', '"\\u0041😀"', '"//no"', "123456789012345680000"]);
function value(depth) {
  const kind = depth <= 0 ? 0 : int(4);
  if (kind < 2) return scalar();
  const n = int(4);
  const items = [];
  for (let i = 0; i < n; i += 1) items.push(`${blank()}${kind === 2 ? "" : `${JSON.stringify(pick(KEYS))}${blank()}:${blank()}`}${value(depth - 1)}${blank()}`);
  const body = items.join(",") + (n > 0 && int(4) === 0 ? "," : "") + (n === 0 ? blank() : "");
  return kind === 2 ? `[${body}]` : `{${body}}`;
}
function mutate(doc) {
  for (let n = 1 + int(3); n > 0; n -= 1) {
    const at = int(doc.length + 1);
    const junk = pick(["", "", ",", ":", "{", "}", "[", "]", '"', "/", "/*", "*/", "//", "\\", "-", "x", "\n", "\r", "\t", "\u0000", "1", ".", "e", "\\u12", "\u00a0"]);
    doc = (doc.slice(0, at) + junk + doc.slice(at + int(3))).toWellFormed();
  }
  return doc;
}
const docs = [...FIXED];
for (let i = 0; i < count; i += 1) {
  const doc = blank() + value(4) + blank();
  docs.push(int(3) === 0 ? mutate(doc) : doc);
}

const PARSE_OPTIONS = [{}, { allowTrailingComma: true, disallowComments: false }, { disallowComments: true, allowEmptyContent: true }];
const FORMATTING = [
  { insertSpaces: true, tabSize: 2, eol: "\n" }, { insertSpaces: false }, { insertSpaces: true, eol: "\r\n", insertFinalNewline: true }, { insertSpaces: true, tabSize: 2, keepLines: true },
  { insertSpaces: true, tabSize: 0, eol: "" }, { insertSpaces: true, tabSize: 25, eol: "\n\n", insertFinalNewline: true, keepLines: true }, { insertSpaces: true, tabSize: -1 }, { insertSpaces: true, tabSize: 1, insertFinalNewline: true },
];
const VALUES = [undefined, undefined, null, true, 1, -1.5, 1e21, 1e-7, 9007199254740991, 12345678901234567000, "x", "é\"\\\n\u0001\u2028😀", [], {}, [1, [2, {}]], { a: 1 }, { z: { y: [true, { "10": 1, "9": "b" }] }, k: [] }];

function visitAll(doc, options, suppress, omit) {
  const events = [];
  const rec = (name, withPath) => (...args) => {
    const path = withPath ? args.pop()() : undefined;
    events.push(path === undefined ? [name, ...args] : [name, ...args, path]);
  };
  const begin = (name) => (offset, length, line, ch, path) => {
    events.push([name, offset, length, line, ch, path()]);
    return !(suppress && events.length % 3 === 0);
  };
  const visitor = {
    onObjectBegin: begin("objectBegin"), onObjectProperty: rec("objectProperty", true), onObjectEnd: rec("objectEnd"), onArrayBegin: begin("arrayBegin"), onArrayEnd: rec("arrayEnd"),
    onLiteralValue: (v, ...args) => { const path = args.pop()(); events.push(["literalValue", text(v), ...args, path]); },
    onSeparator: rec("separator"), onComment: rec("comment"), onError: rec("error"),
  };
  for (const name of omit) delete visitor[name];
  const result = j.visit(doc, visitor, options);
  return { result, events };
}

/** The node and its descendants in document order, each with its number of children. */
const node = (n) => [[n.type, text(n.value), n.offset, n.length, n.colonOffset ?? null, (n.children ?? []).length], ...(n.children ?? []).flatMap(node)];
function scan(doc, ignoreTrivia) {
  const s = j.createScanner(doc, ignoreTrivia);
  const tokens = [];
  for (;;) {
    const kind = s.scan();
    tokens.push([kind, s.getPosition(), s.getTokenOffset(), s.getTokenLength(), s.getTokenStartLine(), s.getTokenStartCharacter(), s.getTokenError(), s.getTokenValue()]);
    if (kind === 17) return tokens;
  }
}
function allPaths(root) {
  const paths = [];
  const walk = (n) => {
    if (n.type !== "property") paths.push(j.getNodePath(n));
    (n.children ?? []).forEach(walk);
  };
  if (root) walk(root);
  return paths;
}

const lines = docs.map((doc) => {
  const parses = PARSE_OPTIONS.map((options) => {
    const errors = [], treeErrors = [];
    const value = j.parse(doc, errors, options);
    const tree = j.parseTree(doc, treeErrors, options);
    if (JSON.stringify(errors) !== JSON.stringify(treeErrors)) throw new Error("errors differ");
    return { options, value: text(value), errors: errors.map((e) => [e.error, j.printParseErrorCode(e.error), e.offset, e.length]), tree: tree ? node(tree) : null, nodeValue: tree ? text(j.getNodeValue(tree)) : null };
  });
  const root = j.parseTree(doc);
  const paths = allPaths(root);
  const offsets = [...new Set([0, doc.length, doc.length + 2, ...Array.from({ length: 4 }, () => int(doc.length + 1))])];
  const locations = offsets.map((offset) => {
    const l = j.getLocation(doc, offset);
    const patterns = [[], l.path, ["*"], ["**"], ["a", "**"], ["**", "a"], ["*", 0], ["**", "*"]];
    return { offset, path: l.path, key: l.isAtPropertyKey, previous: l.previousNode ? node(l.previousNode) : null, matches: patterns.map((p) => [p, l.matches(p)]) };
  });
  const at = root ? offsets.flatMap((offset) => [false, true].map((right) => {
    const n = j.findNodeAtOffset(root, offset, right);
    return [offset, right, n ? [n.type, n.offset, n.length, j.getNodePath(n)] : null];
  })) : [];
  const probe = () => {
    const base = paths.length > 0 && int(8) > 0 ? pick(paths) : [];
    return pick([base, base, base, [...base, pick(KEYS)], [...base, int(4)], [...base, -1], [...base.slice(0, -1), int(5) - 1], [...base, "new", "deep"], [...base, "new", 0], ["nope", 1, "x"]]);
  };
  const found = Array.from({ length: 4 }, probe).map((path) => {
    const n = root && j.findNodeAtLocation(root, path);
    return [path, n ? [n.type, n.offset, n.length] : null];
  });
  const formats = Array.from({ length: 4 }, (_, i) => {
    const offset = int(doc.length + 1);
    const range = i < 2 ? undefined : { offset, length: int(doc.length - offset + 1) };
    const options = pick(FORMATTING);
    return { range: range ?? null, options, ...edits(doc, () => j.format(doc, range, options)) };
  });
  const modifies = Array.from({ length: 8 }, (_, i) => {
    const path = probe(), v = pick(VALUES), formattingOptions = int(4) === 0 ? undefined : pick(i < 4 ? FORMATTING.slice(0, 1) : FORMATTING);
    const isArrayInsertion = int(3) === 0, insertionIndex = int(4) === 0 ? int(4) - 1 : null;
    const options = { formattingOptions, isArrayInsertion };
    let names = null;
    if (insertionIndex !== null) options.getInsertionIndex = (properties) => { names = properties; return insertionIndex; };
    const result = edits(doc, () => j.modify(doc, path, v, options));
    return { path, value: text(v), formattingOptions: formattingOptions ?? null, isArrayInsertion, insertionIndex, names, ...result };
  });
  const raw = Array.from({ length: 3 }, () => {
    const list = Array.from({ length: 1 + int(3) }, () => ({ offset: int(doc.length + 2), length: int(4) - (int(10) === 0 ? 2 : 0), content: pick(["", "x", "é😀", "\n"]) }));
    return { edits: list.map((e) => [e.offset, e.length, e.content]), applied: attempt(() => j.applyEdits(doc, list)) };
  });
  const omit = pick([[], ["onArrayBegin"], ["onObjectBegin", "onError"], ["onObjectEnd"], ["onArrayEnd", "onSeparator", "onComment"], ["onObjectProperty", "onLiteralValue"]]);
  return {
    doc, scan: [scan(doc, false), scan(doc, true)], parses,
    visits: [{ options: {}, suppress: false, omit: [], ...visitAll(doc, {}, false, []) }, { options: PARSE_OPTIONS[1], suppress: true, omit, ...visitAll(doc, PARSE_OPTIONS[1], true, omit) }],
    locations, at, found, formats, modifies, raw,
    strip: [null, " ", "", "ab", "$$[$&]", "$`-$'$1$"].map((r) => [r, r === null ? j.stripComments(doc) : j.stripComments(doc, r)]),
  };
});
writeFileSync(out, `[\n${lines.map((l) => JSON.stringify(wellFormed(l))).join(",\n")}\n]\n`);
console.log(lines.length, "documents");
