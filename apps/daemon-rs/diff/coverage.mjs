#!/usr/bin/env node
// What of the daemon the scenarios hit: routes, WebSocket messages, bus events, MCP tools and workflow
// blocks. The routes come from the TypeScript daemon itself, started once with a hook on Fastify's own
// registration (lib/route-probe.cjs); the rest is read from its source; the hits are those of the last
// runs (last-*.json, written by run.mjs).
//
// node coverage.mjs [--all]     --all also lists what is covered, with its answers
import { copyFileSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { BASE, CHECKOUT, DIFF_DIR } from "./lib/paths.mjs";
import { Run } from "./lib/runner.mjs";
import { daemonSpec } from "./lib/specs.mjs";
import { UNTESTED } from "./untested.mjs";

const routesFile = join(BASE, "routes.tsv");
const run = new Run({ jobs: 1 });
const probe = await run.side({ name: "routes", index: 0, async run(d) {
  await d.start({ env: { NODE_OPTIONS: `--require ${join(DIFF_DIR, "lib/route-probe.cjs")}`, DIFF_ROUTES_FILE: join(d.root, "routes") } });
  copyFileSync(join(d.root, "routes"), routesFile);
} }, "l", daemonSpec("ts"));
run.cleanup();
if (probe.error) { console.error(probe.error.message); process.exit(2); }

const routes = new Map();
for (const line of readFileSync(routesFile, "utf8").split("\n").filter(Boolean)) {
  const [app, method, url] = line.split("\t");
  if (method === "HEAD" || method === "OPTIONS") continue; // Fastify's own twins of GET.
  const key = `${method} ${url}`;
  if (!routes.has(key)) routes.set(key, { method, url, apps: new Set(), answers: new Map() });
  routes.get(key).apps.add(app === "0" ? "unix" : "tcp");
}

const last = readdirSync(BASE).filter((name) => /^last-\w+-\w+\.json$/.test(name)).flatMap((name) => Object.entries(JSON.parse(readFileSync(join(BASE, name), "utf8"))));
const hits = last.flatMap(([scenario, { requests }]) => requests.map((request) => [scenario, request]));
/** The route Fastify picks: literal segments before parameters, a wildcard last. */
const matchers = [...routes.values()].map((route) => ({
  route,
  test: new RegExp(`^${route.url.split("/").map((part) => (part === "*" ? ".*" : part.split(/(:[A-Za-z]+)/).map((piece) => (piece.startsWith(":") ? "[^/]+" : piece.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"))).join(""))).join("/")}/?$`),
  rank: route.url.split("/").map((part) => (part === "*" ? "2" : part.includes(":") ? "1" : "0")).join("")
})).sort((a, b) => (a.rank < b.rank ? -1 : a.rank > b.rank ? 1 : 0));
for (const [scenario, request] of hits) {
  const [method, path, status] = request.split(" ");
  const found = matchers.find(({ route, test }) => route.method === method && test.test(path));
  if (!found) continue;
  const { answers } = found.route;
  if (!answers.has(status)) answers.set(status, new Set());
  answers.get(status).add(scenario);
}

let unexplained = 0;
/** Prints what of a kind nothing hits, each with its reason in untested.mjs. */
function missed(kind, names) {
  if (names.length > 0) console.log(`\n${kind} not hit:`);
  for (const name of names) {
    const reason = UNTESTED.find(([pattern]) => pattern.test(`${kind === "routes" ? "" : `${kind} `}${name}`))?.[1];
    if (!reason) unexplained++;
    console.log(`  ${name}  ${reason ?? "NO REASON GIVEN"}`);
  }
}
const every = process.argv.includes("--all");

const all = [...routes.values()].sort((a, b) => (a.url < b.url ? -1 : a.url > b.url ? 1 : 0));
const covered = all.filter((route) => route.answers.size > 0);
const succeeds = (route) => [...route.answers.keys()].some((status) => Number(status) < 400);
if (every) for (const { method, url, answers } of covered) console.log(`${method.padEnd(6)} ${url}  ${[...answers.keys()].sort().join(" ")}`);
missed("routes", all.filter((route) => route.answers.size === 0).map(({ method, url }) => `${method} ${url}`));
missed("success", covered.filter((route) => !succeeds(route)).map(({ method, url }) => `${method} ${url}`));

// ---- the rest, as the source names it -----------------------------------------------------------
const files = (dir) => readdirSync(join(CHECKOUT, dir), { withFileTypes: true, recursive: true }).filter((entry) => entry.isFile() && /(?<!\.test)\.ts$/.test(entry.name)).map((entry) => readFileSync(join(entry.parentPath, entry.name), "utf8"));
const wire = files("packages/api/src");
const daemon = files("apps/daemon/src");
const source = [...wire, ...daemon].join("\n");
const constants = new Map([...source.matchAll(/const ([A-Z][A-Z0-9_]+) = "([^"]+)"/g)].map(([, name, value]) => [name, value]));
const uses = new Set(last.flatMap(([, entry]) => entry.uses ?? []));
/** The `t`/`type` words of a union type. */
const words = (name) => {
  const text = wire.join("\n");
  const from = text.search(new RegExp(`export type ${name}\\b`));
  if (from < 0) throw new Error(`packages/api has no ${name}`);
  const rest = text.slice(from + 10);
  const to = rest.search(/\nexport |\n\/\/ |\nconst /);
  const body = rest.slice(0, to < 0 ? undefined : to).replace(/\/\*[\s\S]*?\*\//g, "");
  return [...new Set([...body.matchAll(/^ {2}\| [({]*(?:\s*\/\*\*.*\*\/)?\s*(?:t|type): ((?:"[a-zA-Z]+"(?: \| )?)+)/gm)].flatMap(([, list]) => [...list.matchAll(/"([a-zA-Z]+)"/g)].map(([, word]) => word)))];
};
const count = (kind, names) => {
  const hit = names.filter((name) => uses.has(name));
  if (every) for (const name of hit) console.log(`${kind}: ${name}`);
  missed(kind, names.filter((name) => !uses.has(name)).sort());
  return `${hit.length}/${names.length} ${kind}`;
};
const messages = [
  ["/ws >", words("TerminalStreamClientFrame")], ["/ws <", words("TerminalStreamServerFrame")],
  ["/ws-speech >", [...words("SpeechCommand"), "binary"]], ["/ws-speech <", words("SpeechEvent")],
  ["/ws-browser >", words("BrowserClientMessage")], ["/ws-browser <", ["state", ...words("BrowserServerJsonMessage"), "binary"]]
].flatMap(([way, names]) => names.map((name) => `ws ${way} ${name}`));
const events = new Set([...source.matchAll(/publish\(\s*(?:"[\w-]+"|[A-Z_]+),\s*(?:"([\w.-]+)"|([A-Z_]+))/g)].map(([, text, name]) => text ?? constants.get(name)).filter(Boolean));
for (const [name, value] of constants) if (/^(DEVICES|KNOWLEDGE)_\w*EVENT$/.test(name)) events.add(value);
const tools = new Set([...files("apps/daemon/src/mcp/tools").join("\n").matchAll(/^\s+name: (?:"([a-z_]+)"|([A-Z_]+_TOOL_NAME)),$/gm)].map(([, text, name]) => text ?? constants.get(name)));
const blocks = [.../WORKFLOW_NODE_TYPES = \[([^\]]+)\]/.exec(files("packages/config/src").join("\n"))[1].matchAll(/"([\w.]+)"/g)].map(([, type]) => type);
const ran = (type) => [...uses].some((use) => use.startsWith(`block ${type} `) && !/ (skipped|pending|queued)$/.test(use));

const totals = [
  `${covered.length}/${all.length} routes hit (${covered.filter(succeeds).length} of them with a success)`,
  count("WebSocket messages", messages),
  count("bus events", [...events].map((name) => `event ${name}`)),
  count("MCP tools answering", [...tools].map((name) => `tool ${name} ok`)),
  `${blocks.filter(ran).length}/${blocks.length} workflow blocks run`
];
if (every) for (const use of [...uses].filter((name) => name.startsWith("block ")).sort()) console.log(use);
missed("workflow blocks", blocks.filter((type) => !ran(type)));
console.log(`\n${totals.join("\n")}${unexplained ? `\n${unexplained} without a reason` : ""}`);
process.exit(unexplained > 0 ? 1 : 0);
