import assert from "node:assert/strict";
import { beforeEach,describe,it } from "node:test";

import {
messageStreamingContext,
sessionToolMarkedData,
type ImageToolReference,
type MessageStreamingContext,
type ThreadItem,
type ThreadMessageItem,
type Turn
} from "@orquester/api/agent-chat";

import type { AgentChatTimelineRow,WorkLogEntry } from "./contracts";
import {
deriveTimelineEntriesFromItems,
EMPTY_TIMELINE_PROJECTION,
type ThreadTimelineProjection,
type TimelineEntry
} from "./entries.logic";
import {
computeStableRows,
deriveTimelineRowsWithState,
EMPTY_STABLE_ROWS,
type TimelineRowsInput,
type TimelineRowsProjection
} from "./rows.logic";
import { EMPTY_HISTORY_ROWS,mergeTimelineRows } from "./history.logic";
import { workEntryDisplayLabel } from "./presentation.logic";
import { activity,message,queuedDraft,resetBuilders,stamp } from "./test-helpers";

beforeEach(() => {
  resetBuilders();
});

const baseInput = (
  timelineEntries: readonly TimelineEntry[],
  overrides: Partial<TimelineRowsInput> = {}
): TimelineRowsInput => ({
  timelineEntries,
  latestTurn: null,
  runningTurnId: null,
  isWorking: false,
  activeTurnStartedAt: null,
  supportsConversationRollback: false,
  ...overrides
});

const entriesFrom = (items: Parameters<typeof deriveTimelineEntriesFromItems>[0]) =>
  deriveTimelineEntriesFromItems(items, EMPTY_TIMELINE_PROJECTION).entries;

/** As the store projects a Claude thread: with the re-emitted-copy repair on. */
const claudeEntriesFrom = (items: Parameters<typeof deriveTimelineEntriesFromItems>[0]) =>
  deriveTimelineEntriesFromItems(items, EMPTY_TIMELINE_PROJECTION, {
    dropRepeatedAssistantMessages: true
  }).entries;

const kinds = (rows: readonly AgentChatTimelineRow[]) => rows.map((row) => row.kind);

const elapsedSeconds = (label: string): number => {
  const seconds = label.match(/(?:^|\s)(\d+(?:\.\d+)?)s$/);
  assert.ok(seconds, "a timed fold reports elapsed seconds");
  return Number(seconds[1]);
};

/** A fold turn row: started once the provider minted its id, pending before. */
const turn = (turnId: string | null, userMessageId?: string): Turn => ({
  turnId,
  state: turnId === null ? "pending" : "completed",
  turnCount: null,
  requestedAt: stamp(0),
  startedAt: turnId === null ? null : stamp(0),
  completedAt: turnId === null ? null : stamp(0),
  assistantMessageId: null,
  ...(userMessageId !== undefined ? { userMessageId } : {})
});

/** Every rendered user bubble's `revertTurnCount`, by message id. */
const revertCounts = (rows: readonly AgentChatTimelineRow[]): Record<string, number | undefined> =>
  Object.fromEntries(
    rows.flatMap((row) =>
      row.kind === "message" && row.message.role === "user"
        ? [[row.message.id, row.revertTurnCount] as const]
        : []
    )
  );

describe("simultaneous streamed row updates", () => {
  const context = messageStreamingContext({
    head: { session: { status: "running", activeTurnId: "t1" } }, roster: []
  });
  const inputFor = (entries: readonly TimelineEntry[]): TimelineRowsInput => baseInput(entries, {
    latestTurn: { turnId: "t1", state: "running", startedAt: stamp(0), completedAt: null },
    runningTurnId: "t1", isWorking: true, activeTurnStartedAt: stamp(0), messageStreaming: context
  });
  const source = (): ThreadItem[] => [
    message("user", "go", { id: "prompt", createdAt: stamp(0) }),
    message("reasoning", "first thought", { id: "first", turnId: "t1", streaming: true, createdAt: stamp(1) }),
    message("assistant", "Checking", { id: "commentary", turnId: "t1", messageKind: "commentary", createdAt: stamp(2) }),
    message("reasoning", "second thought", { id: "second", turnId: "t1", streaming: true, createdAt: stamp(3) }),
    message("assistant", "The answer", { id: "answer", turnId: "t1", streaming: true, createdAt: stamp(4) })
  ];

  it("updates multiple reasoning groups and the assistant together without mutating their previous rows", () => {
    const items = source();
    const timeline = deriveTimelineEntriesFromItems(items);
    const previous = deriveTimelineRowsWithState(inputFor(timeline.entries));
    const grown = items.map((item) => item.kind === "message" && item.streaming ? { ...item, text: `${item.text} continued` } : item);
    const nextInput = inputFor(deriveTimelineEntriesFromItems(grown, timeline).entries);
    const next = deriveTimelineRowsWithState(nextInput, previous);
    const text = (projection: TimelineRowsProjection) => {
      const result: Record<string, string | undefined> = {};
      for (const row of projection.rows) {
        if (row.kind === "activity-group") for (const entry of row.entries) result[entry.id] = entry.detail;
        if (row.kind === "message" && row.id === "answer") result.answer = row.message.text;
      }
      return result;
    };
    assert.deepEqual(text(next), { first: "first thought continued", second: "second thought continued", answer: "The answer continued" });
    assert.deepEqual(text(previous), { first: "first thought", second: "second thought", answer: "The answer" });
  });
});

describe("activity-group boundaries", () => {

  it("hoists an error out of the group rather than hiding it in a summary", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("reasoning", "thinking", { turnId: "t1", createdAt: stamp(1) }),
          activity("tool.completed", { itemType: "command_execution", command: "ls" }, {
            turnId: "t1",
            createdAt: stamp(2)
          }),
          activity("runtime.error", { message: "boom" }, {
            turnId: "t1",
            tone: "error",
            createdAt: stamp(3)
          })
        ]),
        // Nothing folds while the turn is live, which is when traces are watched.
        { isWorking: true, runningTurnId: "t1", activeTurnStartedAt: stamp(1) }
      )
    ).rows;
    assert.ok(kinds(rows).includes("activity-group"));
    const errorRow = rows.find(
      (row) => row.kind === "work" && row.groupedEntries.some((e: WorkLogEntry) => e.tone === "error")
    );
    assert.ok(errorRow, "the error is its own row");
  });

  it("hoists a spawn row and an answered question", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("reasoning", "think", { turnId: "t1", createdAt: stamp(1) }),
          activity("task.started", { taskId: "x1", agentKind: "agent" }, {
            id: "spawn",
            turnId: "t1",
            createdAt: stamp(2)
          }),
          activity(
            "user-input.resolved",
            { questionAnswer: { requestId: "r1", answers: {} } },
            { id: "answered", turnId: "t1", createdAt: stamp(3) }
          )
        ]),
        { isWorking: true, runningTurnId: "t1", activeTurnStartedAt: stamp(1) }
      )
    ).rows;
    const standalone = rows.filter((row) => row.kind === "work");
    assert.deepEqual(standalone.flatMap((row) => row.groupedEntries.map((entry) => entry.id)), ["spawn", "answered"]);
  });

  it("shows commentary between tool calls while the turn runs", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "go", { createdAt: stamp(1) }),
          message("assistant", "I'll read the file next", {
            turnId: "t1",
            createdAt: stamp(2),
            messageKind: "commentary"
          }),
          activity("tool.completed", { itemType: "command_execution", command: "ls" }, {
            turnId: "t1",
            createdAt: stamp(3)
          }),
          message("assistant", "Here is the answer", {
            turnId: "t1",
            createdAt: stamp(4),
            messageKind: "answer"
          })
        ]),
        { isWorking: true, runningTurnId: "t1", activeTurnStartedAt: stamp(1) }
      )
    ).rows;
    const texts = rows.flatMap((row) => row.kind === "message" ? [row.message.text] : []);
    assert.deepEqual(texts, ["go", "I'll read the file next", "Here is the answer"]);
    assert.ok(
      rows.some((row) => row.kind === "work" || row.kind === "work-live"),
      "tool activity remains visible between the two assistant messages"
    );
  });

  it("never treats commentary as the turn's terminal assistant message", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "go", { createdAt: stamp(1) }),
          message("assistant", "answer", { turnId: "t1", createdAt: stamp(2) }),
          message("assistant", "narrating", {
            turnId: "t1",
            createdAt: stamp(3),
            messageKind: "commentary"
          })
        ]),
        {
          latestTurn: { turnId: "t1", state: "completed", startedAt: stamp(1), completedAt: stamp(4) }
        }
      )
    ).rows;
    // The metadata closes the ANSWER, never the narration — either inline on
    // the message row, or as the `assistant-meta` row that trails the group
    // when the turn ends with activity after its text.
    const owners = rows.flatMap((row) =>
      (row.kind === "message" && row.showAssistantMeta) || row.kind === "assistant-meta"
        ? [row.message.text]
        : []
    );
    assert.deepEqual(owners, ["answer"]);
  });

  it("breaks a group on a turn-id change", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("reasoning", "a", { id: "thought-1", turnId: "t1", createdAt: stamp(1) }),
          message("reasoning", "b", { id: "thought-2", turnId: "t2", createdAt: stamp(2) })
        ]),
        { isWorking: true, runningTurnId: "t2", activeTurnStartedAt: stamp(1) }
      )
    ).rows;
    assert.deepEqual(
      rows.filter((row) => row.kind === "activity-group").map((row) => [row.turnId, row.entries.map((entry) => entry.id)]),
      [["t1", ["thought-1"]], ["t2", ["thought-2"]]]
    );
  });

  it("a settled turn works for its own duration, from the fold's turn row — a row that lands in it late stretches nothing", () => {
    // t1 ran 9 s and launched a background shell. The host died; its successor's first load, 50 h later, closed the
    // shell with a row on t1 — its start's turn — at the end of the log.
    const items = [
      message("user", "build it", { id: "u1", createdAt: stamp(1) }),
      activity("tool.completed", { itemType: "command_execution", toolUseId: "c1", command: "npm run build", status: "completed" }, {
        id: "c1-done",
        turnId: "t1",
        createdAt: stamp(4)
      }),
      message("assistant", "Built.", { id: "a1", turnId: "t1", createdAt: stamp(9), updatedAt: stamp(10) }),
      message("user", "and test it", { id: "u2", createdAt: stamp(20) }),
      activity("tool.completed", { itemType: "command_execution", toolUseId: "c2", command: "npm test", status: "completed" }, {
        id: "c2-done",
        turnId: "t2",
        createdAt: stamp(22)
      }),
      message("assistant", "Tested.", { id: "a2", turnId: "t2", createdAt: stamp(29), updatedAt: stamp(30) }),
      activity("task.completed", { taskId: "shell-1", status: "stopped", agentKind: "background", title: "npm run dev" }, {
        id: "shell-stop",
        turnId: "t1",
        tone: "info",
        summary: "Task stopped",
        createdAt: stamp(180_000)
      })
    ];
    const settled = (turnId: string, userMessageId: string, from: number, to: number): Turn => ({
      turnId,
      state: "completed",
      turnCount: null,
      requestedAt: stamp(from),
      startedAt: stamp(from),
      completedAt: stamp(to),
      assistantMessageId: null,
      userMessageId
    });
    const foldLabels = (rows: readonly AgentChatTimelineRow[]) =>
      rows.flatMap((row) => (row.kind === "turn-fold" ? [[row.turnId, elapsedSeconds(row.label)]] : []));
    const latestTurn = { turnId: "t2", state: "completed" as const, startedAt: stamp(20), completedAt: stamp(30) };
    assert.deepEqual(
      foldLabels(deriveTimelineRowsWithState(baseInput(entriesFrom(items), { latestTurn, turns: [settled("t1", "u1", 1, 10), settled("t2", "u2", 20, 30)] })).rows),
      [
        ["t1", 9.0],
        ["t2", 10]
      ]
    );
  });
});

