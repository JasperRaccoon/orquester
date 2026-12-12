/**
 * Agent chat — the composer's account chip (spec §3.4, §7.4).
 *
 * The account a thread runs under is changed from the composer and applied on
 * the **next message**: the daemon records the new identity and §3.4's
 * ensure-session step restarts the provider child on the send path, carrying
 * the resume cursor. Everything here is pure, so the gate and the option list
 * are testable without a DOM.
 *
 * No React import.
 */

import { SYSTEM_ACCOUNT_ID, type AgentAccount } from "@orquester/api";
import type {
  AdapterGoalSupport,
  AgentGoal,
  ChatBusySwitchState,
  ChatBusySwitchStep,
  ThreadSessionStatus
} from "@orquester/api/agent-chat";

/**
 * Whether this thread can switch accounts at all.
 *
 * OpenCode runs **one server per project** under the daemon's own identity and
 * refuses a non-system home (§3.2), so there is no per-thread account to move
 * and the daemon answers 400. Decided from the registry id **first** — that is
 * known synchronously, while the provider snapshot may not have landed yet, and
 * a chip that offers a switch for a few hundred milliseconds and then errors is
 * worse than one that never offers it.
 */
export function chatAccountSwitchSupported(input: {
  refId: string;
  adapterId?: string | undefined;
}): boolean {
  return input.refId !== "agy" && input.adapterId !== "antigravity" && input.refId !== "opencode" && input.adapterId !== "opencode";
}

export interface ChatAccountOption {
  id: string;
  label: string;
  /** The account's credentials went stale; it is offered, but flagged. */
  needsReauth: boolean;
  loginExpiresAt?: string;
}

/**
 * The accounts a chat thread of this launcher may switch to: "System" first,
 * then every managed account of the launcher's family — the "+" menu's launch
 * chips offer the same list.
 */
export function buildChatAccountOptions(input: {
  refId: string;
  accounts: readonly AgentAccount[] | undefined;
  /** How a label is shortened for a chip (`shortAccountLabel`). */
  shortLabel: (label: string | undefined) => string | undefined;
}): ChatAccountOption[] {
  const managed = (input.accounts ?? []).filter((account) => account.agent === input.refId);
  return [
    { id: SYSTEM_ACCOUNT_ID, label: "System", needsReauth: false },
    ...managed.map((account) => ({
      id: account.id,
      label: input.shortLabel(account.label) ?? account.id,
      needsReauth: account.needsReauth === true,
      ...(account.loginExpiresAt ? { loginExpiresAt: account.loginExpiresAt } : {})
    }))
  ];
}

/** Everything the chip's idle gate reads, straight off the thread slice. */
export interface ChatAccountSwitchState {
  /** A turn is running or starting. */
  isTurnActive: boolean;
  /** An approval or a question is parked. */
  hasPendingRequest: boolean;
  /** Client-side queued messages waiting for a boundary (§7.4). */
  queuedCount: number;
  /** A `/revert` is rewriting the thread (§7.5). */
  reverting: boolean;
  /** The stream's own state; anything but `synchronized` is not idle. */
  connection: string;
  /** A background shell or task is still reporting. */
  backgroundLive: boolean;
  /**
   * A composer send from this thread is still on its way (§7.4,
   * `composer-sends.ts`) — possibly retrying after the composer that sent it
   * was unmounted. The host has not seen the turn yet, so its own gate cannot
   * refuse the switch; a switch racing that turn would leave it unclear which
   * identity runs the message.
   */
  isSending: boolean;
  /**
   * The thread's goal is continuing — {@link isGoalContinuing} (goals §5.5),
   * a goal a deploy holds included (§5.7). Absent reads as no.
   *
   * *Added with agent goals; additive.*
   */
  goalContinuing?: boolean;
  /**
   * The thread's goal is HELD for an Orquester update — `isGoalHeldForUpdate`
   * (`goal.logic.ts`, goals §5.7), the goal chip's "paused for update". It
   * closes the chip like a continuing goal, but its pause is the deploy's,
   * so the reason names the hold instead of asking for a pause. Absent reads
   * as no.
   *
   * *Added with the held goal's own refusal; additive.*
   */
  goalHeldForUpdate?: boolean;
  /**
   * The provider is compacting the conversation (the store's
   * `isCompacting`). The host refuses a switch for it first, ahead of a
   * continuing goal. Absent reads as no.
   *
   * *Added with agent goals (fix round 2); additive.*
   */
  compacting?: boolean;
  /**
   * The provider session is `starting` (the head's session status). The host
   * refuses a switch then, busy switch or not. Absent reads as no.
   *
   * *Added with the busy switch; additive.*
   */
  sessionStarting?: boolean;
  /**
   * A busy switch is in flight on this chat: the tab summary's
   * `accountSwitch`, or this client's own `whileBusy` request still open.
   * Nothing else switches meanwhile. Absent reads as no.
   *
   * *Added with the busy switch; additive.*
   */
  busySwitchInFlight?: boolean;
}

