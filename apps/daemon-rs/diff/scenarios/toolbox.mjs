// The daemon's tools that only a chat's own agent has, used by a fake Grok: secrets, pages and images,
// other chats, workflows with a gate, the knowledge base, and the cards that wait for the owner.
import { Chat, bare, fakeTools, forChats, providerReady } from "../lib/chat.mjs";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { git, q, seedProject, writeFiles } from "../lib/seed.mjs";
import { until } from "../lib/side.mjs";

const PIXEL = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64");

async function open(d, { plugins = [], remote, files = {}, ...options } = {}) {
  const dir = seedProject(d);
  if (remote) git(d, dir, "remote", "add", "origin", remote);
  writeFiles(dir, files);
  writeFiles(dir, { "pixel.png": PIXEL });
  forChats(d);
  await d.start();
  await d.events();
  await providerReady(d, "grok");
  for (const plugin of plugins) await d.put(`/api/plugins/${plugin}`, { enabled: true });
  return Chat.open(d, "grok", dir, { runtimeMode: "full-access", ...options });
}

async function close(d) {
  await d.stop();
  d.recordAppdir("appdir on disk", { skip: (path) => /agent\/threads/.test(path) });
  // Who waits for a reply of another chat reads that chat when it gets to it, sometimes once more.
  d.recordLogs(undefined, { drop: [/\/head\?turnIds=/] });
}

async function secrets(d) {
  const chat = await open(d, { plugins: ["secret-files"] });
  await d.post("/api/secrets", { name: "TOKEN", value: "a value nobody reads" });
  await d.post("/api/secrets", { name: "SHORT", value: "abc" });
  const run = (command, rest = {}) => ({ secrets: ["TOKEN"], command, ...rest });
  await chat.tools([["list_secrets"], ["run_with_secrets", { secrets: ["NONE"], command: "true" }], ["get_secret_run", { run_id: "none" }], ["cancel_secret_run", { run_id: "none" }], ["secret_files_status", { project: "acme/demo" }]], "secrets nobody has allowed yet");
  await chat.asking("run_with_secrets", run("echo \"it is $TOKEN\"", { reason: "To see it" }), "a run that is refused", { decision: "deny", reason: "No" });
  await chat.asking("run_with_secrets", run("echo \"it is $TOKEN\"", { wait_seconds: 20 }), "a run that is always allowed", { decision: "approve", remember: true });
  await chat.tools([["list_secrets"], ["run_with_secrets", run("echo \"it is $TOKEN\"", { wait_seconds: 20 })]], "the same run without a card");
  await chat.asking("run_with_secrets", { secrets: ["TOKEN", "SHORT"], command: "echo $SHORT; echo $GREETING; sleep 60", env: { GREETING: "hello" }, wait_seconds: 0 }, "a run that takes long", { decision: "approve" });
  const runId = /"run_id":"([^"]+)"/.exec(JSON.stringify(chat.answered("run_with_secrets")))?.[1] ?? "none";
  await chat.tools([["cancel_secret_run", { run_id: runId }], ["get_secret_run", { run_id: runId, wait_seconds: 20 }]], "stop it");
  // The card that asks for a value.
  const path = `${chat.at}/secret-requests`;
  for (const [as, answer] of [["a value is given", { answer: "provide", value: "typed by the owner" }], ["a value is not given", { answer: "decline" }]]) {
    await chat.send(`do: tool request_secret ${JSON.stringify({ name: "API_KEY", prompt: "The key of the service", purpose: "To call it" })}`, undefined, { step: as });
    const { requestId } = await until("a value is asked for", async () => (await d.get(path, { quiet: true })).json?.requests?.[0]);
    await d.get(path, { step: `${as}: what is asked` });
    await d.post(`${path}/${requestId}`, { answer: "provide" }, { step: `${as}: an answer without one` });
    await d.post(`${path}/${requestId}`, answer, { step: `${as}: answered` });
    await d.post(`${path}/${requestId}`, answer, { step: `${as}: answered again` });
    await chat.turnEnds();
    await chat.record(as);
    d.record(`${as}: what the tool answered`, fakeTools(d).at(-1) ?? null);
  }
  await d.get("/api/secrets", { step: "the secrets and what is allowed" });
  d.recordEvents("events");
  await close(d);
}

