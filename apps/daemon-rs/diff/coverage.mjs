#!/usr/bin/env node
// Which of the daemon's routes the scenarios hit. The routes come from the TypeScript daemon itself: it
// is started once with a hook on Fastify's own registration (lib/route-probe.cjs); the hits from the
// last runs (last-*.json, written by run.mjs).
//
// node coverage.mjs [--all]     --all also lists the routes that are covered, with their answers
import { copyFileSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { BASE, DIFF_DIR } from "./lib/paths.mjs";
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

const hits = readdirSync(BASE).filter((name) => /^last-\w+-\w+\.json$/.test(name)).flatMap((name) => Object.entries(JSON.parse(readFileSync(join(BASE, name), "utf8"))).flatMap(([scenario, { requests }]) => requests.map((request) => [scenario, request])));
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

const all = [...routes.values()].sort((a, b) => (a.url < b.url ? -1 : a.url > b.url ? 1 : 0));
const covered = all.filter((route) => route.answers.size > 0);
const succeeded = covered.filter((route) => [...route.answers.keys()].some((status) => Number(status) < 400));
if (process.argv.includes("--all")) for (const { method, url, answers } of covered) console.log(`${method.padEnd(6)} ${url}  ${[...answers.keys()].sort().join(" ")}`);
const missing = all.filter((route) => route.answers.size === 0);
if (missing.length > 0) console.log("\nnot hit:");
let unexplained = 0;
for (const { method, url } of missing) {
  const reason = UNTESTED.find(([pattern]) => pattern.test(`${method} ${url}`))?.[1];
  if (!reason) unexplained++;
  console.log(`  ${method.padEnd(6)} ${url}  ${reason ?? "NO REASON GIVEN"}`);
}
console.log(`\n${covered.length}/${all.length} routes hit (${succeeded.length} of them with a success), ${missing.length} not hit${unexplained ? `, ${unexplained} without a reason` : ""}`);
process.exit(unexplained > 0 ? 1 : 0);
