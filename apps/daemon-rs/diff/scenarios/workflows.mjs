// Automated workflows: the editor's routes, runs of every block that needs no account, gates, agent
// blocks with a fake CLI, and a daemon restart while runs wait.
import { createServer } from "node:http";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { seedProject } from "../lib/seed.mjs";
import { Chat, filledIndex, providerReady, timeless } from "../lib/chat.mjs";
import { until } from "../lib/side.mjs";

const manual = (config = {}) => ({ id: "start", type: "trigger.manual", name: "Start", config });
const node = (id, type, config, rest = {}) => ({ id, type, name: id, config, ...rest });
const edge = (source, target, sourceHandle, loop) => ({ source, target, ...(sourceHandle ? { sourceHandle } : {}), ...(loop ? { loop } : {}) });

async function create(d, dir, name, nodes, edges, rest = {}) {
  const answer = await d.post("/api/workflows", { name, project: { kind: "existing", projectPath: dir }, nodes: [manual(rest.manual), ...nodes], edges, ...rest.body }, { step: `create ${name}` });
  if (!answer.json?.workflow) throw new Error(`create ${name}: ${answer.status} ${answer.body}`);
  return answer.json.workflow;
}

/** A thrown error's stack is the runtime's: its first line, the error itself, is compared. */
const firstLines = (value) => {
  if (Array.isArray(value)) return value.map(firstLines);
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, key === "stack" && typeof item === "string" ? item.split("\n")[0] : firstLines(item)]));
  return value;
};

const settled = (status) => !["queued", "running", "waiting"].includes(status);

/** Waits for a run to end (or for `when`) and records it, with the output and logs of its blocks. */
async function finished(d, runId, step, { when = (run) => settled(run.status), logs = true } = {}) {
  const run = await until(`the run "${step}" is over`, async () => {
    const { json } = await d.get(`/api/workflow-runs/${runId}`, { quiet: true });
    return json?.run && when(json.run) && json.run;
  }, { timeoutMs: 60_000, everyMs: 120 });
  await d.get(`/api/workflow-runs/${runId}`, { step });
  if (logs) for (const block of Object.values(run.blocks ?? run.nodes ?? {})) if (["shell", "code"].includes(block.type)) await d.get(`/api/workflow-runs/${runId}/nodes/${block.nodeId}/log`, { step: `${step}: the log of ${block.nodeId}` });
  return run;
}

async function run(d, workflow, step, body = {}, options) {
  const { json, status } = await d.post(`/api/workflows/${workflow.id}/run`, body, { step: `run ${step}` });
  const runId = json?.runId ?? json?.run?.id;
  if (!runId) { if (options?.refused) return null; throw new Error(`run ${step}: ${status} ${JSON.stringify(json)}`); }
  return options?.wait === false ? runId : finished(d, runId, step, options);
}

