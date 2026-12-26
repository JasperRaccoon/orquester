// An appdir written by one daemon and opened by the other. On the left the left daemon writes and the
// right one opens; on the right it is the other way round. What is read afterwards must be the same.
import { Chat, bare, forChats, providerReady } from "../lib/chat.mjs";
import { q, seedProject } from "../lib/seed.mjs";
import { PASSWORD, until } from "../lib/side.mjs";
import { claudeLogin, codexLogin } from "./kits.mjs";

async function write(d) {
  const dir = seedProject(d, { repo: true });
  forChats(d);
  d.seed(`${d.world.home}/.claude/.credentials.json`, claudeLogin("someone@example.com"));
  d.seed(`${d.world.home}/.codex/auth.json`, codexLogin("someone@example.com"));
  await d.start();
  await d.events();
  await providerReady(d, "claude");
  const post = async (path, body, options) => { const answer = await d.post(path, body, { quiet: true, ...options }); if (answer.status >= 300) throw new Error(`${path}: ${answer.status} ${answer.body}`); return answer.json; };
  await post("/api/workspaces", { name: "second" });
  await post("/api/todos", { scope: "project", refKey: dir, name: "Things" });
  await post("/api/saved-prompts", { title: "Kept", body: "Keep {{this}}" });
  await d.put("/api/workflow-secrets/TOKEN", { value: "kept" }, { quiet: true });
  await d.put("/api/plugins/knowledge-graph", { enabled: true }, { quiet: true });
  await post("/api/knowledge/collections", { name: "Kept", description: "x" });
  await post("/api/knowledge/save", { entries: [{ title: "A kept entry", body: "Something about zeppelins", collections: ["Kept"] }] });
  const profile = await post("/api/session-profiles", { name: "Kept profile" });
  const workflow = (await post("/api/workflows", { name: "Kept", project: { kind: "existing", projectPath: dir }, nodes: [{ id: "start", type: "trigger.manual", name: "Start", config: {} }, { id: "Say", type: "shell", name: "Say", config: { script: "echo kept" } }], edges: [{ source: "Start", target: "Say" }] })).workflow;
  const { runId } = await post(`/api/workflows/${workflow.id}/run`, {});
  await until("the run is over", async () => (await d.get(`/api/workflow-runs/${runId}`, { quiet: true })).json?.run.status === "succeeded");
  await post("/api/auth/tokens", { label: "kept token", password: PASSWORD });
  const chat = await Chat.open(d, "claude", dir);
  await chat.act("say Written by the first daemon");
  await chat.answering("bash echo kept > kept.txt; say Ran", "approval", (requestId) => chat.command("approval", { requestId, decision: "acceptForSession" }));
  const shell = await post("/api/sessions", { kind: "shell", refId: "bash", projectPath: dir, title: "Kept shell" });
  await post(`/api/sessions/${shell.id}/input`, { data: "echo in-$((40+2))-shell\r" });
  return { dir, chat, shell, workflow, runId, profileId: profile.profile?.id ?? profile.id };
}

/** Everything a client reads when it opens the app. */
async function read(d, { dir, chat, workflow, runId, profileId }, { live }) {
  await until("the plugin jobs are over", async () => (await d.get("/api/plugins", { quiet: true })).json?.plugins.every((plugin) => plugin.job === "idle"));
  await d.all([
    ["GET", "/api/info"], ["GET", "/api/config/daemon"], ["GET", "/api/workspaces"], ["GET", "/api/workspaces/acme/projects"], ["GET", `/api/todos?scope=project&refKey=${q(dir)}`], ["GET", "/api/saved-prompts"], ["GET", "/api/plugins"], ["GET", "/api/agent-accounts"],
    ["GET", "/api/workflows"], ["GET", `/api/workflows/${workflow.id}`], ["GET", `/api/workflow-runs/${runId}`], ["GET", "/api/workflow-secrets"],
    ["GET", "/api/knowledge/collections"], ["GET", "/api/knowledge/entries"], ["POST", "/api/knowledge/search", { query: "zeppelins" }],
    ["GET", "/api/session-profiles"], ["GET", `/api/session-profiles/${profileId}`], ["GET", "/api/auth/sessions"]
  ]);
  await until("the chat can be read", async () => (await d.get(`${chat.at}/thread`, { quiet: true })).status === 200);
  await d.get("/api/sessions", { step: "the tabs", pick: (rows) => rows.map(bare) });
  await chat.record("the chat the other daemon wrote");
  await d.all([["GET", `${chat.at}/history`], ["GET", `${chat.at}/prompts`], ["GET", `${chat.at}/turns/2/diff`], ["GET", "/api/agent/search?q=Written"], ["GET", `${chat.at}/lineage`]]);
  if (live) await d.get("/api/agent-host/status");
}

async function cross(d, { live }) {
  const state = await write(d);
  const { chat, shell, dir } = state;
  await d.stop({ step: "the first daemon stops" });
  // A cold start: the terminals and the agent host of the first daemon are gone, as after a reboot.
  if (!live) d.reap();
  await d.start({ spec: d.other });
  await d.events();
  await read(d, state, { live });
  await chat.act("say Continued by the second daemon");
  await chat.act("bash echo again > again.txt; say Still allowed");
  if (live) {
    const socket = await d.socket(`/ws?token=${d.token}`);
    const output = () => socket.items.map((item) => (item.text ? JSON.parse(item.text) : {})).filter((frame) => frame.t === "out" && frame.id === shell.id).map((frame) => frame.data).join("");
    socket.ws.send(JSON.stringify({ t: "sub", id: shell.id }));
    await until("the terminal shows what was typed before", () => output().includes("in-42-shell"));
    await d.post(`/api/sessions/${shell.id}/input`, { data: "echo now-$((50+5))\r" });
    await until("the terminal answers the second daemon", () => output().includes("now-55"));
    socket.stop();
  }
  await d.post(`/api/workflows/${state.workflow.id}/run`, {}, { step: "run the kept workflow" });
  await d.stop({ step: "the second daemon stops" });
  // And back again: the first daemon reads what the second one left.
  if (!live) d.reap();
  await d.start({ spec: d.first });
  await d.events();
  await read(d, state, { live });
  await d.stop({ step: "the first daemon stops again" });
  d.recordTree("the project", dir, { skip: (path) => path.startsWith(".git/") });
  d.recordAppdir("appdir on disk", { skip: (path) => /workflow-runs?\/.*\.(log|ndjson)$/.test(path) });
}

export default [
  { name: "cross-cold", about: "each daemon opens the appdir the other wrote, after everything was stopped, and hands it back", world: { fakes: ["claude", "codex"] }, run: (d) => cross(d, { live: false }) },
  { name: "cross-live", about: "the same with the terminals and the agent host of the other daemon still running", world: { fakes: ["claude", "codex"] }, run: (d) => cross(d, { live: true }) }
];
