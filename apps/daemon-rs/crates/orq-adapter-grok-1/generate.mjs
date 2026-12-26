#!/usr/bin/env node
// generate.mjs: writes generated/{meta,methods,schema,xai}.rs from apps/daemon/src/agent-host/adapters/grok/acp/_generated/*.ts.
// Run it again after the TypeScript catalog is regenerated (or `xai.ts` is edited). What the output's types promise is in lib.rs.
import fs from "node:fs"; import path from "node:path"; import { createRequire } from "node:module";
const HERE = import.meta.dirname, REPO = path.join(HERE, "../../../..");
const ts = createRequire(path.join(REPO, "apps/daemon/package.json"))("typescript"), K = ts.SyntaxKind;
const FROM = "apps/daemon/src/agent-host/adapters/grok/acp/_generated/", OUT = path.join(HERE, "src/agent_host/adapters/grok/acp/generated");

const pascal = s => s.split(/[^A-Za-z0-9]+/).filter(Boolean).map(w => w[0].toUpperCase() + w.slice(1)).join("");
const snake = s => s.replace(/^_/, "").replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase();
const camel = s => snake(s).split("_").map((w, i) => i ? w[0].toUpperCase() + w.slice(1) : w).join("");
const KEYWORDS = new Set(["type", "const", "enum"]), ident = s => KEYWORDS.has(snake(s)) ? `r#${snake(s)}` : snake(s);

// `number`s that are not whole; everything else is a count, a size, an id or a code.
const FLOAT = /^(Cost\.amount|Annotations\.priority|NumberPropertySchema\.(default|minimum|maximum)|XaiGoalUpdate\.live_context_pct|XaiSubagentProgressUpdate\.context_usage_pct)$/;
// Handed on as they came (their entries carry keys the schema does not name): `Value`, not the element type.
const OPAQUE = /^((ToolCall|ToolCallUpdate)\.(content|locations)|\w+\.configOptions|\w+\._meta)$/;
// Members told apart by a key alone: [variant, the key that says so], the last one takes the rest.
const BY_SHAPE = {
  AgentResponse: [["Error", "error"], ["Result"]], ClientResponse: [["Error", "error"], ["Result"]], EmbeddedResourceResource: [["Blob", "blob"], ["Text"]],
  MultiSelectItems: [["Titled", "anyOf"], ["Untitled"]], SetSessionConfigOptionRequest: [["Boolean", "type"], ["Value"]],
};
// A `ToolCall` is a `ToolCallUpdate` with a title; whoever reads one reads both.
const MEMBER = { "SessionUpdate.tool_call": "ToolCallUpdate" };
const BY_HAND = {
  RequestId: `#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]\n#[serde(untagged)]\npub enum RequestId {\n    #[default]\n    Null,\n    Number(serde_json::Number),\n    String(String),\n}\n`,
  ElicitationContentValue: `#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]\n#[serde(untagged)]\npub enum ElicitationContentValue {\n    String(String),\n    Number(serde_json::Number),\n    Boolean(bool),\n    Strings(Vec<String>),\n}\nimpl Default for ElicitationContentValue {\n    fn default() -> Self {\n        Self::String(String::new())\n    }\n}\n`,
  SessionConfigSelectOptions: `#[derive(Clone, Debug, PartialEq, Serialize)]\n#[serde(untagged)]\npub enum SessionConfigSelectOptions {\n    Options(Vec<SessionConfigSelectOption>),\n    Groups(Vec<SessionConfigSelectGroup>),\n}\nimpl Default for SessionConfigSelectOptions {\n    fn default() -> Self {\n        Self::Options(Vec::new())\n    }\n}\nimpl<'de> Deserialize<'de> for SessionConfigSelectOptions {\n    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {\n        let value = Value::deserialize(d)?;\n        let groups = value.get(0).is_some_and(|first| first.get("options").is_some());\n        if groups { serde_json::from_value(value).map(Self::Groups) } else { serde_json::from_value(value).map(Self::Options) }.map_err(serde::de::Error::custom)\n    }\n}\n`,
  GrokContentChunk: `pub type GrokContentChunk = TextContent;\n`,
};

