import { strict as assert } from "node:assert";
import { createServer } from "node:http";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import type { SessionSummary } from "@orquester/api";
import type { ThreadUsageLimitNotice } from "@orquester/api/agent-chat";
import { ChatSessionManager } from "./chat-sessions.ts";
import {
  AgentHostClient,
  HostUnavailableError,
  RoutingHostClient,
  type HostClient,
  type HostJsonResponse
} from "./host-client.ts";
import type { HostDirectory, HostEndpoint } from "./host-directory.ts";
import {
  AgentChatSummaryService,
  type ThreadUsageReading
} from "./summary.ts";

// the six derived fields, the coarse bus events, and the pushes the
// protocol now produces instead of bells and hooks.

interface Published {
  channel: string;
  type: string;
  payload: unknown;
}

interface Harness {
  service: AgentChatSummaryService;
  chat: ChatSessionManager;
  published: Published[];
  pushes: Array<{ id: string; type: string }>;
  /** Moves the clock while the host answers, as a slow read does. */
  answerAt: number | null;
  read(id: string, fields: unknown, pendingRequests?: unknown[], status?: number): Promise<void>;
}

async function harness(
  t: TestContext,
  now: () => number = () => 1_000_000,
  onTurnSettled?: () => void,
  onBackgroundWorkEnded?: () => void,
  onUsageLimits?: (reading: ThreadUsageReading) => void,
  approvalPushes?: Array<{ id: string; title: string }>,
  onUsageLimitNotice?: (threadId: string, notice: ThreadUsageLimitNotice | null) => void
): Promise<Harness> {
  t.mock.timers.enable({ apis: ["Date"], now: now() });
  const dir = await mkdtemp(join(tmpdir(), "orq-summary-"));
  const socketPath = join(dir, "host.sock");
  const responses = new Map<string, { status: number; body: unknown }>();
  const server = createServer((req, res) => {
    const response = responses.get(req.url ?? "") ?? { status: 200, body: {} };
    if (h.answerAt !== null) t.mock.timers.setTime(h.answerAt);
    res.writeHead(response.status, { "content-type": "application/json" }).end(JSON.stringify(response.body));
  });
  await new Promise<void>((resolve) => server.listen(socketPath, resolve));
  t.after(async () => {
    await new Promise<void>((resolve) => server.close(() => resolve()));
    await rm(dir, { recursive: true, force: true });
  });
  const chat = new ChatSessionManager({ requestPersist: () => undefined });
  const published: Published[] = [];
  const pushes: Array<{ id: string; type: string }> = [];
  const service = new AgentChatSummaryService({
    client: new AgentHostClient({ socketPath, token: () => "tok" }),
    chat,
    broadcaster: { publish: (channel, type, payload) => published.push({ channel, type, payload }) },
    push: {
      notifyStructural: async (session: SessionSummary, type) => { pushes.push({ id: session.id, type }); },
      ...(approvalPushes
        ? { notifyApprovalNeeded: async (session: SessionSummary, title: string) => { approvalPushes.push({ id: session.id, title }); } }
        : {})
    },
    onTurnSettled,
    onBackgroundWorkEnded,
    onUsageLimits,
    onUsageLimitNotice
  });
  const h: Harness = {
    service, chat, published, pushes, answerAt: null,
    async read(id, fields, pendingRequests, status = 200) {
      t.mock.timers.setTime(now());
      responses.set(`/threads/${encodeURIComponent(id)}/summary`, {
        status,
        body: pendingRequests === undefined ? fields : { ...(fields as object), pendingRequests }
      });
      await service.refreshAll();
    }
  };
  return h;
}

function seedTab(chat: ChatSessionManager, id: string): void {
  chat.create({
    id,
    refId: "claude",
    title: id,
    projectPath: "/w/p",
    cwd: "/w/p",
    order: 0,
    accountId: "acc-1",
    home: "account"
  });
}

test("a daemon restart NEVER pushes for state it is merely discovering", async (t) => {
  // Regression: after `systemctl restart orquester` (every deploy) the first
  // poll tick reads each open tab's long-settled turn as a brand-new
  // "finished" attention and fired one Web Push per tab for work the user saw
  // hours ago. The 30 s debounce is in-memory and resets with the process, so
  // it was no backstop.
  const h = await harness(t);

  const settledHoursAgo = {
    chatSessionStatus: "ready" as const,
    latestTurn: {
      turnId: "a",
      state: "completed" as const,
      startedAt: null,
      completedAt: "2026-09-20T09:00:00.000Z"
    }
  };
  for (const id of ["t1", "t2", "t3"]) {
    seedTab(h.chat, id);
    await h.read(id, settledHoursAgo);
  }
  assert.deepEqual(h.pushes, [], "no push for state the daemon is discovering");
  // …but the tabs still get their activity, so the UI is correct immediately.
  assert.equal(h.chat.get("t1")?.activity?.attention, "finished");
  assert.equal(h.published.filter((p) => p.type === "session.activity").length, 3);
  // And a genuine transition after that still pushes.
  await h.read("t1", { hasPendingApprovals: true });
  assert.deepEqual(h.pushes, [{ id: "t1", type: "needs-input" }]);
});

test("a knowledge indexer's worker chat never pushes", async (t) => {
  const h = await harness(t);
  h.chat.create({
    id: "w1",
    refId: "claude",
    title: "Knowledge indexer",
    projectPath: "/plugin/workers/w1",
    cwd: "/plugin/workers/w1",
    order: 0,
    accountId: "acc-1",
    home: "account",
    owner: { kind: "knowledge-indexer", runId: "kr1" }
  });
  seedTab(h.chat, "t1");
  for (const id of ["w1", "t1"]) {
    await h.read(id, { chatSessionStatus: "ready" as const });
    await h.read(id, { hasPendingApprovals: true });
  }
  assert.equal(h.chat.get("w1")?.activity?.attention, "needs-input");
  assert.deepEqual(h.pushes.filter((p) => p.id === "w1"), [], "the worker chat never pushes");
  assert.ok(h.pushes.some((p) => p.id === "t1" && p.type === "needs-input"), "an ordinary chat still does");
});

