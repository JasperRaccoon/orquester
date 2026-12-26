// Tailscale on the daemon's host, answered by the fakes `tailscale` and `sudo`: the tailnet
// address, who may change it, shared previews, machines of the tailnet. And a plugin whose
// downloaded versions are already there.
import { createServer } from "node:http";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Chat, forChats, providerReady } from "../lib/chat.mjs";
import { seedProject } from "../lib/seed.mjs";
import { until } from "../lib/side.mjs";

const NAME = "server.tail0000.ts.net";

/** A dev server on a port of its own, above `above`: previews are listed by their port. */
async function page(d, name, above = 0) {
  const server = createServer((_, answer) => answer.end(name));
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const { port } = server.address();
  if (port < above) { server.close(); return page(d, name, above); }
  d.pairs.push([String(port), `<${name}>`]);
  d.streams.push({ stop: () => { server.closeAllConnections(); server.close(); } });
  return { port, stop: () => new Promise((done) => { server.closeAllConnections(); server.close(done); }) };
}

async function tailnet(d) {
  const file = join(d.root, "fake", "tailscale.json");
  const read = () => JSON.parse(readFileSync(file, "utf8"));
  const set = (change) => { let now = {}; try { now = read(); } catch { /* the first */ } writeFileSync(file, JSON.stringify({ ...now, ...change })); };
  // The app that has the default port already is somebody else's.
  set({ backend: "Stopped", name: NAME, certs: false, operator: "", sudo: false, serve: { 10000: "http://127.0.0.1:9" }, peers: [["nLaptop", "Laptop", "macOS", "100.64.0.2"], ["nPhone", "Phone", "iOS", "100.64.0.3"], ["nOld", "Old", "windows", "100.64.0.4", { Online: false, LastSeen: "2026-01-02T03:04:05Z" }]] });
  const dir = seedProject(d);
  forChats(d);
  await d.start();
  await d.events();
  const https = "/api/tailnet/https";
  const look = (step) => d.get(https, { step });
  await look("Tailscale is stopped");
  await d.post(https, undefined, { step: "an address while it is stopped" });
  set({ backend: "Running", name: "" });
  await look("no name yet");
  set({ name: NAME });
  await look("no certificates");
  await d.post(https, undefined, { step: "an address with no certificates" });
  set({ certs: true });
  await look("ready");
  await d.post(https, undefined, { step: "an address nobody may make" });
  await look("after the refusal");
  await d.post("/api/tailnet/operator", undefined, { step: "make the daemon the operator, with a password" });
  set({ sudo: true });
  await d.post(https, undefined, { step: "an address through sudo" });
  await d.post("/api/tailnet/operator", undefined, { step: "make the daemon the operator" });
  await d.post("/api/tailnet/operator", undefined, { step: "make it the operator again" });
  await d.post(https, undefined, { step: "the address again" });
  // Who is on the tailnet is read again every so often.
  await until("the tailnet has been read", async () => (await d.get("/api/machines", { quiet: true })).json.machines.length > 1);
  await d.get("/api/machines", { step: "the machines of the tailnet" });
  // The address serves the boxes too.
  await d.put("/api/plugins/ephemeral-vms", { enabled: true });
  await d.post("/api/boxes/connection/tailscale-serve", undefined, { step: "the boxes use it" });
  await d.get("/api/boxes/connection");
  const made = (await d.post("/api/boxes/byo", { kind: "linux", name: "Laptop" })).json;
  await d.delete(https, { step: "take it away while a machine uses it" });
  await d.delete(`/api/boxes/byo/${made?.box?.id}`);
  await d.delete(https, { step: "take it away" });
  await d.post(https, undefined, { step: "and make it again" });

  const dev = await page(d, "DEV");
  const other = await page(d, "OTHER", dev.port);
  const previews = "/api/tailnet/previews";
  await d.post(previews, { port: dev.port }, { step: "share a preview" });
  await d.post(previews, { port: dev.port }, { step: "share it again" });
  await d.post(previews, { port: 80 });
  const gone = await page(d, "GONE");
  await gone.stop();
  await d.post(previews, { port: gone.port }, { step: "share a port nobody listens on" });
  await d.get(previews, { step: "the previews" });
  await providerReady(d, "grok");
  const chat = await Chat.open(d, "grok", dir, { runtimeMode: "full-access" });
  await chat.tools([["share_preview", { port: other.port }], ["share_preview", { port: gone.port }], ["unshare_preview", { port: dev.port }]], "the chat shares one");
  await d.get(`${previews}?threadId=${chat.id}`, { step: "the chat's previews" });
  await chat.tools([["unshare_preview", { port: other.port }], ["share_preview", { port: other.port }]], "and takes it back, and shares it");
  await chat.close();
  await until("its preview went with it", async () => (await d.get(previews, { quiet: true })).json.previews.length === 1);
  d.record("what Tailscale serves", read().serve);
  await d.delete(`${previews}/${dev.port}`, { step: "stop the preview" });
  await d.delete(`${previews}/${dev.port}`, { step: "stop it again" });

  // The route is somebody's to remove: the daemon makes its own again, and never takes another's.
  await d.stop({ step: "daemon stops for a restart" });
  const { serve } = read();
  const own = Object.keys(serve).find((port) => serve[port].endsWith(`:${d.port}`));
  set({ serve: { 10000: serve[10000] } });
  await d.start();
  await d.events();
  await until("the address is back", () => read().serve[own]);
  await look("after a restart");
  await d.stop({ step: "daemon stops once more" });
  set({ serve: { 10000: serve[10000], [own]: "http://127.0.0.1:9" } });
  await d.start();
  await d.events();
  await look("another app took its port");
  await d.post(https, undefined, { step: "set it up beside that app" });
  await d.delete(`${https}?confirm=true`, { step: "take the address away" });
  await d.delete(https, { step: "take it away again" });
  d.record("what Tailscale serves at the end", read().serve);
  const asked = readFileSync(join(d.root, "fake", "tailscale.log"), "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line)).filter(({ args }) => !(args[0] === "status" || args[1] === "status" || args[0] === "debug"));
  d.record("what Tailscale was asked to change", asked);
  await d.stop();
  d.recordAppdir("appdir on disk", { skip: (path) => /agent\/threads/.test(path) });
  d.recordLogs();
}

/** A checker with two versions on disk: which one runs, back to the one before, and all removed. */
async function versions(d) {
  const at = "2026-01-02T03:04:05.000Z";
  const version = (name) => ({ version: name, integrity: `sha512-${name}`, installedAt: at });
  const engine = { current: version("1.2.0"), previous: version("1.1.0"), lastCheckAt: at };
  d.seed("plugins.json", { version: 1, later: { kept: true }, plugins: { "ts-rust": { enabled: true, engine: "tsrs", tsrs: engine, ...engine, note: "kept" }, unknown: { a: 1 } } });
  const binary = "#!/bin/sh\necho \"Version $0\"\n";
  for (const [folder, name] of [["plugins/ts-rust/tsrs", "tsrs"], ["plugins/ts-rust", "tsc"]]) for (const each of ["1.1.0", "1.2.0"]) d.seed(`${folder}/versions/${each}/${name}`, binary, 0o755);
  await d.start();
  await d.events();
  const at1 = "/api/plugins/ts-rust";
  const idle = () => until("nothing is being fetched", async () => { const plugin = (await d.get("/api/plugins", { quiet: true })).json.plugins.find((row) => row.id === "ts-rust"); return plugin.job === "idle"; });
  await idle();
  await d.get("/api/plugins", { step: "two versions of each engine" });
  await d.post(`${at1}/rollback`, undefined, { step: "back to the one before" });
  await d.post(`${at1}/rollback`, undefined, { step: "and forth" });
  await d.put(at1, { engine: "tsc-rs" }, { step: "the other engine" });
  await idle();
  await d.post(`${at1}/rollback`, undefined, { step: "back, in the other engine" });
  await d.delete(`${at1}/downloads`, { step: "remove the downloads while it is on" });
  await d.put(at1, { enabled: false });
  await idle();
  await d.delete(`${at1}/downloads`, { step: "remove the downloads" });
  await d.post(`${at1}/rollback`, undefined, { step: "back to nothing" });
  d.recordEvents("events");
  await d.stop();
  d.recordAppdir();
  d.recordLogs();
}

export default [
  { name: "tailnet", about: "the tailnet address, the operator, shared previews, a route that was taken: with a fake tailscale", world: { fakes: ["grok", "tailscale", "sudo"] }, run: tailnet },
  { name: "plugin-versions", about: "a downloaded plugin's versions: rolled back, switched, removed", run: versions }
];
