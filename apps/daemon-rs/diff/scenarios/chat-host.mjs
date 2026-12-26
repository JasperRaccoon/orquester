// The agent host's life beside the daemon's: a daemon restart in the middle of a turn, a host that is
// told to hand over, and the recorded provider captures played through each adapter.
import { Chat, atGate, bare, forChats, openGate, providerReady, timeless } from "../lib/chat.mjs";
import { seedProject } from "../lib/seed.mjs";
import { until } from "../lib/side.mjs";
import { open } from "./chat-routes.mjs";

async function restart(d, refId) {
  const chat = await open(d, refId, { runtimeMode: "approval-required" });
  await chat.act("say Before");
  await chat.send("do: say Half way; gate restart; say The other half");
  await atGate(d, "restart");
  await until("the turn has its id", async () => (await d.get(`${chat.at}/head`, { quiet: true })).json?.head.session?.activeTurnId);
  await until("the chat shows what was said so far", async () => /Half way/.test(JSON.stringify((await d.get(`${chat.at}/thread`, { quiet: true })).json?.thread.items.filter((item) => item.role === "assistant"))));
  // Where the CLI's session can be resumed is written when the CLI's first message has come.
  await d.get(`${chat.at}/head`, { step: "the running chat", pick: ({ head: { session: { resumeCursor, ...session }, ...head }, ...rest }) => timeless({ ...rest, head: { ...head, session } }) });
  await d.restart();
  await d.events();
  chat.from = 0;
  await until("the daemon has found its agent host again", async () => (await d.get(`${chat.at}/thread`, { quiet: true })).status === 200);
  await d.get("/api/sessions", { step: "sessions after the restart", pick: (rows) => rows.map(bare) });
  openGate(d, "restart");
  await until("the turn ends", async () => (await d.get(`${chat.at}/thread`, { quiet: true })).json?.thread.turns.at(-1)?.state === "completed");
  await chat.record("the turn that outlived the daemon");
  // And one that stops while a permission is open.
  await chat.send("do: bash echo later > later.txt; say Written");
  const { requestId } = await chat.pending("approval");
  await d.restart();
  await d.events();
  chat.from = 0;
  await until("the approval is there again", async () => JSON.stringify((await d.get(`${chat.at}/thread`, { quiet: true })).json ?? {}).includes(requestId));
  await chat.command("approval", { requestId, decision: "accept" });
  await until("the approved turn ends", async () => (await d.get(`${chat.at}/thread`, { quiet: true })).json?.thread.turns.at(-1)?.state === "completed");
  await chat.record("an approval that outlived the daemon");
  await d.stop();
  d.recordTree("the project", `${d.workspaces}/acme/demo`, { skip: (path) => path.startsWith(".git/") });
  d.recordAppdir();
  d.recordLogs();
}

async function handover(d) {
  const chat = await open(d);
  await chat.act("say Before the handover");
  await d.get("/api/agent-host/status");
  await d.get("/api/agent-host/status", { via: "unix" });
  d.record("the host's files", d.tree(`${d.daemonDir}/agent`, { content: false, skip: (path) => /threads|provider-snapshots|sqlite-/.test(path) }));
  await d.post("/api/agent-host/stop", {}, { timeoutMs: 60_000, step: "stop an idle host" });
  await until("another host is up", async () => (await d.get(`${chat.at}/thread`, { quiet: true })).status === 200);
  await chat.act("say On the new host");
  await chat.send("do: gate handover; say After it");
  await atGate(d, "handover");
  await until("the thread says it runs", async () => (await d.get(`${chat.at}/thread`, { quiet: true })).json?.thread.head.session?.status === "running");
  // The turn's CLI goes with the host. Whether the next host tells a new one to go on depends on what the
  // old one still wrote about the turn's end, so the chat itself is not compared after this.
  await d.post("/api/agent-host/stop", {}, { timeoutMs: 60_000, step: "stop the host while a turn runs" });
  await until("the turn is over on the next host", async () => (await d.get(`${chat.at}/thread`, { quiet: true })).json?.thread.turns.every((turn) => turn.state !== "running"));
  await d.stop();
  d.recordLogs();
}

/** Captures whose turn a fake can play: the frames of one turn, approvals and questions included. */
const CAPTURES = { claude: ["01", "02", "07", "08"], codex: ["01", "02", "04", "05", "11"], opencode: ["02", "03", "05", "07", "08"], grok: ["02", "03", "07b", "15"] };

async function replay(d, refId) {
  const dir = seedProject(d);
  forChats(d);
  await d.start();
  await d.events();
  await providerReady(d, refId);
  for (const number of CAPTURES[refId]) {
    const chat = await Chat.open(d, refId, dir, { step: `a ${refId} chat for capture ${number}` });
    await chat.send(`do: replay ${number}`);
    // Whatever the capture asks is answered: approvals accepted, questions with their first option.
    const seen = new Set();
    for (;;) {
      const { type, payload } = await d.bus.wait((item) => item.payload?.id === chat.id && ((item.type === "agentChat.turn" && !["running", "pending"].includes(item.payload.state)) || (item.type === "agentChat.pending" && item.payload.open && !seen.has(item.payload.requestId))), { from: chat.from, what: `the end of capture ${number}`, timeoutMs: 45_000 });
      if (type === "agentChat.turn") break;
      seen.add(payload.requestId);
      if (payload.kind === "approval") { await chat.command("approval", { requestId: payload.requestId, decision: "accept" }); continue; }
      const { json } = await d.get(`${chat.at}/thread`, { quiet: true });
      const questions = json.thread.items.find((item) => item.payload?.requestId === payload.requestId)?.payload.questions ?? [];
      await chat.command("answer", { requestId: payload.requestId, answers: Object.fromEntries(questions.map((question) => [question.id, question.options?.[0]?.label ?? "Yes"])) });
    }
    await chat.record(`capture ${number}`);
    chat.recordLog(`capture ${number}`);
  }
  await d.stop();
  d.recordLogs();
}

export default [
  ...["claude", "codex", "opencode", "grok"].flatMap((refId) => [
    { name: `restart-${refId}`, about: `the daemon restarts while a ${refId} turn runs, and while an approval is open`, world: { fakes: [refId] }, run: (d) => restart(d, refId) },
    { name: `replay-${refId}`, about: `recorded ${refId} captures played through the adapter`, world: { fakes: [refId] }, run: (d) => replay(d, refId) }
  ]),
  { name: "chat-handover", about: "the agent host is told to stop, with a turn running and without, and another takes over", world: { fakes: ["claude"] }, run: handover }
];
