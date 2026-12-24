/**
 * Agent host — the session restart policy (spec §3.4).
 *
 * Ported from T3 Code (MIT):
 * `apps/server/src/orchestration/Layers/ProviderCommandReactor.ts:752-779`
 * (`runtimeModeChanged` / `cwdChanged` / `instanceChanged` /
 * `shouldRestartForModelChange` / `shouldRestartForModelSelectionChange`).
 *
 * This lives in orchestration, not in an adapter: a thread's session restarts,
 * carrying its resume cursor, when any of runtime mode, cwd, account, autocompact
 * limit or (Claude only) the whole model-selection object changed. A model change on an adapter
 * declaring `sessionModelSwitch: "in-session"` is applied live, and plan mode
 * is a per-turn field that never restarts anything.
 */

import type {
  AdapterCapabilities,
  AgentAdapterId,
  ModelSelection,
  ProviderSession,
  RuntimeMode,
  ThreadSessionStatus
} from "@orquester/api/agent-chat";

/** What the thread now wants, as the head (and its `launch.json`) records it. */
export interface DesiredSessionShape {
  adapter: AgentAdapterId;
  runtimeMode: RuntimeMode;
  cwd: string;
  accountKey: string;
  modelSelection: ModelSelection;
  /**
   * The Agent Profile the thread launches with, as {@link profileKeyOf} spells it: `""` for
   * Global. Kept apart from `accountKey` on purpose — a profile change restarts the session
   * with reason `"profile"` and carries the cursor, and is never an account switch (transcripts
   * and session stores are shared across profiles, spec 2026-10-18 §7 "Resume identity").
   */
  profileKey: string;
  /** The autocompact limits the session's CLI starts with, as {@link autoCompactKeyOf} spells them. */
  autoCompactKey: string;
}

/** What the live session was started with. */
export interface BoundSessionShape {
  adapter: AgentAdapterId;
  runtimeMode: RuntimeMode;
  cwd: string;
  accountKey: string;
  modelSelection: ModelSelection;
  profileKey: string;
  autoCompactKey: string;
  session: ProviderSession;
  /**
   * The prepared profile dir the live provider session STARTED on (absent = Global). It outlives
   * a switch that rewrites `launch.json` until the session restarts, so it is what the
   * prepared-dir leases name.
   */
  preparedDir?: string;
}

/**
 * A launch profile as one comparable string: `""` without one (Global), else its id, revision
 * and prepared directory — so switching to another revision of the same profile restarts too.
 */
export function profileKeyOf(
  profile: { profileId: string; revision: string; preparedDir: string } | undefined
): string {
  return profile === undefined
    ? ""
    : JSON.stringify([profile.profileId, profile.revision, profile.preparedDir]);
}

/**
 * The autocompact limits a session depends on, as one comparable string, so a changed limit — or
 * a switch to a model with another one — restarts it: every CLI reads its limit at launch. Claude
 * takes a limit per model, its subagents' included, so all of them count; the others take one for
 * the process, the selected model's. OpenCode's are its shared server's, which a change recycles
 * (`recycleIdleServers`), so they never restart a thread.
 */
export function autoCompactKeyOf(
  adapter: AgentAdapterId,
  model: string,
  limits: Readonly<Record<string, number>>
): string {
  if (adapter === "opencode") return "";
  if (adapter === "claude") {
    const entries = Object.entries(limits).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
    return entries.length === 0 ? "" : JSON.stringify(entries);
  }
  return Object.hasOwn(limits, model) ? String(limits[model]) : "";
}

interface RestartDecision {
  restart: boolean;
  /** Every trigger that fired, for the log and for the tests. */
  reasons: string[];
  /**
   * False when the model itself changed on an adapter that cannot switch in
   * session — the cursor is dropped so the provider starts a clean thread.
   * *T3: `ProviderCommandReactor.ts:781-784`.*
   */
  carryResumeCursor: boolean;
}