async function editor(d) {
  const dir = seedProject(d);
  await d.start();
  await d.events();
  await d.all([["GET", "/api/workflows"], ["GET", "/api/workflows/block-types"], ["GET", "/api/workflow-secrets"], ["GET", "/api/workflow-gates"]]);
  const at = "/api/workflows";
  const project = { kind: "existing", projectPath: dir };
  const flow = await create(d, dir, "Build", [node("Make", "shell", { script: "echo made" }), node("Check", "if", { rules: [{ left: "{{ nodes.Make.output.stdout }}", op: "contains", right: "made" }] }), node("Stop", "stop", { as: "failure", message: "no" })], [edge("Start", "Make"), edge("Make", "Check"), edge("Check", "Stop", "false")]);
  const one = `${at}/${flow.id}`;
  await d.all([
    ["POST", at, {}], ["POST", at, { name: "", project }], ["POST", at, { name: "x", project: { kind: "existing", projectPath: "/etc" } }], ["POST", at, { name: "x", project, nodes: [{ type: "nope" }] }], ["POST", at, { name: "x", project, nodes: [manual()], edges: [edge("Start", "Missing")] }],
    ["GET", one], ["GET", `${at}/none`], ["GET", `${at}?projectPath=${encodeURI(dir)}`], ["GET", `${at}?projectPath=/etc`],
    ["POST", `${at}/validate`, { workflow: flow }], ["POST", `${at}/validate`, { workflow: { ...flow, nodes: [], edges: [] } }], ["POST", `${at}/validate`, { workflow: { ...flow, edges: [...flow.edges, { id: "back", source: "Check", sourceHandle: "true", target: "Make" }] } }], ["POST", `${at}/validate`, { workflow: 3 }], ["POST", `${at}/validate`, {}],
    ["GET", `${at}/schedule-preview?cron=*/15%20*%20*%20*%20*&tz=Europe/Madrid&count=3`, undefined, { step: "a schedule preview", pick: ({ runs, next, times, ...rest }) => ({ ...rest, count: (runs ?? next ?? times)?.length }) }], ["GET", `${at}/schedule-preview?cron=nope`], ["GET", `${at}/schedule-preview`], ["GET", `${at}/schedule-preview?cron=0%203%20*%20*%20*&tz=Mars/Base`], ["GET", `${at}/schedule-preview?cron=0%203%20*%20*%20*&count=900`],
    ["POST", `${at}/account-preview`, { chain: [{ agent: "claude", model: "sonnet" }], projectPath: dir }], ["POST", `${at}/account-preview`, { chain: "x" }], ["POST", `${at}/account-preview`, { chain: [{}] }],
    ["POST", `${one}/expression-preview`, { templates: ["{{ workflow.name | upper }}", "{{ nodes.Make.output.stdout }}", "{{ nope.x }}", "{{ project.name }} and \\{{ kept", "{{ input.a | default(\"none\") }}"], node: "Check" }], ["POST", `${one}/expression-preview`, { templates: [] }], ["POST", `${one}/expression-preview`, { templates: ["{{ workflow.id }}"], mode: "value", node: "none" }]
  ]);
  const patch = (revision, ...ops) => d.post(`${one}/patch`, { revision, ops }, { step: `patch ${ops.map((op) => op.op).join(", ")} on revision ${revision}` });
  let { revision } = flow;
  const next = (answer) => { revision = answer.json?.workflow?.revision ?? revision; };
  next(await patch(revision, { op: "add_node", node: { id: "Note", type: "note", config: { text: "hello" } } }, { op: "rename_node", node: "Stop", to: "GiveUp" }));
  next(await patch(revision, { op: "update_node", node: "Make", set: { config: { script: "echo made again" }, notes: "why" } }, { op: "set_settings", settings: { overlap: "queue", timezone: "Europe/Madrid" } }));
  next(await patch(revision, { op: "set_name", name: "Build it", description: "All of it" }, { op: "set_pinned", node: "Make", output: { stdout: "pinned" } }));
  await patch(revision - 1, { op: "set_name", name: "Late" });
  await patch(revision, { op: "remove_node", node: "none" });
  await patch(revision, { op: "connect", source: "GiveUp", target: "Make" });
  await patch(revision, { op: "nope" });
  next(await patch(revision, { op: "connect", source: "Check", sourceHandle: "true", target: "Make", loop: { maxLoops: 2 } }));
  next(await patch(revision, { op: "add_node", node: { id: "Nightly", type: "trigger.schedule", config: { preset: { kind: "daily", time: "03:30" }, cron: "30 3 * * *" } } }, { op: "connect", source: "Nightly", target: "Make" }, { op: "set_enabled", enabled: true }));
  await until("the schedule has its next run", async () => /nextRunAt":"/.test((await d.get(one, { quiet: true })).body + (await d.get(at, { quiet: true })).body));
  await d.get(at, { step: "the list with a schedule" });
  next(await patch(revision, { op: "set_enabled", enabled: false }, { op: "disconnect", source: "Nightly", target: "Make" }, { op: "remove_node", node: "Nightly" }));
  const { workflow } = (await d.get(one, { step: "the workflow after the patches" })).json;
  const { id, revision: _revision, createdAt, updatedAt, ...content } = workflow;
  next(await d.put(one, { revision, workflow: { ...content, description: "Replaced" } }, { step: "replace it" }));
  await d.put(one, { revision: 1, workflow: content }, { step: "replace an old revision" });
  await d.put(one, { revision }, { step: "replace with nothing" });
  const copy = (await d.post(`${one}/duplicate`, {})).json.workflow;
  // Who names whom, and secrets.
  const caller = await create(d, dir, "Caller", [node("Sub", "workflow", { workflowId: flow.id, input: "{}" })], [edge("Start", "Sub")]);
  await d.all([
    ["GET", `/api/workflow-references/workflows/${flow.id}`], ["GET", `/api/workflow-references/workflows/${caller.id}`], ["GET", "/api/workflow-references/prompts/none"], ["GET", "/api/workflow-references/profiles/none"],
    ["PUT", "/api/workflow-secrets/API_KEY", { value: "s3cret" }], ["PUT", `/api/workflow-secrets/LOCAL?workflowId=${flow.id}`, { value: "here" }], ["PUT", "/api/workflow-secrets/bad-name", { value: "x" }], ["PUT", "/api/workflow-secrets/EMPTY", {}], ["PUT", "/api/workflow-secrets/X?workflowId=none", { value: "x" }],
    ["GET", "/api/workflow-secrets"], ["GET", `/api/workflow-secrets?workflowId=${flow.id}`], ["DELETE", "/api/workflow-secrets/API_KEY"], ["DELETE", "/api/workflow-secrets/API_KEY"],
    ["DELETE", `${at}/${copy.id}?revision=999`], ["DELETE", `${at}/${copy.id}`], ["DELETE", `${one}?revision=${revision}`], ["DELETE", one], ["DELETE", `${one}?revision=x`],
    ["GET", at]
  ]);
  // Such an event holds the workflow as it is when it is sent, which may be an edit later: the last of each is compared.
  const upserted = new Map(d.bus.items.filter((item) => item.type === "workflow.upserted").map((item) => [item.payload.workflow.id, item.payload]));
  d.record("the last event of each workflow", [...upserted.values()]);
  d.recordEvents("events", { drop: ["workflow.upserted"], collapse: ["workflow.updated"] });
  await d.stop();
  d.recordAppdir();
  d.recordLogs();
}