/**
 * Goals §5.5, §5.7: the goal is **continuing** — the provider will start the
 * thread's next turn by itself, so the gaps between its turns are not idle.
 *
 * The host computes exactly this for the tab summary
 * (`SessionSummary.goal.continuing`), and whenever the view has that verdict
 * it wins: `null` there means the host holds no unfinished goal for the
 * thread. Without one — a host that predates the field, a summary not yet
 * received, a malformed one — a coarser form of the host's predicate, with no
 * running-turn or grace check, in the host's order:
 *
 *  - First a goal a deploy HELD (goals §5.7, the head's
 *    `goalHeldForHandover`; the host's `goalHeld`): paused between two of its
 *    turns so the drain could go ahead, and set going again by the next host,
 *    so it continues whatever the session says — on an adapter that continues
 *    across turns (Codex), and only while the goal reads `paused` (or still
 *    `active`, the pause's update on its way). One that ended, blocked or hit
 *    a limit during its final turn is set going by nobody.
 *  - Then an `active` goal on such an adapter with a provider session that is
 *    live (`starting`/`ready`/`running`) or a head marked for a resume after a
 *    restart (`resumeGoalAfterRestart`).
 *
 * A stopped or errored session starts nothing, so it may switch — unless one
 * of those marks is still pending (after a handover it may read `stopped` or
 * `error`), which reads as continuing. Any other paused goal may switch, and
 * so may a blocked or limited one, and Claude's and Grok's, which run inside
 * turns the user sends. Both marks are head-only state, refreshed by a
 * snapshot and never live — which is why the summary's verdict, when there is
 * one, still wins over them: a hold the user ended can outlive its mark here.
 */
export function isGoalContinuing(input: {
  /** `SessionSummary.goal` for this thread — wire data, read field-wise. */
  summaryGoal?: unknown;
  /** The fold's goal. */
  goal: AgentGoal | null | undefined;
  /** The adapter's `capabilities.goals`. */
  support: AdapterGoalSupport | null | undefined;
  /** The head's session status. */
  sessionStatus: ThreadSessionStatus | null | undefined;
  /** The head carries `resumeGoalAfterRestart` (a deploy handover's mark). */
  resumeGoalAfterRestart?: boolean;
  /**
   * The head carries `goalHeldForHandover` (goals §5.7: a deploy's drain
   * holds the goal between its turns, and the next host resumes it).
   *
   * *Added with the deploy hold; additive.*
   */
  goalHeldForHandover?: boolean;
}): boolean {
  const summary = input.summaryGoal;
  if (summary === null) return false;
  if (typeof summary === "object" && summary !== undefined && !Array.isArray(summary)) {
    const continuing = (summary as { continuing?: unknown }).continuing;
    if (typeof continuing === "boolean") return continuing;
  }
  const status = input.goal?.status;
  const continuesAcrossTurns = input.support?.continuesAcrossTurns === true;
  if (
    input.goalHeldForHandover === true &&
    continuesAcrossTurns &&
    (status === "paused" || status === "active")
  ) {
    return true;
  }
  const live =
    input.sessionStatus === "starting" ||
    input.sessionStatus === "ready" ||
    input.sessionStatus === "running";
  return (
    status === "active" &&
    continuesAcrossTurns &&
    (live || input.resumeGoalAfterRestart === true)
  );
}

