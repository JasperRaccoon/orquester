// Writes ./protocol and ./meta.ts from the full output of `codex app-server generate-ts --experimental`:
// only the client requests listed here, everything the server can send, and the types those need.
// Run:  node regenerate-meta.mjs <full-ts-dir> <cliVersion>      (see ./README.md)
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";

const [, , FULL, CLI_VERSION] = process.argv;
if (!FULL || !CLI_VERSION) throw new Error("usage: regenerate-meta.mjs <full-ts-dir> <cliVersion>");
const HERE = import.meta.dirname;
const OUT = path.join(HERE, "protocol");
if (path.resolve(FULL) === OUT) throw new Error("the input is the FULL generator output, not the trimmed ./protocol");

/** The roots: the client requests the chat adapter sends through `CodexPeer.request`. Add one here to send a new one. */
const CLIENT_REQUESTS = [
  "initialize",
  "account/login/start",
  "account/rateLimits/read",
  "account/read",
  "config/mcpServer/reload",
  "config/read",
  "mcpServer/resource/read",
  "mcpServer/tool/call",
  "mcpServerStatus/list",
  "model/list",
  "skills/list",
  "thread/compact/start",
  "thread/fork",
  "thread/goal/clear",
  "thread/goal/get",
  "thread/goal/set",
  "thread/resume",
  "thread/revert",
  "thread/settings/update",
  "thread/start",
  "thread/turns/list",
  "thread/unsubscribe",
  "turn/interrupt",
  "turn/start"
];

/** Results the `FooParams` -> `FooResponse` rule cannot reach, resolved by hand against the generated file list. */
const RESULT_OVERRIDES = { "config/mcpServer/reload": "McpServerRefreshResponse" };

const read = (rel) => readFileSync(path.join(FULL, rel), "utf8");

/** The `{ "method": "x", …, params: T }` arms of a generated union, as `{ method, params }`. */
function parseUnion(name) {
  const src = read(`${name}.ts`);
  const at = src.indexOf(`export type ${name} =`);
  if (at < 0) throw new Error(`${name} not found`);
  const arm = /\{\s*"method":\s*"([^"]+)"(?:,\s*id:\s*RequestId)?(?:,\s*"?params"?\??:\s*([A-Za-z0-9_]+)(?:\s*\|\s*(?:undefined|null))?)?\s*,?\s*\}/g;
  const body = src.slice(at);
  const arms = [...body.matchAll(arm)].map((m) => ({ method: m[1], params: m[2] === "undefined" ? null : (m[2] ?? null) }));
  if (arms.length !== body.split('"method":').length - 1) throw new Error(`${name}: an arm of a shape this parser does not know`);
  return arms;
}

/** Type name -> its module relative to ./protocol; the root wins over v2. */
const resolveType = (name) => [name, `v2/${name}`].find((module) => existsSync(path.join(FULL, `${module}.ts`))) ?? null;

function paramsOf({ method, params }) {
  if (params === null) return null;
  const module = resolveType(params);
  if (!module) throw new Error(`${method}: no params type ${params}`);
  return module;
}

function resultOf({ method, params }) {
  const camel = method
    .split(/[/_]/)
    .map((s) => s.charAt(0).toUpperCase() + s.slice(1))
    .join("");
  const candidates = [RESULT_OVERRIDES[method], params?.replace(/Params$/, "Response"), `${camel}Response`, camel];
  for (const candidate of candidates) {
    const module = candidate && candidate !== params && resolveType(candidate);
    if (module) return module;
  }
  throw new Error(`${method}: no result type found; add it to RESULT_OVERRIDES`);
}

const allClientRequests = parseUnion("ClientRequest");
for (const method of CLIENT_REQUESTS) {
  if (!allClientRequests.some((e) => e.method === method)) throw new Error(`${method} is not a client request of this CLI`);
}
const withResult = (e) => ({ method: e.method, params: paramsOf(e), result: resultOf(e) });
const clientRequests = allClientRequests.filter((e) => CLIENT_REQUESTS.includes(e.method)).map(withResult);
const serverRequests = parseUnion("ServerRequest").map(withResult);
const serverNotifications = parseUnion("ServerNotificationEnvelope").map((e) => ({ method: e.method, params: paramsOf(e) }));
const clientNotifications = parseUnion("ClientNotification");