test("a re-adopted thread (after forget) also seeds silently", async (t) => {
  const h = await harness(t);
  seedTab(h.chat, "t1");
  await h.read("t1", { hasPendingApprovals: true });
  await h.read("t1", { chatSessionStatus: "running" });
  const before = h.pushes.length;
  h.service.forget("t1");
  await h.read("t1", { hasPendingApprovals: true });
  assert.equal(h.pushes.length, before, "a host handover is not a new attention");
});

test("a continuing goal never feeds the drain's background-work view", async (t) => {
  // A Codex goal survives a drain-restart — the resume continues it — so it
  // must never hold a deploy's handover open the way a subagent fleet does.
  const h = await harness(t);
  seedTab(h.chat, "t1");
  await h.read("t1", {
    chatSessionStatus: "ready",
    goal: { objective: "ship it", status: "active", continuing: true }
  });
  assert.deepEqual(h.service.threadsWithBackgroundLiveness(), []);
});

test("an errored thread keeps status 'running' — the TAB is live — and shows the error via activity", async (t) => {
  // `SessionSummary.status` is the tab's liveness, not the thread's.
  // `exited` would make every client drop a tab the user can still recover
  // with `/session/stop` or a new turn; the error reaches the tab strip and the
  // Attention Center through `activity` + `chatSessionStatus`.
  const h = await harness(t);
  seedTab(h.chat, "t1");
  await h.read("t1", { chatSessionStatus: "running" });
  await h.read("t1", { chatSessionStatus: "error" });
  const summary = h.chat.get("t1");
  assert.equal(summary?.status, "running");
  assert.equal(summary?.chatSessionStatus, "error");
  assert.equal(summary?.activity?.state, "idle");
  assert.equal(summary?.activity?.attention, "finished");
});

test("needsAttentionAt is stamped when attention rises and cleared when it clears", async (t) => {
  let clock = 1_000;
  const h = await harness(t, () => clock);
  seedTab(h.chat, "t1");
  await h.read("t1", { hasPendingApprovals: true });
  const raised = h.chat.get("t1")?.activity?.needsAttentionAt;
  assert.equal(raised, new Date(1_000).toISOString());
  clock = 9_999;
  await h.read("t1", { hasPendingApprovals: true });
  assert.equal(
    h.chat.get("t1")?.activity?.needsAttentionAt,
    raised,
    "a still-raised attention keeps its original stamp — the Attention Center orders by it"
  );
  await h.read("t1", { chatSessionStatus: "running" });
  assert.equal(h.chat.get("t1")?.activity?.needsAttentionAt, null);
});

// --- the stamp is the MCP wait's cursor --------------------
//
// `wait_for_session` reports a session only once its `needsAttentionAt` passes
// the caller's cursor, so the stamp must move whenever something NEW calls for
// the user — also when the attention VALUE stays the same.

const iso = (ms: number): string => new Date(ms).toISOString();
const approval = (requestId: string) => ({ requestId, kind: "approval" as const, title: `Run ${requestId}?` });
/** A Supervised turn parked on an approval: the ladder's `needs-input`. */
const awaitingApproval = { chatSessionStatus: "running" as const, hasPendingApprovals: true };
const activityEvents = (h: Harness) => h.published.filter((p) => p.type === "session.activity");
const settledTurn = (turnId: string, state: "completed" | "failed", at: number) => ({
  chatSessionStatus: "ready" as const,
  latestTurn: { turnId, state, startedAt: iso(at - 400), completedAt: iso(at) }
});

test("approval A answered and approval B raised inside one poll restamps, and says so on the bus", async (t) => {
  // A Supervised Claude session raises Edit/Bash approvals back to back. The
  // attention stays `needs-input` throughout, so a value-change-only stamp kept
  // A's and the bus carried only `agentChat.pending`: a client looping on A's
  // cursor never heard about B.
  let clock = 1_000;
  const h = await harness(t, () => clock);
  seedTab(h.chat, "c1");
  await h.read("c1", { chatSessionStatus: "running" });
  clock = 2_000;
  await h.read("c1", awaitingApproval, [approval("A")]);
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(2_000));
  const seen = activityEvents(h).length;

  clock = 3_500;
  await h.read("c1", awaitingApproval, [approval("B")]);
  const expected = { state: "waiting", attention: "needs-input", lastOutputAt: null, needsAttentionAt: iso(3_500) };
  assert.deepEqual(h.chat.get("c1")?.activity, expected, "the same attention, re-stamped: B is a new call");
  assert.deepEqual(
    activityEvents(h).slice(seen).map((p) => p.payload),
    [{ id: "c1", activity: expected }],
    "a stamp that moved alone is still published"
  );
});

test("a turn that starts and settles inside one poll restamps; a turn that stays settled does not", async (t) => {
  // t2 fails fast (a usage limit, say) between two polls: `finished` stays
  // `finished`, and only the latest turn moving says anything happened.
  let clock = 1_000;
  const h = await harness(t, () => clock);
  seedTab(h.chat, "c1");
  await h.read("c1", settledTurn("t1", "completed", 900));
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(1_000));
  const seen = activityEvents(h).length;

  clock = 2_500;
  await h.read("c1", settledTurn("t2", "failed", 2_400));
  assert.equal(h.chat.get("c1")?.activity?.attention, "finished", "the attention value never moved");
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(2_500));
  assert.equal(activityEvents(h).length, seen + 1, "session.activity carried the new stamp");

  clock = 4_000;
  await h.read("c1", settledTurn("t2", "failed", 2_400));
  assert.equal(
    h.chat.get("c1")?.activity?.needsAttentionAt,
    iso(2_500),
    "a settled turn is reported once — restamping every poll is v1's busy loop"
  );
  assert.equal(activityEvents(h).length, seen + 1);
});

