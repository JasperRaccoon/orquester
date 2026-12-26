// The routes around an agent chat, with a fake Claude: history, rewind, forks, merges, schedules, limits.
import { Chat, atGate, bare, fakeLog, forChats, openGate, providerReady, timeless } from "../lib/chat.mjs";
import { seedProject } from "../lib/seed.mjs";
import { until } from "../lib/side.mjs";
import { claudeLogin } from "./kits.mjs";

const NOBODY = "00000000-0000-4000-8000-000000000000";

export async function open(d, refId = "claude", { repo = true, ...options } = {}) {
  const dir = seedProject(d, { repo });
  forChats(d);
  await d.start();
  await d.events();
  await providerReady(d, refId);
  return Chat.open(d, refId, dir, { runtimeMode: "full-access", ...options });
}

async function close(d, { content = true } = {}) {
  await d.stop();
  d.recordAppdir("appdir on disk", { content });
  d.recordLogs();
}

async function history(d) {
  const chat = await open(d);
  await chat.act("write one.txt first; say The first answer has a pineapple in it");
  await chat.act("write one.txt changed; bash seq 1 400; say Second");
  await chat.act("say Third");
  const at = chat.at;
  const { json } = await d.get(`${at}/thread`, { step: "the whole thread" });
  const items = json.thread.items;
  const command = items.find((item) => /seq 1 400/.test(JSON.stringify(item)));
  const prompt = items.find((item) => item.role === "user");
  await d.all([
    ["GET", `${at}/thread?turns=1`], ["GET", `${at}/thread?replyChars=20`], ["GET", `${at}/thread?turnIds=nope`],
    ["GET", `${at}/head`],
    ["GET", `${at}/items/${encodeURIComponent(command.id)}`], ["GET", `${at}/items/${encodeURIComponent(command.id)}/output`], ["GET", `${at}/items/${encodeURIComponent(command.id)}/output?offset=10&limit=20`], ["GET", `${at}/items/none`], ["GET", `${at}/items/none/output`],
    ["GET", `${at}/turns/1/diff`], ["GET", `${at}/turns/2/diff`], ["GET", `${at}/turns/2/diff?path=one.txt`], ["GET", `${at}/turns/3/diff`], ["GET", `${at}/turns/9/diff`], ["GET", `${at}/turns/x/diff`],
    ["GET", `${at}/history?turns=2`], ["GET", `${at}/history?turns=0`], ["GET", `${at}/history?before=rubbish`],
    ["GET", `${at}/prompts`], ["GET", `${at}/prompts?limit=1`], ["GET", `${at}/prompts/${encodeURIComponent(prompt.id)}`], ["GET", `${at}/prompts/none`],
    ["GET", `${at}/catalog`],
    ["GET", "/api/agent/search?q=pineapple"], ["GET", "/api/agent/search?q=pine*%20%22x&limit=2"], ["GET", "/api/agent/search?q="], ["GET", "/api/agent/search"], ["GET", `/api/agent/search?q=answer&projectPath=${encodeURI(d.workspaces)}/acme/demo`],
    ["GET", `/api/agents/conversations?projectPath=${encodeURI(d.workspaces)}/acme/demo`],
    ["POST", "/api/agent/providers/claude/refresh", {}], ["POST", "/api/agent/providers/nobody/refresh", {}],
    ["GET", `/api/sessions/${NOBODY}/thread`], ["GET", `/api/sessions/${NOBODY}/head`], ["GET", `/api/sessions/${NOBODY}/events`], ["GET", `/api/sessions/${NOBODY}/history`], ["GET", `/api/sessions/${NOBODY}/catalog`], ["POST", `/api/sessions/${NOBODY}/turn`, { commandId: "x", input: "hello" }]
  ]);
  const page = await d.get(`${at}/history?turns=1`);
  if (page.json?.page?.beforeCursor) await d.get(`${at}/history?turns=1&before=${encodeURIComponent(page.json.page.beforeCursor)}`, { step: "the page before it" });
  // The stream: a snapshot or the events after a point, then what happens next.
  const live = await d.stream(`${at}/events`);
  await chat.ask("Stream this");
  await until("the stream has the answer", () => live.items.some((item) => JSON.stringify(item).includes("You said: Stream this")));
  d.record("the live stream begins with", { status: live.response.status, type: live.response.headers["content-type"], kinds: live.items.slice(0, 1).map((item) => ({ kind: item.kind, keys: Object.keys(item).sort() })), all: [...new Set(live.items.map((item) => item.kind ?? item.type))].sort() });
  live.stop();
  await chat.idle();
  await chat.command("revert", { targetTurnCount: 9 });
  await chat.command("revert", { targetTurnCount: 1 });
  await until("the chat is rewound", async () => (await d.get(`${at}/thread`, { quiet: true })).json.thread.turns.length === 1);
  // The CLI of the rewound chat is stopped, unless it was between two states.
  const { pick } = d;
  d.pick = (json) => { const out = pick(json); if (out?.thread?.head?.session) out.thread.head.session.status = "<status>"; return out; };
  await chat.record("rewound to the first turn");
  d.pick = pick;
  await chat.act("say After the rewind");
  await d.get(`${at}/history?turns=20`, { step: "history after the rewind" });
  // Commands: the same id twice, and what they refuse.
  await d.post(`${at}/turn`, { commandId: "c0000000-0000-4000-8000-000000000001", input: "again" }, { step: "a command id used before" });
  await d.all([
    ["POST", `${at}/turn`, {}], ["POST", `${at}/turn`, { commandId: "x1" }], ["POST", `${at}/turn`, { commandId: "x2", input: "" }], ["POST", `${at}/turn`, { commandId: "x3", input: 5 }],
    ["POST", `${at}/approval`, { commandId: "x4", requestId: "none", decision: "accept" }], ["POST", `${at}/approval`, { commandId: "x5", requestId: "none", decision: "maybe" }],
    ["POST", `${at}/answer`, { commandId: "x6", requestId: "none", answers: {} }], ["POST", `${at}/dismiss`, { commandId: "x7", requestId: "none" }], ["POST", `${at}/interrupt`, { commandId: "x8" }],
    ["POST", `${at}/revert`, { commandId: "x9", targetTurnCount: -1 }], ["POST", `${at}/mode`, { commandId: "x10", runtimeMode: "wild" }], ["POST", `${at}/mode`, { commandId: "x11", runtimeMode: "approval-required" }],
    ["POST", `${at}/mode`, { commandId: "x12", modelSelection: { model: "opus" } }], ["POST", `${at}/background`, { commandId: "x13" }], ["POST", `${at}/task/stop`, { commandId: "x14", taskId: "none" }], ["POST", `${at}/session/stop`, { commandId: "x15" }]
  ]);
  await chat.record("after the refusals");
  chat.recordLog("at the end");
  d.recordTree("the project", `${d.workspaces}/acme/demo`, { skip: (path) => path.startsWith(".git/") });
  await close(d);
}