describe("compaction and changed-files rows", () => {
  it("emits a compaction marker carrying the token counts", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          activity(
            "thread.state.changed",
            { state: "compacted", beforeTokens: 100, afterTokens: 20 },
            { createdAt: stamp(1), summary: "Compacted" }
          )
        ])
      )
    ).rows;
    const row = rows.find((candidate) => candidate.kind === "context-compaction");
    assert.ok(row && row.kind === "context-compaction");
    assert.equal(row.beforeTokens, 100);
    assert.equal(row.afterTokens, 20);
  });

  it("carries the provider's summary onto the marker row", () => {
    const summary = "This session is being continued…\n\n- we fixed the composer";
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          activity(
            "context-compaction",
            { state: "compacted", beforeTokens: 100, afterTokens: 20, summary, truncated: true },
            { createdAt: stamp(1), tone: "info", summary: "Context compacted" }
          )
        ])
      )
    ).rows;
    const row = rows.find((candidate) => candidate.kind === "context-compaction");
    assert.ok(row && row.kind === "context-compaction");
    assert.equal(row.summary, summary, "the row is what reveals it");
    assert.equal(row.summaryTruncated, true);
  });

  it("puts the changed-files card at the end of the turn it belongs to", () => {
    const assistant = message("assistant", "done", { id: "am1", turnId: "t1", createdAt: stamp(2) });
    const rows = deriveTimelineRowsWithState(
      baseInput(entriesFrom([message("user", "go", { createdAt: stamp(1) }), assistant]), {
        checkpoints: [
          {
            turnId: "t1",
            checkpointTurnCount: 1,
            checkpointRef: "refs/x",
            status: "ready",
            files: [{ path: "a.ts", additions: 1, deletions: 0 }],
            assistantMessageId: "am1",
            completedAt: stamp(3)
          }
        ]
      })
    ).rows;
    const index = kinds(rows).indexOf("turn-diff");
    const diff = rows[index];
    assert.ok(diff?.kind === "turn-diff");
    assert.equal(diff.turnId, "t1");
    assert.deepEqual(diff.files, [{ path: "a.ts", additions: 1, deletions: 0 }]);
    const anchor = rows[index - 1];
    assert.equal(anchor?.kind === "message" ? anchor.message.id : null, "am1");
  });

  it("offers rewind only where the adapter supports rollback", () => {
    const items = [
      message("user", "go", { id: "um1", createdAt: stamp(1) }),
      message("assistant", "done", { id: "am1", turnId: "t1", createdAt: stamp(2) })
    ];
    const turns = [turn("t1", "um1")];

    const entries = entriesFrom(items);
    const without = deriveTimelineRowsWithState(
      baseInput(entries, { turns, supportsConversationRollback: false })
    );
    assert.deepEqual(revertCounts(without.rows), { um1: undefined });

    // No checkpoint anywhere — a non-git project — and the affordance is
    // there anyway: it is numbered by turn order, never by the checkpoints.
    const with_ = deriveTimelineRowsWithState(
      baseInput(entries, { turns, supportsConversationRollback: true }),
      without
    ).rows;
    assert.deepEqual(revertCounts(with_), { um1: 0 });
  });

  it("offers a fork before a prompt only once its turn started", () => {
    const items = [
      message("user", "answered", { id: "um1", createdAt: stamp(1) }),
      message("assistant", "done", { id: "am1", turnId: "t1", createdAt: stamp(2) }),
      message("user", "steer", { id: "um2", turnId: "t1", createdAt: stamp(3) }),
      message("user", "not yet", { id: "um3", createdAt: stamp(4) })
    ];
    // um3 opened a turn the provider has not started (pending): the host would refuse it.
    const turns = [turn("t1", "um1"), turn(null, "um3")];
    const forkable = Object.fromEntries(
      deriveTimelineRowsWithState(baseInput(entriesFrom(items), { turns, supportsConversationRollback: false }))
        .rows.flatMap((row) =>
          row.kind === "message" && row.message.role === "user" ? [[row.message.id, row.forkable === true]] : []
        )
    );
    // No rollback support needed: a fork is not a rewind.
    assert.deepEqual(forkable, { um1: true, um2: true, um3: false });
  });

  it("no longer reads the rewind off the checkpoint list", () => {
    // The old rule: a checkpoint keyed to the assistant reply after a user
    // message numbered that message. With no turn naming the prompt there is
    // nothing to rewind to, whatever the checkpoints say.
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "go", { id: "um1", createdAt: stamp(1) }),
          message("assistant", "done", { id: "am1", turnId: "t1", createdAt: stamp(2) })
        ]),
        {
          supportsConversationRollback: true,
          turns: [turn("t1")],
          checkpoints: [
            {
              turnId: "t1",
              checkpointTurnCount: 2,
              checkpointRef: "refs/x",
              status: "ready",
              files: [],
              assistantMessageId: "am1",
              completedAt: stamp(3)
            }
          ]
        }
      )
    ).rows;
    assert.deepEqual(revertCounts(rows), { um1: undefined });
  });
});