const unparen = n => ts.isParenthesizedTypeNode(n) ? unparen(n.type) : n;
const literal = n => ts.isLiteralTypeNode(n) && ts.isStringLiteral(n.literal) ? n.literal.text : null;
const isNull = n => ts.isLiteralTypeNode(n) && n.literal.kind === K.NullKeyword;
const keyOf = m => m.name.text;
const indexOf = n => ts.isTypeLiteralNode(n) && n.members.length === 1 && ts.isIndexSignatureDeclaration(n.members[0]) ? n.members[0].type : null;
const isOpen = n => n.kind === K.StringKeyword || (ts.isIntersectionTypeNode(n) && n.types[0].kind === K.StringKeyword); // `string & {}`

const sources = Object.fromEntries(["meta", "methods", "schema", "xai"].map(f => [f, ts.createSourceFile(f, fs.readFileSync(path.join(REPO, FROM, f + ".ts"), "utf8"), ts.ScriptTarget.Latest, true)]));
const declared = new Map();
for (const sf of Object.values(sources)) for (const s of sf.statements) if (ts.isTypeAliasDeclaration(s) || ts.isInterfaceDeclaration(s)) declared.set(s.name.text, s);
const docs = (n, pad = "") => {
  const text = n.getSourceFile().text, at = (ts.getLeadingCommentRanges(text, n.getFullStart()) ?? []).filter(r => text.startsWith("/**", r.pos)).pop();
  if (!at) return "";
  const lines = text.slice(at.pos + 3, at.end - 2).split("\n").map(l => l.replace(/^\s*(?:\*(?!\*))? ?/, "").trimEnd());
  while (lines.length && !lines[0]) lines.shift(); while (lines.length && !lines.at(-1)) lines.pop();
  return lines.map(l => `${pad}///${l ? " " + l.replace(/\{@link (\S+?)\}/g, "`$1`").replace(/\[(?=[^\]]*\](?!\())/g, "\\[") : ""}\n`).join("");
};