test("the same turn settling under a still-open question restamps too", async (t) => {
  // A message-mode question may outlive its turn: `needs-input` holds while the
  // turn goes running → completed, and that settle is news for a waiter.
  let clock = 1_000;
  const h = await harness(t, () => clock);
  seedTab(h.chat, "c1");
  const question = [{ requestId: "q1", kind: "question" as const, title: "Which branch?" }];
  await h.read(
    "c1",
    {
      chatSessionStatus: "running",
      hasPendingUserInput: true,
      latestTurn: { turnId: "t1", state: "running", startedAt: iso(500), completedAt: null }
    },
    question
  );
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(1_000));

  clock = 2_500;
  await h.read(
    "c1",
    {
      chatSessionStatus: "ready",
      hasPendingUserInput: true,
      latestTurn: { turnId: "t1", state: "completed", startedAt: iso(500), completedAt: iso(2_400) }
    },
    question
  );
  assert.equal(h.chat.get("c1")?.activity?.attention, "needs-input");
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(2_500));
});

test("a turn that settles while its summary is still being read restamps on the next poll, once", async (t) => {
  let clock = 1_000;
  const h = await harness(t, () => clock);
  seedTab(h.chat, "c1");
  const question = [{ requestId: "q1", kind: "question" as const, title: "Which branch?" }];
  const turn = (state: "running" | "completed", completedAt: string | null) => ({
    chatSessionStatus: "ready",
    hasPendingUserInput: true,
    latestTurn: { turnId: "t1", state, startedAt: iso(500), completedAt }
  });
  // The host answers with the turn running, the turn settles at 1_001, the daemon folds the answer at 1_003.
  h.answerAt = 1_003;
  await h.read("c1", turn("running", null), question);
  clock = 2_500;
  h.answerAt = 2_503;
  await h.read("c1", turn("completed", iso(1_001)), question);
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(2_503));

  // A settle inside a read whose answer already shows it is not news again.
  clock = 4_000;
  h.answerAt = 4_003;
  await h.read("c1", turn("completed", iso(4_001)), question);
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(4_003));
  clock = 5_500;
  h.answerAt = 5_503;
  await h.read("c1", turn("completed", iso(4_001)), question);
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(4_003));
});

test("a request that stays open keeps its stamp; only a request id the last poll lacked restamps", async (t) => {
  let clock = 1_000;
  const h = await harness(t, () => clock);
  seedTab(h.chat, "c1");
  const stampOf = () => h.chat.get("c1")?.activity?.needsAttentionAt;
  await h.read("c1", { chatSessionStatus: "running" });
  clock = 2_000;
  await h.read("c1", awaitingApproval, [approval("A")]);
  let seen = activityEvents(h).length;

  clock = 3_500;
  await h.read("c1", awaitingApproval, [approval("A")]);
  assert.equal(stampOf(), iso(2_000), "A still open: the same call keeps the same stamp");
  assert.equal(activityEvents(h).length, seen, "and nothing is re-broadcast");

  clock = 5_000;
  await h.read("c1", awaitingApproval, [approval("A"), approval("B")]);
  assert.equal(stampOf(), iso(5_000), "B opened beside A");
  seen = activityEvents(h).length;

  clock = 6_500;
  await h.read("c1", awaitingApproval, [approval("B")]);
  assert.equal(stampOf(), iso(5_000), "A closing while B stays open is not a new call");
  assert.equal(activityEvents(h).length, seen);
});

test("a restamp alone never pushes: pushes stay gated on the attention VALUE changing", async (t) => {
  let clock = 1_000;
  const h = await harness(t, () => clock);
  seedTab(h.chat, "c1");
  await h.read("c1", { chatSessionStatus: "running" });
  clock = 2_000;
  await h.read("c1", awaitingApproval, [approval("A")]);
  assert.deepEqual(h.pushes, [{ id: "c1", type: "needs-input" }]);

  clock = 3_500;
  await h.read("c1", awaitingApproval, [approval("B")]);
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(3_500), "B restamped");

  clock = 5_000;
  await h.read("c1", settledTurn("t1", "completed", 4_900));
  clock = 6_500;
  await h.read("c1", settledTurn("t2", "failed", 6_400));
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(6_500), "t2 restamped");

  assert.deepEqual(
    h.pushes,
    [
      { id: "c1", type: "needs-input" },
      { id: "c1", type: "finished" }
    ],
    "one push per attention VALUE change; neither restamp pushed"
  );
});

test("a chat that fails while background work is live pushes finished once that work ends", async (t) => {
  const h = await harness(t);
  seedTab(h.chat, "t1");
  await h.read("t1", { chatSessionStatus: "running", backgroundLiveness: "monitoring" });
  await h.read("t1", { chatSessionStatus: "error", backgroundLiveness: "monitoring" });
  await h.read("t1", { chatSessionStatus: "error", backgroundLiveness: "monitoring" });
  assert.deepEqual(h.pushes, [], "work is still live in the thread");
  await h.read("t1", { chatSessionStatus: "error", backgroundLiveness: null });
  await h.read("t1", { chatSessionStatus: "error", backgroundLiveness: null });
  assert.deepEqual(h.pushes, [{ id: "t1", type: "finished" }]);
});

// A turn restamps only when it settled SINCE the last poll: its `completedAt`
// is later than that poll. "The latest turn moved onto a settled one" is not
// enough, because a rewind and a history replay both move it onto turns that
// settled long ago.