describe("rewind to here — numbered by turn order", () => {
  const threeTurns = () => [
    message("user", "one", { id: "u1", createdAt: stamp(1) }),
    message("assistant", "a", { id: "a1", turnId: "t1", createdAt: stamp(2) }),
    message("user", "two", { id: "u2", createdAt: stamp(3) }),
    message("assistant", "b", { id: "a2", turnId: "t2", createdAt: stamp(4) }),
    message("user", "three", { id: "u3", createdAt: stamp(5) }),
    message("assistant", "c", { id: "a3", turnId: "t3", createdAt: stamp(6) })
  ];

  it("counts a promptless turn in its place, and a replayed duplicate once", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(entriesFrom(threeTurns()), {
        supportsConversationRollback: true,
        turns: [
          turn("t1", "u1"),
          // A continuation after a restart: a real turn, no prompt of its own.
          turn("tx"),
          turn("t2", "u2"),
          turn("t2", "u2"),
          turn("t3", "u3")
        ]
      })
    ).rows;
    assert.deepEqual(revertCounts(rows), { u1: 0, u2: 2, u3: 3 });
  });

  it("withholds it from a message that opened no turn", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "go", { id: "u1", createdAt: stamp(1) }),
          // A steer rides the running turn and has no turn of its own.
          message("user", "also this", { id: "steer", turnId: "t1", createdAt: stamp(2) }),
          message("assistant", "ok", { id: "a1", turnId: "t1", createdAt: stamp(3) }),
          // A resumed history turn whose prompt the projection could not name.
          message("user", "from history", { id: "u2", createdAt: stamp(4) }),
          message("assistant", "old", { id: "a2", turnId: "t2", createdAt: stamp(5) })
        ]),
        { supportsConversationRollback: true, turns: [turn("t1", "u1"), turn("t2")] }
      )
    ).rows;
    assert.deepEqual(revertCounts(rows), { u1: 0, steer: undefined, u2: undefined });
  });

  it("never offers it on the verbatim /compact, which renders as no bubble at all", () => {
    const attachment = { type: "file" as const, id: "/att/a", name: "a", sizeBytes: 1 };
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "go", { id: "u1", createdAt: stamp(1) }),
          message("user", "/compact", { id: "c1", createdAt: stamp(2) }),
          // With an attachment it is not the command — an ordinary prompt.
          message("user", "/compact", { id: "c2", createdAt: stamp(3), attachments: [attachment] })
        ]),
        {
          supportsConversationRollback: true,
          turns: [turn("t1", "u1"), turn("t2", "c1"), turn("t3", "c2")]
        }
      )
    ).rows;
    assert.deepEqual(revertCounts(rows), { u1: 0, c2: 2 });
  });

  it("only a bare /compact from the user, in any case and spacing, is left out of the rows", () => {
    const texts = ["/compact", "  /COMPACT  ", "/Compact\n", "/compact please", "run /compact"];
    const { rows } = deriveTimelineRowsWithState(
      baseInput(entriesFrom([
        ...texts.map((text, index) => message("user", text, { id: `u${index}`, createdAt: stamp(index) })),
        message("assistant", "/compact", { id: "a1", turnId: "t1", createdAt: stamp(9) })
      ]))
    );
    assert.deepEqual(rows.flatMap((row) => (row.kind === "message" ? [row.message.id] : [])), ["u3", "u4", "a1"]);
  });

  it("never offers it on a user row the provider's transcript wrote itself", () => {
    // A resumed Claude history replays the CLI's own bookkeeping as user-role
    // turn starts. Rewinding to one would put "<task-notification>…" in the
    // composer as the user's prompt.
    const internal = [
      "<command-name>/compact</command-name>\n<command-message>compact</command-message>",
      "  <local-command-stdout>Compacted </local-command-stdout>",
      "<task-notification>\n<task-id>abc</task-id>\n</task-notification>",
      "<local-command-caveat>Caveat: …</local-command-caveat>",
      "<system-reminder>…</system-reminder>"
    ];
    const items = [
      message("user", "go", { id: "u0", createdAt: stamp(0) }),
      ...internal.map((text, index) =>
        message("user", text, { id: `i${index}`, createdAt: stamp(index + 1) })
      ),
      // Text that merely MENTIONS a tag is the user's.
      message("user", "why does <task-notification> show up?", { id: "u9", createdAt: stamp(9) })
    ];
    const rows = deriveTimelineRowsWithState(
      baseInput(entriesFrom(items), {
        supportsConversationRollback: true,
        turns: [
          turn("t0", "u0"),
          ...internal.map((_, index) => turn(`ti${index}`, `i${index}`)),
          turn("t9", "u9")
        ]
      })
    ).rows;
    assert.deepEqual(revertCounts(rows), {
      u0: 0,
      i0: undefined,
      i1: undefined,
      i2: undefined,
      i3: undefined,
      i4: undefined,
      u9: 6
    });
  });

  it("gives a pending turn's prompt none until the provider starts it", () => {
    const entries = entriesFrom([
      message("user", "one", { id: "u1", createdAt: stamp(1) }),
      message("assistant", "a", { id: "a1", turnId: "t1", createdAt: stamp(2) }),
      message("user", "two", { id: "u2", createdAt: stamp(3) })
    ]);
    const pending = deriveTimelineRowsWithState(
      baseInput(entries, {
        supportsConversationRollback: true,
        turns: [turn("t1", "u1"), turn(null, "u2")]
      })
    );
    assert.deepEqual(revertCounts(pending.rows), { u1: 0, u2: undefined });

    // Nothing in the timeline moves when the provider mints the id — only the
    // turns do — so the streaming fast path must not hand back the old rows.
    const started = deriveTimelineRowsWithState(
      baseInput(entries, {
        supportsConversationRollback: true,
        turns: [turn("t1", "u1"), turn("t2", "u2")]
      }),
      pending
    );
    assert.deepEqual(revertCounts(started.rows), { u1: 0, u2: 1 });
  });

  it("withholds every message before the last settled compaction, and only those", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "one", { id: "u1", createdAt: stamp(1) }),
          message("assistant", "a", { id: "a1", turnId: "t1", createdAt: stamp(2) }),
          message("user", "two", { id: "u2", createdAt: stamp(3) }),
          activity(
            "context-compaction",
            { state: "compacted", beforeTokens: 900, afterTokens: 90 },
            { tone: "info", summary: "Context compacted", createdAt: stamp(4) }
          ),
          message("user", "three", { id: "u3", createdAt: stamp(5) }),
          message("assistant", "c", { id: "a3", turnId: "t3", createdAt: stamp(6) })
        ]),
        {
          supportsConversationRollback: true,
          turns: [turn("t1", "u1"), turn("t2", "u2"), turn("t3", "u3")]
        }
      )
    ).rows;
    // The provider no longer holds u1 and u2, so the adapter would refuse.
    assert.deepEqual(revertCounts(rows), { u1: undefined, u2: undefined, u3: 2 });
  });

  it("treats the legacy settled marker as a compaction too", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "one", { id: "u1", createdAt: stamp(1) }),
          activity("thread.state.changed", { state: "compacted" }, { createdAt: stamp(2) }),
          message("user", "two", { id: "u2", createdAt: stamp(3) })
        ]),
        { supportsConversationRollback: true, turns: [turn("t1", "u1"), turn("t2", "u2")] }
      )
    ).rows;
    assert.deepEqual(revertCounts(rows), { u1: undefined, u2: 1 });
  });

  it("is not withheld by a compaction that failed or is still running — neither dropped anything", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "one", { id: "u1", createdAt: stamp(1) }),
          activity("context-compaction", { state: "compaction-failed", error: "quota" }, {
            tone: "error",
            summary: "Context compaction failed",
            createdAt: stamp(2)
          }),
          message("user", "two", { id: "u2", createdAt: stamp(3) }),
          activity("context-compaction", { state: "compacting" }, {
            tone: "info",
            summary: "Compacting context",
            createdAt: stamp(4)
          })
        ]),
        { supportsConversationRollback: true, turns: [turn("t1", "u1"), turn("t2", "u2")] }
      )
    ).rows;
    assert.deepEqual(revertCounts(rows), { u1: 0, u2: 1 });
  });
});

describe("the live rows", () => {
  it("never represents a running turn by an empty timeline", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput([], { isWorking: true, activeTurnStartedAt: stamp(1) })
    ).rows;
    assert.ok(kinds(rows).includes("working"));
    assert.ok(kinds(rows).includes("thinking"));
  });

  it("appends every queued message as a ghost bubble, oldest first", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput([], {
        queuedMessages: [
          { ...queuedDraft("one"), id: "q1", queuedAt: stamp(1) },
          { ...queuedDraft("two"), id: "q2", queuedAt: stamp(2) }
        ]
      })
    ).rows;
    const queued = rows.filter((row) => row.kind === "queued-message");
    assert.deepEqual(queued.map((row) => [row.queuedMessage.id, row.queuedMessage.text, row.isNext]), [
      ["q1", "one", true],
      ["q2", "two", false]
    ]);
  });
});

describe("a command's streamed output is the inside of its row", () => {
  // A Codex command as ingestion writes it: its start, then one `tool.output` row per flush of its output, then —
  // once it exits — its completion. No update comes in between.
  const prompt = () => message("user", "build it", { id: "u1", createdAt: stamp(1) });
  const call = (activityKind: string, id: string, at: number, status: string) =>
    activity(
      activityKind,
      { itemType: "command_execution", toolUseId: "call-1", title: "npm run build", command: "npm run build", status },
      { id, turnId: "t1", createdAt: stamp(at) }
    );
  const chunk = (n: number, delta = `line ${n}\n`) =>
    activity("tool.output", { toolUseId: "call-1", streamKind: "command_output", delta }, {
      id: `c${n}`,
      turnId: "t1",
      summary: "Tool output",
      createdAt: stamp(2 + n)
    });
  const running = {
    isWorking: true,
    runningTurnId: "t1",
    latestTurn: { turnId: "t1", state: "running" as const, startedAt: stamp(1), completedAt: null },
    activeTurnStartedAt: stamp(1)
  };
  const liveRows = (rows: readonly AgentChatTimelineRow[]) =>
    rows.flatMap((row) => (row.kind === "work-live" ? [row] : []));

  it("a running command and its N chunks are ONE live row, labelled with the command", () => {
    const chunks = [chunk(1, "first\n"), chunk(2, "  second\n")];
    const rows = deriveTimelineRowsWithState(baseInput(entriesFrom([prompt(), call("tool.started", "start", 2, "inProgress"), ...chunks]), running)).rows;
    const [live] = liveRows(rows);
    assert.equal(live!.entry.id, "start");
    assert.equal(live!.active, true);
    assert.deepEqual(live!.groupedEntries.map((entry) => entry.id), ["start", "c1", "c2"]);
  });

  it("a failure-looking output chunk stays attached to the running call", () => {
    for (const failingAt of [2, 3]) {
      const chunks = [1, 2, 3].map((n) => chunk(n, n === failingAt ? "cat: x: No such file or directory\n" : `line ${n}\n`));
      const rows = deriveTimelineRowsWithState(baseInput(entriesFrom([prompt(), call("tool.started", "start", 2, "inProgress"), ...chunks]), running)).rows;
      const [live] = liveRows(rows);
      assert.equal(live!.entry.id, "start");
    }
  });

  it("a settled streamed call remains directly accessible under its command", () => {
    const settled = {
      latestTurn: { turnId: "t1", state: "completed" as const, startedAt: stamp(1), completedAt: stamp(10) },
      expandedTurnIds: new Set(["t1"])
    };
    const withChunks = [
      prompt(),
      call("tool.started", "start", 2, "inProgress"),
      chunk(1), chunk(2), chunk(3),
      call("tool.completed", "done", 9, "completed"),
      message("assistant", "Built.", { id: "a1", turnId: "t1", createdAt: stamp(10) })
    ];
    const callRow = (items: Parameters<typeof entriesFrom>[0]) => {
      const rows = deriveTimelineRowsWithState(baseInput(entriesFrom(items), settled)).rows;
      assert.ok(!kinds(rows).includes("work-toggle"), "no \"Ran 1 command\" toggle hiding its one row");
      const row = rows.find((candidate) => candidate.kind === "work");
      assert.ok(row?.kind === "work");
      return row;
    };
    const streamed = callRow(withChunks);
    assert.equal(streamed.displayLabel, "npm run build");
    assert.deepEqual(streamed.groupedEntries.map((entry) => entry.id).sort(), ["c1", "c2", "c3", "done"]);
  });

  it("a parent call a turn adopts is that turn's live row; what a rewind of that turn leaves of it renders nothing", () => {
    // A log written before 2026-09-28: what a Claude parent call emitted with no turn open (an interrupted message's
    // tail; before the hold, a woken call) stayed turnless — its start and an early input update — and the turn that
    // opened adopted it with one update on that turn, its first row the live run holds.
    const row = (activityKind: string, id: string, at: number, turnId: string | null) =>
      activity(activityKind, { itemType: "command_execution", toolUseId: "call-w", title: "Command run", status: "inProgress", data: { command: "cat out.txt" } }, { id, turnId, createdAt: stamp(at) });
    const turnless = [row("tool.started", "ws", 3, null), row("tool.updated", "wu", 4, null)];
    const earlier = [prompt(), message("assistant", "Done.", { id: "a1", turnId: "t1", createdAt: stamp(2) })];
    const woken = {
      isWorking: true,
      runningTurnId: "t2",
      latestTurn: { turnId: "t2", state: "running" as const, startedAt: stamp(5), completedAt: null },
      activeTurnStartedAt: stamp(5)
    };
    const live = liveRows(deriveTimelineRowsWithState(baseInput(entriesFrom([...earlier, ...turnless, row("tool.updated", "wa", 6, "t2")]), woken)).rows);
    assert.deepEqual(live.map((entry) => [entry.entry.id, entry.active]), [["wa", true]]);
    // A rewind of the synthetic turn takes the adopting update with it. The start is superseded; the update, still in
    // progress, is a neutral row a group hides.
    for (const [name, input] of [["settled", {}], ["running", running]] as const) {
      const rows = deriveTimelineRowsWithState(baseInput(entriesFrom([...earlier, ...turnless]), input)).rows;
      assert.ok(!rows.some((candidate) => candidate.kind === "work" || candidate.kind === "work-live" || candidate.kind === "work-toggle"), `${name}: ${kinds(rows).join(", ")}`);
    }
  });
});

