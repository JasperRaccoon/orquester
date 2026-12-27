#!/usr/bin/env node
// generate-meta.mjs [out]: rewrites generated/meta.rs, the method catalogue of `codex app-server`, from
// apps/daemon/src/agent-host/adapters/codex/_generated/meta.ts. Run it again after that file is regenerated; the types
// under generated/protocol come from `node crates/orq-adapter-codex-1/generate.mjs orq-adapter-codex-2`.
import fs from "node:fs"; import path from "node:path"; import { createRequire } from "node:module";
const HERE = import.meta.dirname, REPO = path.join(HERE, "../../../..");
const ts = createRequire(path.join(REPO, "apps/daemon/package.json"))("typescript");
const TS = "apps/daemon/src/agent-host/adapters/codex/_generated/meta.ts";
const out = process.argv[2] ?? path.join(HERE, "src/agent_host/adapters/codex/generated/meta.rs");
const text = fs.readFileSync(path.join(REPO, TS), "utf8"), sf = ts.createSourceFile(TS, text, ts.ScriptTarget.Latest, true);

// The same variant names as generate.mjs gives the `ServerRequest` union.
const words = s => (/^[A-Z0-9_]+$/.test(s) ? s.toLowerCase() : s).split(/[^A-Za-z0-9]+/).filter(Boolean);
const pascal = s => words(s).map(w => w[0].toUpperCase() + w.slice(1)).join("");
const q = s => JSON.stringify(s);

const tables = new Map(), types = new Map(), docs = new Map(), imported = new Map();
const nameOf = m => m.name.text;
for (const s of sf.statements) {
  const at = (ts.getLeadingCommentRanges(text, s.getFullStart()) ?? []).filter(r => text.startsWith("/**", r.pos)).pop();
  const doc = at ? text.slice(at.pos + 3, at.end - 2).split("\n").map(l => l.replace(/^\s*\*? ?/, "").trimEnd()).filter(Boolean).map(l => `/// ${l}\n`).join("") : "";
  if (ts.isImportDeclaration(s)) for (const e of s.importClause.namedBindings.elements) imported.set(e.name.text, s.moduleSpecifier.text.replace("./protocol/", ""));
  if (ts.isInterfaceDeclaration(s)) { docs.set(s.name.text, doc); types.set(s.name.text, new Map(s.members.map(m => [nameOf(m), ts.isTypeReferenceNode(m.type) ? m.type.typeName.text : null]))); }
  if (ts.isVariableStatement(s)) for (const d of s.declarationList.declarations) {
    const v = ts.isAsExpression(d.initializer) ? d.initializer.expression : d.initializer; docs.set(d.name.text, doc);
    tables.set(d.name.text, ts.isStringLiteral(v) ? v.text : ts.isArrayLiteralExpression(v) ? v.elements.map(e => e.text)
      : new Map(v.properties.map(p => [nameOf(p), ts.isStringLiteral(p.initializer) ? p.initializer.text : null])));
  }
}
// `V2X` is `v2::X`; one root type and its v2 twin keep apart that way.
const rust = alias => { const m = alias && imported.get(alias); return !alias ? "()" : m.startsWith("v2/") ? `v2::${m.slice(3)}` : `protocol::${m}`; };

const list = name => `${docs.get(name)}pub const ${name}: &[&str] = &[\n${[...(tables.get(name).keys?.() ?? [])].map(k => { const v = Array.isArray(tables.get(name)) ? tables.get(name)[k] : k; return `    ${q(v)},\n`; }).join("")}];\n`;
const typeNames = name => { const t = tables.get(name), open = [...t.values()].includes(null);
  return `${docs.get(name)}pub const ${name}: &[(&str, ${open ? "Option<&str>" : "&str"})] = &[\n${[...t].map(([k, v]) => `    (${q(k)}, ${open ? (v === null ? "None" : `Some(${q(v)})`) : q(v)}),\n`).join("")}];\n`; };
const methods = (name, table) => { const m = [...tables.get(table).keys()], v = m.map(pascal); if (new Set(v).size !== v.length) throw new Error(`${table}: variants collide`);
  return `orq_adapter_codex_1::string_enum! {\n    /// A key of [\`${table}\`]; any other method is kept in \`Unrecognized\`.\n    pub enum ${name} {\n${m.map((k, i) => `        ${v[i]} = ${q(k)},\n`).join("")}    }\n}\n`; };
const calls = (mod, macro, table, params, results) => `${macro}! {\n${[...tables.get(table).keys()].map(k => `    ${pascal(k)}: ${rust(types.get(params).get(k))}${results ? ` => ${rust(types.get(results).get(k))}` : ""},\n`).join("")}}\n`;

