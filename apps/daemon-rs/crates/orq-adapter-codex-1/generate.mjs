#!/usr/bin/env node
// generate.mjs [crate] [dir]: rewrites the Rust modules of `codex app-server`'s generated protocol types that PORTMAP.tsv
// gives to `crate` (default: this one) into `dir` (default: that crate), from apps/daemon/src/agent-host/adapters/codex/_generated/protocol.
// Run it again for the three crates after the TypeScript bindings are regenerated, once PORTMAP.tsv has a line for every
// file there and for no other. Modules that are not in PORTMAP.tsv are deleted. The barrels (protocol/mod.rs, protocol/v2/mod.rs) of
// orq-adapter-codex-3 are the TS `index.ts` files; the other crates get one that lists their own modules.
import fs from "node:fs"; import path from "node:path"; import { createRequire } from "node:module";
const HERE = import.meta.dirname, RS = path.join(HERE, "../.."), REPO = path.join(RS, "../..");
const ts = createRequire(path.join(REPO, "apps/daemon/package.json"))("typescript");
const crate = process.argv[2] ?? path.basename(HERE), out = process.argv[3] ?? path.join(RS, "crates", crate);
const PROTOCOL = "apps/daemon/src/agent-host/adapters/codex/_generated/protocol/";
const RUST = "agent_host::adapters::codex::generated::protocol";
const map = new Map(fs.readFileSync(path.join(RS, "plan/PORTMAP.tsv"), "utf8").split("\n").filter(l => l.startsWith(PROTOCOL))
  .map(l => { const [f, c, r] = l.split("\t"); return [f.slice(PROTOCOL.length), { crate: c, file: r }]; }));

const words = s => (/^[A-Z0-9_]+$/.test(s) ? s.toLowerCase() : s).split(/[^A-Za-z0-9]+/).filter(Boolean);
const PASCAL = { "openai/form": "OpenaiSlashForm" }; // beside `openaiForm`
const pascal = s => PASCAL[s] ?? words(s).map(w => w[0].toUpperCase() + w.slice(1)).join("");
const snake = s => s.replace(/^\$/, "").replace(/([a-z0-9])([A-Z])/g, "$1_$2").replace(/([A-Z]+)([A-Z][a-z])/g, "$1_$2").toLowerCase();
const KEYWORDS = new Set(["type", "const", "enum", "async", "move", "ref", "use", "mod", "match", "in", "where", "impl", "trait", "static", "loop", "fn", "let", "pub", "final", "override", "abstract", "yield", "try", "box", "do", "macro", "priv", "typeof", "unsized", "virtual"]);
const ident = s => KEYWORDS.has(snake(s)) ? `r#${snake(s)}` : snake(s);
// serde's own camelCase rule.
const serdeCamel = s => { const p = s.split("_").map(w => w && w[0].toUpperCase() + w.slice(1)).join(""); return p && p[0].toLowerCase() + p.slice(1); };

// `number`s that are not whole numbers (the JSON Schema of the same protocol says `double`), and the percentages, which are read tolerantly.
const FLOATS = new Set(["cpuPercent", "minimum", "maximum", "usedPercent", "remainingPercent"]);
const isFloat = (type, key) => FLOATS.has(key) || (type === "McpElicitationNumberSchema" && key === "default");
// Elicitation field schemas are told apart by their shape alone, so these are read strictly.
const strict = t => /^McpElicitation/.test(t) && !["McpElicitationSchema", "McpElicitationObjectType"].includes(t);
// The adapter passes these on as they came, with whatever a newer CLI put in them.
const EXTRA = new Set(["v2/FileUpdateChange", "v2/PatchChangeKind", "v2/CommandAction", "v2/AsyncUserInputQuestion", "v2/McpToolCallResult", "v2/WebSearchAction",
  "Tool", "ResourceContent"]); // what an MCP app is given