let items = [];
const push = s => items.push(s);
// The string literals of a union, through the aliases it names; null when it is something else.
function literals(node) {
  const n = unparen(node), all = ts.isUnionTypeNode(n) ? n.types.map(unparen) : [n], out = [];
  for (const t of all) {
    if (literal(t) !== null) out.push(literal(t)); else if (isOpen(t) && all.length > 1) continue;
    else if (ts.isTypeReferenceNode(t) && all.length > 1 && declared.has(t.typeName.text) && ts.isTypeAliasDeclaration(declared.get(t.typeName.text))) { const l = literals(declared.get(t.typeName.text).type); if (!l) return null; out.push(...l); }
    else return null;
  }
  return out;
}
function stringEnum(name, all, doc) {
  const list = all.filter(v => v !== "other"); // the macro's own `Other` spells it
  if (list.length < all.length) doc += "///\n/// The schema's `other` is `Other(\"other\")`.\n";
  push(`rt::string_enum! {\n${doc.replace(/^(?=.)/gm, "    ")}    pub enum ${name} {\n${list.map(v => `        ${pascal(v)} = "${v}",\n`).join("")}        ..Other\n    }\n}\nimpl Default for ${name} {\n    fn default() -> Self {\n        ${list.length === 1 ? `Self::${pascal(list[0])}` : "Self::Other(String::new())"}\n    }\n}\n`);
}
function typeOf(node, owner, field) { // without null; an inline type is declared as <owner><Field>
  const n = unparen(node), name = owner + pascal(field.replace(/^_/, ""));
  if (OPAQUE.test(`${owner}.${field}`)) return "Value";
  if (n.kind === K.StringKeyword) return "String";
  if (n.kind === K.BooleanKeyword) return "bool";
  if (n.kind === K.UnknownKeyword) return "Value";
  if (n.kind === K.NumberKeyword) return FLOAT.test(`${owner}.${field}`) ? "f64" : "i64";
  if (ts.isTypeReferenceNode(n)) return n.typeName.text === "ReadonlyArray" ? `Vec<${typeOf(n.typeArguments[0], owner, field)}>` : n.typeName.text;
  const of = indexOf(n);
  if (of) return of.kind === K.UnknownKeyword ? "Map<String, Value>" : `IndexMap<String, ${typeOf(of, owner, field)}>`;
  if (ts.isTypeLiteralNode(n)) { struct(name, [...n.members], ""); return name; }
  const list = literals(n);
  if (list) {
    const refs = ts.isUnionTypeNode(n) ? n.types.map(unparen).filter(t => ts.isTypeReferenceNode(t)) : [];
    if (refs.length === 1 && ts.isUnionTypeNode(n) && n.types.map(unparen).every(t => t === refs[0] || isOpen(t))) return refs[0].typeName.text;
    stringEnum(name, list, `/// \`${owner}.${field}\`.\n`); return name;
  }
  if (ts.isUnionTypeNode(n)) return "Value"; // the params or the result of any method
  throw new Error(`${owner}.${field}: ${n.getText()}`);
}
function struct(name, members, doc, tag = null) { // `tag`: the key a tagged union already holds
  let body = "", rest = "";
  const keys = members.filter(m => !ts.isIndexSignatureDeclaration(m)).map(keyOf), isCamel = keys.filter(k => /[a-z][A-Z]/.test(k)).length > keys.filter(k => /[a-z]_/.test(k)).length;
  for (const m of members) {
    if (ts.isIndexSignatureDeclaration(m)) { rest = `    /// Every other key, as it came.\n    #[serde(flatten)]\n    pub extra: Map<String, Value>,\n`; continue; }
    const k = keyOf(m); if (k === tag) continue;
    const n = unparen(m.type), parts = ts.isUnionTypeNode(n) ? n.types.filter(t => !isNull(unparen(t))) : [n], nullable = ts.isUnionTypeNode(n) && parts.length < n.types.length;
    let t = typeOf(parts.length === 1 ? parts[0] : nullable && !literals(ts.factory.createUnionTypeNode(parts)) ? ts.factory.createKeywordTypeNode(K.UnknownKeyword) : nullable ? ts.factory.createUnionTypeNode(parts) : n, name, k);
    const attrs = [], optional = !!m.questionToken;
    if ((isCamel ? camel(k) : snake(k)) !== k) attrs.push(`rename = "${k}"`);
    if (t === "Value") { if (optional) attrs.push(`deserialize_with = "rt::serde_ext::present"`); }
    else if (optional && nullable) attrs.push(`deserialize_with = "super::nullable"`);
    else if (t.startsWith("Vec<")) attrs.push(`deserialize_with = "${optional ? "super::optional_vec" : "rt::serde_ext::lenient_vec"}"`);
    else attrs.push(`deserialize_with = "rt::serde_ext::lenient"`);
    if (optional) { attrs.push(`skip_serializing_if = "Option::is_none"`); t = nullable && t !== "Value" ? `Option<Option<${t}>>` : `Option<${t}>`; }
    else if (nullable && t !== "Value") throw new Error(`${name}.${k}: required and nullable`);
    body += (k === "_meta" ? "" : docs(m, "    ")) + (attrs.length ? `    #[serde(${attrs.join(", ")})]\n` : "") + `    pub ${ident(k)}: ${t},\n`;
  }
  push(`${doc}#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]\n#[serde(${isCamel ? `rename_all = "camelCase", ` : ""}default)]\npub struct ${name} {\n${body}${rest}}\n`);
}
// One member of a union told apart by a tag: { tag, value, type }.
function member(node, union) {
  const n = unparen(node), tagIn = ms => { const m = ms.find(m => ts.isPropertySignature(m) && literal(m.type) !== null); return m && { tag: keyOf(m), value: literal(m.type) }; };
  if (ts.isIntersectionTypeNode(n)) { const t = tagIn(n.types[1].members); return { ...t, type: n.types[0].typeName.text }; }
  if (ts.isTypeLiteralNode(n)) { const t = tagIn(n.members); if (!t) return null; const rest = n.members.filter(m => keyOf(m) !== t.tag); if (rest.length) struct(union + pascal(t.value), rest, `/// \`${union}\`'s \`${t.value}\`.\n`); return { ...t, type: rest.length ? union + pascal(t.value) : null }; }
  const d = ts.isTypeReferenceNode(n) && declared.get(n.typeName.text), t = d && ts.isInterfaceDeclaration(d) && tagIn(d.members);
  return t ? { ...t, type: n.typeName.text } : null;
}
const tagged = new Map(); // interfaces that are a tagged union's member → its tag
for (const [name, d] of declared) if (name === "XaiSessionUpdate") for (const t of d.type.types) if (ts.isTypeReferenceNode(t)) tagged.set(t.typeName.text, name);
function declare(name, d) {
  const doc = docs(d);
  if (BY_HAND[name]) return push(doc + BY_HAND[name]);
  if (ts.isInterfaceDeclaration(d)) return struct(name, [...d.members], doc + (tagged.has(name) ? `///\n/// Its \`sessionUpdate\` is not a field: it is the tag [\`${tagged.get(name)}\`] writes.\n` : ""), tagged.has(name) ? "sessionUpdate" : null);
  const n = unparen(d.type), list = literals(n);
  if (list && (ts.isUnionTypeNode(n) || literal(n) !== null)) return stringEnum(name, list, doc);
  if (ts.isTypeLiteralNode(n)) return struct(name, [...n.members], doc);
  if (!ts.isUnionTypeNode(n) || n.types.some(t => t.kind === K.NumberKeyword)) return push(`${doc}pub type ${name} = ${ts.isUnionTypeNode(n) ? "i64" : typeOf(n, name, "")};\n`);
  if (BY_SHAPE[name]) {
    const parts = n.types.map(unparen), find = key => parts.findIndex(p => (ts.isTypeLiteralNode(p) ? [...p.members] : [...declared.get(p.typeName.text).type.members]).some(m => keyOf(m) === key));
    const [[a, key], [b]] = BY_SHAPE[name], first = find(key), at = [first, 1 - first], types = at.map((i, j) => { const p = parts[i]; if (!ts.isTypeLiteralNode(p)) return p.typeName.text; const s = name + (j ? b : a); struct(s, [...p.members], `/// \`${name}\` ${j ? `without` : `with`} \`${key}\`.\n`); return s; });
    return push(`${doc}#[derive(Clone, Debug, PartialEq, Serialize)]\n#[serde(untagged)]\npub enum ${name} {\n    /// With \`${key}\`.\n    ${a}(${types[0]}),\n    ${b}(${types[1]}),\n}\nimpl Default for ${name} {\n    fn default() -> Self {\n        Self::${b}(Default::default())\n    }\n}\nimpl<'de> Deserialize<'de> for ${name} {\n    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {\n        let value = Value::deserialize(d)?;\n        if value.get("${key}").is_some() { serde_json::from_value(value).map(Self::${a}) } else { serde_json::from_value(value).map(Self::${b}) }.map_err(serde::de::Error::custom)\n    }\n}\n`);
  }
  let body = "", names = "", tag, last = null;
  for (const t of n.types) {
    const m = ts.isTypeLiteralNode(unparen(t)) && unparen(t).members.some(x => ts.isIndexSignatureDeclaration(x)) ? "open" : member(t, name);
    if (m === "open") continue;
    if (!m) { last = unparen(t).typeName.text; continue; }
    tag = m.tag; const v = pascal(m.value), type = MEMBER[`${name}.${m.value}`] ?? m.type;
    body += `    #[serde(rename = "${m.value}")]\n    ${v}${type ? `(${type})` : ""},\n`; names += `            Self::${v}${type ? "(_)" : ""} => "${m.value}",\n`;
  }
  const other = last ? last.slice(name.length) : "Unrecognized";
  body += last ? `    /// One without a \`${tag}\`, or with one this build does not know.\n    #[serde(untagged)]\n    ${other}(${last}),\n` : `    /// A \`${tag}\` this build does not know: the object as it came.\n    #[serde(untagged)]\n    Unrecognized(Value),\n`;
  names += `            Self::${other}(${last ? "_" : "value"}) => ${last ? `""` : `value.get("${tag}").and_then(Value::as_str).unwrap_or("")`},\n`;
  push(`${doc}#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]\n#[serde(tag = "${tag}")]\npub enum ${name} {\n${body}}\nimpl ${name} {\n    /// Its \`${tag}\`, \`""\` without one.\n    pub fn ${tag === "type" ? "type_name" : snake(tag)}(&self) -> &str {\n        match self {\n${names}        }\n    }\n}\nimpl Default for ${name} {\n    fn default() -> Self {\n        Self::${other}(${last ? "Default::default()" : "Value::Null"})\n    }\n}\n`);
}