async function runs(d) {
  const dir = seedProject(d);
  d.pick = firstLines;
  d.pickFile = (path, entry) => firstLines(entry);
  const web = createServer((req, res) => {
    let text = "";
    req.on("data", (chunk) => { text += chunk; });
    req.on("end", () => {
      if (req.url === "/fail") { res.writeHead(503, { "content-type": "text/plain" }).end("down"); return; }
      if (req.url === "/moved") { res.writeHead(302, { location: "/echo?moved=1" }).end(); return; }
      const { host, date, ...headers } = req.headers;
      res.writeHead(200, { "content-type": "application/json", "x-test": "yes" }).end(JSON.stringify({ method: req.method, url: req.url, headers, body: text }));
    });
  });
  await new Promise((done) => web.listen(0, "127.0.0.1", done));
  d.pairs.push([`127.0.0.1:${web.address().port}`, "<WEB>"]);
  const site = `http://127.0.0.1:${web.address().port}`;
  try {
    await d.start();
    await d.events();
    await d.put("/api/workflow-secrets/API_KEY", { value: "very-secret-value" });
    const flow = await create(d, dir, "Everything", [
      node("Sh", "shell", { script: "echo \"hello $WHO\"; echo problem >&2; echo '{\"n\": 3}'; echo \"${#KEY}\"", env: [{ name: "WHO", value: "{{ input.who }}" }, { name: "KEY", value: "{{ secrets.API_KEY }}" }] }),
      node("Js", "code", { source: "export default async ({ input }) => { console.log(\"in code\", typeof input); return { doubled: 21 * 2, seen: JSON.stringify(input).length > 0, at: typeof Date.now() }; };" }),
      node("Ask", "http", { method: "POST", url: `${site}/echo`, query: [{ name: "q", value: "{{ nodes.Js.output.doubled }}" }], headers: [{ name: "x-key", value: "{{ secrets.API_KEY }}" }], body: { kind: "json", value: "{\"who\": \"{{ trigger.input.who }}\"}" } }),
      node("Big", "if", { rules: [{ left: "{{ nodes.Js.output.doubled }}", op: "gt", right: "40" }] }),
      node("Pick", "switch", { cases: [{ label: "A", rules: [{ left: "{{ trigger.input.who }}", op: "equals", right: "nobody" }] }, { label: "B", rules: [{ left: "{{ trigger.input.who }}", op: "startsWith", right: "wor" }] }], fallback: true }),
      node("Never", "shell", { script: "echo never" }),
      node("Join", "merge", { mode: "first" }),
      node("Pause", "wait", { kind: "duration", minutes: 0.01 }),
      node("End", "stop", { as: "success", message: "All {{ nodes.Js.output.doubled }}", value: "{{ nodes.Ask.output | json }}" })
    ], [edge("Start", "Sh"), edge("Sh", "Js"), edge("Js", "Ask"), edge("Ask", "Big"), edge("Big", "Pick", "true"), edge("Big", "Never", "false"), edge("Pick", "Never", "case:0"), edge("Pick", "Join", "case:1"), edge("Never", "Join"), edge("Join", "Pause"), edge("Pause", "End")], { manual: { inputs: [{ name: "who", type: "string", required: true, default: "world" }] } });
    const first = await run(d, flow, "everything", { input: { who: "world" } });
    const at = `/api/workflow-runs/${first.id}`;
    await d.all([
      ["GET", `${at}/nodes/Ask/output`], ["GET", `${at}/nodes/Never/output`], ["GET", `${at}/nodes/none/output`], ["GET", `${at}/nodes/Sh/log?stream=stderr`], ["GET", `${at}/nodes/Sh/log?offset=6&maxBytes=5`], ["GET", `${at}/nodes/Sh/log?stream=nope`], ["GET", `${at}/nodes/Sh/log?follow=1`],
      ["POST", `${at}/cancel`, {}], ["POST", `${at}/delete-temp-project`, {}], ["GET", "/api/workflow-runs/none"], ["POST", "/api/workflow-runs/none/cancel", {}],
      ["GET", `/api/workflows/${flow.id}/runs`], ["GET", `/api/workflows/${flow.id}/runs?limit=0`], ["GET", "/api/workflows/none/runs"], ["POST", "/api/workflows/none/run", {}],
      ["POST", `/api/workflows/${flow.id}/run`, { input: { who: 5 } }], ["POST", `/api/workflows/${flow.id}/run`, { expectedRevision: 99 }], ["POST", `/api/workflows/${flow.id}/run`, { fromNodeId: "none" }],
      ["POST", `/api/workflows/${flow.id}/expression-preview`, { templates: ["{{ nodes.Js.output.doubled }}", "{{ nodes.Sh.output.stdout | lines | length }}"], runId: first.id }]
    ]);
    const tested = await d.post(`/api/workflows/${flow.id}/nodes/Js/test`, {});
    if (tested.json?.runId) await finished(d, tested.json.runId, "one block tested");
    await d.post(`/api/workflows/${flow.id}/nodes/none/test`, {});
    await run(d, flow, "again from the switch", { fromNodeId: "Pick", retryOf: first.id });

    const failing = await create(d, dir, "Failures", [
      node("Bad", "shell", { script: "echo partial; exit 3", shell: "sh" }, { retry: { maxTries: 2, delaySeconds: 0 } }), node("Caught", "shell", { script: "echo caught $WHY", env: [{ name: "WHY", value: "{{ nodes.Bad.error.message }}" }] }),
      node("Throws", "code", { source: "export default () => { throw new TypeError(\"no such thing\"); };" }), node("Down", "http", { url: `${site}/fail` }), node("Moved", "http", { url: `${site}/moved` }), node("Syntax", "code", { source: "export default (" }), node("Off", "shell", { script: "echo off" }, { disabled: true }), node("Last", "shell", { script: "exit 9" })
    ], [edge("Start", "Bad"), edge("Bad", "Caught", "error"), edge("Caught", "Throws"), edge("Throws", "Down", "error"), edge("Down", "Moved", "error"), edge("Moved", "Syntax"), edge("Syntax", "Off", "error"), edge("Off", "Last")]);
    await run(d, failing, "failures");

    const loop = await create(d, dir, "Loop", [
      node("Count", "shell", { script: "echo \"pass $PASS\" >> count.txt; wc -l < count.txt", env: [{ name: "PASS", value: "{{ loop.pass }}" }] }), node("Enough", "if", { rules: [{ left: "{{ nodes.Count.output.stdout | trim }}", op: "gte", right: "3" }] }), node("Done", "shell", { script: "cat count.txt" })
    ], [edge("Start", "Count"), edge("Count", "Enough"), edge("Enough", "Count", "false", { maxLoops: 4 }), edge("Enough", "Done", "true")]);
    await run(d, loop, "a loop");

    const child = await create(d, dir, "Child", [node("Say", "shell", { script: "echo child got $TEXT", env: [{ name: "TEXT", value: "{{ input.text }}" }] }), node("Out", "stop", { value: "{{ nodes.Say.output.stdout }}" })], [edge("Start", "Say"), edge("Say", "Out")]);
    const parent = await create(d, dir, "Parent", [node("Call", "workflow", { workflowId: child.id, input: "{\"text\": \"a word\"}" }), node("After", "shell", { script: "echo after $CHILD", env: [{ name: "CHILD", value: "{{ nodes.Call.output | compact }}" }] })], [edge("Start", "Call"), edge("Call", "After")]);
    await run(d, parent, "a workflow in a workflow");

    const temp = await create(d, dir, "Temporary", [node("Where", "shell", { script: "basename \"$PWD\" | cut -c1-3; echo file > made.txt; ls" }), node("No", "shell", { script: "exit 1" })], [edge("Start", "Where"), edge("Where", "No")], { body: { project: { kind: "temp", workspace: "acme", source: { kind: "empty" } } } });
    const kept = await run(d, temp, "in a temporary project");
    // The engine lets go of a run a moment after it is over, and refuses until then.
    d.record("its project is deleted", await until("the project may be deleted", async () => { const { status, json } = await d.post(`/api/workflow-runs/${kept.id}/delete-temp-project`, {}, { quiet: true }); return json?.deleted !== false && { status, json }; }));
    d.recordTree("the workspace after the temporary project", join(d.workspaces, "acme"), { content: false, skip: (path) => /^demo\/./.test(path) });

    const slow = await create(d, dir, "Slow", [node("Sleep", "shell", { script: "touch started; sleep 60" })], [edge("Start", "Sleep")]);
    const running = await run(d, slow, "one to cancel", {}, { wait: false });
    await until("the block runs", () => existsSync(join(dir, "started")));
    await d.post(`/api/workflows/${slow.id}/run`, {}, { step: "a second run while one is on" });
    await d.post(`/api/workflow-runs/${running}/cancel`, {});
    await finished(d, running, "cancelled");
    await d.get("/api/workflows", { step: "the list after the runs" });
    d.recordEvents("events", { drop: ["workflow.upserted", "workflowRun.updated"] });
    await d.stop();
    d.recordTree("the project", dir, { skip: (path) => path.startsWith(".git/") });
    d.recordAppdir("appdir on disk", { skip: (path) => /workflow-runs?\/.*\.(log|ndjson)$/.test(path) });
    d.recordLogs();
  } finally { web.close(); }
}

