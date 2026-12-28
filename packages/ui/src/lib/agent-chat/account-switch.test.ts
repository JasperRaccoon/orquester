/**
 * The composer's account chip — the gate, the option list
 * and the labels, all pure.
 */

import assert from "node:assert/strict";
import { describe,it } from "node:test";

import type { AgentAccount } from "@orquester/api";
import type { AdapterGoalSupport,AgentGoal } from "@orquester/api/agent-chat";

import {
buildChatAccountOptions,
busySwitchInFlight,
canSwitchChatAccount,
chatAccountLabel,
chatAccountSwitchGate,
chatAccountSelectionId,
chatAccountSwitchRefusal,
chatAccountSwitchSupported,
identityChangeSummary,
isGoalContinuing,
type ChatAccountSwitchState
} from "./account-switch.ts";
import { isGoalHeldForUpdate } from "./goal.logic.ts";

function account(overrides: Partial<AgentAccount> & Pick<AgentAccount, "id" | "agent">): AgentAccount {
  return {
    label: `${overrides.id}@example.com`,
    email: null,
    plan: null,
    needsReauth: false,
    createdAt: "2026-09-01T00:00:00.000Z",
    importedAt: "2026-09-01T00:00:00.000Z",
    ...overrides
  };
}

const ACCOUNTS: AgentAccount[] = [
  account({ id: "cla-1", agent: "claude" }),
  account({ id: "cla-2", agent: "claude", needsReauth: true }),
  account({ id: "cod-1", agent: "codex" }),
  account({ id: "grk-1", agent: "grok" })
];

const idle: ChatAccountSwitchState = {
  isTurnActive: false,
  hasPendingRequest: false,
  queuedCount: 0,
  reverting: false,
  connection: "synchronized",
  backgroundLive: false,
  isSending: false
};

describe("the option list", () => {
  it("offers System plus the launcher's OWN family", () => {
    const options = buildChatAccountOptions({
      refId: "claude",
      accounts: ACCOUNTS
    });
    assert.deepEqual(
      options.map((option) => option.id),
      ["system", "cla-1", "cla-2"]
    );
    assert.equal(options[2]!.needsReauth, true, "a stale account is offered, flagged");
  });

  it("OpenCode has no per-thread account, decided without waiting for a snapshot", () => {
    assert.equal(chatAccountSwitchSupported({ refId: "opencode" }), false);
    assert.equal(
      chatAccountSwitchSupported({ refId: "opencode", adapterId: undefined }),
      false,
      "the registry id alone is enough — the snapshot may not have landed"
    );
    assert.equal(chatAccountSwitchSupported({ refId: "claude", adapterId: "opencode" }), false);
    assert.equal(chatAccountSwitchSupported({ refId: "claude", adapterId: "claude" }), true);
    assert.equal(chatAccountSwitchSupported({ refId: "codex" }), true);
  });
});

describe("the idle gate", () => {
  it("opens only when nothing is in flight", () => {
    assert.equal(canSwitchChatAccount(idle), true);
  });

  it("closes for every in-flight shape", () => {
    const closed: Array<Partial<ChatAccountSwitchState>> = [
      { isTurnActive: true },
      { hasPendingRequest: true },
      { queuedCount: 1 },
      { reverting: true },
      { connection: "connecting" },
      { connection: "reconnecting" },
      { backgroundLive: true },
      // A composer send still on its way: a switch racing its retried
      // turn would leave it unclear which identity runs that message.
      { isSending: true },
      { compacting: true },
      { goalContinuing: true },
      { goalHeldForUpdate: true }
    ];
    for (const patch of closed) {
      assert.equal(
        canSwitchChatAccount({ ...idle, ...patch }),
        false,
        `closed for ${JSON.stringify(patch)}`
      );
    }
  });
});