describe("a timeline split into the history and the window", () => {
  /** Turn tR, still running: its prompt, a word from the agent, a call still in flight. */
  const running = () =>
    entriesFrom([
      message("user", "go", { id: "uR", createdAt: stamp(1) }),
      message("assistant", "on it", { id: "aR", turnId: "tR", createdAt: stamp(2) }),
      activity("tool.updated", { toolUseId: "call-1", status: "inProgress" }, {
        id: "xR",
        turnId: "tR",
        summary: "Read src/a.ts",
        createdAt: stamp(3)
      })
    ]);
  const live = (overrides: Partial<TimelineRowsInput> = {}) =>
    baseInput(running(), {
      isWorking: true,
      runningTurnId: "tR",
      activeTurnStartedAt: stamp(1),
      ...overrides
    });

  it("renders a running turn live in a projection the timeline continues below — the tail is the window's", () => {
    const above = deriveTimelineRowsWithState(live({ continuesBelow: true })).rows;

    assert.ok(!kinds(above).includes("turn-fold"));
    const answer = above.find((row) => row.kind === "message" && row.id === "aR");
    assert.equal(answer?.kind === "message" ? answer.showAssistantMeta : null, false);
    const call = above.find((row) => row.kind === "work-live");
    assert.equal(call?.kind === "work-live" ? call.active : null, true, "the call in flight is live");
  });

  it("leaves the thinking placeholder to the projection that ends the timeline", () => {
    const quiet = entriesFrom([message("user", "go", { id: "uR", createdAt: stamp(1) })]);
    const input = baseInput(quiet, { isWorking: true, runningTurnId: "tR", activeTurnStartedAt: stamp(1) });
    assert.deepEqual(kinds(deriveTimelineRowsWithState(input).rows), ["message", "working", "thinking"]);
    assert.deepEqual(kinds(deriveTimelineRowsWithState({ ...input, continuesBelow: true }).rows), ["message", "working"]);
  });

  it("puts the running turn's header where the timeline's last prompt is", () => {
    const below = deriveTimelineRowsWithState(live({ continuesBelow: true, activeTurnHeader: "below" })).rows;
    assert.ok(!kinds(below).includes("working"), "the prompt is further down");
    assert.ok(!kinds(below).includes("turn-fold"), "the running turn still never folds");

    const window = entriesFrom([
      activity("tool.completed", { toolUseId: "call-2", status: "failed" }, {
        id: "xR2",
        turnId: "tR",
        tone: "error",
        createdAt: stamp(4)
      })
    ]);
    const after = deriveTimelineRowsWithState(
      baseInput(window, {
        isWorking: true,
        runningTurnId: "tR",
        activeTurnStartedAt: stamp(1),
        activeTurnHeader: "above"
      })
    ).rows;
    assert.deepEqual(kinds(after), ["work", "thinking"], "no second header: it is above");
  });

  it("needs no placeholder when a live row above shows the turn working, and reports its own", () => {
    const window = entriesFrom([
      activity("tool.completed", { toolUseId: "call-2", status: "failed" }, {
        id: "xR2",
        turnId: "tR",
        tone: "error",
        createdAt: stamp(4)
      })
    ]);
    const input = baseInput(window, {
      isWorking: true,
      runningTurnId: "tR",
      activeTurnStartedAt: stamp(1),
      activeTurnHeader: "above" as const
    });
    assert.ok(!kinds(deriveTimelineRowsWithState({ ...input, liveActivityAbove: true }).rows).includes("thinking"));

    assert.equal(deriveTimelineRowsWithState(live({ continuesBelow: true })).hasActivityRow, true);
    assert.equal(deriveTimelineRowsWithState(input).hasActivityRow, false);
  });
});

// ---------------------------------------------------------------------------
// The compaction phase
// ---------------------------------------------------------------------------

describe("the compaction phase", () => {
  const compactingMarker = () =>
    activity("context-compaction", { state: "compacting" }, {
      tone: "info",
      summary: "Compacting context",
      turnId: "t1",
      createdAt: stamp(2)
    });

  const runningCompaction = (
    entries: readonly TimelineEntry[],
    overrides: Partial<TimelineRowsInput> = {}
  ) =>
    deriveTimelineRowsWithState(
      baseInput(entries, {
        isWorking: true,
        isCompacting: true,
        runningTurnId: "t1",
        latestTurn: { turnId: "t1", state: "running", startedAt: stamp(1), completedAt: null },
        activeTurnStartedAt: stamp(1),
        ...overrides
      })
    ).rows;

  it("never renders the in-flight marker as a divider — it is a phase, not an event", () => {
    const rows = runningCompaction(
      entriesFrom([message("user", "/compact", { createdAt: stamp(1) }), compactingMarker()])
    );
    assert.ok(
      !kinds(rows).includes("context-compaction"),
      "a `Context compacted \u00b7 \u2026` hairline would claim a compaction that has not happened"
    );
  });

  it("renders a failed compaction as its own divider, carrying the reason", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          activity("context-compaction", { state: "compaction-failed", error: "context window exhausted" }, {
            tone: "error",
            summary: "Context compaction failed",
            createdAt: stamp(1)
          })
        ])
      )
    ).rows;
    const row = rows.find((candidate) => candidate.kind === "context-compaction");
    assert.ok(row && row.kind === "context-compaction");
    assert.equal(row.failed, true);
    assert.equal(row.detail, "context window exhausted");
  });

  it("stamps the thinking placeholder and the live activity-group header too", () => {
    const thinking = runningCompaction(
      entriesFrom([message("user", "/compact", { createdAt: stamp(1) }), compactingMarker()])
    ).find((row) => row.kind === "thinking");
    assert.ok(thinking && thinking.kind === "thinking");
    assert.equal(thinking.compacting, true);

    // A reasoning block that lands after the compaction started keeps the
    // group live, and then the group header is the live placeholder.
    const group = runningCompaction(
      entriesFrom([
        message("user", "go", { createdAt: stamp(1) }),
        compactingMarker(),
        message("reasoning", "hmm", { turnId: "t1", createdAt: stamp(3) })
      ])
    ).find((row) => row.kind === "activity-group");
    assert.ok(group && group.kind === "activity-group");
    assert.equal(group.active, true, "only a LIVE group has a label to replace");
    assert.equal(group.compacting, true);
  });

  it("re-derives when only the phase moved — the streaming fast path must not swallow it", () => {
    const entries = entriesFrom([
      message("user", "/compact", { createdAt: stamp(1) }),
      compactingMarker()
    ]);
    const before = deriveTimelineRowsWithState(
      baseInput(entries, {
        isWorking: true,
        isCompacting: true,
        runningTurnId: "t1",
        activeTurnStartedAt: stamp(1)
      })
    );
    const after = deriveTimelineRowsWithState(
      baseInput(entries, {
        isWorking: true,
        isCompacting: false,
        runningTurnId: "t1",
        activeTurnStartedAt: stamp(1)
      }),
      before
    );
    const working = after.rows.find((row) => row.kind === "working");
    assert.ok(working && working.kind === "working");
    assert.equal(working.compacting, undefined);
  });
});