// Unions whose members the adapter hands around by themselves (`Extract<ThreadItem, {type: …}>`): a struct per member.
const MEMBER_STRUCTS = new Set(["v2/ThreadItem"]);

// A permission grant is read whole or not at all: a command prefix that lost a word allows more than what was proposed.
const GRANTS = new Set(["ExecPolicyAmendment"]);

const K = ts.SyntaxKind;
const unparen = n => ts.isParenthesizedTypeNode(n) ? unparen(n.type) : n;
const literal = n => ts.isLiteralTypeNode(n) && ts.isStringLiteral(n.literal) ? n.literal.text : null;
const isNull = n => ts.isLiteralTypeNode(n) && n.literal.kind === K.NullKeyword;
const keyOf = m => m.name.text;
const tagOf = n => { // the quoted discriminant of an object type: `{ "type": "x", … }`
  if (!ts.isTypeLiteralNode(n)) return null;
  const m = n.members.find(m => ts.isPropertySignature(m) && ts.isStringLiteral(m.name) && literal(m.type) !== null);
  return m ? { key: keyOf(m), value: literal(m.type) } : null;
};
const isMapped = n => ts.isMappedTypeNode(n);

function generate(rel) {
  const text = fs.readFileSync(path.join(REPO, PROTOCOL, rel), "utf8"), sf = ts.createSourceFile(rel, text, ts.ScriptTarget.Latest, true);
  const imports = new Map(), used = new Map(), items = [], key = rel.replace(/\.ts$/, "");
  let usesValue = false, usesMap = false, usesMacro = null;
  for (const s of sf.statements) if (ts.isImportDeclaration(s)) for (const e of s.importClause.namedBindings.elements)
    imports.set(e.name.text, path.join(path.dirname(rel), s.moduleSpecifier.text) + ".ts");
  const docs = (n, pad = "") => {
    const ranges = ts.getLeadingCommentRanges(text, n.getFullStart()) ?? [], at = ranges.filter(r => text.startsWith("/**", r.pos)).pop();
    if (!at) return "";
    const lines = text.slice(at.pos + 3, at.end - 2).split("\n").map(l => l.replace(/^\s*\*? ?/, "").trimEnd());
    while (lines.length && !lines[0]) lines.shift(); while (lines.length && !lines.at(-1)) lines.pop();
    return lines.map(l => `${pad}///${l ? " " + l : ""}\n`).join("");
  };
  const value = () => { usesValue = true; return "Value"; };
  // A type in field position; `name` is what an inline object or union there is called.
  function typeOf(node, owner, field, name) {
    const n = unparen(node);
    if (n.kind === K.StringKeyword) return "String";
    if (n.kind === K.BooleanKeyword) return "bool";
    if (n.kind === K.UnknownKeyword) return value();
    if (n.kind === K.BigIntKeyword) return "i64";
    if (n.kind === K.NumberKeyword) return isFloat(owner, field) ? "f64" : "i64";
    if (ts.isArrayTypeNode(n)) return `Vec<${typeOf(n.elementType, owner, field, name + "Item")}>`;
    if (ts.isTypeReferenceNode(n)) {
      const t = n.typeName.text;
      if (t === "Array") return `Vec<${typeOf(n.typeArguments[0], owner, field, name + "Item")}>`;
      if (t === "Record") { usesValue = true; return "::serde_json::Map<String, Value>"; }
      used.set(t, imports.get(t) ?? (() => { throw new Error(`${rel}: unknown type ${t}`); })());
      return t;
    }
    if (isMapped(n)) { usesMap = true; return `IndexMap<String, ${nullable(n.type, owner, field, name + "Entry")}>`; }
    if (ts.isUnionTypeNode(n)) {
      if (n.types.some(t => isMapped(unparen(t)))) return value(); // JsonValue, written out
      declare(name, n, "");
      return name;
    }
    if (ts.isTypeLiteralNode(n)) { declare(name, n, ""); return name; }
    throw new Error(`${rel}: ${owner}.${field}: ${n.getText()}`);
  }
  function nullable(node, owner, field, name) {
    const n = unparen(node);
    if (!ts.isUnionTypeNode(n)) return typeOf(n, owner, field, name);
    const rest = n.types.filter(t => !isNull(t));
    if (rest.length === n.types.length) return typeOf(n, owner, field, name);
    if (n.types.some(t => isMapped(unparen(t)) && n.types.length > 2)) return value();
    return `Option<${rest.length === 1 ? typeOf(rest[0], owner, field, name) : typeOf(ts.factory.createUnionTypeNode(rest), owner, field, name)}>`;
  }
  // The fields of an object type. `defaults`: they carry their own `#[serde(default)]` (an enum has no container-wide one).
  // `exact`: a field that does not read fails its object, which is then tried as another member of its union.
  function fields(members, owner, { pad, vis, defaults, camel, base, extra, exact = false }) {
    let o = "";
    for (const m of members) {
      if (m.type.kind === K.UndefinedKeyword) continue; // the key is never there
      const k = keyOf(m), id = ident(k), attrs = [], undef = ts.isUnionTypeNode(m.type) && m.type.types.filter(t => t.kind !== K.UndefinedKeyword);
      const maybe = undef && undef.length < m.type.types.length, optional = !!m.questionToken || maybe;
      let t = nullable(maybe ? (undef.length === 1 ? undef[0] : ts.factory.createUnionTypeNode(undef)) : m.type, owner, k, base + pascal(k));
      if ((camel ? serdeCamel(snake(k)) : snake(k)) !== k) attrs.push(`rename = "${k}"`);
      const double = optional && t.startsWith("Option<"), any = /^(Option<)?(Json)?Value>?$/.test(t); // `any`: always reads
      if (exact && double) throw new Error(`${rel}: ${owner}.${k}: a union member told apart by shape has a \`?: T | null\``);
      const grant = GRANTS.has(t.replace(/^Option<|>$/g, "")); // in a union's arm: read as `exact`, so an odd arm is kept as it came
      if (grant && !double && !defaults) throw new Error(`${rel}: ${owner}.${k}: a grant that is neither an arm's nor nullable`);
      if (defaults && !grant) attrs.push("default");
      if (grant && double) attrs.push(`deserialize_with = "crate::lenient::nullable_whole"`);
      else if (!exact && !grant && (double || !any)) attrs.push(`deserialize_with = "crate::lenient::${double ? "nullable" : "field"}"`);
      if (optional) { attrs.push(`skip_serializing_if = "Option::is_none"`); t = `Option<${t}>`; }
      o += docs(m, pad) + (attrs.length ? `${pad}#[serde(${attrs.join(", ")})]\n` : "") + `${pad}${vis}${id}: ${t},\n`;
    }
    if (extra) { usesValue = true; o += `${pad}/// What this build does not know, as it came.\n${pad}#[serde(flatten)]\n${pad}${vis}extra: ::serde_json::Map<String, Value>,\n`; }
    return o;
  }
  const isCamel = members => members.some(m => serdeCamel(snake(keyOf(m))) === keyOf(m) && snake(keyOf(m)) !== keyOf(m));
  const members = n => ts.isTypeLiteralNode(n) ? [...n.members] : (() => { throw new Error(`${rel}: ${n.getText()}`); })();
  const push = s => items.push(s);

  function struct(name, list, doc, flat = "", extra = false, byShape = false) {
    const camel = isCamel(list);
    const serde = [...(camel ? [`rename_all = "camelCase"`] : []), ...(byShape ? [] : strict(name) ? ["deny_unknown_fields"] : ["default"])];
    const body = fields(list, name, { pad: "    ", vis: "pub ", defaults: false, camel, base: name, extra, exact: byShape || strict(name) });
    push(`${doc}#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]\n${serde.length ? `#[serde(${serde.join(", ")})]\n` : ""}pub struct ${name} {\n${body}${flat}}\n`);
  }
  function tagged(name, parts, doc) { // [{ key, value, members, inner }]
    const tag = parts[0].key, all = parts.flatMap(p => p.members ?? []), camel = isCamel(all), extra = EXTRA.has(key), seen = new Set();
    let body = "";
    for (const p of parts) {
      const v = pascal(p.value); if (seen.has(v)) throw new Error(`${rel}: two variants ${v}`); seen.add(v);
      body += p.doc ?? ""; body += `    #[serde(rename = "${p.value}")]\n`;
      if (p.inner) body += `    ${v}(${typeOf(p.inner, name, v, name + v)}),\n`;
      else if (MEMBER_STRUCTS.has(key)) { struct(name + v, p.members, `/// \`${name}\`'s \`${p.value}\`.\n`); body += `    ${v}(${name + v}),\n`; }
      else if (!p.members.length && !extra) body += `    ${v},\n`;
      else body += `    ${v} {\n${fields(p.members, name, { pad: "        ", vis: "", defaults: true, camel, base: name + v, extra })}    },\n`;
    }
    value();
    push(`${doc}#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]\n#[serde(tag = "${tag}"${camel && !MEMBER_STRUCTS.has(key) ? `, rename_all_fields = "camelCase"` : ""})]\npub enum ${name} {\n${body}    /// A \`${tag}\` this build does not know, or a member that does not read as its own: the object as it came.\n    #[serde(untagged)]\n    Unrecognized(Value),\n}\nimpl Default for ${name} {\n    fn default() -> Self {\n        Self::Unrecognized(Value::Object(Default::default()))\n    }\n}\n`);
  }
  const part = node => { // one member of a tagged union, or null
    const n = unparen(node), t = tagOf(n);
    if (t) return { ...t, members: n.members.filter(m => keyOf(m) !== t.key), doc: "" };
    if (ts.isIntersectionTypeNode(n) && n.types.length === 2 && tagOf(n.types[0])?.key && n.types[0].members.length === 1 && ts.isTypeReferenceNode(n.types[1])) return { ...tagOf(n.types[0]), inner: n.types[1] };
    return null;
  };
  function declare(name, node, doc) {
    const n = unparen(node);
    if (literal(n) !== null || (ts.isUnionTypeNode(n) && n.types.every(t => literal(t) !== null))) {
      const all = ts.isUnionTypeNode(n) ? n.types.map(literal) : [literal(n)], macro = strict(name) ? "literal_enum" : "string_enum";
      if (new Set(all.map(pascal)).size !== all.length) throw new Error(`${rel}: variants collide`);
      usesMacro = macro;
      return push(`crate::${macro}! {\n${doc.replace(/^/gm, "    ").trimEnd()}${doc ? "\n" : ""}    pub enum ${name} {\n${all.map(v => `        ${pascal(v)} = "${v}",\n`).join("")}    }\n}\n`);
    }
    const one = part(n);
    if (one) return tagged(name, [one], doc);
    if (ts.isUnionTypeNode(n)) {
      const parts = n.types.map(part);
      if (parts.every(Boolean)) return tagged(name, parts, doc);
      if (n.types.every(t => literal(t) !== null || (ts.isTypeLiteralNode(t) && t.members.length === 1))) { // serde's external tagging
        let body = "", extraCamel = false;
        for (const t of n.types) {
          const s = literal(t);
          if (s !== null) { body += `    #[serde(rename = "${s}")]\n    ${pascal(s)},\n`; continue; }
          const m = t.members[0], k = keyOf(m), v = pascal(k); body += docs(m, "    ") + `    #[serde(rename = "${k}")]\n`;
          if (ts.isTypeLiteralNode(m.type)) body += `    ${v} {\n${fields([...m.type.members], name, { pad: "        ", vis: "", defaults: true, camel: isCamel([...m.type.members]), base: name + v }).replace(/^/, "")}    },\n`, extraCamel ||= isCamel([...m.type.members]);
          else body += `    ${v}(${nullable(m.type, name, k, name + v)}),\n`;
        }
        value();
        return push(`${doc}#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]\n${extraCamel ? `#[serde(rename_all_fields = "camelCase")]\n` : ""}pub enum ${name} {\n${body}    /// A value this build does not know, as it came.\n    #[serde(untagged)]\n    Unrecognized(Value),\n}\nimpl Default for ${name} {\n    fn default() -> Self {\n        Self::Unrecognized(Value::Null)\n    }\n}\n`);
      }
      const nameOf = t => {
        const u = unparen(t);
        if (u.kind === K.StringKeyword) return "String";
        if (u.kind === K.NumberKeyword) return "Number";
        if (ts.isTypeLiteralNode(u)) { // told apart by the first required key the others do not have
          const others = n.types.map(unparen).filter(o => o !== u && ts.isTypeLiteralNode(o)), m = u.members.find(m => !m.questionToken && !others.some(o => o.members.some(x => keyOf(x) === keyOf(m))));
          return pascal(keyOf(m));
        }
        if (ts.isTypeReferenceNode(u)) return u.typeName.text === "Array" ? "Array" : u.typeName.text.replace(/^McpElicitation(.+?)(Schema)$/, "$1");
        throw new Error(`${rel}: ${name}: a union member of kind ${K[u.kind]}`);
      };
      const names = n.types.map(nameOf);
      const plain = names.every(v => v === "String" || v === "Number"), open = ["McpElicitationPrimitiveSchema", "ResourceContent"].includes(name);
      n.types.map(unparen).forEach((t, i) => { if (ts.isTypeLiteralNode(t)) struct(name + names[i], [...t.members], `/// The \`${name}\` with a \`${snake(names[i])}\`.\n`, "", EXTRA.has(key), true); });
      const body = n.types.map((t, i) => ts.isTypeLiteralNode(unparen(t)) ? `    ${names[i]}(${name + names[i]}),\n` : `    ${names[i]}(${typeOf(t, name, names[i], name + names[i])}),\n`).join("") + (open ? `    /// One of another shape, as it came.\n    Unrecognized(${value()}),\n` : "");
      const fallback = names[0] === "String" && !open && n.types[0].kind === K.StringKeyword ? "Self::String(String::new())" : open ? "Self::Unrecognized(Value::Null)" : null;
      push(`${doc}#[derive(Clone, Debug, PartialEq, ${plain ? "Eq, Hash, " : ""}Serialize, Deserialize)]\n#[serde(untagged)]\npub enum ${name} {\n${body}}\n` + (fallback ? `impl Default for ${name} {\n    fn default() -> Self {\n        ${fallback}\n    }\n}\n` : ""));
      if (plain) push(`/// JavaScript's \`String(value)\`.\nimpl std::fmt::Display for ${name} {\n    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {\n        match self {\n            Self::String(v) => f.write_str(v),\n            Self::Number(v) => write!(f, "{v}"),\n        }\n    }\n}\nimpl From<i64> for ${name} {\n    fn from(v: i64) -> Self {\n        Self::Number(v)\n    }\n}\nimpl From<&str> for ${name} {\n    fn from(v: &str) -> Self {\n        Self::String(v.to_string())\n    }\n}\n`);
      return;
    }
    if (ts.isIntersectionTypeNode(n)) {
      const [base, rest] = n.types.map(unparen);
      if (isMapped(rest)) {
        usesMap = true; const t = nullable(rest.type, name, "extra", name + "Entry");
        return struct(name, members(base), doc, `    /// Every other key.\n    #[serde(flatten)]\n    pub extra: IndexMap<String, ${t}>,\n`);
      }
      const parts = rest.types.map(part), k = parts[0].key, inner = name + pascal(k);
      tagged(inner, parts, `/// The members of \`${name}\` that go with its \`${k}\`.\n`);
      return struct(name, members(base), doc, `    #[serde(flatten)]\n    pub ${ident(k)}: ${inner},\n`);
    }
    if (ts.isTypeLiteralNode(n)) return struct(name, [...n.members], doc, "", EXTRA.has(key));
    push(`${doc}pub type ${name} = ${nullable(n, name, "", name)};\n`);
  }
  for (const s of sf.statements) if (ts.isTypeAliasDeclaration(s)) {
    if (s.name.text === "JsonValue") { value(); push(`/// Any JSON.\npub type JsonValue = Value;\n`); } else declare(s.name.text, s.type, docs(s));
  }
  let body = items.join("\n"), head = `//! Port of ${PROTOCOL}${rel}\n`;
  if (body.includes("Serialize")) head += "use serde::{Deserialize, Serialize};\n";
  if (usesValue && /\bValue\b/.test(body)) head += "use ::serde_json::Value;\n";
  if (usesMap) head += "use indexmap::IndexMap;\n";
  const from = new Map();
  for (const [t, f] of used) { const c = map.get(f)?.crate; if (!c) throw new Error(`${rel}: ${f} is not in PORTMAP`); const at = `${c === crate ? "crate" : c.replaceAll("-", "_")}::${RUST}`, d = path.dirname(f) === "." ? "" : "::" + path.dirname(f); from.set(at + d, [...(from.get(at + d) ?? []), t]); }
  for (const [p, names] of [...from].sort()) head += names.length === 1 ? `use ${p}::${names[0]};\n` : `use ${p}::{${names.sort().join(", ")}};\n`;
  if (crate !== "orq-adapter-codex-1") body = body.replace(/^crate::(string_enum|literal_enum)!/gm, "orq_adapter_codex_1::$1!").replaceAll(`"crate::lenient::`, `"orq_adapter_codex_1::lenient::`);
  return `${head}\n${body}`;
}

const mine = [...map].filter(([f, m]) => m.crate === crate && !f.endsWith("index.ts"));
const base = path.join(out, "src/agent_host/adapters/codex/generated/protocol");
const modules = mine.map(([f, m]) => [path.join(out, m.file), generate(f)]);
fs.rmSync(base, { recursive: true, force: true });
for (const [p, module] of modules) { fs.mkdirSync(path.dirname(p), { recursive: true }); fs.writeFileSync(p, module); }
// Barrels. A module cannot carry the name of the type it exports, hence `#[path]`.
for (const dir of ["", "v2", "serde_json"]) {
  const list = mine.map(([f]) => f).filter(f => (path.dirname(f) === "." ? "" : path.dirname(f)) === dir).map(f => path.basename(f, ".ts")).sort();
  const index = `${PROTOCOL}${dir ? dir + "/" : ""}index.ts`, whole = map.get(`${dir ? dir + "/" : ""}index.ts`)?.crate === crate;
  if (!list.length && !whole) continue;
  const subs = dir === "" ? ["serde_json", "v2"].filter(d => map.get(`${d}/index.ts`)?.crate === crate || mine.some(([f]) => f.startsWith(d + "/"))) : [], others = [...new Set([...map.values()].map(m => m.crate))].sort();
  const up = others.filter(c => c < crate).map(c => `pub use ${c.replaceAll("-", "_")}::${RUST}${dir ? "::" + dir : ""}::*;\n`).join("");
  fs.mkdirSync(path.join(base, dir), { recursive: true });
  fs.writeFileSync(path.join(base, dir, "mod.rs"), `//! ${whole ? `Port of ${index}` : `This crate's part of ${index}`}\n${subs.map(d => `pub mod ${d};\n`).join("")}${dir === "serde_json" ? "" : up}${list.length ? "\n" : ""}` +
    list.map(t => `#[path = "${t}.rs"]\npub mod ${snake(t)};\npub use ${snake(t)}::${t === "JsonValue" ? "JsonValue" : "*"};\n`).join(""));
}
console.log(`${crate}: ${mine.length} modules`);