/** Deep structural equality over a `ModelSelection`, option order included. */
export function modelSelectionEquals(
  left: ModelSelection | undefined,
  right: ModelSelection | undefined
): boolean {
  if (left === right) return true;
  if (left === undefined || right === undefined) return false;
  if (left.model !== right.model) return false;
  if ((left.instanceId ?? null) !== (right.instanceId ?? null)) return false;
  const leftOptions = left.options ?? [];
  const rightOptions = right.options ?? [];
  if (leftOptions.length !== rightOptions.length) return false;
  for (let index = 0; index < leftOptions.length; index += 1) {
    const a = leftOptions[index]!;
    const b = rightOptions[index]!;
    if (a.id !== b.id || a.value !== b.value) return false;
  }
  return true;
}

/**
 * §3.4. A restart is a no-op when nothing changed, so the common case costs one
 * comparison.
 */
export function decideSessionRestart(input: {
  desired: DesiredSessionShape;
  bound: BoundSessionShape;
  capabilities: AdapterCapabilities;
}): RestartDecision {
  const { desired, bound, capabilities } = input;
  const reasons: string[] = [];

  if (desired.adapter !== bound.adapter) reasons.push("adapter");
  if (desired.runtimeMode !== bound.runtimeMode) reasons.push("runtimeMode");
  if (desired.cwd !== bound.cwd) reasons.push("cwd");
  if (desired.accountKey !== bound.accountKey) reasons.push("account");
  if (desired.profileKey !== bound.profileKey) reasons.push("profile");
  if (desired.autoCompactKey !== bound.autoCompactKey) reasons.push("autoCompact");

  const modelChanged = desired.modelSelection.model !== bound.modelSelection.model;
  const modelRestart = modelChanged && capabilities.sessionModelSwitch === "unsupported";
  if (modelRestart) reasons.push("model");

  // Claude only, and compared by deep equality on the WHOLE selection object —
  // thinking level and fast mode are launch configuration there.
  const selectionRestart =
    desired.adapter === "claude" &&
    !modelSelectionEquals(desired.modelSelection, bound.modelSelection);
  if (selectionRestart && !modelRestart) reasons.push("modelSelection");

  return {
    restart: reasons.length > 0,
    reasons,
    carryResumeCursor: !modelRestart
  };
}

// ---------------------------------------------------------------------------
// §3.4 — switching the account of an EXISTING thread
// ---------------------------------------------------------------------------

/**
 * Everything the identity gate reads, as data.
 *
 * The switch is applied on the next message: it rewrites the thread's launch
 * configuration and its head, and `decideSessionRestart` then restarts the
 * provider child on the send path with reason `"account"`. That is only safe
 * while nothing is in flight — a restart under a running turn would kill work
 * the user is watching, and a parked approval belongs to a provider process
 * that is about to be replaced.
 */
export interface IdentitySwitchState {
  /** The head's session status. */
  status: ThreadSessionStatus;
  activeTurnId: string | null;
  /** A turn row that has not reached a settled state. */
  hasUnsettledTurn: boolean;
  /** Open approvals + open questions. */
  pendingRequestCount: number;
  /** `/turn`s parked behind a running compaction. */
  queuedTurnCount: number;
  compacting: boolean;
  /** A background shell or task is still reporting. */
  backgroundLive: boolean;
  /**
   * The thread's goal is CONTINUING, in the summary's sense (goals §4.7,
   * §5.5): `active` on an adapter whose provider starts its next turn by
   * itself (`goals.continuesAcrossTurns`, Codex), with a live session running
   * a turn or inside the continuation grace, or a restart's resume still owed.
   * Between its turns the thread only looks idle — a turn the provider starts
   * under the old account would be killed by the next message's account
   * restart. A stopped or errored session is not continuing, and may switch —
   * unless its resume mark is still pending (after a handover the head may
   * read `stopped` or `error`), which reads as continuing.
   */
  goalContinuing: boolean;
  /**
   * The thread's goal is HELD for an Orquester update (goals §5.7): a
   * deploy's drain paused it between two of its turns, and the next host —
   * or this one, once the lease runs out — sets it going again by itself. It
   * reads as continuing, but it is paused already, so "pause the goal" is the
   * wrong advice: the user's own `/goal pause` takes it back instead, and the
   * goal then stays paused, continues no more and may switch. A held goal the
   * host has just set going again is not held any more — it continues.
   */
  goalHeldForUpdate: boolean;
  /**
   * The switch is a busy account switch's own (`SetThreadIdentityRequest.busySwitch`): the
   * daemon stopped the work first — which paused a continuing goal, though the summary's
   * predicate may still read it continuing — or found a goal held for an update, whose hold the
   * switch keeps. Only the two goal refusals may be skipped, and only for a goal that is not
   * going on ({@link goalRunning}) or one an update really holds; absent reads as no.
   */
  busySwitch?: boolean;
  /**
   * The goal is going on right now: the fold reads it `active`, or the host has just set it going
   * again and the provider's own update has not landed (`goalJustResumed`). A busy switch's stop
   * pauses such a goal first; one still going on keeps the continuing refusal. Absent reads as no.
   */
  goalRunning?: boolean;
}