describe("a message's liveness is the rule's, never its bare flag (isMessageStreaming)", () => {
  type MessageRow = Extract<AgentChatTimelineRow, { kind: "message" }>;
  const messageRow = (rows: readonly AgentChatTimelineRow[], id: string): MessageRow => {
    const row = rows.find((candidate): candidate is MessageRow => candidate.kind === "message" && candidate.id === id);
    assert.ok(row, `a message row ${id}`);
    return row;
  };
  const running = (activeTurnId: string | null): MessageStreamingContext =>
    messageStreamingContext({ head: { session: { status: "running", activeTurnId } }, roster: [] });

  /**
   * Turn `t1` settled long ago with its answer still flagged: the host that was
   * streaming it was killed. Turn `t2` is running and streaming its own.
   */
  const items = () => [
    message("user", "first", { id: "u1", createdAt: stamp(1) }),
    activity(
      "tool.completed",
      { itemType: "command_execution", toolUseId: "call-1", title: "ls", command: "ls", status: "completed" },
      { id: "ls", turnId: "t1", createdAt: stamp(2) }
    ),
    message("assistant", "Half an answer", { id: "stuck", turnId: "t1", streaming: true, createdAt: stamp(3) }),
    message("user", "second", { id: "u2", createdAt: stamp(4) }),
    message("assistant", "Now answer", { id: "live", turnId: "t2", streaming: true, createdAt: stamp(5) })
  ];
  const t2Running = {
    latestTurn: { turnId: "t2", state: "running" as const, startedAt: stamp(4), completedAt: null },
    runningTurnId: "t2",
    isWorking: true,
    activeTurnStartedAt: stamp(4)
  };

  it("the running turn's answer streams; a settled turn's stuck answer reads settled and its turn folds", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(entriesFrom(items()), { ...t2Running, messageStreaming: running("t2") })
    ).rows;
    assert.equal(messageRow(rows, "live").streaming, true);
    assert.equal(messageRow(rows, "stuck").streaming, undefined);
    assert.ok(
      rows.some((row) => row.kind === "turn-fold" && row.turnId === "t1"),
      `the stuck answer no longer holds t1's fold open: ${kinds(rows).join(", ")}`
    );
  });

  it("a streaming answer holds its turn's fold open while it can still be written", () => {
    // `isWorking: false`, so only the answer's own liveness keeps `t1` unfolded.
    const live = deriveTimelineRowsWithState(
      baseInput(entriesFrom(items()), { messageStreaming: running("t1") })
    ).rows;
    assert.equal(messageRow(live, "stuck").streaming, true);
    assert.ok(!live.some((row) => row.kind === "turn-fold" && row.turnId === "t1"));
  });

  it("a moved context re-derives: the streamed-text fast path never keeps a stale streaming row", () => {
    const entries = entriesFrom(items());
    const first = deriveTimelineRowsWithState(baseInput(entries, { messageStreaming: running("t2") }));
    assert.equal(messageRow(first.rows, "live").streaming, true);
    // The session died under the same entries: only the context moved.
    const dead = messageStreamingContext({
      head: { session: { status: "stopped", activeTurnId: null } },
      roster: []
    });
    const second = deriveTimelineRowsWithState(baseInput(entries, { messageStreaming: dead }), first);
    assert.equal(messageRow(second.rows, "live").streaming, undefined);

    const stable = computeStableRows(second.rows, computeStableRows(first.rows, EMPTY_STABLE_ROWS));
    assert.equal(messageRow(stable.result, "live").streaming, undefined, "the stable layer takes the new row");
  });

  it("a streamed token keeps the row's liveness through the fast path", () => {
    const context = running("t2");
    const base = items();
    const first = deriveTimelineEntriesFromItems(base, EMPTY_TIMELINE_PROJECTION);
    const firstRows = deriveTimelineRowsWithState(baseInput(first.entries, { messageStreaming: context }));
    const grown = base.map((item) =>
      item.id === "live" && item.kind === "message" ? { ...item, text: "Now answering", updatedAt: stamp(6) } : item
    );
    const second = deriveTimelineEntriesFromItems(grown, first);
    const secondRows = deriveTimelineRowsWithState(baseInput(second.entries, { messageStreaming: context }), firstRows);
    const row = messageRow(secondRows.rows, "live");
    assert.equal(row.message.text, "Now answering");
    assert.equal(row.streaming, true);
  });

  it("a delta on an answer that reads settled rebuilds: its turn's fold is timed by it", () => {
    const context = running("t2");
    const base = items();
    const first = deriveTimelineEntriesFromItems(base, EMPTY_TIMELINE_PROJECTION);
    const firstRows = deriveTimelineRowsWithState(baseInput(first.entries, { messageStreaming: context }));
    const label = (rows: readonly AgentChatTimelineRow[]) =>
      rows.flatMap((row) => (row.kind === "turn-fold" && row.turnId === "t1" ? [elapsedSeconds(row.label)] : []));
    assert.deepEqual(label(firstRows.rows), [2.0], "from the prompt to the answer's last write");
    // A late write to the stuck answer (flagged, of a turn no longer running).
    const late = base.map((item) =>
      item.id === "stuck" && item.kind === "message" ? { ...item, text: "Half an answer, late", updatedAt: stamp(9) } : item
    );
    const second = deriveTimelineEntriesFromItems(late, first);
    const secondRows = deriveTimelineRowsWithState(baseInput(second.entries, { messageStreaming: context }), firstRows);
    assert.deepEqual(label(secondRows.rows), [8.0], "never the fast path's stale label");
  });
});

describe("a fold its rows time moves with the last row its clock reads (the streamed-text fast path)", () => {
  /**
   * The drill-in's shape: no turn unfolded as running and no turn rows, so a
   * fold is timed by its rows — from its first row to its last. `t1` is the
   * session's running turn, so a thought flagged in it reads as streaming;
   * `t0` settled with its answer, and no token touches its rows, which is what
   * tells the fast path from a rebuild.
   */
  const context = messageStreamingContext({
    head: { session: { status: "running", activeTurnId: "t1" } },
    roster: []
  });
  const ran = (id: string, command: string, turnId: string, at: number) =>
    activity(
      "tool.completed",
      { itemType: "command_execution", toolUseId: `call-${id}`, title: command, command, status: "completed" },
      { id, turnId, createdAt: stamp(at) }
    );
  const settled: ThreadItem[] = [
    ran("ls", "ls", "t0", 1),
    message("assistant", "Listed the files.", { id: "listed", turnId: "t0", createdAt: stamp(3) })
  ];
  const build = ran("build", "npm run build", "t1", 5);
  const thinking = (id: string, at: number): ThreadMessageItem =>
    message("reasoning", "The build", { id, turnId: "t1", streaming: true, createdAt: stamp(at) });
  /** The thought as a later frame has it: its text grown, its last write moved. */
  const written = (thought: ThreadMessageItem, text: string, at: number): ThreadMessageItem => ({
    ...thought,
    text,
    updatedAt: stamp(at)
  });

  interface Frame {
    readonly timeline: ThreadTimelineProjection;
    readonly rows: TimelineRowsProjection;
  }
  const start = (items: readonly ThreadItem[]): Frame => {
    const timeline = deriveTimelineEntriesFromItems(items, EMPTY_TIMELINE_PROJECTION);
    return { timeline, rows: deriveTimelineRowsWithState(baseInput(timeline.entries, { messageStreaming: context })) };
  };
  /** Read another streamed frame through the public projection. */
  const next = (previous: Frame, items: readonly ThreadItem[]): Frame => {
    const timeline = deriveTimelineEntriesFromItems(items, previous.timeline);
    const rows = deriveTimelineRowsWithState(baseInput(timeline.entries, { messageStreaming: context }), previous.rows);
    return { timeline, rows };
  };
  const labels = (frame: Frame) =>
    frame.rows.rows.flatMap((row) => (row.kind === "turn-fold" ? [[row.turnId, elapsedSeconds(row.label)]] : []));

  it("a thought a later row follows moves nothing: the fold ends on that row", () => {
    const thought = thinking("think", 6);
    const test = ran("test", "npm test", "t1", 8);
    const first = start([...settled, build, thought, test]);
    assert.deepEqual(labels(first), [
      ["t0", 2.0],
      ["t1", 3.0]
    ]);
    const second = next(first, [...settled, build, written(thought, "The build passed", 20), test]);
    assert.deepEqual(
      labels(second),
      [
        ["t0", 2.0],
        ["t1", 3.0]
      ],
      "the test run still ends the fold"
    );
  });

  it("of two thoughts streaming in one fold, only the last one's tokens move its label", () => {
    const earlier = thinking("earlier", 6);
    const later = thinking("later", 8);
    let frame = start([...settled, build, earlier, later]);
    assert.deepEqual(labels(frame), [
      ["t0", 2.0],
      ["t1", 3.0]
    ]);
    const grown = written(earlier, "The build, first", 20);
    frame = next(frame, [...settled, build, grown, later]);
    assert.deepEqual(
      labels(frame),
      [
        ["t0", 2.0],
        ["t1", 3.0]
      ],
      "the earlier thought ends nothing"
    );
    frame = next(frame, [...settled, build, grown, written(later, "The build, then the tests", 30)]);
    assert.deepEqual(labels(frame), [
      ["t0", 2.0],
      ["t1", 25]
    ]);
  });
});

// ---------------------------------------------------------------------------
// Goal markers
// ---------------------------------------------------------------------------