async function owner(d) {
  const chat = await open(d);
  // A setting an agent changes: asked once, then granted to the chat.
  const command = (name) => ({ agent: "claude", changes: [{ action: "create", command: { name, body: `Say ${name}` } }], reason: "It is handy" });
  await chat.asking("edit_agent_profile", command("one"), "a change of a CLI's setup", { decision: "approve" });
  await chat.asking("edit_agent_profile", command("two"), "a change its owner refuses", { decision: "deny" });
  await chat.tools([["get_agent_profile", { agent: "claude", kind: "command" }]], "the setup");
  await chat.asking("set_workflow_secret", { name: "TOKEN", reason: "The deploy needs it" }, "a workflow secret the owner types", (card) => ({ decision: "approve", secrets: Object.fromEntries(card.secretFields.map((field) => [field.key, "typed by the owner"])) }));
  await chat.asking("set_workflow_secret", { name: "TOKEN", delete: true, reason: "It is old" }, "a workflow secret taken away", { decision: "approve" });
  // Pages and images shown in the chat.
  await chat.tools([["html_render", { html: "<!doctype html><p>Hello</p>", title: "A page", height: 200 }], ["html_preview", { html: "<p>Hello</p>" }], ["show_image", { images: [{ path: "pixel.png", caption: "One pixel" }], title: "Images" }], ["show_image", { images: [{ ref: "recent:1" }] }], ["show_image", { images: [{ path: "/etc/passwd" }] }], ["show_image", { images: [{ path: "README.md" }] }], ["generate_image", { prompt: "A pixel" }], ["notify_user", { title: "Done", body: "All of it" }], ["get_usage", { include: ["quota", "session"] }]], "pages and images");
  const page = /"attachmentId":"([^"]+)"/.exec(JSON.stringify(chat.answered("html_render")))?.[1] ?? "none";
  const link = await d.post(`${chat.at}/visuals/${page}/url`, {}, { step: "the page's address", pick: ({ path, ...rest }) => ({ ...rest, path: path?.replace(/exp=\d+/, "exp=<time>").replace(/sig=[^&]+/, "sig=<signature>") }) });
  const address = link.json?.path;
  if (address) {
    await d.get(address, { auth: null, step: "the page" });
    await d.get(address.replace(/sig=.*/, "sig=x"), { auth: null, step: "the page with another signature" });
  }
  // Another chat: a question to it, a fork, and what the fork sends back.
  await chat.tools([["create_session", { agent: "grok", prompt: "do: say A child", title: "Child" }], ["list_agents"], ["list_projects"], ["get_git_state", { project: "acme/demo", view: "status" }], ["read_file", { path: "README.md" }], ["share_preview", { port: 4321 }], ["unshare_preview", { port: 4321 }], ["list_devices"], ["get_desktops", { host: true }]], "around the project");
  const child = (await d.get("/api/sessions", { quiet: true })).json.find((row) => row.id !== chat.id).id;
  await until("the child has answered", async () => (await d.get("/api/sessions", { quiet: true })).json.find((row) => row.id === child && row.latestTurn?.state === "completed")?.activity?.attention === "finished");
  await chat.tools([["send_message", { sessionId: child, text: "do: say An answer", reply: "wait", timeoutSeconds: 30 }], ["get_session", { sessionId: child }], ["read_transcript", { sessionId: child }], ["wait_for_session", { sessionId: child, timeoutSeconds: 5 }], ["control_session", { sessionId: child, action: "close" }]], "ask another chat");
  await chat.tools([["report_step_result", { summary: "Not in a workflow" }], ["list_conversations", { project: "acme/demo" }], ["search_sessions", { query: "child" }]], "what only a workflow's agent has");
  const fork = await d.post(`${chat.at}/fork`, { commandId: "f1", title: "A side quest" }, { pick: (value) => ({ ...value, ...(value.session ? { session: bare(value.session) } : {}) }) });
  const side = new Chat(d, fork.json.session ?? fork.json, "grok");
  await until("the fork has the parent's rows", async () => (await d.get(`${side.at}/thread`, { quiet: true })).json?.thread.items.length > 0);
  await side.record("the fork");
  chat.from = d.bus.items.length;
  await side.tools([["merge_back_session", { text: "do: say The side quest is done" }]], "the fork sends its result back");
  await chat.turnEnds("the parent's turn after the merge");
  await chat.record("the parent after the merge");
  await close(d);
}