// ./protocol: the types the methods name and what those import, as the generator wrote them.
const methodTypes = [...clientRequests, ...serverRequests, ...serverNotifications].flatMap((e) => [e.params, e.result]).filter(Boolean);
const kept = new Set(methodTypes);
for (const module of kept) {
  for (const [, from] of read(`${module}.ts`).matchAll(/^import type .* from "(.+)";$/gm)) {
    kept.add(path.posix.join(path.posix.dirname(module), from));
  }
}
rmSync(OUT, { recursive: true, force: true });
for (const module of kept) {
  mkdirSync(path.dirname(path.join(OUT, module)), { recursive: true });
  cpSync(path.join(FULL, `${module}.ts`), path.join(OUT, `${module}.ts`));
}
for (const dir of ["", "v2/"]) {
  const lines = read(`${dir}index.ts`).split("\n");
  const barrel = lines.filter((line) => {
    const from = /^export type .* from "\.\/(.+)";$/.exec(line)?.[1];
    return from === undefined || kept.has(dir + from);
  });
  writeFileSync(path.join(OUT, dir, "index.ts"), barrel.join("\n"));
}

// ./meta.ts
const baseOf = (module) => path.posix.basename(module);
const alias = (module) => (module ? (module.startsWith("v2/") ? "V2" : "") + baseOf(module) : "undefined");
const importBlock = [...new Set(methodTypes)]
  .sort((a, b) => alias(a).localeCompare(alias(b)))
  .map((module) => {
    const as = alias(module) === baseOf(module) ? "" : ` as ${alias(module)}`;
    return `import type { ${baseOf(module)}${as} } from "./protocol/${module}";`;
  })
  .join("\n");

const key = (method) => (/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(method) ? method : JSON.stringify(method));
const byMethod = (name, entries, field, doc) =>
  `/** ${doc} */\nexport interface ${name} {\n` +
  entries.map((e) => `  readonly ${key(e.method)}: ${alias(e[field])};`).join("\n") +
  `\n}\n`;

writeFileSync(
  path.join(HERE, "meta.ts"),
  `// GENERATED — do not edit by hand. See ./README.md for the regeneration commands.
// Source: \`codex app-server generate-ts --experimental\` from codex-cli ${CLI_VERSION}.
//
// The methods of the app-server protocol with their params/result types: the client->server requests this
// program sends (the list in ./regenerate-meta.mjs), and every server->client request and server notification.

${importBlock}

/** Every server->client request method. Each one MUST be answered or the turn wedges. */
export const SERVER_REQUEST_METHODS = {
${serverRequests.map((e) => `  ${key(e.method)}: ${JSON.stringify(e.method)},`).join("\n")}
} as const;

${byMethod("ClientRequestParamsByMethod", clientRequests, "params", "Typed params map for client->server requests.")}
${byMethod("ClientRequestResultsByMethod", clientRequests, "result", "Typed result map for client->server requests.")}
${byMethod("ServerRequestParamsByMethod", serverRequests, "params", "Typed params map for server->client requests.")}
${byMethod("ServerRequestResultsByMethod", serverRequests, "result", "Typed result map for server->client requests.")}
${byMethod("ServerNotificationParamsByMethod", serverNotifications, "params", "Typed params map for server notifications.")}
export type ClientRequestMethod = keyof ClientRequestParamsByMethod;
export type ClientNotificationMethod = ${clientNotifications.map((e) => JSON.stringify(e.method)).join(" | ")};
export type ServerRequestMethod = keyof typeof SERVER_REQUEST_METHODS;
export type ServerNotificationMethod = keyof ServerNotificationParamsByMethod;
`
);
console.log(
  `${kept.size} types, ${clientRequests.length} client requests, ${serverRequests.length} server requests, ` +
    `${serverNotifications.length} server notifications`
);