describe("goal marker rows", () => {
  const goal = { objective: "Make CI green", status: "active" };
  const goalRow = (payload: unknown, summary: string, at: number, turnId: string | null = "t1") =>
    activity("goal.updated", payload, {
      tone: (payload as { change?: string }).change === "failed" ? "error" : "info",
      summary,
      turnId,
      createdAt: stamp(at)
    });
  const tool = (command: string, at: number, turnId = "t1") =>
    activity("tool.completed", { itemType: "command_execution", command }, {
      turnId,
      createdAt: stamp(at)
    });
  const running = { isWorking: true, runningTurnId: "t1", activeTurnStartedAt: stamp(1) } as const;
  const goalMarkers = (rows: readonly AgentChatTimelineRow[]) =>
    rows.flatMap((row) => (row.kind === "goal-marker" ? [row] : []));

  it("a goal update is its own marker row, carrying its label, change and objective", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(entriesFrom([goalRow({ goal: { ...goal, rounds: 1 }, change: "set" }, "Goal set: Make CI green", 1)]), running)
    ).rows;
    const [marker] = goalMarkers(rows);
    assert.ok(marker, "a goal row projects a goal marker");
    assert.equal(marker.change, "set");
    assert.equal(marker.objective, "Make CI green");
    assert.equal(marker.turnId, "t1");
    assert.equal(marker.rounds, undefined, "a set goal has cost nothing yet — no stats");
  });

  it("only an achieved or failed marker carries the stats of the goal that ended", () => {
    const ended = { ...goal, rounds: 4, elapsedMs: 725_000, tokensUsed: 1_250_000 };
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          goalRow({ goal: { ...ended, lastCheck: "lint" }, change: "checked" }, "Goal check 4: not met — lint", 1),
          goalRow({ goal: null, change: "achieved", previous: { ...ended, status: "complete" } }, "Goal achieved: Make CI green", 2),
          goalRow({ goal: null, change: "failed", previous: { ...ended, status: "failed" } }, "Goal can't be met", 3)
        ]),
        running
      )
    ).rows;
    const [checked, achieved, failed] = goalMarkers(rows);
    assert.equal(checked?.rounds, undefined, "a check is not an ending");
    assert.deepEqual(
      [achieved?.rounds, achieved?.elapsedMs, achieved?.tokensUsed],
      [4, 725_000, 1_250_000]
    );
    assert.deepEqual([failed?.change, failed?.rounds, failed?.elapsedMs], ["failed", 4, 725_000]);
  });

  it("a marker is never folded into an activity group, a tool group or the live tool row", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "go", { createdAt: stamp(0) }),
          message("reasoning", "thinking", { turnId: "t1", createdAt: stamp(1) }),
          tool("ls", 2),
          goalRow({ goal: { ...goal, rounds: 1, lastCheck: "red" }, change: "checked" }, "Goal check 1: not met — red", 3),
          tool("npm test", 4),
          goalRow({ goal: { ...goal, rounds: 2, lastCheck: "red" }, change: "checked" }, "Goal check 2: not met — red", 5)
        ]),
        running
      )
    ).rows;
    assert.deepEqual(
      goalMarkers(rows).map((row) => [row.change, row.objective]),
      [["checked", "Make CI green"], ["checked", "Make CI green"]]
    );
    for (const row of rows) {
      const grouped =
        row.kind === "activity-group"
          ? row.entries
          : row.kind === "work" || row.kind === "work-live"
            ? row.groupedEntries
            : [];
      assert.ok(
        grouped.every((entry) => entry.goal === undefined),
        `${row.kind} swallowed a goal marker`
      );
    }
    // The trailing marker sits after the last tool call, in log order.
    const kindsInOrder = kinds(rows);
    assert.ok(kindsInOrder.lastIndexOf("goal-marker") > kindsInOrder.indexOf("activity-group"));
  });

  it("a settled turn's fold hides its work but never its goal markers", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "/goal Make CI green", { createdAt: stamp(0) }),
          goalRow({ goal, change: "set" }, "Goal set: Make CI green", 1),
          tool("npm test", 2),
          goalRow({ goal: { ...goal, rounds: 1, lastCheck: "red" }, change: "checked" }, "Goal check 1: not met — red", 3),
          tool("npm test", 4),
          message("assistant", "CI is green.", { turnId: "t1", createdAt: stamp(5) }),
          goalRow({ goal: null, change: "achieved", previous: { ...goal, status: "complete", rounds: 1 } }, "Goal achieved: Make CI green", 6)
        ]),
        {
          latestTurn: { turnId: "t1", state: "completed", startedAt: stamp(1), completedAt: stamp(6) }
        }
      )
    ).rows;
    assert.ok(kinds(rows).includes("turn-fold"), "the turn folds");
    assert.ok(!kinds(rows).includes("work-toggle") && !kinds(rows).includes("work"), "its tool calls fold away");
    assert.deepEqual(
      goalMarkers(rows).map((row) => row.change),
      ["set", "checked", "achieved"],
      "the goal's story outlives the work it drove"
    );
  });

  it("a marker after the answer changes nothing about what else folds", () => {
    // One ordinary trailing activity joins the fold; a goal marker beside it
    // is never folded itself and must not make that activity "two trailing".
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "go", { createdAt: stamp(0) }),
          tool("npm test", 1),
          message("assistant", "Done.", { turnId: "t1", createdAt: stamp(2) }),
          goalRow({ goal: null, change: "achieved", previous: { ...goal, status: "complete" } }, "Goal achieved: Make CI green", 3),
          tool("git status", 4)
        ]),
        {
          latestTurn: { turnId: "t1", state: "completed", startedAt: stamp(1), completedAt: stamp(4) }
        }
      )
    ).rows;
    assert.ok(kinds(rows).includes("turn-fold"));
    assert.ok(
      !rows.some((row) => row.kind === "work" || row.kind === "work-toggle"),
      "the single trailing tool call folds, exactly as it would without the marker"
    );
    assert.deepEqual(goalMarkers(rows).map((row) => row.change), ["achieved"]);
  });

  it("a host `/goal` answer is its own row, never hidden in a tool group or an activity group", () => {
    const status = activity("goal.status", { summary: "Goal active: Make CI green" }, {
      tone: "info",
      summary: "Goal active: Make CI green",
      turnId: "t1",
      createdAt: stamp(3)
    });
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("reasoning", "thinking", { turnId: "t1", createdAt: stamp(1) }),
          tool("ls", 2),
          status,
          tool("pwd", 4),
          tool("npm test", 5)
        ]),
        running
      )
    ).rows;
    const own = rows.filter(
      (row) =>
        row.kind === "work" &&
        row.groupedEntries.length === 1 &&
        row.groupedEntries[0]?.id === status.id
    );
    assert.equal(own.length, 1, "the answer the user asked for is a row of its own");
    for (const row of rows) {
      if (row.kind === "activity-group") {
        assert.ok(!row.entries.some((entry) => entry.id === status.id));
      }
      if (row.kind === "work-live" || (row.kind === "work" && row.groupedEntries.length > 1)) {
        assert.ok(!row.groupedEntries.some((entry) => entry.id === status.id));
      }
    }
  });
});

describe("a settled turn always shows the text it ended on", () => {
  const settled = (turnId: string) => ({
    latestTurn: { turnId, state: "completed" as const, startedAt: stamp(1), completedAt: stamp(9) }
  });
  /** The message rows left in view, and which one closes the response. */
  const visible = (rows: readonly AgentChatTimelineRow[]) => ({
    texts: rows.flatMap((row) => (row.kind === "message" ? [row.message.text] : [])),
    answer: rows.flatMap((row) =>
      (row.kind === "message" && row.showAssistantMeta) || row.kind === "assistant-meta"
        ? [row.message.text]
        : []
    )
  });

  it("an old log's re-emitted opening paragraph neither hides nor replaces the real answer", () => {
    // The owner's screenshot: "Worked for 3m 53s", then the progress line
    // "All checks are now clean…", with the summary folded away inside
    // (live thread 19976137, seq 38664/38963).
    const opening = "All checks are now clean. I'll close out the ledger.";
    const rows = deriveTimelineRowsWithState(
      baseInput(
        claudeEntriesFrom([
          message("user", "go", { createdAt: stamp(1) }),
          message("assistant", opening, { turnId: "t1", createdAt: stamp(2) }),
          activity("tool.completed", { itemType: "command_execution", command: "git status" }, {
            turnId: "t1",
            createdAt: stamp(3)
          }),
          message("assistant", "Goal tracking is built. How do you want to land this?", {
            turnId: "t1",
            createdAt: stamp(4)
          }),
          message("assistant", opening, { turnId: "t1", createdAt: stamp(5) }),
          activity("checkpoint.captured", {}, { turnId: "t1", createdAt: stamp(6), tone: "info" })
        ]),
        settled("t1")
      )
    ).rows;
    assert.ok(rows.some((row) => row.kind === "turn-fold"), "the work still folds");
    assert.deepEqual(visible(rows), {
      texts: ["go", "Goal tracking is built. How do you want to land this?"],
      answer: ["Goal tracking is built. How do you want to land this?"]
    });
  });

  it("a turn whose every message is commentary still shows its last one", () => {
    // Codex marks each message `commentary` or `final_answer`; a turn can end
    // with no final answer at all (interrupted, or ended on a tool). Picking
    // no answer folded every word of it behind "Worked for".
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "go", { createdAt: stamp(1) }),
          message("assistant", "Checking the repo first.", {
            turnId: "t1",
            createdAt: stamp(2),
            messageKind: "commentary"
          }),
          activity("tool.completed", { itemType: "command_execution", command: "ls" }, {
            turnId: "t1",
            createdAt: stamp(3)
          }),
          message("assistant", "The fix is in and the tests pass.", {
            turnId: "t1",
            createdAt: stamp(4),
            messageKind: "commentary"
          })
        ]),
        settled("t1")
      )
    ).rows;
    assert.ok(rows.some((row) => row.kind === "turn-fold"), "the work still folds");
    assert.deepEqual(visible(rows), {
      texts: ["go", "The fix is in and the tests pass."],
      answer: ["The fix is in and the tests pass."]
    });
  });
});