const all = [...tables.keys()], METHODS = all.filter(n => /^(CLIENT|SERVER)_.*_METHODS$/.test(n)), TYPES = all.filter(n => n.endsWith("_TYPES")), ONLY = all.filter(n => n.startsWith("EXPERIMENTAL_ONLY_"));
fs.writeFileSync(out, `//! Port of ${TS}
//! Written by \`generate-meta.mjs\`; do not edit by hand.
//!
//! The method catalogue of the app-server protocol, with the params/result type of every client->server request,
//! server->client request and server notification.
//!
//! TS indexes its \`…ByMethod\` interfaces with a method name. Here every method is also a type, in the module of its
//! direction, and \`ClientRequestParamsByMethod<client_request::ThreadStart>\` is \`v2::ThreadStartParams\`: a generic
//! \`request<TMethod>(method, params)\` is \`fn request<M: ClientRequestOf>(&self, params: M::Params) -> … M::Result\`.
use super::protocol::{self, v2};
use serde::{Serialize, de::DeserializeOwned};

${METHODS.map(list).join("\n")}
${TYPES.map(typeNames).join("\n")}
/// One client->server request method, as a type.
pub trait ClientRequestOf: 'static {
    /// The method on the wire.
    const METHOD: ClientRequestMethod;
    /// What the request carries; \`()\`, which serialises as \`null\`, for a method that has no \`params\` key at all.
    type Params: Serialize + DeserializeOwned + Clone + std::fmt::Debug + 'static;
    /// What the server answers.
    type Result: Serialize + DeserializeOwned + Clone + std::fmt::Debug + 'static;
}

/// One server->client request method, as a type.
pub trait ServerRequestOf: 'static {
    /// The method on the wire.
    const METHOD: ServerRequestMethod;
    /// What the request carries.
    type Params: Serialize + DeserializeOwned + Clone + std::fmt::Debug + 'static;
    /// The shape WE must send back.
    type Result: Serialize + DeserializeOwned + Clone + std::fmt::Debug + 'static;
}

/// One server notification method, as a type.
pub trait ServerNotificationOf: 'static {
    /// The method on the wire.
    const METHOD: ServerNotificationMethod;
    /// What the notification carries.
    type Params: Serialize + DeserializeOwned + Clone + std::fmt::Debug + 'static;
}

${docs.get("ClientRequestParamsByMethod")}pub type ClientRequestParamsByMethod<M> = <M as ClientRequestOf>::Params;
${docs.get("ClientRequestResultsByMethod")}pub type ClientRequestResultsByMethod<M> = <M as ClientRequestOf>::Result;
${docs.get("ServerRequestParamsByMethod")}pub type ServerRequestParamsByMethod<M> = <M as ServerRequestOf>::Params;
${docs.get("ServerRequestResultsByMethod")}pub type ServerRequestResultsByMethod<M> = <M as ServerRequestOf>::Result;
${docs.get("ServerNotificationParamsByMethod")}pub type ServerNotificationParamsByMethod<M> = <M as ServerNotificationOf>::Params;

/// A module of method types: \`Name: Params => Result\`, or \`Name: Params\` for notifications.
macro_rules! methods {
    ($(#[$meta:meta])* $mod:ident, $of:ident, $method:ident { $($name:ident: $params:ty $(=> $result:ty)?,)+ }) => {
        $(#[$meta])*
        pub mod $mod {
            use super::{$method, $of, protocol, v2};
            $(
                #[doc = concat!("\`", stringify!($method), "::", stringify!($name), "\`.")]
                #[derive(Clone, Copy, Debug, Default)]
                pub struct $name;
                impl $of for $name {
                    const METHOD: $method = $method::$name;
                    type Params = $params;
                    $(type Result = $result;)?
                }
            )+
        }
    };
}

${[["client_request", "Every client->server request method, as a type.", "ClientRequest", "CLIENT_REQUEST_METHODS", "ClientRequestResultsByMethod"], ["server_request", "Every server->client request method, as a type.", "ServerRequest", "SERVER_REQUEST_METHODS", "ServerRequestResultsByMethod"], ["server_notification", "Every server notification method, as a type.", "ServerNotification", "SERVER_NOTIFICATION_METHODS", null]]
  .map(([mod, doc, base, table, results]) => calls(mod, "methods", table, `${base}ParamsByMethod`, results).replace("methods! {\n", `methods! {\n    /// ${doc}\n    ${mod}, ${base}Of, ${base}Method {\n`).replace(/^    (\w+: .*,)$/gm, "        $1").replace(/\}\n$/, "    }\n}\n")).join("\n")}
${[["ClientRequestMethod", "CLIENT_REQUEST_METHODS"], ["ClientNotificationMethod", "CLIENT_NOTIFICATION_METHODS"], ["ServerRequestMethod", "SERVER_REQUEST_METHODS"], ["ServerNotificationMethod", "SERVER_NOTIFICATION_METHODS"]].map(a => methods(...a)).join("\n")}
${ONLY.map(n => list(n).replace(docs.get(n), docs.get(n) || `/// The same for ${words(n).slice(2).join(" ")}.\n`)).join("\n")}
${docs.get("CODEX_PROTOCOL_CLI_VERSION")}pub const CODEX_PROTOCOL_CLI_VERSION: &str = ${q(tables.get("CODEX_PROTOCOL_CLI_VERSION"))};
`);
console.log(`meta.rs: ${METHODS.map(m => `${tables.get(m).size} ${m}`).join(", ")}`);