const constOf = (f, name) => { const d = sources[f].statements.filter(ts.isVariableStatement).flatMap(s => [...s.declarationList.declarations].map(d => [s, d])).find(([, d]) => d.name.text === name); let e = d[1].initializer; while (ts.isAsExpression(e)) e = e.expression; return { doc: docs(d[0]), e }; };
const rust = e => e.kind === K.NullKeyword ? null : e.kind === K.TrueKeyword ? "true" : e.kind === K.FalseKeyword ? "false" : ts.isStringLiteral(e) ? JSON.stringify(e.text) : (() => { throw new Error(e.getText()); })();
const str = s => JSON.stringify(s);
function names(f, name) { // `{ key: "method" } as const`
  const { doc, e } = constOf(f, name), type = pascal(name.toLowerCase()), ps = [...e.properties];
  push(`/// The type of [\`${name}\`].\n#[derive(Clone, Copy, Debug)]\npub struct ${type} {\n${ps.map(p => `${docs(p, "    ")}    pub ${keyOf(p)}: &'static str,\n`).join("")}}\nimpl ${type} {\n    /// \`Object.values\`.\n    pub const fn values(&self) -> [&'static str; ${ps.length}] {\n        [${ps.map(p => `self.${keyOf(p)}`).join(", ")}]\n    }\n}\n${doc}pub const ${name}: ${type} = ${type} {\n${ps.map(p => `    ${keyOf(p)}: ${str(p.initializer.text)},\n`).join("")}};\n`);
}
function write(f, uses) {
  const body = items.join("\n"); items = [];
  let head = `//! Port of ${FROM}${f}.ts\n//!\n//! Written by \`generate.mjs\` at the crate's root; do not edit by hand.\n`;
  if (body.includes("Serialize,")) head += "use serde::{Deserialize, Serialize};\n";
  if (/\bMap</.test(body.replace(/IndexMap</g, ""))) head += "use serde_json::{Map, Value};\n"; else if (/\bValue\b/.test(body)) head += "use serde_json::Value;\n";
  if (body.includes("IndexMap<")) head += "use indexmap::IndexMap;\n";
  fs.writeFileSync(path.join(OUT, f + ".rs"), `${head}${uses}\n${body}`);
}
const alias = (f, name) => push(`${docs(declared.get(name)) || `/// One of the names in the table above.\n`}pub type ${name} = &'static str;\n`);

for (const t of ["AGENT_METHODS", "CLIENT_METHODS", "PROTOCOL_METHODS"]) names("meta", t);
push(`/// The ACP major version negotiated in \`initialize\`.\npub const ACP_PROTOCOL_VERSION: i64 = ${constOf("meta", "ACP_PROTOCOL_VERSION").e.text};\n/// The upstream release these tables were generated from.\npub const ACP_SCHEMA_RELEASE: &str = ${str(constOf("meta", "ACP_SCHEMA_RELEASE").e.text)};\n`);
for (const t of ["AgentMethodName", "ClientMethodName", "ProtocolMethodName", "AcpMethodName"]) alias("meta", t);
write("meta", "");

{
  const { doc, e } = constOf("methods", "ACP_METHOD_CATALOG"), rows = e.properties.map(p => [p.name.text, Object.fromEntries(p.initializer.properties.map(q => [keyOf(q), q.initializer.kind === K.NullKeyword ? null : q.initializer.text]))]);
  push(`rt::string_enum! {\n    /// Which side receives a method.\n    pub enum AcpMethodSide { Agent = "agent", Client = "client", Protocol = "protocol" }\n}\nrt::string_enum! {\n    /// \`Notification\`: the protocol defines no response type for it.\n    pub enum AcpMethodKind { Request = "request", Notification = "notification" }\n}\n\n/// One row of [\`ACP_METHOD_CATALOG\`].\n#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub struct AcpMethodDescriptor {\n    pub side: AcpMethodSide,\n    pub kind: AcpMethodKind,\n    /// The name of its params type in \`schema\`.\n    pub params: &'static str,\n    /// The name of its result type; \`None\` for a notification.\n    pub result: Option<&'static str>,\n}\n\n${doc}pub const ACP_METHOD_CATALOG: &[(&str, AcpMethodDescriptor)] = &[\n${rows.map(([m, r]) => `    (${str(m)}, AcpMethodDescriptor { side: AcpMethodSide::${pascal(r.side)}, kind: AcpMethodKind::${pascal(r.kind)}, params: ${str(r.params)}, result: ${r.result ? `Some(${str(r.result)})` : "None"} }),\n`).join("")}];\n\n/// \`ACP_METHOD_CATALOG[method]\`.\npub fn acp_method_descriptor(method: &str) -> Option<&'static AcpMethodDescriptor> {\n    ACP_METHOD_CATALOG.iter().find(|(name, _)| *name == method).map(|(_, descriptor)| descriptor)\n}\n`);
  const used = new Set();
  for (const [name, what] of [["AcpMethodParams", "params"], ["AcpMethodResult", "result"]]) push(`/// The ${what} of every method that has ${what === "params" ? "them" : "one"}, by method.\n#[derive(Clone, Debug, PartialEq)]\npub enum ${name} {\n${rows.filter(([, r]) => r[what]).map(([m, r]) => { used.add(r[what]); return `    /// \`${m}\`.\n    ${pascal(m)}(${r[what]}),\n`; }).join("")}}\n`);
  push(`/// A key of [\`ACP_METHOD_CATALOG\`].\npub type AcpMethodWithParams = &'static str;\n`);
  for (const t of ["CLIENT_HANDLED_METHODS", "AGENT_CALLABLE_METHODS"]) { const c = constOf("methods", t); push(`${c.doc}pub const ${t}: &[AcpMethodWithParams] = &[\n${c.e.elements.map(x => `    ${str(x.text)},\n`).join("")}];\n`); }
  write("methods", `use super::schema::{${[...used].sort().join(", ")}};\n`);
}

for (const s of sources.schema.statements) if (ts.isTypeAliasDeclaration(s)) declare(s.name.text, s);
write("schema", "");

push(`/// Every extension method may exist in a bare (\`x.ai/…\`) and an underscore-prefixed (\`_x.ai/…\`) spelling. Dispatch is an exact\n/// string match, so BOTH must be registered for each entry.\npub fn xai_method_spellings(bare: &str) -> [String; 2] {\n    [bare.to_owned(), format!("_{bare}")]\n}\n`);
names("xai", "XAI_EXTENSION_REQUESTS"); names("xai", "XAI_EXTENSION_NOTIFICATIONS"); alias("xai", "XaiExtensionRequestName"); alias("xai", "XaiExtensionNotificationName");
{
  const d = declared.get("XaiExtensionEntry"), doc = k => docs(d.members.find(m => keyOf(m) === k), "    ");
  push(`rt::string_enum! {\n    /// Whether an extension expects a JSON-RPC result.\n    pub enum XaiExtensionKind { Request = "request", Notification = "notification" }\n}\nrt::string_enum! {\n    /// The spelling the CLI used.\n    pub enum XaiObservedSpelling { Bare = "bare", Underscore = "underscore" }\n}\n\n/// One row of [\`XAI_EXTENSION_CATALOG\`].\n#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub struct XaiExtensionEntry {\n${doc("method")}    pub method: &'static str,\n    pub kind: XaiExtensionKind,\n${doc("observed")}    pub observed: bool,\n${doc("observedSpelling")}    pub observed_spelling: Option<XaiObservedSpelling>,\n${doc("observedWrapped")}    pub observed_wrapped: bool,\n    pub note: &'static str,\n}\n`);
  const cell = (k, e) => k === "kind" ? `XaiExtensionKind::${pascal(e.text)}` : k === "observedSpelling" ? (e.kind === K.NullKeyword ? "None" : `Some(XaiObservedSpelling::${pascal(e.text)})`) : rust(e);
  push(`/// The extension surface: every method, and what the captures showed of it.\npub const XAI_EXTENSION_CATALOG: &[XaiExtensionEntry] = &[\n${constOf("xai", "XAI_EXTENSION_CATALOG").e.elements.map(o => `    XaiExtensionEntry {\n${o.properties.map(p => `        ${snake(keyOf(p))}: ${cell(keyOf(p), p.initializer)},\n`).join("")}    },\n`).join("")}];\n`);
}
const SKIP = new Set(["XaiExtensionEntry", "XaiExtensionRequestName", "XaiExtensionNotificationName"]);
for (const s of sources.xai.statements) if ((ts.isTypeAliasDeclaration(s) || ts.isInterfaceDeclaration(s)) && !SKIP.has(s.name.text)) declare(s.name.text, s);
write("xai", "use super::schema::{SessionId, StopReason, TextContent, ToolCallId};\n");