test("a rewind back onto a turn that settled long ago keeps the stamp", async (t) => {
  // `thread.reverted` truncates the turns, so `latestTurn` goes t3 → t2. A
  // Codex rewind stays `finished`, and a client that called `revert_session`
  // itself must not be woken by its own rewind.
  let clock = 1_000;
  const h = await harness(t, () => clock);
  seedTab(h.chat, "c1");
  await h.read("c1", settledTurn("t2", "completed", 900));
  clock = 2_500;
  await h.read("c1", settledTurn("t3", "completed", 2_400));
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(2_500));
  const seen = activityEvents(h).length;
  const turnEvents = () => h.published.filter((p) => p.type === "agentChat.turn").length;
  const turnsSeen = turnEvents();

  clock = 4_000;
  await h.read("c1", settledTurn("t2", "completed", 900));
  assert.equal(h.chat.get("c1")?.activity?.attention, "finished");
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(2_500), "t2 settled long before the last poll");
  assert.equal(activityEvents(h).length, seen);
  assert.equal(turnEvents(), turnsSeen + 1, "agentChat.turn still reports the move");
});

test("a history replay committing settled rows one poll at a time keeps the stamp", async (t) => {
  // A create-time resume opens the session at once and replays the provider's
  // history while the head is still `idle`, i.e. `finished`. `stampHistoryTimes`
  // dates every replayed row before the thread was created, so each one is
  // older than any poll of the thread.
  let clock = 10_000;
  const h = await harness(t, () => clock);
  seedTab(h.chat, "c1");
  const replayed = (turnId: string, at: number) => ({
    chatSessionStatus: "idle" as const,
    latestTurn: { turnId, state: "completed" as const, startedAt: iso(at - 1), completedAt: iso(at) }
  });
  await h.read("c1", { chatSessionStatus: "idle", latestTurn: null });
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(10_000));
  const seen = activityEvents(h).length;

  clock = 11_500;
  await h.read("c1", replayed("h1", 9_997));
  clock = 13_000;
  await h.read("c1", replayed("h2", 9_998));
  assert.equal(h.chat.get("c1")?.activity?.attention, "finished");
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(10_000), "a replayed turn is the past");
  assert.equal(activityEvents(h).length, seen);
});

test("two turns that fail before the provider names them, inside one poll, restamp", async (t) => {
  // A turn that fails while still `pending` settles `failed` with a null id, so
  // two in a row look alike to `turnMoved`. Only the second one's
  // `completedAt`, written once when it settled, says it is new.
  let clock = 1_000;
  const h = await harness(t, () => clock);
  seedTab(h.chat, "c1");
  const failedUnnamed = (at: number) => ({
    chatSessionStatus: "error" as const,
    latestTurn: { turnId: null, state: "failed" as const, startedAt: null, completedAt: iso(at) }
  });
  await h.read("c1", failedUnnamed(900));
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(1_000));
  const seen = activityEvents(h).length;

  clock = 2_500;
  await h.read("c1", failedUnnamed(2_400));
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(2_500));
  assert.equal(activityEvents(h).length, seen + 1);
});

test("a turn moving into pending or running never restamps, whatever its completedAt says", async (t) => {
  // Pins the "settled" half. The error rung outranks running, so the attention
  // stays `finished` while a new turn is requested and runs. A running turn's
  // `completedAt` can hold a mid-turn placeholder-checkpoint stamp
  // (`turn-state.ts`), so a `completedAt` later than the last poll alone does
  // not mean the turn settled since then.
  let clock = 1_000;
  const h = await harness(t, () => clock);
  seedTab(h.chat, "c1");
  await h.read("c1", {
    chatSessionStatus: "error",
    latestTurn: { turnId: "t1", state: "failed", startedAt: iso(500), completedAt: iso(900) }
  });
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(1_000));
  const seen = activityEvents(h).length;

  clock = 2_500;
  await h.read("c1", {
    chatSessionStatus: "error",
    latestTurn: { turnId: null, state: "pending", startedAt: null, completedAt: null }
  });
  clock = 4_000;
  await h.read("c1", {
    chatSessionStatus: "error",
    latestTurn: { turnId: "t2", state: "running", startedAt: iso(3_000), completedAt: iso(3_900) }
  });
  assert.equal(h.chat.get("c1")?.activity?.attention, "finished", "the error rung outranks running");
  assert.equal(h.chat.get("c1")?.activity?.needsAttentionAt, iso(1_000));
  assert.equal(activityEvents(h).length, seen);
});

test("a turn transition becomes the coarse agentChat.turn bus event", async (t) => {
  const h = await harness(t);
  seedTab(h.chat, "t1");
  const turn = (state: "running" | "completed") => ({
    chatSessionStatus: "running" as const,
    latestTurn: { turnId: "a", state, startedAt: null, completedAt: null }
  });
  await h.read("t1", turn("running"));
  await h.read("t1", turn("running"));
  await h.read("t1", turn("completed"));
  assert.deepEqual(
    h.published
      .filter((p) => p.type === "agentChat.turn")
      .map((p) => (p.payload as { state: string }).state),
    ["running", "completed"],
    "one event per transition, never per poll tick"
  );
});

test("a settled turn reopens the version drain window", async (t) => {
  const settled: number[] = [];
  const h = await harness(
    t,
    () => 1_000_000,
    () => settled.push(1)
  );
  seedTab(h.chat, "t1");
  await h.read("t1", {
    chatSessionStatus: "running",
    latestTurn: { turnId: "a", state: "running", startedAt: null, completedAt: null }
  });
  assert.deepEqual(settled, []);
  await h.read("t1", {
    chatSessionStatus: "ready",
    latestTurn: { turnId: "a", state: "completed", startedAt: null, completedAt: "1970-01-01T00:16:40.000Z" }
  });
  assert.deepEqual(settled, [1]);
});

test("agentChat.pending fires once per open and once per close, deduped across polls", async (t) => {
  const h = await harness(t);
  seedTab(h.chat, "t1");
  const approval = { requestId: "r1", kind: "approval" as const, title: "Run tests?" };
  const pendingEvents = () => h.published.filter((p) => p.type === "agentChat.pending");

  // Three polls with the same open request → exactly one event.
  await h.read("t1", { hasPendingApprovals: true }, [approval]);
  await h.read("t1", { hasPendingApprovals: true }, [approval]);
  await h.read("t1", { hasPendingApprovals: true }, [approval]);
  assert.equal(pendingEvents().length, 1);
  assert.deepEqual(pendingEvents()[0].payload, {
    id: "t1",
    requestId: "r1",
    kind: "approval",
    title: "Run tests?",
    open: true
  });

  // It is answered: one close event.
  await h.read("t1", {}, []);
  assert.equal(pendingEvents().length, 2);
  assert.deepEqual(pendingEvents()[1].payload, {
    id: "t1",
    requestId: "r1",
    kind: "approval",
    title: "Run tests?",
    open: false
  });
  await h.read("t1", {}, []);
  assert.equal(pendingEvents().length, 2, "a closed request is never re-closed");
});

