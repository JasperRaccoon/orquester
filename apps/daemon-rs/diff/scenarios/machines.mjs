// An owner's machine paired with the daemon, driven by a stand-in for `orq-agent` on loopback
// (lib/box.mjs), and the cards a chat's agent opens for what needs its owner.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { join } from "node:path";
import { Chat, forChats, providerReady } from "../lib/chat.mjs";
import { Machine } from "../lib/box.mjs";
import { BASE } from "../lib/paths.mjs";
import { seedProject, writeFiles } from "../lib/seed.mjs";
import { unordered, until } from "../lib/side.mjs";
import { claudeLogin } from "./kits.mjs";

const plugin = "/api/plugins/ephemeral-vms";
/** What a machine is asked, without the order of what is asked at once. */
const askedOf = (machine) => unordered(machine.asked.map((entry) => JSON.stringify(entry)).map((text) => JSON.parse(text.replace(/ssh-ed25519 [A-Za-z0-9+/=]+/g, "<the daemon's key>"))));
const settled = ({ connected, lastSeenAt, ...rest }) => rest;

async function pair(d, machine, name) {
  const made = (await d.post("/api/boxes/byo", { kind: "linux", name })).json;
  const code = /\/pair\/([^/"' |]+)/.exec(made.command)[1];
  const script = await d.get(`/api/boxes/pair/${code}`, { auth: null, step: "the pairing script" });
  await d.get(`/api/boxes/pair/${code}`, { auth: null, step: "its code again" });
  machine.id = made.box.id;
  machine.token = new RegExp(`${made.box.id}\\.[A-Za-z0-9_-]{43}`).exec(script.body.toString("utf8"))[0];
  return made.box;
}

const state = (d, id, wanted) => until(`the machine is ${wanted}`, async () => (await d.get(`/api/boxes/${id}`, { quiet: true })).json?.box?.state === wanted);

async function owner(d) {
  seedProject(d);
  await d.start();
  await d.events();
  await d.put(plugin, { enabled: true });
  await d.post("/api/boxes/byo", { kind: "linux", name: "Too early" }, { step: "a machine while no address is known" });
  await d.put("/api/boxes/connection", { mode: "public-url", publicUrl: "https://daemon.example.invalid" });
  const machine = new Machine(d);
  await pair(d, machine, "Build server");
  const { id } = machine;
  const box = { headers: { authorization: `Bearer ${machine.token}` }, auth: null };
  for (const platform of ["linux-x64", "vax"]) await d.get(`/api/boxes/agent/${platform}`, { ...box, step: `the agent for ${platform}` });
  for (const variant of ["container", "vm", "none"]) await d.get(`/api/boxes/bootstrap/${variant}`, { ...box, step: `the bootstrap for ${variant}` });
  for (const [what, auth, hello] of [
    ["a wrong token", { kind: "bootstrap", token: `${id}.${"A".repeat(43)}` }], ["no such machine", { kind: "credential", boxId: "none", credential: "x" }], ["another protocol", { kind: "bootstrap", token: machine.token }, { protocol: 9 }], ["GitHub's word", { kind: "github-oidc", boxId: id, jwt: "a.b.c" }]
  ]) { const refused = new Machine(d, "stranger"); d.record(`hello with ${what}`, await refused.connect(auth, hello)); refused.ws.close(); }
  // A machine that is ready is given the daemon's SSH key next: each link gets it before the next step.
  let links = 0;
  const settledSsh = async () => {
    links++;
    await state(d, id, "ready");
    await until("the machine has the daemon's key", () => machine.asked.filter((entry) => entry.request === "ssh.keys").length >= links);
  };
  d.record("the welcome", await machine.connect({ kind: "bootstrap", token: machine.token }));
  await settledSsh();
  const again = new Machine(d, "stranger");
  d.record("the spent token again", await again.connect({ kind: "bootstrap", token: machine.token }));
  again.ws.close();
  const machines = (await d.get("/api/machines")).json.machines;
  const own = machines.find((row) => row.boxId === id);
  const at = `/api/machines/${encodeURIComponent(own.id)}`;
  await d.all([
    ["GET", "/api/boxes"], ["GET", `/api/boxes/${id}`], ["GET", `/api/boxes/${id}/stats`], ["GET", "/api/boxes/kinds"], ["GET", "/api/boxes/providers/byo/offers?kind=linux"], ["GET", "/api/boxes/providers/byo/offers?kind=windows"],
    ["GET", at], ["PATCH", at, { visibility: "free", capabilities: { commands: true } }]
  ]);
  // Free to use, it gets an SSH alias of its own, with a key made in the background.
  await until("the machine has its SSH alias", async () => (await d.get(at, { quiet: true })).json.machine.sshAlias);
  await d.all([
    ["PATCH", at, { visibility: "nobody" }], ["PATCH", at, { capabilities: { flying: true } }], ["PATCH", at, { ssh: { user: "me", port: 2222 } }], ["PATCH", at, { ssh: { port: 99999 } }], ["PATCH", at, { ssh: { user: null, port: null } }], ["PATCH", at, {}],
    ["POST", `${at}/wake`], ["POST", `${at}/restart`], ["POST", `${at}/pair-ssh`, {}], ["PATCH", `/api/boxes/byo/${id}`, { name: "Renamed" }], ["DELETE", `/api/boxes/${id}`]
  ]);
  machine.send({ t: "event", name: "sys.nics", data: { nics: [{ name: "eth1", mac: "02:00:00:00:00:02", ipv4: "192.0.2.77", prefixLength: 24, broadcast: "192.0.2.255", wired: true, wolEnabled: false }, { mac: "bad" }] } });
  // Requests a box makes of the daemon.
  for (const [method, params] of [["token.get", { agent: "claude", accountId: "none" }], ["git.credential", { operation: "get", input: "protocol=https\nhost=example.invalid\n" }], ["nobody.asks", {}]]) {
    const answer = machine.answerTo(method, params);
    d.record(`the machine asks ${method}`, await answer);
  }
  await machine.disconnect();
  await state(d, id, "offline");
  await d.get(at, { step: "the machine offline" });
  await d.post(`${at}/wake`, undefined, { step: "wake it" });
  await d.restart();
  await d.events();
  await d.get(`/api/boxes/${id}`, { step: "after a restart" });
  d.record("the welcome with its credential", await machine.connect(machine.auth));
  await settledSsh();
  await d.get("/api/boxes/agent/linux-x64", { headers: { authorization: `Bearer ${machine.auth.credential}` }, auth: null, step: "the agent with the credential" });
  // A build of the agent for the machine, and one that is not what its manifest says.
  const sum = (text) => ({ sha256: createHash("sha256").update(text).digest("hex"), size: text.length });
  writeFiles(join(d.daemonDir, "boxes/agent-builds"), { "linux-x64/orq-agent": "the agent, version 2\n", "linux-arm64/orq-agent": "something else\n", "manifest.json": JSON.stringify({ version: "2", platforms: { "linux-x64": sum("the agent, version 2\n"), "linux-arm64": sum("SOMETHING ELSE\n") } }) });
  for (const platform of ["linux-x64", "linux-arm64", "darwin-x64"]) await d.get(`/api/boxes/agent/${platform}`, { headers: { authorization: `Bearer ${machine.auth.credential}` }, auth: null, step: `a build for ${platform}` });
  for (const refusal of ["BUSY", "EACCES", undefined]) {
    await machine.disconnect();
    await state(d, id, "offline");
    machine.noUpdate = refusal;
    d.record(`it comes back and ${refusal ? `cannot be updated: ${refusal}` : "is updated"}`, await machine.connect(machine.auth));
    if (refusal === "BUSY") await settledSsh();
    else d.record(`how its link ended: ${refusal ?? "updated"}`, await machine.gone);
  }
  await state(d, id, "offline");
  d.record("the new version says hello", await machine.connect(machine.auth));
  await settledSsh();
  await d.get(`/api/boxes/${id}`, { step: "the updated machine" });
  await d.get(`/api/boxes/${id}/setup-log`);
  await d.delete(at, { step: "remove the machine" });
  d.record("how its link ended", await machine.gone);
  await d.get("/api/machines", { step: "the machines at the end" });
  d.record("what the machine was asked", askedOf(machine));
  d.recordEvents("events", { collapse: ["machines.changed", "boxes.changed"] });
  await d.stop();
  d.recordAppdir();
  d.recordLogs();
}

/** The host's Go with the modules it already has: a build reaches nothing, and caches below the harness's own folder. */
function toolchain() {
  const [root, modules] = execFileSync("go", ["env", "GOROOT", "GOMODCACHE"], { encoding: "utf8" }).trim().split("\n");
  return { GO: join(root, "bin", "go"), GOMODCACHE: modules, GOCACHE: join(BASE, "go-cache"), GOPROXY: "off", GOTOOLCHAIN: "local", GOTELEMETRY: "off" };
}

async function built(d) {
  await d.start({ env: toolchain() });
  await d.put(plugin, { enabled: true });
  await d.put("/api/boxes/connection", { mode: "public-url", publicUrl: "https://daemon.example.invalid" });
  const machine = new Machine(d);
  await pair(d, machine, "Build server");
  const box = { headers: { authorization: `Bearer ${machine.token}` }, auth: null, timeoutMs: 150_000 };
  for (const platform of ["linux-x64", "win32-x64"]) await d.get(`/api/boxes/agent/${platform}`, { ...box, step: `the agent it built for ${platform}` });
  // The machine runs another version: it is asked to fetch this one, and comes back as it.
  d.record("the welcome of an outdated agent", await machine.connect({ kind: "bootstrap", token: machine.token }));
  d.record("how its link ended", await machine.gone);
  d.record("the welcome of the updated one", await machine.connect(machine.auth));
  await state(d, machine.id, "ready");
  d.record("its version", machine.version);
  await d.stop();
  d.recordAppdir();
  d.recordLogs();
}

async function lent(d) {
  const dir = seedProject(d);
  writeFiles(dir, { "up/a.txt": "one\n", "up/b/c.txt": "two\n" });
  forChats(d);
  // The daemon's key for the machine is new each time: its lines and their lengths are compared.
  d.pickFile = (path, entry) => (path.startsWith("daemon/ssh/") ? JSON.parse(JSON.stringify(entry).replace(/(?<!\\)[A-Za-z0-9+/=]{20,}/g, (text) => `<${text.length} characters of a key>`)) : entry);
  await d.start();
  await d.events();
  await providerReady(d, "grok");
  await d.put(plugin, { enabled: true });
  await d.put("/api/boxes/connection", { mode: "public-url", publicUrl: "https://daemon.example.invalid" });
  const machine = new Machine(d);
  await pair(d, machine, "Build server");
  const { id } = machine;
  await machine.connect({ kind: "bootstrap", token: machine.token });
  await state(d, id, "ready");
  const own = (await d.get("/api/machines", { quiet: true })).json.machines.find((row) => row.boxId === id);
  const account = (await d.post("/api/agent-accounts", { content: claudeLogin(1), label: "Personal" })).json;
  const chat = await Chat.open(d, "grok", dir, { runtimeMode: "full-access" });
  const box = { box_id: id };
  await chat.asking("create_box", { kind: "linux", provider: "byo", purpose: "Build it" }, "ask for the machine", { decision: "deny", reason: "Not today" });
  await chat.asking("create_box", { kind: "linux", provider: "byo", purpose: "Build it", lifetime_minutes: 120 }, "ask for it again", { decision: "approve" });
  await d.get(`/api/boxes/${id}`, { step: "the lent machine" });
  await d.get("/api/boxes/temporary", { step: "the temporary boxes" });
  await chat.tools([["list_boxes", {}], ["list_machines", {}], ["box_exec", { ...box, command: "echo out; echo err >&2; exit 3" }], ["box_exec", { ...box, command: "cat; pwd | tail -c 9", shell: "sh", timeout_seconds: 20 }]], "run commands on it");
  await chat.tools([["box_upload", { ...box, local_path: "up/a.txt", remote_path: "in/a.txt" }], ["box_upload", { ...box, local_path: "up", remote_path: "dir" }], ["box_download", { ...box, remote_path: "in/a.txt", local_path: "down/a.txt" }], ["box_download", { ...box, remote_path: "dir", local_path: "down/dir" }], ["box_download", { ...box, remote_path: "none", local_path: "down/none" }], ["box_upload", { ...box, local_path: "/etc/passwd", remote_path: "x" }]], "move files");
  const page = await machine.serve("a page on the machine\n");
  await chat.tools([["box_forward_port", { ...box, port: page }]], "forward a port");
  const forwarded = /"url":"([^"]+)"/.exec(JSON.stringify(chat.answered("box_forward_port")))?.[1];
  d.record("the forwarded page", forwarded ? await fetch(forwarded).then((answer) => answer.text(), (error) => error.message) : "no address");
  await chat.tools([["box_exec", { ...box, command: "echo in the background", background: true }]], "a command in the background");
  const job = /"job_id":"([^"]+)"/.exec(JSON.stringify(chat.answered("box_exec")))?.[1] ?? "none";
  await chat.tools([["box_exec_output", { ...box, job_id: job, wait_seconds: 20 }], ["box_exec_output", { ...box, job_id: "none" }]], "read the background command");
  await d.post(`/api/boxes/${id}/account-lends/preview`, { claude: ["Personal"], minutes: 30 }, { step: "preview a lend" });
  await chat.asking("box_lend_accounts", { ...box, claude: ["Personal"], purpose: "To try it", minutes: 30 }, "borrow an account", { decision: "approve" });
  const { json: lends } = await d.get("/api/account-lends");
  await d.delete(`/api/boxes/${id}/account-lends/${lends?.lends?.[0]?.id ?? "none"}`, { step: "the owner takes it back" });
  const borrow = (as) => chat.asking("box_lend_accounts", { ...box, claude: ["Personal"], purpose: "To try it", minutes: 30 }, as, { decision: "approve" });
  await d.post(`/api/boxes/${id}/account-lends`, { accounts: [{ agent: "claude", accountId: account.id }], minutes: 30, purposeNote: "From its owner" }, { step: "the owner lends it" });
  await borrow("borrow it again");
  await d.get(`/api/boxes/${id}`, { step: "the machine with a lent account" });
  d.record("the machine's files", d.tree(machine.home, { skip: (path) => path.startsWith("agent") }));
  await d.delete(`/api/boxes/${id}/account-lends`, { step: "the owner takes everything back" });
  await borrow("borrow it once more");
  await chat.asking("wake_machine", { machine_id: own.id }, "wake it", { decision: "approve" });
  await chat.tools([["box_return_accounts", box], ["destroy_box", box], ["list_boxes", {}]], "give it all back");
  // Free to use: no card.
  await d.patch(`/api/machines/${encodeURIComponent(own.id)}`, { visibility: "free", capabilities: { commands: true } });
  await chat.tools([["create_box", { kind: "linux", provider: "byo", purpose: "Again" }]], "a machine that is free to use");
  await d.get(`/api/boxes/temporary/${id}`, { step: "the free machine" });
  await d.delete(`/api/boxes/temporary/${id}?reason=none`, { step: "take it back for no reason" });
  await d.delete(`/api/boxes/temporary/${id}`, { step: "take it back" });
  await chat.tools([["create_box", { kind: "linux", provider: "byo", purpose: "Once more" }]], "the free machine once more");
  await d.delete(`/api/boxes/${id}`, { step: "destroy what is only lent" });
  await d.get(`/api/boxes/${id}`, { step: "the machine is still its owner's" });
  await d.post("/api/boxes/temporary", { kind: "linux", provider: "byo", purpose: "The owner's" }, { step: "its owner asks for a temporary box" });
  await chat.close();
  await state(d, id, "ready");
  await d.get(`/api/boxes/${id}`, { step: "the machine after the chat was closed", pick: ({ box: row }) => ({ box: settled(row) }) });
  d.record("what the machine was asked", askedOf(machine));
  d.recordTree("the project", dir, { skip: (path) => path.startsWith(".git/") });
  await d.stop();
  d.recordAppdir("appdir on disk", { skip: (path) => /agent\/threads/.test(path) });
  d.recordLogs();
}

export default [
  { name: "machine-owner", about: "an owner's machine: pairing, its link, refused hellos, settings, offline and back, removal", run: owner },
  { name: "machine-agent", about: "the daemon builds the machine's agent with Go and updates an outdated one", run: built },
  { name: "machine-lent", about: "a chat borrows the machine: the cards its owner answers, commands, files, ports, jobs, a lent account", world: { fakes: ["grok"] }, run: lent }
];