async function family(d) {
  const chat = await open(d, "claude", { title: "Parent" });
  const { at } = chat;
  await chat.act("say One");
  await chat.act("say Two");
  const fork = await d.post(`${at}/fork`, { commandId: "f1", title: "A side quest" }, { pick: (json) => ({ ...json, ...(json.session ? { session: bare(json.session) } : {}) }) });
  const child = new Chat(d, fork.json.session ?? fork.json, "claude");
  // The TypeScript daemon answers before the parent's rows are in the fork: a turn sent now may come before them.
  await until("the fork has the parent's rows", async () => /say Two/.test((await d.get(`${child.at}/thread`, { quiet: true })).body.toString()));
  await child.act("say From the fork");
  await d.all([["GET", `${at}/lineage`], ["GET", `${child.at}/lineage`], ["GET", "/api/sessions"], ["POST", `${at}/merge-back`, { text: "nowhere to go" }], ["POST", `/api/sessions/${NOBODY}/fork`, {}], ["POST", `${at}/fork`, { refId: "nobody" }]]);
  chat.from = d.bus.items.length;
  const merged = await d.post(`${child.at}/merge-back`, { text: "do: say The fork is done", commandId: "m1" });
  await chat.turnEnds("the parent's turn after the merge");
  await chat.record("the parent after the merge");
  const mergeId = merged.json?.mergeId ?? "none";
  await d.all([["POST", `${child.at}/merge-back/${mergeId}`, { action: "deliver" }], ["POST", `${child.at}/merge-back/${mergeId}`, { action: "dismiss" }], ["POST", `${child.at}/merge-back/none`, { action: "discard" }], ["GET", `${child.at}/lineage`]]);
  // A merge into a busy parent waits for it.
  await chat.send("do: gate merge; say Now");
  await atGate(d, "merge");
  const queued = await d.post(`${child.at}/merge-back`, { text: "do: say Queued", commandId: "m2" });
  await d.get(`${at}/lineage`, { step: "a merge waits" });
  await d.post(`${child.at}/merge-back/${queued.json?.mergeId}`, { action: "discard" });
  openGate(d, "merge");
  await chat.turnEnds();
  await chat.idle();
  // Asking another chat for its answer (socket only).
  const causedBy = { threadId: child.id, exchangeId: "e0000000-0000-4000-8000-000000000001", hop: 1 };
  chat.from = d.bus.items.length;
  const asked = await d.post(`${at}/reply-subscriptions`, { fromThreadId: child.id, reply: "wait", input: "do: say The reply", causedBy, idempotencyKey: "k1" }, { via: "unix" });
  const subscription = asked.json?.subscriptionId ?? asked.json?.id ?? "none";
  await d.all([
    ["POST", `${at}/reply-subscriptions/${subscription}/wait`, { timeoutSeconds: 40 }, { via: "unix" }],
    ["POST", `${at}/reply-subscriptions/${subscription}/release`, {}, { via: "unix" }],
    ["POST", `${at}/reply-subscriptions`, { fromThreadId: chat.id, reply: "wait", input: "me?" }, { via: "unix" }],
    ["POST", `${at}/reply-subscriptions`, { fromThreadId: NOBODY, reply: "wait", input: "x" }, { via: "unix" }],
    ["POST", `${at}/reply-subscriptions/none/wait`, {}, { via: "unix" }],
    ["POST", `${at}/reply-subscriptions`, { fromThreadId: child.id }]
  ]);
  await chat.record("the parent after a question");
  await child.record("the fork at the end");
  await chat.close();
  await d.get(`${child.at}/lineage`, { step: "the parent is closed" });
  await d.get("/api/sessions", { step: "sessions after closing the parent" });
  await close(d, { content: false });
}