test("one request closing while another opens is TWO events, not silence", async (t) => {
  // The booleans stay `true` across such a tick, so a diff on them alone would
  // never tell the client the first request was answered.
  const h = await harness(t);
  seedTab(h.chat, "t1");
  await h.read("t1", { hasPendingApprovals: true }, [
    { requestId: "r1", kind: "approval", title: "first" }
  ]);
  await h.read("t1", { hasPendingApprovals: true }, [
    { requestId: "r2", kind: "approval", title: "second" }
  ]);
  assert.deepEqual(
    h.published
      .filter((p) => p.type === "agentChat.pending")
      .map((p) => {
        const payload = p.payload as { requestId: string; open: boolean };
        return [payload.requestId, payload.open];
      }),
    [
      ["r1", true],
      ["r2", true],
      ["r1", false]
    ]
  );
});

test("pending rows are validated and duplicate request IDs keep the last row", async (t) => {
  const h = await harness(t);
  seedTab(h.chat, "t1");
  await h.read("t1", { pendingRequests: "nope" });
  assert.equal(h.published.filter((event) => event.type === "agentChat.pending").length, 0);
  await h.read("t1", {}, [
    { requestId: "", kind: "approval", title: "x" },
    { requestId: "r1", kind: "elsewhere", title: "x" },
    { requestId: "r2", kind: "approval", title: 7 },
    null,
    { requestId: "r3", kind: "approval", title: "replaced" },
    { requestId: "r3", kind: "question", title: "ok" }
  ]);
  assert.deepEqual(h.published.filter((event) => event.type === "agentChat.pending").map((event) => event.payload), [
    { id: "t1", requestId: "r2", kind: "approval", title: "", open: true },
    { id: "t1", requestId: "r3", kind: "question", title: "ok", open: true }
  ]);
});

test("a thread the host no longer has closes out its open requests", async (t) => {
  const h = await harness(t);
  seedTab(h.chat, "t1");
  await h.read("t1", { hasPendingApprovals: true }, [
    { requestId: "r1", kind: "approval", title: "Run tests?" }
  ]);
  h.published.length = 0;
  await h.read("t1", {}, undefined, 404);
  assert.deepEqual(h.published.filter((event) => event.type === "agentChat.pending").map((event) => event.payload), [
    { id: "t1", requestId: "r1", kind: "approval", title: "Run tests?", open: false }
  ]);
});

test("a thread the host no longer has leaves nothing to answer on its tab", async (t) => {
  const h = await harness(t);
  seedTab(h.chat, "t1");
  await h.read("t1", awaitingApproval, [approval("r1")]);
  h.published.length = 0;
  await h.read("t1", {}, undefined, 404);
  await h.read("t1", {}, undefined, 404);
  const tab = h.chat.get("t1");
  assert.equal(tab?.hasPendingApprovals, false, "said, not left out: a client merges summaries field-wise");
  assert.equal(tab?.chatSessionStatus, "stopped");
  const activity = { state: "idle", attention: null, lastOutputAt: null, needsAttentionAt: null };
  assert.deepEqual(tab?.activity, activity);
  assert.deepEqual(activityEvents(h).map((event) => event.payload), [{ id: "t1", activity }]);
});

test("a failed read leaves the last known state alone rather than blanking the tab", async (t) => {
  const h = await harness(t);
  seedTab(h.chat, "t1");
  await h.read("t1", { chatSessionStatus: "running" });
  await h.read("t1", {}, undefined, 503);
  assert.equal(h.chat.get("t1")?.activity?.state, "working");
});

test("a summary body is validated field-wise before it reaches typed code", async (t) => {
  const h = await harness(t);
  seedTab(h.chat, "t1");
  for (const body of [null, "nope", [1, 2]]) {
    await h.read("t1", body);
    assert.equal(h.chat.get("t1")?.activity?.attention, null);
  }
  await h.read("t1", {
    hasPendingApprovals: "yes",
    hasPendingUserInput: true,
    backgroundLiveness: "spinning",
    chatSessionStatus: "ready",
    latestTurn: { turnId: 7, state: "completed", startedAt: null, completedAt: null },
    somethingElse: { big: "payload" }
  });
  const summary = h.chat.get("t1");
  assert.equal(summary?.hasPendingApprovals, undefined);
  assert.equal(summary?.hasPendingUserInput, true);
  assert.equal(summary?.backgroundLiveness, undefined);
  assert.equal(summary?.chatSessionStatus, "ready");
  assert.equal(summary?.latestTurn?.turnId, null);
  assert.equal(summary?.activity?.attention, "needs-input");
  assert.equal((summary as unknown as Record<string, unknown>).somethingElse, undefined);
});