/** The host's own words for goals §5.5's refusal (`identitySwitchRefusal`). */
export const GOAL_CONTINUING_SWITCH_REFUSAL = "Pause the goal before switching accounts.";

/**
 * The host's own words for a goal held for an Orquester update (goals §5.7,
 * `identitySwitchRefusal`): paused already, set going again by the next agent
 * host, and taken back — paused for good — by the user's own `/goal pause`.
 */
const GOAL_HELD_SWITCH_REFUSAL =
  "The goal is paused for an Orquester update and resumes by itself once the agent host has restarted. Send /goal pause to keep it paused, then switch accounts.";

/** The host's own words for a switch refused during a compaction (`identitySwitchRefusal`). */
const COMPACTION_SWITCH_REFUSAL =
  "Wait for the context compaction to finish before switching accounts.";

/**
 * The client half of §3.4's identity gate, mirroring
 * `identitySwitchRefusal` on the host — the daemon is authoritative and
 * answers 409, this only decides whether the chip is offered. One clause the
 * host cannot mirror: a send the client has not finished posting.
 *
 * A continuing goal closes it too (goals §5.5): a turn the provider starts
 * under the old account would be killed by the next message's account
 * restart. Pausing the goal opens it again, and the host re-creates the goal
 * on the new account (`carryGoal`). So does a goal a deploy holds (§5.7) —
 * continuing as well, and checked on its own as the host checks it, so a
 * reason the chip names is always a closed chip's.
 */
export function canSwitchChatAccount(state: ChatAccountSwitchState): boolean {
  return (
    !state.isTurnActive &&
    !state.hasPendingRequest &&
    state.queuedCount === 0 &&
    !state.reverting &&
    state.connection === "synchronized" &&
    !state.backgroundLive &&
    !state.isSending &&
    state.goalContinuing !== true &&
    state.goalHeldForUpdate !== true &&
    state.compacting !== true &&
    state.sessionStarting !== true &&
    state.busySwitchInFlight !== true
  );
}

/**
 * What the account chip does with a pick (spec 2026-11-14 §3–§4):
 * - `idle`: switch at once, as {@link canSwitchChatAccount} always has;
 * - `busy`: the chat works, but a stop can clear what it does — a running or
 *   unsettled turn, live background work, an open approval or question,
 *   queued messages, a continuing goal or one held for an update. A pick opens
 *   the warning modal, and its confirm posts the account route with
 *   `whileBusy: true`. `goal` names the goal the daemon will handle (§4);
 * - `switching`: a busy switch is in flight; the chip is closed and says so;
 * - `refused`: what the host refuses even with `whileBusy` — a running
 *   compaction (named, in the host's words), a starting session — and what
 *   this client cannot vouch for yet: a revert, a stream not synchronized, a
 *   send still on its way. `reason` is the host's words when it has some,
 *   `null` where the chip's own "available when the agent is idle" is the
 *   truth.
 *
 * The Agent Profile chip keeps the idle-only gate ({@link canSwitchChatAccount},
 * {@link chatAccountSwitchRefusal}).
 */
export type ChatAccountSwitchGate =
  | { kind: "idle" }
  | { kind: "busy"; goal: "continuing" | "held" | null }
  | { kind: "switching" }
  | { kind: "refused"; reason: string | null };

export function chatAccountSwitchGate(state: ChatAccountSwitchState): ChatAccountSwitchGate {
  if (state.busySwitchInFlight === true) return { kind: "switching" };
  if (state.compacting === true) return { kind: "refused", reason: COMPACTION_SWITCH_REFUSAL };
  if (
    state.reverting ||
    state.connection !== "synchronized" ||
    state.isSending ||
    state.sessionStarting === true
  ) {
    return { kind: "refused", reason: null };
  }
  if (canSwitchChatAccount(state)) return { kind: "idle" };
  return {
    kind: "busy",
    goal: state.goalHeldForUpdate === true ? "held" : state.goalContinuing === true ? "continuing" : null
  };
}

/**
 * `SessionSummary.accountSwitch`, read field-wise: wire data from a daemon of
 * any version. A record without the fields the chip reads is no switch.
 */