const GATE = { question: "Ship {{ input.who }}?", details: "It is **ready**", choices: [{ id: "yes", label: "Yes", color: "success" }, { id: "no", label: "No", comment: "required" }] };

/** An agent block's activity line is updated at most every two seconds: which line was the last is timing. */
function anyActivity(value) {
  if (Array.isArray(value)) return value.map(anyActivity);
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, key === "activity" && value.nodeId && typeof item === "string" ? "<activity>" : anyActivity(item)]));
  return value;
}

async function gates(d) {
  const dir = seedProject(d);
  d.pick = anyActivity;
  // Two readings of a CLI's context use are one when their requests fell in the same millisecond, so the rows
  // of the agent's chat are not counted: `recordLog` compares them.
  d.pickFile = (path, entry) => (/agent\/index\.sqlite$/.test(path) ? filledIndex(entry) : anyActivity(path === "daemon/sessions.json" ? timeless(entry) : entry));
  await d.start();
  await d.events();
  await providerReady(d, "claude");
  const flow = await create(d, dir, "Release", [node("Ok", "gate", GATE), node("Ship", "shell", { script: "echo shipped" }), node("Drop", "shell", { script: "echo dropped $COMMENT", env: [{ name: "COMMENT", value: "{{ nodes.Ok.output.comment }}" }] })], [edge("Start", "Ok"), edge("Ok", "Ship", "choice:yes"), edge("Ok", "Drop", "choice:no")]);
  const open = async () => {
    const gate = await until("a gate is open", async () => (await d.get("/api/workflow-gates", { quiet: true })).json?.gates?.[0]);
    // The note that its owner was told follows a moment later, or not at all when the gate is decided first.
    await until("its owner was told", () => /"gateNotices"/.test(readFileSync(join(d.daemonDir, "workflow-runs", gate.runId, "run.json"), "utf8")));
    return gate;
  };
  const start = async (step) => run(d, flow, step, { input: { who: "it" } }, { wait: false });
  const one = await start("to be accepted");
  const gate = await open();
  const id = gate.id ?? gate.gateId;
  const decide = `/api/workflow-runs/${one}/gates/${id}/decide`;
  await d.all([["GET", "/api/workflow-gates"], ["GET", `/api/workflow-gates?projectPath=${encodeURI(dir)}`], ["GET", "/api/workflow-gates?projectPath=/etc"], ["POST", decide, {}], ["POST", decide, { choice: "maybe" }], ["POST", decide, { choice: "no" }], ["POST", decide, { escalate: true }], ["POST", `/api/workflow-runs/${one}/gates/none/decide`, { choice: "yes" }], ["POST", decide, { choice: "yes" }], ["POST", decide, { choice: "yes" }]]);
  await finished(d, one, "accepted");
  const two = await start("to be refused after a restart");
  await open();
  const waiting = await create(d, dir, "Wait", [node("Pause", "wait", { kind: "duration", minutes: 0.2 }), node("Then", "shell", { script: "echo waited" })], [edge("Start", "Pause"), edge("Pause", "Then")]);
  const three = await run(d, waiting, "a wait over the restart", {}, { wait: false });
  await until("it waits", async () => /waiting/.test((await d.get(`/api/workflow-runs/${three}`, { quiet: true })).body.toString()));
  const busy = await create(d, dir, "Busy", [node("Sleep", "shell", { script: "echo before; touch busy; until [ -e go ]; do sleep 0.2; done; echo after" })], [edge("Start", "Sleep")]);
  const four = await run(d, busy, "a shell over the restart", {}, { wait: false });
  await until("the shell runs", () => existsSync(join(dir, "busy")));
  await d.restart();
  await d.events();
  const again = await open();
  await d.get("/api/workflow-gates?includeDecided=1", { step: "gates after the restart" });
  await d.post(`/api/workflow-runs/${two}/gates/${again.id ?? again.gateId}/decide`, { choice: "no", comment: "not today" });
  await finished(d, two, "refused");
  await finished(d, three, "waited over the restart");
  writeFileSync(join(dir, "go"), "");
  await finished(d, four, "a shell that outlived the daemon");

  // An agent block, and a gate an agent decides, with a fake CLI.
  const chain = [{ agent: "claude", model: "sonnet", accounts: { strategy: "least-used", includeSystem: true } }];
  const agent = await create(d, dir, "Agent", [node("Work", "agent", { prompt: { kind: "text", text: "do: write agent.txt {{ input.word }}; say Finished the work" }, chain, session: { kind: "new" } }), node("Read", "shell", { script: "cat agent.txt" })], [edge("Start", "Work"), edge("Work", "Read")]);
  await run(d, agent, "an agent block", { input: { word: "written" } });
  const { json: tabs } = await d.get("/api/sessions", { step: "the agent's tab", pick: (rows) => rows.map(({ activity, ...row }) => row) });
  await d.all([["POST", "/api/workflow-step-report", { summary: "x" }], ["POST", "/api/workflow-step-report", {}], ["POST", "/api/workflow-step-report", { summary: "x" }, { via: "unix" }]]);
  const chat = new Chat(d, tabs.find((row) => row.kind === "agent-chat"), "claude");
  await chat.idle();
  chat.recordLog("the agent's chat");
  await d.stop();
  d.recordTree("the project", dir, { skip: (path) => path.startsWith(".git/") });
  d.recordAppdir("appdir on disk", { skip: (path) => /agent\/threads|workflow-runs?\/.*\.(log|ndjson)$/.test(path) });
  d.recordLogs();
}

export default [
  { name: "workflows-editor", about: "create, validate, patch, replace, duplicate, previews, schedules, references, secrets, delete", run: editor },
  { name: "workflows-runs", about: "runs of shell, code, http, if, switch, merge, wait, stop, loops, sub-workflows, temporary projects, retries, cancel", run: runs },
  { name: "workflows-gates", about: "gates, an agent block with a fake CLI, and runs that a daemon restart interrupts", world: { fakes: ["claude"] }, run: gates }
];