test("the daemon's own background-liveness view feeds the drain, and its ending reopens the window", async (t) => {
  // The drain-restart also waits on subagent fleets and watch loops. A
  // host from before `/health` reported them cannot say so itself, so the
  // supervisor reads the summary poll's `backgroundLiveness` too.
  let reopened = 0;
  const h = await harness(t, undefined, undefined, () => reopened++);
  seedTab(h.chat, "t1");
  seedTab(h.chat, "t2");
  await h.read("t1", { chatSessionStatus: "ready", backgroundLiveness: "working" });
  await h.read("t2", { chatSessionStatus: "ready", backgroundLiveness: "monitoring" });
  assert.deepEqual(h.service.threadsWithBackgroundLiveness().sort(), ["t1", "t2"]);
  assert.equal(reopened, 0, "work starting reopens nothing");
  await h.read("t1", { chatSessionStatus: "ready", backgroundLiveness: null });
  assert.deepEqual(h.service.threadsWithBackgroundLiveness(), ["t2"]);
  assert.equal(reopened, 1, "the fleet finishing reopens the drain window");
  await h.read("t2", { chatSessionStatus: "ready" });
  assert.deepEqual(h.service.threadsWithBackgroundLiveness(), [], "an absent field reads as none");
  assert.equal(reopened, 2);
  h.service.forget("t2");
  assert.deepEqual(h.service.threadsWithBackgroundLiveness(), []);
});

test("hasPolled flips after the first completed poll round, even an empty one", async (t) => {
  // The supervisor adopts a host at boot BEFORE the poll starts; until one
  // round has run, the background-liveness view is unknown, not empty.
  const h = await harness(t);
  assert.equal(h.service.hasPolled(), false);
  await h.service.refreshAll();
  assert.equal(h.service.hasPolled(), true, "no tabs open is still a completed round");
});

test("the goal is validated field-wise, with a fallback, before the ladder reads it", async (t) => {
  const h = await harness(t);
  seedTab(h.chat, "t1");
  await h.read("t1", { goal: { objective: "ship it", status: "active", continuing: true, extra: { big: 1 } } });
  assert.deepEqual(h.chat.get("t1")?.goal, { objective: "ship it", status: "active", continuing: true });
  await h.read("t1", { goal: null });
  assert.equal(h.chat.get("t1")?.goal, null);
  for (const goal of [
    { objective: "", status: "active", continuing: true },
    { objective: 7, status: "active", continuing: true },
    { objective: "ship it", status: "running", continuing: true },
    { objective: "ship it", continuing: true },
    "ship it", ["ship it"]
  ]) {
    await h.read("t1", { chatSessionStatus: "idle", goal });
    assert.equal(h.chat.get("t1")?.goal, undefined, JSON.stringify(goal));
    assert.equal(h.chat.get("t1")?.activity?.attention, "finished");
  }
  for (const continuing of [undefined, "yes"]) {
    await h.read("t1", { goal: { objective: "ship it", status: "active", continuing } });
    assert.deepEqual(h.chat.get("t1")?.goal, { objective: "ship it", status: "active", continuing: false });
  }
  await h.read("t1", {});
  assert.equal(h.chat.get("t1")?.goal, undefined, "an older host can omit the goal field");
});

test("a thread's live usage reading is handed on once per new reading, with the tab's entry", async (t) => {
  const readings: ThreadUsageReading[] = [];
  const h = await harness(t, undefined, undefined, undefined, (reading) => readings.push(reading));
  seedTab(h.chat, "t1");
  const usageLimits = {
    observedAt: "2026-09-28T14:00:00.000Z", home: "account", accountId: "acc-1",
    windows: [
      { id: "session", kind: "session", label: "Session", usedPercent: 4 },
      { id: "junk", kind: "weekly", label: "x", usedPercent: "12" }
    ]
  };
  await h.read("t1", { usageLimits });
  await h.read("t1", { usageLimits });
  assert.deepEqual(readings, [{
    threadId: "t1", refId: "claude",
    limits: { observedAt: "2026-09-28T14:00:00.000Z", home: "account", accountId: "acc-1",
      windows: [{ id: "session", kind: "session", label: "Session", usedPercent: 4 }] }
  }]);
  await h.read("t1", { usageLimits: { ...usageLimits, observedAt: "2026-09-28T14:00:05.000Z" } });
  assert.equal(readings.length, 2);
  for (const body of [{}, { usageLimits: { ...usageLimits, observedAt: "nope" } }, { usageLimits: { ...usageLimits, home: "elsewhere" } }]) {
    await h.read("t1", body);
    assert.equal(readings.length, 2);
  }
  h.chat.close("t1");
  await h.read("t1", { usageLimits: { ...usageLimits, observedAt: "2026-09-28T14:00:10.000Z" } });
  assert.equal(readings.length, 2);
});

test("a pending request_secret card is a pending question: tab, attention, agentChat.pending, push", async (t) => {
  const h = await harness(t);
  const cards = new Map<string, Array<{ requestId: string; name: string; prompt: string }>>();
  h.service.setSecretRequests({ list: (threadId) => cards.get(threadId) ?? [] });
  seedTab(h.chat, "t1");
  const working = {
    chatSessionStatus: "running" as const,
    latestTurn: { turnId: "a", state: "running" as const, startedAt: "2026-09-21T00:00:00.000Z", completedAt: null }
  };
  await h.read("t1", working);
  assert.equal(h.chat.get("t1")?.activity?.attention ?? null, null, "working, nothing asked yet");

  // The card opens: no poll needed.
  cards.set("t1", [{ requestId: "r1", name: "DEPLOY_KEY", prompt: "Paste the key sk-not-a-secret" }]);
  h.service.secretRequestsChanged("t1");
  assert.equal(h.chat.get("t1")?.hasPendingUserInput, true);
  assert.equal(h.chat.get("t1")?.activity?.attention, "needs-input");
  assert.deepEqual(h.pushes, [{ id: "t1", type: "needs-input" }]);
  const opened = h.published.filter((p) => p.type === "agentChat.pending");
  assert.deepEqual(opened.map((p) => p.payload), [
    { id: "t1", requestId: "secret:r1", kind: "question", title: "Secret requested: DEPLOY_KEY", open: true }
  ]);
  assert.ok(!JSON.stringify(h.published).includes("sk-not-a-secret"), "the prompt is not broadcast by the summary");

  // A poll while it is open keeps it (the host knows nothing of it).
  await h.read("t1", working);
  assert.equal(h.chat.get("t1")?.hasPendingUserInput, true);
  assert.equal(h.pushes.length, 1, "no second push for the same card");

  // Answered: the attention clears at once.
  cards.delete("t1");
  h.service.secretRequestsChanged("t1");
  assert.ok(!h.chat.get("t1")?.hasPendingUserInput, "the host reports none");
  assert.notEqual(h.chat.get("t1")?.activity?.attention, "needs-input");
  assert.deepEqual(
    h.published.filter((p) => p.type === "agentChat.pending").map((p) => (p.payload as { open: boolean }).open),
    [true, false]
  );
});