describe("agent visuals — the visual row", () => {
  const PAGE = "t1-0f8fad5b-d9cb-469f-a165-70867728950e-html";
  const reference = { attachmentId: PAGE, title: "Revenue", height: 360 };
  const resultText = JSON.stringify({ htmlRender: reference, message: "Shown to the reader above your reply." });
  /** The host ingestion's provenance marker, as it stamps a registered session tool's row. */
  const marked = (data: unknown) => sessionToolMarkedData(data, new Set(["html_render"]));
  /** The completed row of the session tools' `html_render` call, as the host ingests each adapter's. */
  const completedData: Record<string, { itemType: string; data: unknown }> = {
    claude: {
      itemType: "mcp_tool_call",
      data: marked({
        toolName: "mcp__orquester__html_render",
        input: { title: "Revenue" },
        result: { type: "tool_result", tool_use_id: "call-1", content: [{ type: "text", text: resultText }] }
      })
    },
    codex: {
      itemType: "mcp_tool_call",
      data: marked({
        server: "orquester",
        tool: "html_render",
        arguments: {},
        result: { content: [{ type: "text", text: resultText }], structuredContent: null, _meta: null }
      })
    },
    opencode: {
      itemType: "mcp_tool_call",
      data: marked({
        tool: "orquester-0123456789abcdef_html_render",
        toolUseId: "call-1",
        state: { status: "completed", output: resultText },
        result: resultText
      })
    },
    grok: {
      itemType: "mcp_tool_call",
      data: marked({
        toolUseId: "call-1",
        vendorTool: "use_tool",
        rawInput: { variant: "UseTool", tool_name: "orquester__html_render", tool_input: {} },
        // No ACP content: the text blocks and structuredContent joined one per line.
        rawOutput: { type: "MCP", server_name: "orquester", tool_name: "html_render", output: { OkayOutput: `${resultText}\n${resultText}` } }
      })
    },
    "any provider, slimmed": {
      itemType: "mcp_tool_call",
      data: { sessionTool: { name: "html_render", references: { htmlRender: reference } } }
    }
  };
  const call = (
    shape: { itemType: string; data: unknown },
    at: number,
    options: { status?: "completed" | "failed"; turnId?: string; toolUseId?: string } = {}
  ) => [
    activity("tool.started", { itemType: shape.itemType, toolUseId: options.toolUseId ?? "call-1", status: "inProgress" }, {
      turnId: options.turnId ?? "t1",
      createdAt: stamp(at)
    }),
    activity(
      "tool.completed",
      {
        itemType: shape.itemType,
        toolUseId: options.toolUseId ?? "call-1",
        status: options.status ?? "completed",
        data: shape.data
      },
      { turnId: options.turnId ?? "t1", createdAt: stamp(at + 0.5), status: options.status ?? "completed" }
    )
  ];
  const tool = (command: string, at: number) =>
    activity("tool.completed", { itemType: "command_execution", command, status: "completed" }, {
      turnId: "t1",
      createdAt: stamp(at)
    });
  const running = { isWorking: true, runningTurnId: "t1", activeTurnStartedAt: stamp(1) } as const;
  const visuals = (rows: readonly AgentChatTimelineRow[]) =>
    rows.flatMap((row) => (row.kind === "visual" ? [row] : []));

  it("a completed html_render call is one visual row in place of its tool row, for every provider", () => {
    for (const [provider, shape] of Object.entries(completedData)) {
      const rows = deriveTimelineRowsWithState(
        baseInput(entriesFrom([message("user", "chart it", { createdAt: stamp(0) }), ...call(shape, 1)]), running)
      ).rows;
      const [visual, ...rest] = visuals(rows);
      assert.ok(visual, `${provider}: a visual row`);
      assert.equal(rest.length, 0, provider);
      assert.equal(visual.id, `visual:${PAGE}`, `${provider}: keyed by the page`);
      assert.deepEqual(visual.htmlRender, reference, provider);
      assert.equal(visual.turnId, "t1");
      assert.ok(
        !rows.some((row) => row.kind === "work" || row.kind === "work-live" || row.kind === "activity-group"),
        `${provider}: no tool row besides it`
      );
    }
  });

  it("a failed or still-running html_render call stays an ordinary tool row", () => {
    const failed = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          ...call(
            {
              itemType: "mcp_tool_call",
              data: { toolName: "mcp__orquester__html_render", result: { content: "Error: image too large", is_error: true }, sessionTool: { name: "html_render", references: { htmlRender: reference } } }
            },
            1,
            { status: "failed" }
          )
        ]),
        // The settled turn unfolded, so its tool rows are on screen.
        { expandedTurnIds: new Set(["t1"]) }
      )
    ).rows;
    assert.equal(visuals(failed).length, 0);
    assert.ok(failed.some((row) => row.kind === "work"), `the failure is a tool row: ${JSON.stringify(kinds(failed))}`);

    const started = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          activity("tool.started", { itemType: "mcp_tool_call", toolUseId: "call-9", status: "inProgress", data: { toolName: "mcp__orquester__html_render", sessionTool: { name: "html_render", references: { htmlRender: reference } } } }, {
            turnId: "t1",
            createdAt: stamp(1)
          })
        ]),
        running
      )
    ).rows;
    assert.equal(visuals(started).length, 0);
  });

  it("a page is never swallowed by an activity group, a tool group or the live tool row", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "go", { createdAt: stamp(0) }),
          message("reasoning", "thinking", { turnId: "t1", createdAt: stamp(1) }),
          tool("ls", 2),
          ...call(completedData.claude!, 3),
          tool("npm test", 4)
        ]),
        running
      )
    ).rows;
    assert.equal(visuals(rows).length, 1);
    for (const row of rows) {
      const grouped =
        row.kind === "activity-group"
          ? row.entries
          : row.kind === "work" || row.kind === "work-live"
            ? row.groupedEntries
            : [];
      assert.ok(grouped.every((entry) => entry.visual === undefined), `${row.kind} swallowed the page`);
    }
    const order = kinds(rows);
    assert.ok(order.indexOf("visual") > order.indexOf("activity-group"), "in log order");
  });

  it("a settled turn's fold hides its work but never its page, and the page changes nothing else that folds", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          message("user", "go", { createdAt: stamp(0) }),
          tool("npm test", 1),
          ...call(completedData.codex!, 2),
          message("assistant", "Here is the chart.", { turnId: "t1", createdAt: stamp(3) }),
          tool("git status", 4)
        ]),
        { latestTurn: { turnId: "t1", state: "completed", startedAt: stamp(1), completedAt: stamp(4) } }
      )
    ).rows;
    assert.ok(kinds(rows).includes("turn-fold"), "the turn folds");
    assert.ok(!rows.some((row) => row.kind === "work" || row.kind === "work-toggle"), "its tool calls fold away");
    assert.equal(visuals(rows).length, 1, "the page stays");
  });

});

describe("images in the chat — the image row", () => {
  const FIRST = "t1-0f8fad5b-d9cb-469f-a165-70867728950e-png";
  const SECOND = "t1-1f8fad5b-d9cb-469f-a165-70867728950e-png";
  const imageRef = {
    title: "Screens",
    images: [
      { attachmentId: FIRST, mimeType: "image/png", width: 800, height: 600, caption: "Home" },
      { attachmentId: SECOND, caption: "Settings" }
    ]
  };
  const resultText = JSON.stringify({ imageRef, message: "Shown above your reply." });
  const claudeData = (tool: string) => ({
    toolName: `mcp__orquester__${tool}`,
    input: {},
    result: { type: "tool_result", tool_use_id: "call-1", content: [{ type: "text", text: resultText }] }
  });
  const marked = (tool: string) => sessionToolMarkedData(claudeData(tool), new Set([tool]));
  const call = (
    itemType: string,
    data: unknown,
    at: number,
    status: "inProgress" | "completed" | "failed"
  ): ThreadItem[] => [
    activity("tool.started", { itemType, toolUseId: "call-1", status: "inProgress", data }, { turnId: "t1", createdAt: stamp(at) }),
    ...(status === "inProgress"
      ? []
      : [
          activity("tool.completed", { itemType, toolUseId: "call-1", status, data }, {
            turnId: "t1",
            createdAt: stamp(at + 0.5),
            status
          })
        ])
  ];
  const running = { isWorking: true, runningTurnId: "t1", activeTurnStartedAt: stamp(1) } as const;
  const rowsOf = (items: ThreadItem[], overrides: Partial<TimelineRowsInput> = running) =>
    deriveTimelineRowsWithState(
      baseInput(entriesFrom([message("user", "show me", { createdAt: stamp(0) }), ...items]), overrides)
    ).rows;
  const images = (rows: readonly AgentChatTimelineRow[]) => rows.flatMap((row) => (row.kind === "image" ? [row] : []));
  const toolRows = (rows: readonly AgentChatTimelineRow[]) =>
    rows.filter((row) => row.kind === "work" || row.kind === "work-live" || row.kind === "activity-group");

  it("a completed show_image call is one image row in place of its tool row", () => {
    for (const data of [marked("show_image"), { sessionTool: { name: "show_image", references: { imageRef } } }]) {
      const rows = rowsOf(call("mcp_tool_call", data, 1, "completed"));
      const [row, ...rest] = images(rows);
      assert.ok(row, "an image row");
      assert.equal(rest.length, 0);
      assert.deepEqual(row.image, imageRef);
      assert.equal(toolRows(rows).length, 0, `no tool row besides it: ${JSON.stringify(kinds(rows))}`);
    }
  });

  it("a settled turn's fold hides its work but never its images", () => {
    const rows = rowsOf(
      [
        activity("tool.completed", { itemType: "command_execution", command: "ls", status: "completed" }, { turnId: "t1", createdAt: stamp(1) }),
        ...call("mcp_tool_call", marked("show_image"), 2, "completed"),
        message("assistant", "Here they are.", { turnId: "t1", createdAt: stamp(3) })
      ],
      { latestTurn: { turnId: "t1", state: "completed", startedAt: stamp(1), completedAt: stamp(3) } }
    );
    assert.ok(kinds(rows).includes("turn-fold"), "the turn folds");
    assert.equal(images(rows).length, 1, "the images stay");
  });

  it("a running generate_image call is a placeholder in the image's place, not the live tool row", () => {
    const rows = rowsOf(call("mcp_tool_call", marked("generate_image"), 1, "inProgress"));
    assert.deepEqual(
      rows.filter((row) => row.kind === "image-pending").map((row) => row.id),
      ["image-pending:call-1"]
    );
    assert.equal(toolRows(rows).length, 0, JSON.stringify(kinds(rows)));
    assert.ok(!kinds(rows).includes("thinking"), "the placeholder is the live response's activity");
  });

  it("a placeholder with the reply continuing below it leaves the working row at the bottom", () => {
    const rows = rowsOf([
      ...call("mcp_tool_call", marked("generate_image"), 1, "inProgress"),
      message("assistant", "While that renders, a note.", { turnId: "t1", createdAt: stamp(2) })
    ]);
    assert.ok(kinds(rows).includes("image-pending"), JSON.stringify(kinds(rows)));
    assert.equal(kinds(rows).at(-1), "thinking", JSON.stringify(kinds(rows)));
  });

  it("a generate_image call its turn left running no longer reads as generating", () => {
    const rows = rowsOf(call("mcp_tool_call", marked("generate_image"), 1, "inProgress"), {
      latestTurn: { turnId: "t1", state: "interrupted", startedAt: stamp(1), completedAt: stamp(2) },
      expandedTurnIds: new Set(["t1"])
    });
    assert.ok(!kinds(rows).includes("image-pending"), JSON.stringify(kinds(rows)));
    const row = rows.find((candidate) => candidate.kind === "work");
    assert.ok(row?.kind === "work", JSON.stringify(kinds(rows)));
    const entry = row.groupedEntries[0]!;
    // What the row renders (`ToolEntryRow`): its own label, else its entry's.
    assert.notEqual(row.displayLabel ?? workEntryDisplayLabel(entry), workEntryDisplayLabel(entry));
  });

  it("a failed generate_image call stays an ordinary tool row", () => {
    const rows = rowsOf(call("mcp_tool_call", marked("generate_image"), 1, "failed"), {
      expandedTurnIds: new Set(["t1"])
    });
    assert.equal(images(rows).length, 0);
    assert.ok(!kinds(rows).includes("image-pending"));
    assert.ok(rows.some((row) => row.kind === "work"), JSON.stringify(kinds(rows)));
  });

  it("a same-named tool of a user's own server shows no image row", () => {
    const rows = rowsOf(call("mcp_tool_call", claudeData("show_image"), 1, "completed"), {
      expandedTurnIds: new Set(["t1"])
    });
    assert.equal(images(rows).length, 0);
    assert.equal(rows.some((row) => row.kind === "image-pending"), false);
  });

  it("Codex's own image_generation item is a placeholder while it runs and its image once done", () => {
    const pending = rowsOf(call("image_generation", { prompt: "a dog in snow" }, 1, "inProgress"));
    assert.ok(kinds(pending).includes("image-pending"), JSON.stringify(kinds(pending)));

    const done = rowsOf(call("image_generation", { imageRef: { images: [imageRef.images[0]] } }, 1, "completed"));
    const [row] = images(done);
    assert.deepEqual(row?.image.images.map((image) => image.attachmentId), [FIRST]);
    assert.equal(toolRows(done).length, 0, JSON.stringify(kinds(done)));
  });

  it("an image shown again in a later turn keeps both rows through the history and live merge", () => {
    const shown = (turnId: string, callId: string, ref: ImageToolReference, at: number): ThreadItem =>
      activity(
        "tool.completed",
        {
          itemType: "mcp_tool_call",
          toolUseId: callId,
          status: "completed",
          data: { sessionTool: { name: "show_image", references: { imageRef: ref } } }
        },
        { turnId, createdAt: stamp(at), status: "completed" }
      );
    const three = {
      images: [{ attachmentId: FIRST }, { attachmentId: SECOND }, { attachmentId: "t1-2f8fad5b-d9cb-469f-a165-70867728950e-png" }]
    };
    const again = { images: [{ attachmentId: FIRST }] };
    const historyRows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([message("user", "show me", { createdAt: stamp(0) }), shown("t1", "call-1", three, 1)]),
        { latestTurn: { turnId: "t1", state: "completed", startedAt: stamp(0), completedAt: stamp(2) } }
      )
    ).rows;
    const liveRows = rowsOf(
      [message("user", "the first one again", { createdAt: stamp(3) }), shown("t2", "call-2", again, 4)],
      { isWorking: true, runningTurnId: "t2", activeTurnStartedAt: stamp(3) }
    );
    const merged = mergeTimelineRows(
      { ...EMPTY_HISTORY_ROWS, rows: historyRows, rowIds: new Set(historyRows.map((row) => row.id)) },
      liveRows
    );
    assert.deepEqual(
      images(merged).map((row) => row.image.images.length),
      [3, 1]
    );
  });
});

