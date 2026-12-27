// Agent chats with fake CLIs: what a person does in a chat, from the first message to a rewind.
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { Chat, fakeLog, forChats, providerReady } from "../lib/chat.mjs";
import { seedProject } from "../lib/seed.mjs";
import { unordered, until } from "../lib/side.mjs";

async function open(d, refId, options) {
  const dir = seedProject(d, { repo: true });
  forChats(d);
  await d.start();
  await d.events();
  await providerReady(d, refId);
  await d.get("/api/agent/providers");
  return Chat.open(d, refId, dir, options);
}

/** The end of every chat scenario: what the CLI was asked, the appdir, the project and the log. */
async function close(d, refId, chat) {
  chat.recordLog("at the end");
  await until("the list says what the chat does", async () => {
    const { json } = await d.get(`${chat.at}/thread`, { quiet: true });
    const row = (await d.get("/api/sessions", { quiet: true })).json.find((session) => session.id === chat.id);
    return row.chatSessionStatus === json.thread.head.session.status;
  });
  await d.get("/api/sessions");
  d.recordEvents("bus events");
  d.record("what the CLI was asked", fakeLog(d, refId));
  // How many of the turns the scan of the CLI's files has seen by now is timing: what is there counts, not how much.
  const amounts = (json) => JSON.parse(JSON.stringify(json, (key, value) => (typeof value === "number" ? "<number>" : value)));
  await d.get("/api/usage/history?range=24h&refresh=1", { step: "the usage history", pick: amounts });
  await d.stop();
  // Codex's use is read from its own session files, which the fake does not write: no ledger.
  const file = join(d.daemonDir, "usage-history.json");
  const { buckets = [], sessions = [], ...ledger } = existsSync(file) ? JSON.parse(readFileSync(file, "utf8")) : {};
  // Rows of [hour, …]: numbers and names, compared without the turns' own durations.
  d.record("the usage ledger", { ...ledger, sessions: unordered(sessions), buckets: buckets.map((row) => row.map((cell) => typeof cell)) });
  d.recordTree("the project", chat.dir, { skip: (path) => path.startsWith(".git/") });
  d.recordAppdir();
  d.recordLogs();
}

async function conversation(d, refId) {
  const chat = await open(d, refId);
  chat.dir = `${d.workspaces}/acme/demo`;
  await chat.ask("Hello there");
  await chat.record("after hello");
  await chat.answering("think Let me see; bash echo approved > one.txt; say Done", "approval", (requestId) => chat.command("approval", { requestId, decision: "accept" }));
  await chat.answering("bash touch refused.txt", "approval", (requestId) => chat.command("approval", { requestId, decision: "decline" }));
  await chat.answering("write two.txt second; write two.txt third", "approval", (requestId) => chat.command("approval", { requestId, decision: "acceptForSession" }));
  await chat.answering("ask", "question", async (requestId) => {
    const { json } = await d.get(`${chat.at}/thread`, { quiet: true });
    const question = json.thread.items.find((item) => JSON.stringify(item).includes(requestId));
    const id = question?.payload?.questions?.[0]?.id ?? "colour";
    await chat.command("answer", { requestId, answers: { [id]: "Blue" } });
  });
  // A question of a running turn cannot be dismissed, only answered or stopped.
  await chat.answering("ask", "question", async (requestId) => {
    await chat.command("dismiss", { requestId });
    await chat.command("interrupt", {});
  });
  await chat.act("todo; plan Do it well; say All planned");
  await chat.send("do: wait");
  await until("the CLI works on it", async () => /Working on it/.test((await d.get(`${chat.at}/thread`, { quiet: true })).body.toString()));
  await chat.command("interrupt", {});
  await chat.turnEnds();
  await chat.record("interrupted");
  await chat.command("compact", {});
  await chat.shows("context-compaction");
  await chat.record("compacted");
  await close(d, refId, chat);
}

export default ["claude", "codex", "opencode", "grok"].map((refId) => ({
  name: `chat-${refId}`,
  about: `a ${refId} chat with a fake CLI: messages, approvals, questions, files`,
  world: { fakes: [refId] },
  run: (d) => conversation(d, refId)
}));