/** The refusal for a continuing goal — the composer mirror shows these very words. */
const GOAL_CONTINUING_SWITCH_REFUSAL = "Pause the goal before switching accounts.";

/**
 * The refusal for a goal held for an Orquester update (goals §5.7) — the
 * composer mirror shows these very words. It says what waiting would bring
 * (the goal going again, which refuses the switch too) and what takes the
 * goal back.
 */
const GOAL_HELD_SWITCH_REFUSAL =
  "The goal is paused for an Orquester update and resumes by itself once the agent host has restarted. Send /goal pause to keep it paused, then switch accounts.";

/**
 * The refusal message for an account switch, or `null` when the thread is idle
 * enough to take one. One expression, so the host's 409 and the composer's
 * disabled chip can never disagree about what "idle" means.
 *
 * `subject` names what is being switched in the words: an Agent Profile
 * switch restarts the session exactly as an account switch does, so it is
 * gated by the same rule and only says `"profiles"` instead.
 */
export function identitySwitchRefusal(
  state: IdentitySwitchState,
  subject: "accounts" | "profiles" = "accounts"
): string | null {
  const words = (message: string): string =>
    subject === "accounts" ? message : message.replace(/\b(switch|switching) accounts\b/g, `$1 ${subject}`);
  const refusal = identitySwitchRefusalWords(state);
  return refusal === null ? null : words(refusal);
}

function identitySwitchRefusalWords(state: IdentitySwitchState): string | null {
  if (state.compacting) {
    return "Wait for the context compaction to finish before switching accounts.";
  }
  // Ahead of the turn check: between a continuing goal's turns idle never
  // comes, so waiting is the wrong advice — pausing the goal is the one that
  // works. Behind the compaction, which a goal command waits for too. A held
  // goal continues as well, but its pause is the deploy's: its own words say
  // how to take it back (goals §5.7).
  // A busy switch keeps a held goal held (it reads continuing, maybe still `active` while its
  // pause's update trails); any other goal it may switch only once the stop paused it.
  const busyMaySwitchGoal = state.busySwitch === true && (state.goalHeldForUpdate || state.goalRunning !== true);
  if (state.goalHeldForUpdate && !busyMaySwitchGoal) {
    return GOAL_HELD_SWITCH_REFUSAL;
  }
  if (state.goalContinuing && !busyMaySwitchGoal) {
    return GOAL_CONTINUING_SWITCH_REFUSAL;
  }
  if (
    state.activeTurnId !== null ||
    state.hasUnsettledTurn ||
    state.status === "starting" ||
    state.status === "running"
  ) {
    return "Wait for the agent to finish the current turn before switching accounts.";
  }
  if (state.pendingRequestCount > 0) {
    return "Answer the agent's open request before switching accounts.";
  }
  if (state.queuedTurnCount > 0) {
    return "Send or clear the queued messages before switching accounts.";
  }
  if (state.backgroundLive) {
    return "Wait for the background work to finish before switching accounts.";
  }
  return null;
}