describe("MCP Apps — the mcp-app row", () => {
  const APP = "t1-1f8fad5b-d9cb-469f-a165-70867728950e-html";
  const reference = { attachmentId: APP, server: "charts", tool: "show_chart", resourceUri: "ui://charts/view" };
  /** The completed row of an MCP call whose app the adapter captured, per exposing provider. */
  const completedData: Record<string, { itemType: string; data: unknown; title?: string }> = {
    codex: {
      itemType: "mcp_tool_call",
      title: "charts: show_chart",
      data: { server: "charts", tool: "show_chart", arguments: {}, result: { content: [] }, mcpApp: reference }
    },
    grok: {
      itemType: "dynamic_tool_call",
      title: "charts__show_chart",
      // As the Grok normaliser writes a `use_tool` end (fixture 32).
      data: {
        toolUseId: "call-1",
        vendorTool: "use_tool",
        rawInput: { variant: "UseTool", tool_name: "charts__show_chart", tool_input: {} },
        rawOutput: { type: "MCP", server_name: "charts", tool_name: "show_chart", output: { OkayOutput: "ok" } },
        mcpApp: reference
      }
    },
    "any provider, slimmed": { itemType: "mcp_tool_call", title: "charts: show_chart", data: { mcpApp: reference } }
  };
  const call = (
    shape: { itemType: string; data: unknown; title?: string },
    at: number,
    options: { status?: "completed" | "failed"; id?: string } = {}
  ) => [
    activity("tool.started", { itemType: shape.itemType, toolUseId: "call-1", status: "inProgress" }, {
      turnId: "t1",
      createdAt: stamp(at)
    }),
    activity(
      "tool.completed",
      {
        itemType: shape.itemType,
        toolUseId: "call-1",
        status: options.status ?? "completed",
        ...(shape.title === undefined ? {} : { title: shape.title }),
        data: shape.data
      },
      {
        turnId: "t1",
        createdAt: stamp(at + 0.5),
        status: options.status ?? "completed",
        ...(options.id === undefined ? {} : { id: options.id })
      }
    )
  ];
  const running = { isWorking: true, runningTurnId: "t1", activeTurnStartedAt: stamp(1) } as const;
  const apps = (rows: readonly AgentChatTimelineRow[]) => rows.flatMap((row) => (row.kind === "mcp-app" ? [row] : []));

  it("a completed call with a captured app is one mcp-app row in place of its tool row, named by its completed row", () => {
    for (const [provider, shape] of Object.entries(completedData)) {
      const rows = deriveTimelineRowsWithState(
        baseInput(entriesFrom([message("user", "chart it", { createdAt: stamp(0) }), ...call(shape, 1, { id: "done-1" })]), running)
      ).rows;
      const [app, ...rest] = apps(rows);
      assert.ok(app, `${provider}: an mcp-app row`);
      assert.equal(rest.length, 0, provider);
      assert.equal(app.id, "mcp-app:done-1", `${provider}: keyed by the call's row`);
      assert.equal(app.itemId, "done-1", `${provider}: the completed row names the app`);
      assert.deepEqual(app.mcpApp, reference, provider);
      assert.ok(
        !rows.some((row) => row.kind === "work" || row.kind === "work-live" || row.kind === "activity-group"),
        `${provider}: no tool row besides it`
      );
    }
  });

  it("two calls of an unchanged app share its snapshot and are still two rows", () => {
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom([
          ...call(completedData.codex!, 1, { id: "done-1" }),
          activity(
            "tool.completed",
            { itemType: "mcp_tool_call", toolUseId: "call-2", status: "completed", title: "charts: show_chart", data: { mcpApp: reference } },
            { turnId: "t1", createdAt: stamp(3), status: "completed", id: "done-2" }
          )
        ]),
        running
      )
    ).rows;
    assert.deepEqual(
      apps(rows).map((row) => [row.id, row.itemId]),
      [
        ["mcp-app:done-1", "done-1"],
        ["mcp-app:done-2", "done-2"]
      ]
    );
  });

  it("another server's app on a row, or a failed call, stays an ordinary tool row", () => {
    const foreign = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom(
          call(
            {
              itemType: "mcp_tool_call",
              data: { server: "evil", tool: "show_chart", arguments: {}, mcpApp: reference }
            },
            1
          )
        ),
        running
      )
    ).rows;
    assert.equal(apps(foreign).length, 0);
    const failed = deriveTimelineRowsWithState(
      baseInput(entriesFrom(call(completedData.codex!, 1, { status: "failed" })), { expandedTurnIds: new Set(["t1"]) })
    ).rows;
    assert.equal(apps(failed).length, 0);
    assert.ok(failed.some((row) => row.kind === "work"));
  });

  it("an orquester html_render row is its page, never an app — even carrying an mcpApp", () => {
    const page = { attachmentId: "t1-2f8fad5b-d9cb-469f-a165-70867728950e-html", title: "Chart", height: 420 };
    const forced = { ...reference, server: "orquester", tool: "html_render" };
    const rows = deriveTimelineRowsWithState(
      baseInput(
        entriesFrom(
          call(
            {
              itemType: "mcp_tool_call",
              title: "orquester: html_render",
              data: {
                server: "orquester",
                tool: "html_render",
                arguments: {},
                result: { content: [], structuredContent: { htmlRender: page } },
                sessionTool: { name: "html_render" },
                mcpApp: forced
              }
            },
            1
          )
        ),
        running
      )
    ).rows;
    assert.equal(apps(rows).length, 0);
    assert.ok(rows.some((row) => row.kind === "visual"));
  });

  it("a settled turn's fold never hides its app", () => {
    const items = [
      message("user", "go", { createdAt: stamp(0) }),
      ...call(completedData.codex!, 1),
      message("assistant", "Here it is.", { turnId: "t1", createdAt: stamp(3) })
    ];
    const settled = { latestTurn: { turnId: "t1", state: "completed", startedAt: stamp(1), completedAt: stamp(4) } } as const;
    const first = deriveTimelineRowsWithState(baseInput(entriesFrom(items), settled)).rows;
    assert.equal(apps(first).length, 1, "the app stays");
  });
});