describe("the account chip while the chat is busy", () => {
  it("switches at once when idle, and offers the stop-and-switch for what a stop clears", () => {
    assert.deepEqual(chatAccountSwitchGate(idle), { kind: "idle" });
    const stoppable: Array<Partial<ChatAccountSwitchState>> = [
      { isTurnActive: true },
      { hasPendingRequest: true },
      { queuedCount: 2 },
      { backgroundLive: true },
      { goalContinuing: true }
    ];
    for (const patch of stoppable) {
      const state = { ...idle, ...patch };
      assert.equal(chatAccountSwitchGate(state).kind, "busy", JSON.stringify(patch));
      assert.equal(canSwitchChatAccount(state), false, `the profile chip stays closed for ${JSON.stringify(patch)}`);
    }
  });

  it("names the goal the daemon will handle, a held goal before a continuing one", () => {
    assert.deepEqual(chatAccountSwitchGate({ ...idle, isTurnActive: true }), { kind: "busy", goal: null });
    assert.deepEqual(chatAccountSwitchGate({ ...idle, goalContinuing: true }), { kind: "busy", goal: "continuing" });
    // A held goal reads continuing as well (`isGoalContinuing`); the hold is what the daemon acts on.
    assert.deepEqual(
      chatAccountSwitchGate({ ...idle, goalContinuing: true, goalHeldForUpdate: true }),
      { kind: "busy", goal: "held" }
    );
  });

  it("stays refused for what the host refuses even with whileBusy, busy or not", () => {
    for (const busy of [{}, { isTurnActive: true }, { goalContinuing: true }]) {
      const compacting = chatAccountSwitchGate({ ...idle, ...busy, compacting: true });
      assert.equal(compacting.kind, "refused");
      assert.equal(
        compacting.kind === "refused" ? compacting.reason : null,
        chatAccountSwitchRefusal({ ...idle, compacting: true }),
        "a compaction is named in the host's words"
      );
      assert.deepEqual(chatAccountSwitchGate({ ...idle, ...busy, sessionStarting: true }), {
        kind: "refused",
        reason: null
      });
    }
    for (const patch of [{ reverting: true }, { connection: "connecting" }, { isSending: true }]) {
      assert.equal(chatAccountSwitchGate({ ...idle, isTurnActive: true, ...patch }).kind, "refused", JSON.stringify(patch));
    }
    assert.equal(canSwitchChatAccount({ ...idle, sessionStarting: true }), false);
  });

  it("a busy switch in flight closes both chips", () => {
    for (const busy of [{}, { isTurnActive: true }, { compacting: true }]) {
      assert.deepEqual(chatAccountSwitchGate({ ...idle, ...busy, busySwitchInFlight: true }), { kind: "switching" });
    }
    assert.equal(canSwitchChatAccount({ ...idle, busySwitchInFlight: true }), false);
  });

  it("reads the summary's accountSwitch field-wise", () => {
    const record = {
      commandId: "c1",
      fromAccountId: "",
      toAccountId: "cla-2",
      startedAt: "2026-11-14T00:00:00.000Z",
      step: "settling",
      goal: null
    };
    assert.deepEqual(busySwitchInFlight(record), record);
    assert.equal(busySwitchInFlight({ ...record, goal: "sideways" })?.goal, null, "an unknown goal is none");
    for (const malformed of [null, undefined, "x", [], { ...record, step: "flying" }, { ...record, toAccountId: 7 }]) {
      assert.equal(busySwitchInFlight(malformed), null, JSON.stringify(malformed));
    }
  });
});