async function around(d) {
  d.seed(`${d.world.home}/.claude/.credentials.json`, claudeLogin("someone@example.com"));
  const chat = await open(d);
  const { at } = chat;
  await chat.act("say Ready");
  // Scheduled prompts.
  const later = "2026-12-31T00:00:00.000Z";
  const soon = new Date(Date.now() + 20 * 24 * 3600_000).toISOString();
  await d.all([
    ["POST", `${at}/scheduled-prompts`, { id: "s1", sendAt: soon, input: "do: say Scheduled" }, { step: "schedule a prompt" }],
    ["POST", `${at}/scheduled-prompts`, { id: "s2", sendAt: soon, input: "never" }, { step: "schedule another" }],
    ["POST", `${at}/scheduled-prompts`, { id: "bad id", sendAt: later, input: "x" }], ["POST", `${at}/scheduled-prompts`, { id: "s3", sendAt: "soon", input: "x" }], ["POST", `${at}/scheduled-prompts`, { id: "s3", sendAt: "2099-01-01T00:00:00Z", input: "x" }], ["POST", `${at}/scheduled-prompts`, { id: "s3", sendAt: soon, input: " " }, { step: "an empty scheduled prompt" }],
    ["DELETE", `${at}/scheduled-prompts/s2`], ["DELETE", `${at}/scheduled-prompts/none`]
  ]);
  chat.from = d.bus.items.length;
  await d.post(`${at}/scheduled-prompts/s1/send`, {});
  await chat.turnEnds();
  await chat.record("after the scheduled prompt");
  await d.post(`${at}/scheduled-prompts/none/send`, {});
  // Attachments.
  const upload = await d.call("POST", `${at}/upload?name=notes.txt&type=text%2Fplain`, { body: "some notes\n", contentType: "application/octet-stream" });
  if (upload.json) await chat.ask("do: say Read it", { attachments: [upload.json.attachment ?? upload.json] });
  const attachment = (upload.json?.attachment ?? upload.json)?.id;
  await chat.record("a turn with an attachment");
  await d.all([["GET", `${at}/attachments/${encodeURIComponent(attachment)}`], ["GET", `${at}/attachments/none`], ["GET", `${at}/attachments/..%2F..%2Fmeta.json`], ["POST", `${at}/visuals/none/url`, {}], ["GET", `/api/agent-visuals/${chat.id}/none?exp=1&sig=x`], ["POST", `${at}/mcp-apps/none/call-tool`, {}], ["POST", `${at}/mcp-apps/none/unknown`, {}]]);
  // A usage limit, an error, a CLI that dies. The limit's text is the CLI's own until the daemon's notice has replaced it.
  d.pick = (json) => timeless(JSON.parse(JSON.stringify(json), (key, value) => (key === "usageLimit" && value && /limit/.test(value.message) ? { ...value, message: "<the CLI's notice or the daemon's>" } : value)));
  await chat.ask("do: limit");
  await chat.record("at the usage limit");
  await d.all([["POST", `${at}/usage-limit/auto-resume`, { armed: true }], ["POST", `${at}/usage-limit/auto-resume`, { armed: "yes" }], ["POST", `${at}/usage-limit/auto-resume`, { armed: false }], ["POST", `${at}/usage-limit/switch`, { commandId: "u1", accountId: "none" }], ["POST", `${at}/usage-limit/switch`, { accountId: 3 }], ["POST", `${at}/usage-limit/dismiss-failover`, {}]]);
  chat.from = d.bus.items.length;
  await d.post(`${at}/usage-limit/resume`, { commandId: "u2" });
  await chat.idle();
  await chat.ask("do: fail");
  await chat.record("after a provider error");
  await chat.ask("do: die");
  await chat.record("after the CLI died");
  await chat.act("say Back again");
  // The account and the profile of the chat, its approvals and its tools.
  await d.all([
    ["POST", `${at}/account`, { commandId: "a1", accountId: "none" }], ["POST", `${at}/account`, { commandId: "a2" }], ["POST", `${at}/profile`, { commandId: "a3", profileId: "none" }], ["POST", `${at}/profile`, { commandId: "a4", profileId: null }],
    ["GET", `${at}/secret-requests`], ["POST", `${at}/secret-requests/none`, { values: {} }], ["GET", `${at}/tool-approvals`], ["GET", `${at}/tool-approvals/none`], ["POST", `${at}/tool-approvals/none`, { decision: "allow" }],
    ["GET", `${at}/agent-tools`], ["PUT", `${at}/agent-tools`, { overrides: {} }], ["GET", "/api/agent-tools"], ["DELETE", "/api/agent-tools/grants"], ["DELETE", "/api/agent-tools/grants/none"],
    ["POST", `${at}/agent-rows`, { ids: [] }], ["POST", `${at}/agent-rows`, {}],
    ["POST", `${at}/input`, { data: "x" }], ["POST", `${at}/resize`, { cols: 80, rows: 24 }], ["PATCH", at, { title: "Renamed" }]
  ]);
  const output = await d.stream(`${at}/output`);
  d.record("the output stream of a chat", { status: output.response.status, type: output.response.headers["content-type"] });
  output.stop();
  const profile = await d.post("/api/session-profiles", { name: "Bare" });
  const profileId = profile.json?.profile?.id ?? profile.json?.id;
  await d.post(`${at}/profile`, { commandId: "a5", profileId }, { step: "give the chat a profile" });
  await chat.act("say With a profile");
  chat.recordLog("at the end");
  d.record("what the CLI was asked", fakeLog(d, "claude"));
  await chat.close();
  await d.get(`${at}/thread`, { step: "the closed chat" });
  await close(d);
}