test("a pending Orquester approval card is pending user input: tab, attention, agentChat.pending, one titled push", async (t) => {
  const approvalPushes: Array<{ id: string; title: string }> = [];
  const h = await harness(t, undefined, undefined, undefined, undefined, approvalPushes);
  const cards = new Map<string, Array<{ approvalId: string; title: string }>>();
  h.service.setSecretRequests({ list: () => [], approvals: (threadId) => cards.get(threadId) ?? [] });
  seedTab(h.chat, "t1");
  const working = {
    chatSessionStatus: "running" as const,
    latestTurn: { turnId: "a", state: "running" as const, startedAt: "2026-09-21T00:00:00.000Z", completedAt: null }
  };
  await h.read("t1", working);

  cards.set("t1", [{ approvalId: "a1", title: "Claude wants to run the workflow Deploy" }]);
  h.service.secretRequestsChanged("t1");
  assert.equal(h.chat.get("t1")?.hasPendingUserInput, true);
  assert.equal(h.chat.get("t1")?.activity?.attention, "needs-input");
  assert.deepEqual(approvalPushes, [{ id: "t1", title: "Claude wants to run the workflow Deploy" }]);
  assert.deepEqual(h.pushes, [], "the card's own push replaces the generic needs-input one");
  assert.deepEqual(
    h.published.filter((p) => p.type === "agentChat.pending").map((p) => p.payload),
    [{ id: "t1", requestId: "approval:a1", kind: "question", title: "Approval needed: Claude wants to run the workflow Deploy" }].map((row) => ({ ...row, open: true }))
  );

  // A poll keeps it; a second card pushes once more; nothing pushes twice for the same card.
  await h.read("t1", working);
  cards.set("t1", [...cards.get("t1")!, { approvalId: "a2", title: "Claude wants to open a desktop" }]);
  h.service.secretRequestsChanged("t1");
  assert.deepEqual(approvalPushes.map((p) => p.title), ["Claude wants to run the workflow Deploy", "Claude wants to open a desktop"]);

  // Answered: the attention clears at once.
  cards.delete("t1");
  h.service.secretRequestsChanged("t1");
  assert.ok(!h.chat.get("t1")?.hasPendingUserInput);
  assert.deepEqual(
    h.published.filter((p) => p.type === "agentChat.pending").map((p) => (p.payload as { open: boolean }).open),
    [true, true, false, false]
  );
});

test("without an approval push the card's needs-input transition pushes the structural one", async (t) => {
  const h = await harness(t);
  const cards: Array<{ approvalId: string; title: string }> = [];
  h.service.setSecretRequests({ list: () => [], approvals: () => cards });
  seedTab(h.chat, "t1");
  await h.read("t1", { chatSessionStatus: "running", latestTurn: { turnId: "a", state: "running", startedAt: "2026-09-21T00:00:00.000Z", completedAt: null } });
  cards.push({ approvalId: "a1", title: "Claude wants to open a desktop" });
  h.service.secretRequestsChanged("t1");
  assert.deepEqual(h.pushes, [{ id: "t1", type: "needs-input" }]);
});

test("an approval card on a knowledge indexer's worker chat pushes nothing (neither the card's push nor the structural one)", async (t) => {
  const approvalPushes: Array<{ id: string; title: string }> = [];
  const h = await harness(t, undefined, undefined, undefined, undefined, approvalPushes);
  const cards = new Map<string, Array<{ approvalId: string; title: string }>>();
  h.service.setSecretRequests({ list: () => [], approvals: (threadId) => cards.get(threadId) ?? [] });
  h.chat.create({
    id: "w1",
    refId: "claude",
    title: "Knowledge indexer",
    projectPath: "/plugin/workers",
    cwd: "/plugin/workers",
    order: 0,
    accountId: "acc-1",
    home: "account",
    owner: { kind: "knowledge-indexer", runId: "kr1" }
  });
  seedTab(h.chat, "t1");
  const working = { chatSessionStatus: "running" as const, latestTurn: { turnId: "a", state: "running" as const, startedAt: "2026-09-21T00:00:00.000Z", completedAt: null } };
  for (const id of ["w1", "t1"]) await h.read(id, working);
  for (const id of ["w1", "t1"]) {
    cards.set(id, [{ approvalId: `a-${id}`, title: "Claude wants to open a desktop" }]);
    h.service.secretRequestsChanged(id);
  }
  assert.equal(h.chat.get("w1")?.activity?.attention, "needs-input", "the tab still shows it");
  assert.deepEqual(approvalPushes, [{ id: "t1", title: "Claude wants to open a desktop" }], "only the ordinary chat's card pushes");
  assert.deepEqual(h.pushes, []);
});

test("an approval card pushes once for its life, even when its thread is forgotten and re-adopted", async (t) => {
  const approvalPushes: Array<{ id: string; title: string }> = [];
  const h = await harness(t, undefined, undefined, undefined, undefined, approvalPushes);
  const cards = [{ approvalId: "a1", title: "Claude wants to open a desktop" }];
  h.service.setSecretRequests({ list: () => [], approvals: () => cards });
  seedTab(h.chat, "t1");
  const working = { chatSessionStatus: "running" as const, latestTurn: { turnId: "a", state: "running" as const, startedAt: "2026-09-21T00:00:00.000Z", completedAt: null } };
  await h.read("t1", working);
  assert.equal(approvalPushes.length, 1);
  // The host answers 404 once (state dropped), then the thread is re-adopted; and a forget/re-read.
  await h.read("t1", {}, undefined, 404);
  await h.read("t1", working);
  h.service.forget("t1");
  await h.read("t1", working);
  assert.equal(approvalPushes.length, 1, "no duplicate push for the same card");
  // A new card still pushes.
  cards.push({ approvalId: "a2", title: "Claude wants to run the workflow Deploy" });
  h.service.secretRequestsChanged("t1");
  assert.deepEqual(approvalPushes.map((p) => p.title), ["Claude wants to open a desktop", "Claude wants to run the workflow Deploy"]);
});