describe("a continuing goal closes the gate", () => {
  const CODEX: AdapterGoalSupport = {
    command: "host",
    actions: ["pause", "resume", "clear"],
    continuesAcrossTurns: true
  };
  const CLAUDE: AdapterGoalSupport = {
    command: "provider",
    actions: ["continue", "clear"],
    continuesAcrossTurns: false
  };
  const GROK: AdapterGoalSupport = {
    command: "provider",
    actions: ["resume", "clear"],
    continuesAcrossTurns: false
  };
  const goal = (status: AgentGoal["status"]): AgentGoal => ({ objective: "Make CI green", status });
  /** The fallback predicate on a live session — no host summary in view. */
  const onLiveSession = (g: AgentGoal | null | undefined, support: AdapterGoalSupport | null | undefined) =>
    isGoalContinuing({ goal: g, support, sessionStatus: "ready" });

  it("an active goal on a provider that starts its own turns is continuing — and only that", () => {
    assert.equal(onLiveSession(goal("active"), CODEX), true, "Codex keeps working between turns");
    for (const status of ["paused", "blocked", "budget-limited", "usage-limited", "complete", "failed"] as const) {
      assert.equal(onLiveSession(goal(status), CODEX), false, `a ${status} Codex goal is not`);
    }
    assert.equal(onLiveSession(goal("active"), CLAUDE), false, "Claude's goal runs inside turns the user sends");
    assert.equal(onLiveSession(goal("active"), GROK), false, "so does Grok's");
    assert.equal(onLiveSession(null, CODEX), false, "no goal");
    assert.equal(onLiveSession(undefined, CODEX), false);
    assert.equal(onLiveSession(goal("active"), null), false, "no goal support (OpenCode, an older host)");
    assert.equal(onLiveSession(goal("active"), undefined), false);
  });

  it("final wave (8): only on a live session — a stopped or errored one may switch", () => {
    for (const sessionStatus of ["starting", "ready", "running"] as const) {
      assert.equal(isGoalContinuing({ goal: goal("active"), support: CODEX, sessionStatus }), true, sessionStatus);
    }
    for (const sessionStatus of ["stopped", "error", "idle", null, undefined] as const) {
      assert.equal(
        isGoalContinuing({ goal: goal("active"), support: CODEX, sessionStatus }),
        false,
        `${String(sessionStatus)}: nothing is there to start the next turn`
      );
      assert.equal(
        isGoalContinuing({ goal: goal("active"), support: CODEX, sessionStatus, resumeGoalAfterRestart: true }),
        true,
        `${String(sessionStatus)}, but marked for a resume after the restart: it will continue`
      );
    }
    const stopped = {
      ...idle,
      goalContinuing: isGoalContinuing({ goal: goal("active"), support: CODEX, sessionStatus: "stopped" })
    };
    assert.equal(canSwitchChatAccount(stopped), true, "a stopped session with an active Codex goal switches");
    assert.equal(chatAccountSwitchRefusal(stopped), null);
  });

  it("final wave (8): the host's own verdict wins whenever the view has it", () => {
    const summary = (continuing: unknown) => ({ objective: "Make CI green", status: "active", continuing });
    assert.equal(
      isGoalContinuing({ summaryGoal: summary(false), goal: goal("active"), support: CODEX, sessionStatus: "running" }),
      false,
      "the host says it is not continuing"
    );
    assert.equal(
      isGoalContinuing({ summaryGoal: summary(true), goal: goal("paused"), support: CODEX, sessionStatus: "stopped" }),
      true,
      "the host says it is — whatever the fold has caught up to"
    );
    assert.equal(
      isGoalContinuing({ summaryGoal: null, goal: goal("active"), support: CODEX, sessionStatus: "running" }),
      false,
      "`null`: the host has no unfinished goal for this thread"
    );
    for (const malformed of [summary("yes"), { objective: "x" }, "x", 7, [] as unknown[]]) {
      assert.equal(
        isGoalContinuing({ summaryGoal: malformed, goal: goal("active"), support: CODEX, sessionStatus: "running" }),
        true,
        `${JSON.stringify(malformed)} is not a verdict: the predicate decides`
      );
    }
  });

  it("goals: a goal a deploy HELD is continuing — paused or not, whatever the session says", () => {
    // Without a summary verdict, the head's `goalHeldForHandover` reads as
    // the host's `goalHeld`: the next host sets the goal going again by itself.
    for (const status of ["paused", "active"] as const) {
      for (const sessionStatus of ["starting", "ready", "running", "stopped", "error", "idle", null, undefined] as const) {
        assert.equal(
          isGoalContinuing({ goal: goal(status), support: CODEX, sessionStatus, goalHeldForHandover: true }),
          true,
          `${status} goal, ${String(sessionStatus)} session, held`
        );
      }
    }
    // What the view builds: continuing, and held as the goal chip reads it.
    const held = {
      ...idle,
      goalContinuing: isGoalContinuing({
        goal: goal("paused"),
        support: CODEX,
        sessionStatus: "ready",
        goalHeldForHandover: true
      }),
      goalHeldForUpdate: isGoalHeldForUpdate({ goal: goal("paused"), goalHeldForHandover: true })
    };
    assert.equal(canSwitchChatAccount(held), false, "the switch stays refused while the goal is held");
  });

  it("goals: held without a continuing verdict still closes the chip, as the host refuses it", () => {
    // The head's mark read before the provider's goal block has landed: the
    // chip reads the hold, and the host (which knows its adapter) refuses it.
    const held = {
      ...idle,
      goalContinuing: isGoalContinuing({
        goal: goal("paused"),
        support: null,
        sessionStatus: "ready",
        goalHeldForHandover: true
      }),
      goalHeldForUpdate: isGoalHeldForUpdate({ goal: goal("paused"), goalHeldForHandover: true })
    };
    assert.equal(held.goalContinuing, false);
    assert.equal(canSwitchChatAccount(held), false);
  });

  it("goals: the head's hold mark continues nothing the provider would not set going again", () => {
    for (const status of ["blocked", "budget-limited", "usage-limited", "complete", "failed"] as const) {
      assert.equal(
        isGoalContinuing({ goal: goal(status), support: CODEX, sessionStatus: "ready", goalHeldForHandover: true }),
        false,
        `a goal that went ${status} during its final turn holds nothing up`
      );
    }
    assert.equal(
      isGoalContinuing({ goal: goal("paused"), support: CLAUDE, sessionStatus: "ready", goalHeldForHandover: true }),
      false,
      "only an adapter that continues goals by itself (Codex) holds one"
    );
    assert.equal(
      isGoalContinuing({ goal: goal("paused"), support: null, sessionStatus: "ready", goalHeldForHandover: true }),
      false
    );
    assert.equal(
      isGoalContinuing({ goal: null, support: CODEX, sessionStatus: "ready", goalHeldForHandover: true }),
      false
    );
    assert.equal(
      isGoalContinuing({ goal: goal("paused"), support: CODEX, sessionStatus: "ready", goalHeldForHandover: false }),
      false,
      "without the mark a paused goal is an ordinary pause"
    );
  });

  it("goals: the host's verdict still wins over the head's hold mark", () => {
    // The mark is head-only: a snapshot refreshes it, no live event does, so
    // a hold the user ended (a Stop, `/goal …`) can outlive it here.
    const summary = (continuing: boolean) => ({ objective: "Make CI green", status: "paused", continuing });
    assert.equal(
      isGoalContinuing({
        summaryGoal: summary(false),
        goal: goal("paused"),
        support: CODEX,
        sessionStatus: "ready",
        goalHeldForHandover: true
      }),
      false
    );
    assert.equal(
      isGoalContinuing({ summaryGoal: summary(true), goal: goal("paused"), support: CODEX, sessionStatus: "ready" }),
      true,
      "the host holds it and says so"
    );
  });
});