/** What the agent host asks of the daemon, and the daemon's tools as a chat's own agent uses them. */
async function tools(d) {
  await d.start();
  await d.all([
    ["POST", "/api/agent-host/session-tools/manifest", { threadId: NOBODY }, { via: "unix" }], ["POST", "/api/agent-host/session-tools/call", { threadId: NOBODY, tool: "list_projects", arguments: {} }, { via: "unix" }],
    ["POST", "/api/agent-host/threads/launch-profile", { threadId: NOBODY, profileId: "x" }, { via: "unix" }], ["POST", "/api/agent-host/boxes/sync", {}, { via: "unix" }], ["POST", "/api/agent-host/session-tools/manifest", {}]
  ]);
  await d.stop({ step: null });
  const chat = await open(d, "grok");
  await chat.act("tool list");
  await chat.act('tool list_projects {}; tool get_session {"sessionId":"me"}; tool list_todos {"project":"acme/demo"}; tool update_todos {"project":"acme/demo","action":"create","name":"By an agent","body":"- [ ] x"}');
  await chat.act('tool create_session {"agent":"grok","prompt":"do: say A child","title":"Child"}; tool notify_user {"title":"Done"}; tool create_workflow {"name":"By an agent"}; tool nobody {}');
  await until("the child has answered", async () => (await d.get("/api/sessions", { quiet: true })).json.find((row) => row.id !== chat.id)?.latestTurn?.state === "completed");
  await chat.idle();
  await d.get("/api/sessions");
  await d.get(`${chat.at}/lineage`);
  d.record("what the tools answered", fakeLog(d, "grok").$distinct.flatMap(({ asked = [] }) => asked.filter((entry) => entry.tool)).map(({ tool, answer }) => ({ tool, answer: parsed(answer) })));
  await close(d, { content: false });
}

/** Tool answers carry JSON as text: compared as JSON, so ids and times in it are seen as such. */
const parsed = (value) => {
  if (Array.isArray(value)) return value.map(parsed);
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).filter(([key]) => !/^(attention|needsAttentionAt|sessionStatus|lastActivityAt)$/.test(key)).map(([key, item]) => { if (key === "text") { try { return [key, parsed(JSON.parse(item))]; } catch { /* prose */ } } return [key, parsed(item)]; }));
  return value;
};

export default [
  { name: "chat-tools", about: "the daemon's MCP tools as a chat's own agent uses them, and the agent host's requests", world: { fakes: ["grok"] }, run: tools },
  { name: "chat-history", about: "the thread's read routes, live stream, diffs, history, search, prompts, rewind and refused commands", world: { fakes: ["claude"] }, run: history },
  { name: "chat-family", about: "forks, lineage, merges into an idle and a busy parent, reply subscriptions", world: { fakes: ["claude"] }, run: family },
  { name: "chat-around", about: "scheduled prompts, attachments, limits, errors, a dying CLI, accounts, profiles, tools", world: { fakes: ["claude"] }, run: around }
];