async function workflows(d) {
  const chat = await open(d);
  const project = { kind: "existing", project: "acme/demo" };
  const nodes = [{ type: "trigger.manual", name: "Start", config: {} }, { type: "gate", name: "Ask", config: { question: "Go on?", decider: { kind: "launcher" }, choices: [{ id: "yes", label: "Yes" }, { id: "no", label: "No" }] } }, { type: "shell", name: "Echo", config: { script: "echo went on" } }, { type: "note", name: "Note", config: { text: "A note" } }];
  const definition = { name: "By an agent", project, nodes, edges: [{ source: "Start", target: "Ask" }, { source: "Ask", target: "Echo", sourceHandle: "choice:yes" }] };
  await chat.tools([["list_workflow_block_types", { type: "gate" }], ["list_workflow_block_types", { type: "none" }], ["list_workflow_secrets"], ["create_workflow", { ...definition, dryRun: true }]], "a dry run");
  await chat.asking("create_workflow", definition, "a new workflow", { decision: "approve", grant: "chat" });
  const { id, revision } = (await d.get("/api/workflows", { step: "the workflow" })).json?.workflows?.[0] ?? {};
  const { json: agentTools } = await d.get("/api/agent-tools", { step: "the grants" });
  await d.get(`${chat.at}/agent-tools`, { step: "the chat's grants" });
  /** A run the chat starts: its gate is the chat's to decide, and the daemon says so in a turn of its own. */
  const start = async (as) => {
    const turns = async () => (await d.get(`${chat.at}/thread`, { quiet: true })).json.thread.turns.length;
    const before = await turns();
    await chat.tools([["run_workflow", { workflowId: id, revision }]], as);
    const gate = await until("a gate is open", async () => (await d.get("/api/workflow-gates", { quiet: true })).json?.gates?.[0]);
    await until("the chat was told of the gate", async () => (await turns()) >= before + 2);
    await chat.record(`${as}: the gate is the chat's`);
    return gate;
  };
  const over = (runId, as) => until("the run is over", async () => !["queued", "running", "waiting"].includes((await d.get(`/api/workflow-runs/${runId}`, { quiet: true })).json?.run?.status)).then(() => d.get(`/api/workflow-runs/${runId}`, { step: as }));
  const { runId } = await start("a run under the grant");
  await chat.tools([["list_workflows"], ["list_workflow_gates"], ["get_workflow", { workflowId: id }], ["get_workflow_runs", { workflowId: id }], ["get_workflow_runs", { runId }], ["preview_expression", { workflowId: id, template: "{{ workflow.name | upper }}" }]], "look at it");
  await chat.tools([["decide_workflow_gate", { runId, choice: "yes" }], ["decide_workflow_gate", { runId, nodeName: "Ask", choice: "maybe" }], ["decide_workflow_gate", { runId, nodeName: "Ask", choice: "yes", comment: "Looks good" }], ["decide_workflow_gate", { runId, nodeName: "Ask", choice: "no", comment: "Too late" }]], "decide the gate");
  await over(runId, "the run the agent let go on");
  const second = (await start("another run")).runId;
  await chat.tools([["cancel_workflow_run", { runId: second }], ["cancel_workflow_run", { runId: second }], ["cancel_workflow_run", { runId: "none" }]], "stop the run");
  await over(second, "the run the agent stopped");
  // A step an agent does, that says itself what came out of it.
  const chain = [{ agent: "grok", model: "grok-4.6", accounts: { strategy: "least-used", includeSystem: true } }];
  const step = { type: "agent", name: "Work", config: { prompt: { kind: "text", text: `do: tool report_step_result {"summary":"Found two","outputs":{"count":2}}; tool list_sessions {}; tool create_workflow {}; say Worked` }, chain, session: { kind: "new" }, outputs: [{ name: "count", type: "number", description: "How many" }] } };
  await chat.asking("create_workflow", { name: "With an agent", project, nodes: [nodes[0], step, { type: "shell", name: "Read", config: { script: "echo \"$COUNT $SUMMARY\"", env: [{ name: "COUNT", value: "{{ nodes.Work.output.outputs.count }}" }, { name: "SUMMARY", value: "{{ nodes.Work.output.summary }}" }] } }], edges: [{ source: "Start", target: "Work" }, { source: "Work", target: "Read" }] }, "a workflow with an agent", { decision: "approve" });
  const other = (await d.get("/api/workflows", { quiet: true })).json.workflows.find((row) => row.name === "With an agent");
  const { json: worked } = await d.post(`/api/workflows/${other?.id}/run`, {}, { step: "run it" });
  await over(worked?.runId ?? worked?.run?.id, "the run with an agent");
  await d.delete(`/api/agent-tools/grants/${agentTools?.grants?.[0]?.id ?? "none"}`, { step: "take the grant back" });
  await chat.asking("update_workflow", { workflowId: id, revision, ops: [{ op: "set_name", name: "Renamed" }] }, "rename the workflow", { decision: "approve" });
  await chat.asking("delete_workflow", { workflowId: id, confirm: true }, "delete the workflow", { decision: "approve" });
  await close(d);
}