describe("labels", () => {
  it("an account the list does not hold reads as its id, never as an empty label", () => {
    assert.equal(chatAccountLabel({ accountId: "cla-1", accounts: ACCOUNTS }), "cla-1");
    assert.equal(chatAccountLabel({ accountId: "gone", accounts: ACCOUNTS }), "gone");
    assert.equal(chatAccountLabel({ accountId: "cla-1", accounts: undefined }), "cla-1");
    assert.equal(chatAccountLabel({ accountId: "", accounts: ACCOUNTS }), "System");
    assert.equal(identityChangeSummary({ accountSwitch: { accountId: "gone" }, accounts: ACCOUNTS }), "Switched to gone");
    assert.equal(identityChangeSummary({ accountSwitch: undefined, accounts: ACCOUNTS }), "Switched account");
  });

  it("the system identity's two spellings map onto the menu's one id", () => {
    // The head and the tab record say `""`/`undefined`; the menu says `system`.
    // Without this the System row never shows its checkmark.
    assert.equal(chatAccountSelectionId(""), "system");
    assert.equal(chatAccountSelectionId(undefined), "system");
    assert.equal(chatAccountSelectionId("cla-1"), "cla-1");
    const options = buildChatAccountOptions({ refId: "claude", accounts: ACCOUNTS });
    assert.ok(options.some((option) => option.id === chatAccountSelectionId("")));
  });
});
