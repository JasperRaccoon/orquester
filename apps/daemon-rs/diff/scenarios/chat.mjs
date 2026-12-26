// Agent chats with fake CLIs: what a person does in a chat, from the first message to a rewind.
import { Chat, fakeLog, forChats, providerReady } from "../lib/chat.mjs";
import { seedProject } from "../lib/seed.mjs";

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
  await d.get("/api/sessions");
  d.recordEvents("bus events");
  d.record("what the CLI was asked", fakeLog(d, refId));
  await d.stop();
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