test("a thread's usage-limit notice is handed on when it moves, never for a host without the field", async (t) => {
  const notices: Array<[string, ThreadUsageLimitNotice | null]> = [];
  const h = await harness(t, undefined, undefined, undefined, undefined, undefined, (threadId, notice) => notices.push([threadId, notice]));
  seedTab(h.chat, "t1");
  await h.read("t1", {});
  assert.equal(notices.length, 0, "an older host sends no field: nothing is said");
  await h.read("t1", { usageLimit: null });
  assert.equal(notices.length, 1);
  assert.deepEqual(notices[0], ["t1", null], "the first read says it, even when not limited");
  const usageLimit = { activityId: "a1", turnId: "turn-1", resetsAt: "2026-10-20T15:40:00.000Z", message: "limit", at: "2026-10-20T12:00:00.000Z", parked: true };
  await h.read("t1", { usageLimit });
  await h.read("t1", { usageLimit });
  assert.equal(notices.length, 2, "once per change");
  assert.deepEqual(notices[1], ["t1", usageLimit]);
  await h.read("t1", { usageLimit: { ...usageLimit, parked: false } });
  await h.read("t1", { usageLimit: null });
  assert.deepEqual(notices.map(([, notice]) => notice?.parked ?? null), [null, true, false, null]);
});

test("during an update every thread is read from its own host: liveness is the union, and a retiring host's thread fires every listener", async () => {
  // Host updates. Each fake host answers only the threads it owns.
  const summaries = new Map<string, unknown>();
  let primaryDown = false;
  const host = (owned: string, down: () => boolean = () => false): HostClient => ({
    async json<T>(_method: string, path: string): Promise<HostJsonResponse<T>> {
      if (down()) throw new HostUnavailableError("connect ENOENT agent-host-2.sock");
      if (path !== `/threads/${owned}/summary`) {
        const value = { error: { code: "THREAD_NOT_OWNED", message: "another host's" } };
        return { status: 409, value: value as T, raw: JSON.stringify(value) };
      }
      const value = summaries.get(owned) ?? {};
      return { status: 200, value: value as T, raw: JSON.stringify(value) };
    },
    open: () => Promise.reject(new Error("the summary poll never opens a stream"))
  });
  const hosts: HostEndpoint[] = [
    { generation: 2, role: "primary", client: host("t-new", () => primaryDown) },
    { generation: 1, role: "retiring", client: host("t-old") }
  ];
  const directory: HostDirectory = {
    primary: () => hosts[0]!,
    hosts: () => hosts,
    hostForThread: async (threadId) => (threadId === "t-old" ? hosts[1]! : hosts[0]!),
    ownershipStale: async () => undefined
  };
  const settled: string[] = [];
  const backgroundEnded: string[] = [];
  const notices: Array<[string, ThreadUsageLimitNotice | null]> = [];
  const candidates: string[] = [];
  const chat = new ChatSessionManager({ requestPersist: () => undefined });
  const service = new AgentChatSummaryService({
    client: new RoutingHostClient(directory),
    chat,
    broadcaster: { publish: () => undefined },
    push: { notifyStructural: async () => undefined },
    isHostHealthy: () => !primaryDown,
    directory,
    onTurnSettled: (threadId) => settled.push(threadId),
    onBackgroundWorkEnded: (threadId) => backgroundEnded.push(threadId),
    onUsageLimitNotice: (threadId, notice) => notices.push([threadId, notice]),
    onIdleCompactionCandidate: (threadId, candidate) => {
      if (candidate !== null) candidates.push(threadId);
    }
  });
  seedTab(chat, "t-old");
  seedTab(chat, "t-new");

  const turn = { turnId: "u1", state: "running", startedAt: "2026-11-01T10:00:00.000Z", completedAt: null };
  summaries.set("t-old", {
    chatSessionStatus: "running",
    latestTurn: turn,
    backgroundLiveness: "working",
    usageLimit: { activityId: "a1", turnId: "u1", at: "2026-11-01T10:01:00.000Z", message: "limit", parked: true }
  });
  summaries.set("t-new", { chatSessionStatus: "ready", backgroundLiveness: "monitoring" });
  await service.refreshAll();
  assert.deepEqual(service.threadsWithBackgroundLiveness().sort(), ["t-new", "t-old"]);
  assert.equal(chat.get("t-old")?.chatSessionStatus, "running", "the retiring host's own state");
  assert.deepEqual(notices.map(([threadId]) => threadId), ["t-old"]);

  // The primary goes down for a restart; the retiring host's thread finishes meanwhile.
  primaryDown = true;
  summaries.set("t-old", {
    chatSessionStatus: "ready",
    latestTurn: { ...turn, state: "completed", completedAt: "2026-11-01T10:05:00.000Z" },
    backgroundLiveness: null,
    usageLimit: null,
    idleCompaction: { turnId: "u1", usedTokens: 120_000, promptCacheExpiresAt: "2026-11-01T11:05:00.000Z" }
  });
  await service.refreshAll();
  assert.deepEqual(settled, ["t-old"]);
  assert.deepEqual(backgroundEnded, ["t-old"]);
  assert.deepEqual(notices.map(([threadId, notice]) => [threadId, notice?.parked ?? null]), [["t-old", true], ["t-old", null]]);
  assert.deepEqual(candidates, ["t-old"]);
  assert.deepEqual(service.threadsWithBackgroundLiveness(), ["t-new"], "the unreachable primary's thread keeps its last state");
});