/** Lists, prompts and secret files, as a chat's agent keeps them. */
async function notes(d) {
  const clone = (project, env) => {
    const dir = seedProject(d, { project });
    git(d, dir, "remote", "add", "origin", "https://github.com/acme/demo.git");
    writeFiles(dir, { ".env": env, ".gitignore": ".env\n" });
    return dir;
  };
  const two = clone("demo-2", "A=1\n");
  const one = join(d.workspaces, "acme/demo");
  const chat = await open(d, { plugins: ["secret-files"], remote: "https://github.com/acme/demo.git", files: { ".env": "A=1\n", ".gitignore": ".env\n" } });
  const made = (tool, field) => (JSON.stringify(chat.answered(tool)).match(new RegExp(`"${field}":\\{"id":"([^"]+)"`)) ?? [])[1] ?? "none";
  await chat.tools([["update_todos", { action: "create", name: "By an agent" }]], "a list");
  const id = made("update_todos", "todo");
  await chat.tools([
    ["update_todos", { action: "update", id, name: "Renamed", body: "- [ ] one\n- [ ] two\n" }], ["update_todos", { action: "toggle", id, item: 1 }], ["update_todos", { action: "toggle", id, item: "two", checked: true }], ["update_todos", { action: "toggle", id, item: 9 }],
    ["update_todos", { action: "create", name: "x", body: "y" }], ["update_todos", { action: "update", id: "none", name: "x" }], ["list_todos", {}], ["update_todos", { action: "delete", id }], ["update_todos", { action: "delete", id }]
  ], "change the list");
  await chat.tools([["update_saved_prompts", { action: "create", title: "Review", body: "Review {diff}", description: "Before a merge", tags: ["review"], project: "acme/demo" }]], "a prompt");
  const own = made("update_saved_prompts", "prompt");
  await d.get(`/api/saved-prompts?projectPath=${q(one)}`, { step: "the prompts" });
  await chat.tools([["update_saved_prompts", { action: "update", id: own, project: "acme/demo", title: "Review it" }], ["list_saved_prompts", {}], ["update_saved_prompts", { action: "create", title: "Nowhere", body: "x" }], ["update_saved_prompts", { action: "delete", id: own, project: "acme/demo" }]], "change the prompt");
  const owners = (await d.post("/api/saved-prompts", { title: "The owner's", body: "Mine", scope: { kind: "global" } })).json;
  await chat.asking("update_saved_prompts", { action: "update", id: (owners?.prompt ?? owners)?.id ?? "none", body: "Changed", reason: "It is old" }, "change a prompt of its owner", { decision: "approve" });
  // A changed secret file goes to the vault and the other clone once its owner says so.
  const at = "/api/secret-files";
  const repo = { workspace: "acme", repoKey: "github.com/acme/demo" };
  await chat.tools([["secret_files_status"]], "no vault yet");
  await d.post(`${at}/setup`, { ...repo, files: [{ path: ".env", source: { projectPath: one } }], excluded: [] }, { step: "the vault" });
  writeFiles(one, { ".env": "A=2\nB=3\n" });
  await until("the change is seen", async () => JSON.stringify((await d.get(`${at}/vault?workspace=acme&repoKey=${q(repo.repoKey)}`, { quiet: true })).json).includes('"modified"'));
  await chat.tools([["secret_files_status"]], "a changed file");
  await chat.asking("push_secret_files", { files: [".env"], reason: "A new variable" }, "a push that is refused", { decision: "deny" });
  await chat.asking("push_secret_files", { reason: "A new variable" }, "push it", { decision: "approve" });
  d.record("the other clone", d.tree(two, { skip: (path) => path !== ".env" }));
  await chat.tools([["push_secret_files", {}], ["html_preview", { html: "<!doctype html><p>Hello</p><script>console.log(\"drawn\")</script>" }], ["html_preview", { html: "<p>Small</p>", width: 390, appearance: "light" }], ["html_preview", { html: "<p>x</p>", width: 5 }], ["html_render", { html: "<p>Measured</p>", title: "Measured" }]], "nothing to push, and pages drawn by a browser");
  d.record("what the browser drew", readFileSync(join(d.root, "fake/chromium.ndjson"), "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line)).filter((entry) => entry.page !== undefined || entry.call).map(({ pid, ...entry }) => entry));
  await close(d);
}

async function knowledge(d) {
  const chat = await open(d, { plugins: ["knowledge-graph"] });
  // A new collection changes what the chat's agent is told, and its CLI starts again at some later turn: only the last turn makes one.
  await d.post("/api/knowledge/collections", { name: "Cooking", description: "Recipes" });
  const entry = (title, body, collections = ["Cooking"], rest = {}) => ({ title, body, collections, ...rest });
  await chat.tools([["knowledge_collections"], ["knowledge_save", { entries: [entry("Rest the dough", "Let the dough rest for thirty minutes before you roll it.", ["Cooking"], { kind: "article", author: "Ada", postedAt: "2025-03-04" })] }]], "save something");
  for (const [title, body] of [["Salt the water", "Salt the pasta water until it tastes like the sea."], ["Knives", "A sharp knife is safer than a dull one."]]) await chat.tools([["knowledge_save", { entries: [entry(title, body)] }]], `save ${title}`);
  const listed = (await d.get("/api/knowledge/entries", { quiet: true })).json?.entries ?? [];
  const id = (title) => listed.find((row) => row.title === title)?.id ?? "ke_000000000000";
  await chat.tools([["knowledge_search", { query: "dough" }], ["knowledge_search", { query: "a", authors: ["Ada"], years: ["2025"], limit: 1 }], ["knowledge_search", {}], ["knowledge_search", { similarTo: [id("Knives")] }], ["knowledge_get", { id: id("Knives") }], ["knowledge_get", { ids: [id("Knives"), "ke_000000000000"] }], ["knowledge_insights", { limit: 3 }], ["knowledge_collections"]], "look for it");
  await chat.tools([["knowledge_update", { id: id("Knives"), title: "Sharp knives", collections: ["Cooking"] }], ["knowledge_merge", { ids: [id("Rest the dough"), id("Salt the water")], keep: id("Rest the dough"), title: "Dough and water" }], ["knowledge_delete", { ids: [id("Knives")] }], ["knowledge_delete", { ids: [id("Knives")] }], ["knowledge_worker_next_task"], ["knowledge_worker_submit", { taskId: "none", answer: "x" }]], "change it");
  await chat.tools([["knowledge_save", { entries: [entry("Prune in winter", "Prune apple trees before the buds open.", ["Gardens"])], newCollections: [{ name: "Gardens", description: "Trees" }] }]], "save into a new collection");
  await d.get("/api/knowledge/entries", { step: "the entries at the end" });
  await close(d);
}

export default [
  { name: "tools-secrets", about: "a chat's agent runs commands with secrets it never sees, and asks its owner for a value", world: { fakes: ["grok"] }, run: secrets },
  { name: "tools-owner", about: "cards and grants, pages and images in the chat, other chats, a fork that merges back", world: { fakes: ["claude", "grok"] }, run: owner },
  { name: "tools-workflows", about: "a chat's agent makes, watches, decides and deletes a workflow, card by card", world: { fakes: ["grok"] }, run: workflows },
  { name: "tools-notes", about: "lists, saved prompts and secret files through a chat's own tools, pages drawn by a browser", world: { fakes: ["chromium", "grok"] }, run: notes },
  { name: "tools-knowledge", about: "the knowledge base through a chat's own tools", world: { fakes: ["grok"] }, run: knowledge }
];