export function busySwitchInFlight(value: unknown): ChatBusySwitchState | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  const record = value as Record<string, unknown>;
  const { commandId, fromAccountId, toAccountId, startedAt, step, goal } = record;
  if (
    typeof commandId !== "string" ||
    typeof fromAccountId !== "string" ||
    typeof toAccountId !== "string" ||
    typeof startedAt !== "string" ||
    !BUSY_SWITCH_STEPS.has(step as ChatBusySwitchStep)
  ) {
    return null;
  }
  return {
    commandId,
    fromAccountId,
    toAccountId,
    startedAt,
    step: step as ChatBusySwitchStep,
    goal: goal === "continuing" || goal === "held" ? goal : null
  };
}

const BUSY_SWITCH_STEPS: ReadonlySet<ChatBusySwitchStep> = new Set([
  "stopping",
  "settling",
  "switching",
  "continuing"
]);

/**
 * The reason the chip names, in the host's own order and words
 * (`identitySwitchRefusal`), so the chip and a refused switch never disagree:
 * a running compaction first, then a goal held for an Orquester update —
 * paused already, so it names the hold and the `/goal pause` that takes it
 * back (goals §5.7) — then a continuing goal, which only a pause ends
 * (§5.5); between its turns idle never comes, so both outrank a running
 * turn. `null` otherwise, where the chip's own "available when the agent is
 * idle" is the truth. `subject` "profiles": the Agent Profile chip's words.
 */
export function chatAccountSwitchRefusal(
  state: ChatAccountSwitchState,
  subject: "accounts" | "profiles" = "accounts"
): string | null {
  const refusal =
    state.compacting === true
      ? COMPACTION_SWITCH_REFUSAL
      : state.goalHeldForUpdate === true
        ? GOAL_HELD_SWITCH_REFUSAL
        : state.goalContinuing === true
          ? GOAL_CONTINUING_SWITCH_REFUSAL
          : null;
  // The profile chip shares the gate; the host words a profile switch's refusal the same way.
  return refusal === null || subject === "accounts" ? refusal : refusal.replace(/\b(switch|switching) accounts\b/g, `$1 ${subject}`);
}

/**
 * The option id a thread's stored account corresponds to.
 *
 * The head and the tab record spell the system identity as the **empty
 * string** (and the summary as `undefined`), while the menu — like the "+"
 * launch chips — spells it `SYSTEM_ACCOUNT_ID`. Without this the "System" row
 * never shows its checkmark and picking it looks like a no-op.
 */
export function chatAccountSelectionId(accountId: string | undefined): string {
  return accountId ? accountId : SYSTEM_ACCOUNT_ID;
}

/** The chip's own label: the account's short name, or "System". */
export function chatAccountLabel(input: {
  accountId: string | undefined;
  accounts: readonly AgentAccount[] | undefined;
  shortLabel: (label: string | undefined) => string | undefined;
}): string {
  if (!input.accountId || input.accountId === SYSTEM_ACCOUNT_ID) {
    return "System";
  }
  const account = (input.accounts ?? []).find((candidate) => candidate.id === input.accountId);
  return input.shortLabel(account?.label) ?? "System";
}

/**
 * The timeline row for a `session.identity-changed` activity.
 *
 * The label is resolved HERE, not frozen into the event: an account renamed
 * after the switch should read under its current name, and the host has no
 * account list to write one from.
 */
export function identityChangeSummary(input: {
  payload: unknown;
  accounts: readonly AgentAccount[] | undefined;
  shortLabel: (label: string | undefined) => string | undefined;
}): string {
  const payload =
    typeof input.payload === "object" && input.payload !== null
      ? (input.payload as { accountId?: unknown; home?: unknown })
      : null;
  if (payload === null) {
    return "Switched account";
  }
  const accountId = typeof payload.accountId === "string" ? payload.accountId : undefined;
  if (accountId === undefined) {
    return "Switched account";
  }
  return `Switched to ${chatAccountLabel({
    accountId,
    accounts: input.accounts,
    shortLabel: input.shortLabel
  })}`;
}
