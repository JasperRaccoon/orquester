import React from "react";
import { flushSync } from "react-dom";

import { agentAdapterLabel, DEFAULT_RUNTIME_MODE, SETTLED_TURN_STATES, messageStreamingContext, startedTurns } from "@orquester/api/agent-chat";
import type { ThreadItem } from "@orquester/api/agent-chat";
import type { GoalAction } from "@orquester/api/agent-chat";
import type { ScheduledPrompt, ScheduledPromptTurn } from "@orquester/api/agent-chat";
import type { ForkSessionRequest } from "@orquester/api";

import { shortAccountLabel } from "../../lib/account-label";
import {
  buildChatAccountOptions,
  busySwitchInFlight,
  canSwitchChatAccount,
  chatAccountLabel,
  chatAccountSelectionId,
  chatAccountSwitchGate,
  chatAccountSwitchRefusal,
  chatAccountSwitchSupported,
  isGoalContinuing
} from "../../lib/agent-chat/account-switch";
import { autoCompactOf } from "../../lib/agent-chat/auto-compact";
import { isGoalHeldForUpdate } from "../../lib/agent-chat/goal.logic";
import { ApiError } from "../../lib/api-client";
import { useApi } from "../../context/orquester-context";
import { Modal, ModalCloseButton } from "../ui";
import {
  useAgentChatPending,
  useAgentChatRoster,
  useAgentChatStatus,
  useAgentChatThreadChrome,
  useAgentChatThreadReader,
  useAgentChatThreadSelector,
  useProviderSnapshot,
  useThreadCatalog
} from "../../lib/agent-chat/hooks";
import type { AgentChatThreadState } from "../../lib/agent-chat/store";
import { withThreadCatalog } from "../../lib/agent-chat/thread-catalog";
import {
  clearComposerInbox,
  composerTextForDelivery,
  deliverToComposerDraft,
  subscribeComposerInbox,
  takeComposerDeliveries,
  type ComposerDelivery
} from "../../lib/composer-inbox";
import {
  focusComposer,
  insertComposerText,
  openComposerControl,
  sendComposerText,
  stageComposerAttachment
} from "./composer/composer-bridge";
import { timelineSkillNames } from "./composer/composer-menu";
import {
  composerPendingRequestsOf,
  NO_PENDING_REQUESTS,
  type ComposerPendingRequests
} from "./composer/composer-pending-send";
import { rewindPickerEnabled } from "./composer/RewindControl";
import { useComposerSending } from "./composer/use-composer-sending";
import {
  createEscapeSequence,
  createRewindTargetsMemo,
  type EscapeSequence,
  type RewindTarget
} from "../../lib/agent-chat/rewind.logic";
import { cn } from "../../lib/cn";
import {
  createViewerReads,
  fullOutputNotes,
  fullOutputText,
  fullOutputViewerCopy,
  readFullOutput,
  type FullOutputSource
} from "../../lib/agent-chat/full-output";
import { canLoadOlderHistory } from "../../lib/agent-chat/history.logic";
import { isDefaultThreadTitle } from "../../lib/session-kind";
import { isActiveChatTab, releaseActiveChatTab } from "../../lib/agent-chat-active-tab";
import { anotherLayerOwnsTheKeyboard } from "../attention/GlobalShortcutListener";
import { deriveThreadTitleSeed } from "../../lib/agent-chat/title.logic";
import {
  chatEscapeSequenceStep,
  chatEscapeTargetGate,
  resolveChatEscape,
  type EscapeTargetLike
} from "./escape-action";
import {
  NO_DRILL_IN_WATCH,
  nextDrillInReturn,
  revealClosesDrillIn,
  type DrillInWatch
} from "./drill-in-navigation";
import { proposedPlanTitle, shouldShowPlanFollowUpPrompt } from "../../lib/agent-chat/plan.logic";
import { useAppStore } from "../../store/app";
import { REGISTRY, type RegistryEntryDef } from "@orquester/registry";
import { isSessionProfileAgentId, SYSTEM_ACCOUNT_ID } from "@orquester/api";
import { resolveIdleCompaction } from "@orquester/config";
import { resumeCompactionOffer, resumeCompactionWakeAt } from "../../lib/agent-chat/resume-compaction.logic";
import { useSessionProfileList } from "../../lib/session-profiles/hooks";
import { agentForRefId } from "../right-rail/agent-profile/default-agent";
import { AgentDrillIn } from "./roster/AgentDrillIn";
import { DrillInErrorBoundary } from "./roster/DrillInErrorBoundary";
import {
  EMPTY_DRILL_IN_MEMORY,
  recallDrillIn,
  rememberDrillIn,
  type DrillInMemory,
  type DrillInMemoryEntry
} from "./roster/drill-in-memory";
import { AgentRoster } from "./roster/AgentRoster";
import { useShallow } from "zustand/react/shallow";
import { delegatedChildrenOf, delegateTabView, isDelegateLive } from "../../lib/agent-chat/delegates.logic";
import { rosterKindCounts } from "./roster/roster-summary";
import { EmptyThreadPanel } from "./EmptyThreadPanel";
import { ChatLoadingScreen } from "./ChatLoadingScreen";
import { useRegistry } from "../../hooks";
// boxes:
import { useProjectBox } from "../boxes/surfaces/box-data";
import { BOX_MANAGED_ACCOUNTS_NOTE, boxAccountOptions, boxChatGate } from "../boxes/surfaces/box-surfaces.logic";
import { BoxChatPanel, BoxComposerLock } from "../boxes/surfaces/BoxChatSurfaces";

/** Per-device: the roster folded to its summary line. */
const ROSTER_COLLAPSED_KEY = "orquester.chat.roster-collapsed";
import { ChatBannerDock } from "./banners/ChatBannerDock";
import type { SecretRequestAnswer } from "./banners/SecretRequestCard";
import { useSecretRequests } from "./banners/use-secret-requests";
import { useUsageLimitNotices } from "./banners/use-usage-limit-notices";
import { useScheduledPromptNotices } from "./banners/use-scheduled-prompt-notices";
import { markSecretRequestClosed } from "../../lib/agent-chat/secret-requests";
import { ChatComposer } from "./composer/ChatComposer";
import { DesktopFollowChip } from "../desktop/handoff/DesktopFollowChip";
import { ChatErrorBoundary } from "./ChatErrorBoundary";
import { FullOutputPane } from "./FullOutputPane";
import { ChatStatusLine } from "./status/ChatStatusLine";
import { GOAL_ACTION_TEXT, goalActions, goalActionsNote } from "./status/goal-chip";
import { ChatTimeline } from "./timeline/ChatTimeline";
import type { TimelineForkInput } from "./timeline/context";
import { ThreadLineageBar, type LineageNotice } from "./ThreadLineageBar";
import { ContinueInAgentDialog, type ContinueHandoffPreview } from "./ContinueInAgentDialog";
import { BusyAccountSwitchDialog, type BusyAccountSwitchWork } from "./BusyAccountSwitchDialog";
import {
  continueHandoffBudget,
  continueHandoffPreview,
  type ContinueHandoffTarget
} from "../../lib/agent-chat/continue-in.logic";
import { ThreadGoneNotice } from "./ThreadGoneNotice";
import {
  goneDisplay,
  GoneWatches,
  nextGoneWatch
} from "../../lib/agent-chat/status.logic";
import { defaultMergeBackText } from "../../lib/agent-chat/lineage.logic";
import { resolveMarkdownImageSource } from "./timeline/markdown/local-image";
import { TurnDiffModal, type TurnDiffRequest } from "./TurnDiffModal";
import {
  nextHeldTimeline,
  resolveThreadSwitchTimeline,
  threadSwitchDisplay,
  type HeldTimeline
} from "./thread-switch";
import type { AgentChatTimelineRow } from "../../lib/agent-chat/contracts";
import type { AgentChatViewProps, AgentRosterMainRow, ChatTimelineProps } from "./contracts";

/** Stable empty arrays, so a neutralised render never churns child props. */
const NO_APPROVALS: never[] = [];
/** Each live slice's gone watch, across its views' mounts. */
const goneWatches = new GoneWatches();
const NO_REQUEST_IDS: readonly string[] = [];
const NO_REWIND_TARGETS: readonly RewindTarget[] = [];

/** A fork's or a merge's refusal, in the daemon's words where it gave some. */
function lineageErrorText(error: unknown): string {
  if (error instanceof ApiError) return error.serverMessage ?? `the daemon answered ${error.status}.`;
  return error instanceof Error ? error.message : String(error);
}

/** Every row callback is a no-op while the paint hold is in effect (§7.1). */
const noop = (): void => {};

/**
 * Fire a §6.2 command from a `void`-returning UI callback.
 *
 * The store's `command()` sets `slice.errorBanner` and then **rethrows**, so
 * the user-visible half is already handled — but a bare `void` on a rejecting
 * promise is an `unhandledrejection`, which is noise in the console and a hard
 * failure in the web smoke test (it fails on any uncaught page error). The
 * banner carries the reason; this only stops the rejection escaping.
 */
function dispatch(run: () => Promise<unknown>): void {
  void run().catch(() => {
    /* surfaced by the thread's own error banner */
  });
}

/**
 * The read-only overlay for one row's whole output: its item's full,
 * unslimmed payload, or a streamed command's output as the host joins it
 * (`readFullOutput`). A turn diff has its own, shared with the right rail's
 * History (`TurnDiffModal`).
 */
interface ChatViewerState {
  kind: "output";
  title: string;
  loading: boolean;
  text?: string;
  /** What the read says of `text` (`fullOutputNotes`): so far, its head, or only part of it. */
  notes?: readonly string[];
  error?: string;
}

const NO_NOTES: readonly string[] = [];

/** The daemon's own message where it sent one, else a plain fallback. */
function errorText(error: unknown, fallback: string): string {
  return (error instanceof ApiError ? error.serverMessage : null) ?? fallback;
}

/**
 * The chat shell (spec §7.1).
 *
 * ```
 * ┌─ root (relative, flex col) ───────────────────────────────┐
 * │ ┌─ main area (relative, flex-1) ─────────────────────────┐│
 * │ │  timeline  ·  or the subagent drill-in                 ││
 * │ │ ┌ overlay (absolute, inset-x-0 bottom-0, z-20) ───────┐││
 * │ │ │  status line                                        │││
 * │ │ │  banner dock                                        │││
 * │ │ │  composer                                           │││
 * │ │ │  agent roster                                       │││
 * │ │ └─────────────────────────────────────────────────────┘││
 * │ └────────────────────────────────────────────────────────┘│
 * └───────────────────────────────────────────────────────────┘
 * ```
 *
 * **The composer is an overlay, not a flex child.** It lets the composer grow
 * without moving the messages behind it; the timeline instead reserves space
 * with a bottom inset equal to the overlay's measured height.
 * *T3: `apps/web/src/components/ChatView.tsx:9941-9988` — `contentInsetEndAdjustment`.*
 *
 * **The drill-in swaps only the main area.** The composer and roster stay
 * mounted, so the parent can be steered while watching a child (§7.6). One
 * drill-in mount per agent, opened from what this view remembers of that
 * agent — its disclosures, reading position and follow — in memory only,
 * never the thread's §7.2 LRU (`roster/drill-in-memory.ts`).
 *
 * **Placement note (deliberate difference from §7.1's wording).** The spec says
 * one `AgentChatView` instance serves every chat tab in a project. Orquester's
 * `MainView` keeps *every* tab mounted — that is what makes grid view work and
 * what stops a terminal from being torn down — so here each chat tab owns its
 * instance and switching tabs is show/hide, which is strictly better than a
 * shared instance for the property the rule exists to protect: a switch cannot
 * flash an empty timeline because the outgoing tab was never unmounted. The
 * paint hold is implemented anyway and does engage — on a reconnect
 * re-snapshot, and if this instance is ever handed a different `session.id`.
 */
// What the chat view reads off what a streamed delta replaces: each answers a
// value a delta leaves as it was, so the view does not re-render for one.
const selectHasRows = (state: AgentChatThreadState): boolean => state.rows.length > 0;
const selectHasEntries = (state: AgentChatThreadState): boolean => state.slice.entries.length > 0;
const selectApprovalEntries = (state: AgentChatThreadState): readonly ThreadItem[] | undefined =>
  state.slice.pending.approvals.length > 0 ? state.slice.entries : undefined;
/** The thread's first own prompt — the title's seed — or `undefined`. */
const selectFirstPrompt = (state: AgentChatThreadState): ThreadItem | undefined =>
  state.slice.entries.find(
    (item) => item.kind === "message" && item.role === "user" && item.agentId === undefined
  );
const selectRows = (state: AgentChatThreadState): AgentChatTimelineRow[] => state.rows;
/** The thread on screen is the device cache's unconfirmed copy (`fromDeviceCache`). */
const selectFromDeviceCache = (state: AgentChatThreadState): boolean => state.slice.fromDeviceCache === true;

interface LiveChatTimelineProps extends Omit<ChatTimelineProps, "sessionId" | "rows"> {
  /** The thread the view names; the timeline may still paint the held one (§7.1). */
  threadSessionId: string;
  loading: boolean;
  /** The §7.1 paint hold, kept current here as the rows render. */
  heldRef: React.MutableRefObject<HeldTimeline<AgentChatTimelineRow> | null>;
}

/**
 * The timeline with its own subscription to the thread's rows: a streamed
 * delta re-renders this and the streaming row, never the chat view around it
 * or its composer (T3's `ThreadTimeline`).
 */
// Adapted from T3 Code (MIT): apps/web/src/components/chat/ThreadTimeline.tsx
function LiveChatTimeline({ threadSessionId, loading, heldRef, ...timeline }: LiveChatTimelineProps): React.ReactElement {
  const rows = useAgentChatThreadSelector(threadSessionId, selectRows);
  const displayed = resolveThreadSwitchTimeline({
    sessionId: threadSessionId,
    rows,
    loading,
    held: heldRef.current
  });
  heldRef.current = nextHeldTimeline(heldRef.current, displayed);
  return (
    <ChatTimeline
      {...timeline}
      sessionId={displayed.displaySessionId}
      rows={displayed.rows as AgentChatTimelineRow[]}
    />
  );
}

/** A scheduled prompt's id, minted once per "Schedule" so a retried request schedules it once. */
function newScheduledPromptId(): string {
  const cryptoRef = (globalThis as { crypto?: { randomUUID?: () => string } }).crypto;
  if (cryptoRef?.randomUUID) return cryptoRef.randomUUID();
  return `sp-${Math.random().toString(36).slice(2)}-${Date.now().toString(36)}`;
}

export function AgentChatView({ session, projectPath, active }: AgentChatViewProps): JSX.Element {
  const sessionId = session.id;
  // The chrome's fields only — never `entries` or `rows`, which every streamed
  // delta replaces: the timeline reads its rows itself (`LiveChatTimeline`), and
  // the few facts read here off them come through narrow selectors below.
  const { slice, actions, activePlan, actionableProposedPlan, reverting, reveal } =
    useAgentChatThreadChrome(sessionId);
  const readThread = useAgentChatThreadReader(sessionId);
  // boxes: a chat of a box project (spec 2026-10-19 §9.3): its box's state can make the
  // transcript read-only (destroyed) or hold sends until setup is done (provisioning).
  const boxView = useProjectBox(projectPath || null);
  const boxBlockedReason = boxChatGate(boxView?.info, boxView?.setupStep ?? null).blockedReason;
  const pending = useAgentChatPending(sessionId);
  // `/compact` is offered only on a thread with something in it (§4.6.7).
  const hasEntries = useAgentChatThreadSelector(sessionId, selectHasEntries);
  // An approval card joins a request to the tool call it gates by the thread's
  // items (E2E E7): read only while one is up, so a reply that streams with no
  // card open re-renders nothing here.
  const approvalEntries = useAgentChatThreadSelector(sessionId, selectApprovalEntries);
  // The items an arrow key's prompt recall reads, at the keypress — read from
  // the store then, so neither this view nor the composer re-renders for every
  // streamed token.
  const readRecallItems = React.useCallback(() => readThread().slice.entries, [readThread]);
  // What the dock holds, as the composer needs it: a send over an approval
  // redirects the agent, one over a question answers it (§7.5). A request
  // already answered — here, in another tab, over the MCP — is neither: its
  // resolution is on its way, and a second answer would answer it twice.
  const provider = useProviderSnapshot(session.refId);
  const composerPendingRequests = React.useMemo<ComposerPendingRequests>(
    () =>
      composerPendingRequestsOf({
        ...pending,
        approvalFeedbackToSubagents: provider?.capabilities?.approvalFeedbackToSubagents === true
      }),
    [pending, provider?.capabilities?.approvalFeedbackToSubagents]
  );
  // The dock's in-flight lock-out covers an answer given elsewhere, too.
  const dockRespondingRequestIds = React.useMemo(
    () =>
      pending.answeredRequestIds.length === 0
        ? pending.respondingRequestIds
        : [...new Set([...pending.respondingRequestIds, ...pending.answeredRequestIds])],
    [pending]
  );
  const roster = useAgentChatRoster(sessionId);
  // The banner counts by kind, as the roster's footer does: the panel's
  // `liveCount` also counts running shells as agents.
  const rosterCounts = React.useMemo(() => rosterKindCounts(roster.agents), [roster.agents]);
  const status = useAgentChatStatus(sessionId);
  // An Agent Profile chat offers what ITS session loaded (else its profile's items), never the
  // provider's Global commands and skills; re-read as its session starts and turns end.
  const threadProfileId = slice.head?.profileId ?? null;
  const threadCatalog = useThreadCatalog(
    sessionId,
    threadProfileId,
    `${slice.sessionStatus ?? ""}:${slice.turnStatus ?? ""}`
  );
  const catalogProvider = React.useMemo(
    () => withThreadCatalog(provider, threadProfileId, threadCatalog),
    [provider, threadProfileId, threadCatalog]
  );
  const registry = useRegistry();
  // The skills a sent `$mention` re-chips against (§4.6.7): the ones the
  // composer offers for this thread's cwd — in the thread and in a drill-in.
  const skills = React.useMemo(() => timelineSkillNames(catalogProvider, session.cwd), [catalogProvider, session.cwd]);
  const agentAccounts = useAppStore((s) => s.agentAccounts);
  // The context meter's way to this agent's autocompact limits, where its model takes one.
  const threadModel = slice.head?.modelSelection.model;
  const changeAutoCompact = React.useMemo(() => {
    if (provider === null || autoCompactOf(provider.models.find((model) => model.slug === threadModel)) === null) return null;
    return () => useAppStore.getState().openSettings("chat", agentAdapterLabel(provider.id));
  }, [provider, threadModel]);
  const setPreferredModelSelection = useAppStore((s) => s.setPreferredModelSelection);
  const setPreferredRuntimeMode = useAppStore((s) => s.setPreferredRuntimeMode);
  const setPreferredAccount = useAppStore((s) => s.setPreferredAccount);
  const setPreferredProfile = useAppStore((s) => s.setPreferredProfile);
  // Spec 2026-11-14 §3: a pick on the account chip while the chat works opens
  // the warning (`busySwitchDialog`) instead of switching. Whether it works is
  // read off the gate below, at the pick, through this ref — the composer's
  // actions stay one memoised object.
  const accountPickOpensWarningRef = React.useRef(false);
  const [busySwitchDialog, setBusySwitchDialog] = React.useState<{
    accountId: string;
    error: string | null;
    /** What the dialog said when the user confirmed: kept while the stop changes it. */
    confirmed?: { work: BusyAccountSwitchWork; goal: "continuing" | "held" | null };
  } | null>(null);
  /** The account a confirmed busy switch is moving to, while its request is open. */
  const [busySwitchRequest, setBusySwitchRequest] = React.useState<string | null>(null);
  // What the composer's pickers change becomes this device's preference for
  // the agent, so the next chat opens the same way (model, effort, thinking,
  // fast mode, permission mode). The thread itself still gets the command.
  const composerActions = React.useMemo(
    () => ({
      ...actions,
      setMode: async (input: Parameters<typeof actions.setMode>[0]) => {
        await actions.setMode(input);
        if (input.modelSelection) setPreferredModelSelection(session.refId, input.modelSelection);
        if (input.runtimeMode) setPreferredRuntimeMode(session.refId, input.runtimeMode);
      },
      // §3.4: the account the user moved this thread to becomes this device's
      // preference for the agent, exactly as the model and mode picks do — but
      // only once the switch was accepted.
      setAccount: async (input: Parameters<typeof actions.setAccount>[0]) => {
        if (accountPickOpensWarningRef.current && input.whileBusy !== true) {
          setBusySwitchDialog({ accountId: input.accountId, error: null });
          return;
        }
        await actions.setAccount(input);
        setPreferredAccount(session.refId, input.accountId);
      },
      // Agent profiles §5.3: the profile picked here is remembered for the
      // agent like the account — once the switch was accepted. Picking what the
      // chat already runs (Global in a Global chat) switches nothing, but is
      // still the pick: it clears a remembered profile that no longer applies.
      setProfile: async (input: Parameters<typeof actions.setProfile>[0]) => {
        if (input.profileId === threadProfileId) {
          setPreferredProfile(session.refId, input.profileId);
          return;
        }
        await actions.setProfile(input);
        setPreferredProfile(session.refId, input.profileId);
      }
    }),
    [
      actions,
      threadProfileId,
      session.refId,
      setPreferredAccount,
      setPreferredProfile,
      setPreferredModelSelection,
      setPreferredRuntimeMode
    ]
  );
  const api = useApi();

  // --- the §7.1 paint hold -------------------------------------------------
  // The held rows are the timeline's (`LiveChatTimeline` keeps them current as
  // it renders); this view needs only whether its own thread has rows, which a
  // delta never changes.
  const heldRef = React.useRef<HeldTimeline<AgentChatTimelineRow> | null>(null);
  const loading = slice.connection !== "synchronized";
  const hasRows = useAgentChatThreadSelector(sessionId, selectHasRows);
  const { paintOnly } = threadSwitchDisplay({ sessionId, hasRows, loading, held: heldRef.current });
  // The device cache's copy of the thread, not yet confirmed by the host
  // (`fromDeviceCache`): shown, but nothing that rewrites, forks or stops the
  // conversation acts on what may be hours old. The store refuses them too.
  const deviceCopy = useAgentChatThreadSelector(sessionId, selectFromDeviceCache);

  // --- `request_secret` cards (design 2026-10-14 §5) ------------------------
  // Daemon-owned and memory-only; the value goes from the card to the answer
  // route and nowhere else on this side.
  const secretRequests = useSecretRequests(sessionId);
  // An answer the agent had stopped waiting for was discarded: say so, since
  // the card itself is gone.
  const [secretNotice, setSecretNotice] = React.useState<string | null>(null);
  const answerSecret = React.useCallback(
    async (requestId: string, answer: SecretRequestAnswer): Promise<void> => {
      const name = secretRequests.find((request) => request.requestId === requestId)?.name ?? "the secret";
      let outcome: string;
      try {
        outcome = (await api.answerSecretRequest(sessionId, requestId, answer)).outcome;
      } catch (error) {
        if (error instanceof ApiError && (error.status === 404 || error.status === 409)) {
          // 404: already answered elsewhere, or ended with its turn. 409: the
          // agent stopped waiting before the answer reached it. Nothing was sent.
          markSecretRequestClosed(sessionId, requestId);
          if (error.status === 409) {
            setSecretNotice(`Your answer for ${name} was not delivered: the agent had stopped waiting.`);
          }
          return;
        }
        throw error instanceof ApiError ? error.status : null;
      }
      setSecretNotice(
        outcome === "unconfirmed"
          ? `Your answer for ${name} reached the agent's request, but its delivery could not be confirmed: the agent may not have received it.`
          : null
      );
      markSecretRequestClosed(sessionId, requestId);
    },
    [api, secretRequests, sessionId]
  );
  const secretNotices = React.useMemo(
    () =>
      secretNotice === null
        ? undefined
        : [
            {
              id: `secret-notice:${sessionId}`,
              variant: "warning" as const,
              title: "Secret request",
              description: secretNotice,
              onDismiss: () => setSecretNotice(null)
            }
          ],
    [secretNotice, sessionId]
  );
  // Usage-limit recovery: the limited chat's banner and the "switched account" notice, both off
  // the session summary the daemon keeps current.
  const usageLimitNotices = useUsageLimitNotices({ session, api, accounts: agentAccounts?.accounts });
  // Scheduled prompts: the daemon sends each at its time; "Edit" takes one back into the composer.
  const editScheduledPrompt = React.useCallback(
    (prompt: ScheduledPrompt) => {
      flushSync(() =>
        actions.returnToComposer({ text: prompt.input, attachments: prompt.attachments ?? [], context: prompt.context ?? [] })
      );
      focusComposer(sessionId);
    },
    [actions, sessionId]
  );
  const scheduledPromptNotices = useScheduledPromptNotices({ session, api, onEdit: editScheduledPrompt });
  const scheduleTurn = React.useCallback(
    async (turn: ScheduledPromptTurn & { sendAt: Date }) => {
      const { sendAt, ...rest } = turn;
      try {
        await api.createScheduledPrompt(sessionId, { ...rest, id: newScheduledPromptId(), sendAt: sendAt.toISOString() });
      } catch (error) {
        throw new Error(
          (error instanceof ApiError ? error.serverMessage : null) ?? "The prompt could not be scheduled. Try again."
        );
      }
    },
    [api, sessionId]
  );
  const dockNotices = React.useMemo(() => {
    const own = [...scheduledPromptNotices, ...usageLimitNotices];
    return own.length === 0 ? secretNotices : [...own, ...(secretNotices ?? [])];
  }, [scheduledPromptNotices, secretNotices, usageLimitNotices]);

  // --- the composer overlay's published height -----------------------------
  const [overlay, setOverlay] = React.useState<HTMLDivElement | null>(null);
  const [overlayHeight, setOverlayHeight] = React.useState(0);
  const [composerHeight, setComposerHeight] = React.useState(0);
  React.useEffect(() => {
    if (!overlay) {
      return;
    }
    const publish = () => setOverlayHeight(Math.ceil(overlay.getBoundingClientRect().height));
    publish();
    // A composer grows with its draft and the dock grows with a banner, so the
    // inset is measured rather than derived: one observer covers all of it.
    const observer = new ResizeObserver(publish);
    observer.observe(overlay);
    return () => observer.disconnect();
  }, [overlay]);
  // The composer publishes its own height too (§7.4's contract). It is the
  // floor rather than the value: a mid-layout measurement can read the overlay
  // before the banner above the composer has laid out.
  // boxes: while a box holds sends the composer is not mounted, so its last height is stale.
  const bottomInset = Math.max(overlayHeight, boxBlockedReason === null ? composerHeight : 0);

  // --- the subagent drill-in (§7.6) ----------------------------------------
  const [drillInAgentId, setDrillInAgentId] = React.useState<string | null>(null);
  const closeDrillIn = React.useCallback(() => setDrillInAgentId(null), []);
  // What each agent's drill-in was left as — its disclosures, reading
  // position and follow — so re-opening an agent (Back, an auto-return, a
  // switch to another agent and back) returns to where the reader was. In
  // memory only, never the thread's §7.2 LRU, bounded to the agents most
  // recently opened (`drill-in-memory.ts`).
  const drillInMemory = React.useRef<DrillInMemory>(EMPTY_DRILL_IN_MEMORY);
  const rememberDrillInAgent = React.useCallback((agentId: string, entry: DrillInMemoryEntry) => {
    drillInMemory.current = rememberDrillIn(drillInMemory.current, agentId, entry);
  }, []);
  // A drill-in belongs to one thread; carrying it across a switch would open a
  // stranger's agent. The hold is exactly the window where that could happen.
  // Its memory is the thread's too.
  React.useEffect(() => {
    setDrillInAgentId(null);
    drillInMemory.current = EMPTY_DRILL_IN_MEMORY;
  }, [sessionId]);
  // Auto-return: an agent that SETTLES (finishes, fails, is stopped) while its
  // drill-in is open hands the view back to the thread — the parent is where
  // the result lands. Per agent: only an agent seen at work in this opening
  // of its drill-in does it, so an agent opened already finished stays open,
  // and only while the reader follows its end — a reader who scrolled up is
  // reading, and stays (`nextDrillInReturn`). The follow flag is the one the
  // drill-in reported into its memory.
  const drilledStatus = drillInAgentId
    ? (roster.agents.find((agent) => agent.id === drillInAgentId)?.status ?? null)
    : null;
  const drillInWatch = React.useRef<DrillInWatch>(NO_DRILL_IN_WATCH);
  React.useEffect(() => {
    const following =
      drillInAgentId === null ? true : (recallDrillIn(drillInMemory.current, drillInAgentId)?.follow ?? true);
    const next = nextDrillInReturn(drillInWatch.current, {
      agentId: drillInAgentId,
      status: drilledStatus,
      following
    });
    drillInWatch.current = next.watch;
    if (next.returnToMain) {
      setDrillInAgentId(null);
    }
  }, [drillInAgentId, drilledStatus]);
  // A palette search hit lands in the thread's timeline, which is not mounted
  // while a child is open: a NEW reveal closes the drill-in, and the thread's
  // timeline takes it at once instead of minutes later on Back.
  const revealNonce = reveal?.nonce ?? null;
  const seenRevealNonce = React.useRef(revealNonce);
  React.useEffect(() => {
    if (revealClosesDrillIn(seenRevealNonce.current, revealNonce)) {
      setDrillInAgentId(null);
    }
    seenRevealNonce.current = revealNonce;
  }, [revealNonce]);
  // The child's rows and its roster row come from `useAgentChatDrillIn`, which
  // AgentDrillIn calls itself: one projection of the agent off this thread's
  // slice, and the one its timeline renders.

  // --- roster collapse state (§7.6) ----------------------------------------
  const [rosterExpanded, setRosterExpanded] = React.useState(false);
  // Folded roster: one summary line instead of the rows. Per device — it is
  // how this person likes the space split, not thread state.
  const [rosterCollapsed, setRosterCollapsed] = React.useState<boolean>(() => {
    try {
      return localStorage.getItem(ROSTER_COLLAPSED_KEY) === "1";
    } catch {
      return false;
    }
  });
  const updateRosterCollapsed = React.useCallback((collapsed: boolean) => {
    setRosterCollapsed(collapsed);
    try {
      localStorage.setItem(ROSTER_COLLAPSED_KEY, collapsed ? "1" : "0");
    } catch {
      /* storage unavailable */
    }
  }, []);
  React.useEffect(() => setRosterExpanded(false), [sessionId]);

  // --- the remembered reading position (§7.2) ------------------------------
  // Straight through to the store's 100-entry LRU: the timeline publishes the
  // four scroll fields, the store keeps the disclosures beside them, and
  // `slice.scroll` is what a remount reads back.
  const rememberScrollPosition = actions.rememberScroll;
  const scrollPosition = slice.scroll;

  // --- deliveries into the composer draft (§7.4) ---------------------------
  // A browser element pick and a session upload both end in this thread's
  // draft, never in a pane. They are queued by session id because the
  // delivering surface (a sheet over the browser tab, a drop handler on the
  // shell) cannot hold a handle to a composer it does not render; the shell
  // drains the queue and hands each one to W13's composer bridge.
  React.useEffect(() => {
    const apply = (delivery: ComposerDelivery) => {
      // Attachments become real chips: they are already uploaded, so the
      // composer stages them exactly like a picked file. Only the ones it
      // refuses (the attachment limit, the turn's size bounds, or no
      // composer mounted yet) fall back to their path in the draft text —
      // a visible path beats a file that silently disappears.
      const unstaged = delivery.attachments.filter(
        (attachment) => !stageComposerAttachment(sessionId, attachment)
      );
      const text = composerTextForDelivery({ ...delivery, attachments: unstaged });
      if (text.length > 0) {
        insertComposerText(sessionId, text, "append");
      }
    };
    for (const delivery of takeComposerDeliveries(sessionId)) {
      apply(delivery);
    }
    return subscribeComposerInbox(sessionId, apply);
  }, [sessionId]);

  // A closed tab keeps nothing (§7.2), and an undelivered element-pick payload
  // for a tab that no longer exists must not linger in the inbox. A tab that
  // was the visible one also gives the keyboard back, so no unmounted thread
  // keeps a claim the shell will never correct.
  React.useEffect(
    () => () => {
      clearComposerInbox(sessionId);
      releaseActiveChatTab(sessionId);
    },
    [sessionId]
  );

  // The timeline's row context carries these, so a fresh function per render
  // would hand every row a new context — and re-render the whole timeline —
  // whenever this view re-renders (a roster tick, a status change).
  const sendQueuedNow = React.useCallback(
    (queuedId: string) => dispatch(() => actions.sendQueuedNow(queuedId)),
    [actions]
  );
  const backgroundTool = React.useCallback(
    (toolUseId: string) => dispatch(() => actions.backgroundTool({ toolUseId })),
    [actions]
  );

  // --- a queued message returned to the composer (§7.4) --------------------
  // Every other insert from outside the composer places the caret and leaves
  // focus where it is. "Cancel and return to the composer" is the user asking
  // to edit that message, so here the composer takes focus, at the end of the
  // returned text. The store's action does the insert (`appendToDraft`: the
  // text into the draft, the attachments back as chips); this adds only the
  // explicit `focusComposer`. `flushSync` first: `focusAtEnd` measures the
  // textarea's value, and the returned text must already be in it.
  const returnQueuedToComposer = React.useCallback(
    (queuedId: string) => {
      flushSync(() => actions.returnQueuedToComposer(queuedId));
      focusComposer(sessionId);
    },
    [actions, sessionId]
  );

  // --- the client-seeded thread title (§7.7) -------------------------------
  // There is no title-generation service and none is introduced: the client
  // seeds the title from the first message and writes it through the ordinary
  // rename `PUT`, which appends `thread.meta-updated`. The host may improve it
  // later, but only while the title is still exactly the seed or the default,
  // so a manual rename is never clobbered — and the same rule applies here:
  // once per thread, and only over a title nobody has chosen.
  const seededRef = React.useRef<string | null>(null);
  const first = useAgentChatThreadSelector(sessionId, selectFirstPrompt);
  React.useEffect(() => {
    if (seededRef.current === sessionId) {
      return;
    }
    if (!first || first.kind !== "message") {
      return;
    }
    seededRef.current = sessionId;
    if (!isDefaultThreadTitle(session.title, session.refId)) {
      return;
    }
    const seed = deriveThreadTitleSeed({
      text: first.text,
      attachments: first.attachments,
      context: first.context
    });
    if (seed && seed !== session.title) {
      // `seed: true`: this is the shell's own first-message title, not a
      // rename the user typed, so the host leaves it replaceable by a provider
      // retitle (§7.7). Sending it as a plain rename marked every real thread
      // manually-renamed and no provider name could ever land.
      dispatch(() => useAppStore.getState().renameTab(sessionId, seed, { seed: true }));
    }
  }, [sessionId, first, session.title, session.refId]);

  const turnActive = slice.turnStatus !== null && !SETTLED_TURN_STATES.has(slice.turnStatus);

  // --- "Rewind to here" and the Esc-Esc picker (§5.5) ----------------------
  // Two surfaces, one list: the per-row button reads `revertTurnCount` off
  // the rows the timeline renders, and the composer's picker gets the SAME
  // rows projected into targets, so the two can never disagree about what is
  // rewindable. A rewind is conversation only — files are never touched — and
  // `rewindTo` hands the message back to the composer for editing.
  const canRevert =
    !paintOnly && !deviceCopy && provider?.capabilities?.supportsConversationRollback !== false;
  const startedTurnCount = React.useMemo(() => startedTurns(slice.turns).length, [slice.turns]);
  // Read off the store's rows, and the same list by identity while a delta
  // leaves it as it was, so the composer's footer does not re-render with it.
  const [rewindTargetsOf] = React.useState(createRewindTargetsMemo);
  const rewindTargets = useAgentChatThreadSelector(
    sessionId,
    React.useCallback(
      (state: AgentChatThreadState) =>
        paintOnly || !canRevert ? NO_REWIND_TARGETS : rewindTargetsOf(state.rows, state.slice.turns),
      [canRevert, paintOnly, rewindTargetsOf]
    )
  );
  // A composer send of this thread still on its way (§7.4) — whichever
  // composer sent it, one a project switch unmounted included. The row
  // button, the picker, Esc Esc and the account chip all read this one
  // registry, so they can never disagree with the composer's "Sending".
  const sending = useComposerSending(sessionId);
  // The row button waits while a turn runs (the host refuses a rewind mid-
  // turn), a revert is already rewriting the history it points at (§7.5), or
  // a send is on its way — a turn about to start against that history.
  const revertBusy = !paintOnly && (turnActive || reverting || sending);
  // The picker's own gate, shared with its button and the composer's Esc Esc,
  // so the shell's double press never "opens" a picker that is disabled.
  const rewindAvailable =
    !paintOnly &&
    rewindPickerEnabled({
      targetCount: rewindTargets.length,
      isTurnActive: turnActive,
      reverting,
      hasPendingRequest: pending.totalCount > 0,
      isSending: sending
    });
  const rewindTo = React.useCallback(
    (input: { messageId: string; targetTurnCount: number }) =>
      dispatch(() =>
        actions.rewindTo({ messageId: input.messageId, targetTurnCount: input.targetTurnCount })
      ),
    [actions]
  );
  const rewindToTarget = React.useCallback(
    (target: RewindTarget) =>
      rewindTo({ messageId: target.messageId, targetTurnCount: target.targetTurnCount }),
    [rewindTo]
  );

  // --- thread lineage (spec 2026-10-14 §6) ----------------------------------
  // "Fork from here" opens the fork as a new tab of this project (the store
  // switches to it); a fork taken before a prompt gets that prompt back as its
  // draft, to send differently. A refusal — a reply still being written, a
  // host that needs its update — is said in the lineage bar, as is a merge's
  // outcome. Parent and children are read off the tab records.
  const projectSessions = useAppStore((s) => s.sessions);
  const forkChatTab = useAppStore((s) => s.forkChatTab);
  const activateTab = useAppStore((s) => s.activateTab);
  const closeTab = useAppStore((s) => s.closeTab);
  // The host holds no such thread (its stream said THREAD_NOT_FOUND). A tab whose record is,
  // or just was, `chatPending` is only being created — a grid cell opens its stream on
  // `session.created` — and shows as starting; it connects again once its record says the
  // host has the thread. Otherwise the tab says the chat is gone and offers to close; a change
  // to its record (a fork the daemon confirmed later) is still worth one more look.
  const gone = slice.connection === "gone";
  const chatPending = session.chatPending === true;
  const retryStream = actions.retryStream;
  // Kept with the slice, not the view: a view remounted within the slice's dispose grace
  // carries on from what the last one saw (a record that stopped being pending, or changed,
  // while no view watched still gets its one look).
  const goneWatch = goneWatches.watchFor(actions, { pending: chatPending, record: session });
  const goneShown = goneDisplay({ gone, pending: chatPending, record: session, watch: goneWatch }) === "gone";
  React.useEffect(() => {
    const next = nextGoneWatch(goneWatches.watchFor(actions, { pending: chatPending, record: session }), {
      connection: slice.connection,
      pending: chatPending,
      record: session
    });
    goneWatches.remember(actions, next.watch);
    if (next.retry) retryStream();
  }, [slice.connection, chatPending, session, retryStream, actions]);
  const [lineageNotice, setLineageNotice] = React.useState<LineageNotice | null>(null);
  React.useEffect(() => setLineageNotice(null), [sessionId]);
  // One fork at a time from this view: a second click while the first is on
  // its way is dropped, never a second tab.
  const forkInFlight = React.useRef(false);
  const forkFrom = React.useCallback(
    (input: TimelineForkInput): Promise<void> => {
      if (forkInFlight.current) return Promise.resolve();
      forkInFlight.current = true;
      setLineageNotice(null);
      return forkChatTab(sessionId, {
        messageId: input.messageId,
        ...(input.turnId !== null ? { turnId: input.turnId } : {}),
        role: input.role
      })
        .then((result) => {
          if (input.role === "user" && input.text.trim().length > 0) {
            deliverToComposerDraft(result.session.id, { text: input.text, attachments: [] });
          }
        })
        .catch((error: unknown) => {
          setLineageNotice({ tone: "error", text: `Could not fork: ${lineageErrorText(error)}` });
        })
        .finally(() => {
          forkInFlight.current = false;
        });
    },
    [forkChatTab, sessionId]
  );
  const mergeBack = React.useCallback(
    async (text: string) => {
      setLineageNotice(null);
      try {
        const result = await api.mergeBackSession(sessionId, { text });
        const parentTitle =
          useAppStore.getState().sessions.find((s) => s.id === result.parentSessionId)?.title ??
          "the original chat";
        setLineageNotice({
          tone: "info",
          text:
            result.delivery === "sent"
              ? `Sent to “${parentTitle}”.`
              : `Queued: “${parentTitle}” is busy, and gets it once it is idle.`
        });
      } catch (error) {
        setLineageNotice({ tone: "error", text: `Could not merge back: ${lineageErrorText(error)}` });
        throw error;
      }
    },
    [api, sessionId]
  );
  const actOnMerge = React.useCallback(
    async (mergeId: string, action: "deliver" | "discard") => {
      setLineageNotice(null);
      try {
        const result = await api.mergeBackAction(sessionId, mergeId, { action });
        setLineageNotice({ tone: "info", text: result.outcome === "sent" ? "Delivered." : "Discarded." });
      } catch (error) {
        setLineageNotice({
          tone: "error",
          text: `Could not ${action === "deliver" ? "deliver" : "discard"} the message. ${lineageErrorText(error)}`
        });
        throw error;
      }
    },
    [api, sessionId]
  );
  // Read when the merge composer opens, never per streamed token.
  const readMergeText = React.useCallback(() => {
    const thread = readThread().slice;
    return defaultMergeBackText(thread.entries, messageStreamingContext(thread));
  }, [readThread]);

  // --- older history and the palette's reveal (design 2026-09-23) ----------
  // The "Load older turns" row pages the indexed log in ABOVE the window; the
  // rows it brings are already in `rows` (the store merges them), so this is
  // only the door and its state. A failure lands on the row in words — the
  // action never rejects — and a search hit's reveal scrolls a row into view.
  const historyHasOlder = !paintOnly && canLoadOlderHistory(slice.history);

  // --- "Continue in another agent…" (thread lineage §6) ---------------------
  // From a message (beside "Fork from here") or the whole thread (the tab's menu): the picker
  // forks onto the agent, model and account chosen — natively for the same agent and account,
  // else as a budgeted transcript handoff — and the store opens the new tab.
  const [continueFrom, setContinueFrom] = React.useState<{ input: TimelineForkInput | null } | null>(null);
  React.useEffect(() => setContinueFrom(null), [sessionId]);
  // The picker is portaled over the whole window: leaving this tab closes it, as the popovers do.
  React.useEffect(() => {
    if (active === false) setContinueFrom(null);
  }, [active]);
  const openContinueIn = React.useCallback((input: TimelineForkInput) => setContinueFrom({ input }), []);
  const continueInRequest = useAppStore((s) => s.continueInRequest);
  const clearContinueInRequest = useAppStore((s) => s.clearContinueInRequest);
  React.useEffect(() => {
    // A request for a device copy waits until the host has confirmed it.
    if (paintOnly || deviceCopy || continueInRequest?.sessionId !== sessionId) return;
    clearContinueInRequest();
    setContinueFrom({ input: null });
  }, [continueInRequest, sessionId, paintOnly, deviceCopy, clearContinueInRequest]);
  const continueTarget = React.useMemo(
    () =>
      continueFrom?.input
        ? {
            messageId: continueFrom.input.messageId,
            ...(continueFrom.input.turnId !== null ? { turnId: continueFrom.input.turnId } : {}),
            role: continueFrom.input.role
          }
        : {},
    [continueFrom]
  );
  // Counted for the agent and model the picker names: the handoff's budget is the target model's.
  const continuePreviewFor = React.useCallback(
    (handoff: ContinueHandoffTarget): ContinueHandoffPreview => {
      const state = { turns: slice.turns, items: readThread().slice.entries };
      const budgetBytes = continueHandoffBudget(state, slice.head?.modelSelection ?? null, handoff);
      return { budgetBytes, preview: continueFrom ? continueHandoffPreview(state, continueTarget, budgetBytes) : null };
    },
    [continueFrom, continueTarget, slice.turns, readThread, slice.head?.modelSelection]
  );
  const continueIn = React.useCallback(
    async (fields: Pick<ForkSessionRequest, "refId" | "accountId" | "modelSelection">): Promise<void> => {
      const input = continueFrom?.input ?? null;
      setLineageNotice(null);
      const result = await forkChatTab(sessionId, { ...continueTarget, ...fields });
      if (input?.role === "user" && input.text.trim().length > 0) {
        deliverToComposerDraft(result.session.id, { text: input.text, attachments: [] });
      }
      activateTab(result.session.id);
    },
    [continueFrom, continueTarget, forkChatTab, sessionId, activateTab]
  );
  const continueSource = React.useMemo(
    () => ({
      refId: session.refId,
      adapter: provider?.id ?? null,
      accountId: slice.head?.accountId ?? session.accountId ?? "",
      modelSelection: slice.head?.modelSelection ?? null,
      title: session.title
    }),
    [session.refId, session.accountId, session.title, provider?.id, slice.head?.accountId, slice.head?.modelSelection]
  );
  const loadOlderHistory = React.useCallback(
    () => dispatch(() => actions.loadOlderHistory()),
    [actions]
  );

  // --- the plan-ready decision (§7.3, §7.5) --------------------------------
  // The "Plan ready" banner deliberately carries no buttons: the decision is
  // the composer's primary action, which becomes Implement on an empty draft
  // and Refine once the user types. Handing the composer the proposal is what
  // makes that switch happen — without it the banner is a dead end and the
  // thread can never leave plan mode.
  //
  // The thread-side half of §7.4's gate lives here (nothing pending, still in
  // plan mode, the turn has settled); the last term — an empty attachment tray
  // — is the composer's, because the draft is state inside it. It publishes
  // the count back (`onDraftAttachmentCountChange`) so the **docked banner**,
  // which lives up here, obeys the same rule as the primary action: staging a
  // file while a plan is proposed must not leave a "Plan ready" banner over a
  // composer whose only button is Send.
  const [composerAttachments, setComposerAttachments] = React.useState(0);
  const planFollowUp =
    !paintOnly &&
    shouldShowPlanFollowUpPrompt({
      pendingUserInputCount: pending.userInputs.length,
      interactionMode: slice.interactionMode,
      latestTurnSettled: !turnActive,
      hasActionableProposedPlan: actionableProposedPlan !== null,
      hasComposerAttachments: composerAttachments > 0
    })
      ? actionableProposedPlan
      : null;

  // --- Escape, for the whole visible tab (§7.4, §7.6) ----------------------
  // Escape leaves the drill-in and, failing that, interrupts a running turn.
  // Both are advertised by the shared keybinding table, and both used to work
  // only while focus happened to be inside the chat subtree: click a tool row
  // to expand it and `document.activeElement` becomes `<body>`, after which a
  // React handler on our root never fires again. So it is a `window` listener.
  //
  // **Escape is shared with the composer by SCOPE, never by order.** Two
  // capture-phase `window` listeners exist for this key and exactly one may
  // act: two on the same node cannot be ordered — a listener whose effect deps
  // change (the composer's include `queue`) re-registers and moves to the back
  // of the list — so whichever ran first won, which meant two interrupts when
  // both fired and a stopped turn instead of a closed drill-in when the
  // composer went first. This one therefore owns every Escape whose target is
  // OUTSIDE the composer shell, and the composer's `composerOwnsEscape` owns
  // the inside; that is why `insideComposer` is one of the gates below, and
  // why both sides also bail on `defaultPrevented`.
  //
  // Every rule lives in `resolveChatEscape`, which is pure and tested; this
  // keeps only the three lines that touch the event.
  //
  // **An open layer comes first.** Being first on `window` also puts this
  // ahead of every layer's own Escape listener — this thread's output viewer
  // and context meter, a composer popover, any modal, sheet or menu — and it
  // stops the event when it acts, so it must stand down while one is up or the
  // layer never sees its key: the first Escape under the viewer used to stop
  // the turn, or leave the drill-in behind it. `anotherLayerOwnsTheKeyboard()`
  // is the one set (`lib/open-layers.ts`); the composer's arms read it too.
  // A held Escape is one press — its auto-repeat does nothing at all — so a
  // hold whose first keydown a layer took cannot go on to stop the turn. And
  // an Escape typed into a field that is not this chat's (the tab strip's
  // rename box, the sidebar's name field) is that field's: being first here
  // used to mean the rename never cancelled and the turn stopped instead.
  //
  // **The idle Escape is the CLI's double press** (§5.5): with nothing to
  // leave and nothing to stop, two Escapes in a row outside the composer open
  // the composer's rewind picker — the textarea counts its own Escapes the
  // same way, on its own sequence, so one press can never advance both. What
  // counts as a press (only an idle Escape; anything else starts over) is
  // `chatEscapeSequenceStep`, pure and tested beside the rest.
  const escapeState = React.useRef({ drillInAgentId, turnActive, rewindAvailable });
  escapeState.current = { drillInAgentId, turnActive, rewindAvailable };
  const escapeSequenceRef = React.useRef<EscapeSequence | null>(null);
  if (escapeSequenceRef.current === null) escapeSequenceRef.current = createEscapeSequence();
  React.useEffect(() => {
    if (!active) {
      return;
    }
    const sequence = escapeSequenceRef.current;
    // A tab coming back into view starts a fresh count.
    sequence?.reset();
    const onKeyDown = (event: KeyboardEvent) => {
      const state = escapeState.current;
      const gate = {
        key: event.key,
        defaultPrevented: event.defaultPrevented,
        isActiveTab: isActiveChatTab(sessionId),
        blockingLayerOpen: anotherLayerOwnsTheKeyboard(),
        // Where it landed: this thread's composer, or a field that is not this
        // chat's — the rename box in the tab strip, a terminal, another grid
        // cell's composer — whose key it is.
        ...chatEscapeTargetGate(event.target as EscapeTargetLike | null, sessionId),
        drillInOpen: state.drillInAgentId !== null,
        turnActive: state.turnActive,
        repeat: event.repeat
      };
      const step = chatEscapeSequenceStep(gate);
      if (step === "reset") {
        sequence?.reset();
      }
      const action = resolveChatEscape({
        ...gate,
        secondPress: step === "press" && sequence?.press(Date.now()) === true,
        rewindAvailable: state.rewindAvailable
      });
      if (action === "ignore") {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      if (action === "close-drill-in") {
        setDrillInAgentId(null);
        return;
      }
      if (action === "rewind") {
        // The same door the keybinding handler uses: the composer un-collapses,
        // focuses, and clicks the control carrying the `rewind` token.
        openComposerControl(sessionId, "rewind");
        return;
      }
      void actions.interrupt().catch(() => {
        // The thread's own error banner already carries the reason.
      });
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [active, sessionId, actions]);

  // §3.4's account chip. The HEAD is the authority — the host records the
  // switch there first — with the tab summary as the fallback for a thread
  // whose snapshot has not landed yet.
  const threadAccountId = slice.head?.accountId ?? session.accountId ?? "";
  // Idle compaction's "When you return": offer to compact a large Claude chat whose prompt cache
  // expired, re-read at the expiry itself so the chip appears without another event.
  const agentPrefs = useAppStore((state) => state.appConfig.agents);
  const promptCacheExpiresAt = slice.contextWindow?.promptCacheExpiresAt ?? null;
  const [, setCacheExpiredTick] = React.useState(0);
  React.useEffect(() => {
    const wakeAt = resumeCompactionWakeAt(promptCacheExpiresAt, Date.now());
    if (wakeAt === null) return;
    const timer = setTimeout(() => setCacheExpiredTick((tick) => tick + 1), wakeAt - Date.now());
    return () => clearTimeout(timer);
  }, [promptCacheExpiresAt]);
  const resumeCompactionTokens = paintOnly
    ? null
    : resumeCompactionOffer({
        adapter: provider?.id,
        mode: resolveIdleCompaction(agentPrefs, threadAccountId || SYSTEM_ACCOUNT_ID),
        usedTokens: slice.contextWindow?.usedTokens ?? null,
        promptCacheExpiresAt,
        busy: turnActive || sending || pending.totalCount > 0 || slice.queue.length > 0,
        nowMs: Date.now()
      });
  // OpenCode runs one server per project under its own identity (§3.2), so
  // there is nothing to pick: the chip stays the label it always was.
  // Memoised, like every prop the composer gets: it is a `React.memo` and
  // re-renders only when what it shows changes.
  const accountSwitchable = chatAccountSwitchSupported({
    refId: session.refId,
    adapterId: provider?.id
  });
  const isBoxChat = boxView !== null;
  const accountOptions = React.useMemo(
    () =>
      accountSwitchable
        ? // boxes: a box chat runs under a managed account only (spec 2026-10-19 §17.16).
          boxAccountOptions(
            buildChatAccountOptions({
              refId: session.refId,
              accounts: agentAccounts?.accounts,
              shortLabel: shortAccountLabel
            }),
            isBoxChat
          )
        : undefined,
    [accountSwitchable, session.refId, agentAccounts?.accounts, isBoxChat]
  );
  // A thread on the system identity showed no chip before the picker existed;
  // it shows one now, because "System" is a choice the user can move off.
  const accountLabel =
    accountOptions !== undefined || session.accountId
      ? chatAccountLabel({
          accountId: threadAccountId,
          accounts: agentAccounts?.accounts,
          shortLabel: shortAccountLabel
        })
      : null;
  // The goal the status-line chip renders (goals §8.2).
  const threadGoal = paintOnly ? null : slice.goal;
  // Goals §5.7: a deploy's drain paused the goal between two of its turns and
  // the next host resumes it — the fold reads `paused`, the tab reads working.
  // The goal chip says so rather than showing the user's pause (its actions
  // stay a paused goal's, Resume and Clear, since the user wins), and the
  // account chip names the hold rather than asking for a pause it has had.
  const goalHeldForUpdate = isGoalHeldForUpdate({
    goal: threadGoal,
    summaryGoal: session.goal,
    goalHeldForHandover: slice.head?.goalHeldForHandover === true
  });
  // Spec 2026-11-14 §3: the daemon's busy switch, read field-wise off the tab
  // summary. The thread's queue holds while it stands (the daemon refuses its
  // turns), told here because the store does not see summaries.
  const inFlightSwitch = busySwitchInFlight(session.accountSwitch);
  const switchReported = inFlightSwitch !== null;
  React.useEffect(() => {
    actions.setAccountSwitchInFlight(switchReported);
  }, [actions, switchReported]);
  // Goals §5.5: a goal the provider keeps working on by itself (Codex) holds
  // the switch — its next turn would start under the old account and die on
  // the restart — and the chip says to pause it rather than to wait. Only
  // while it IS continuing: the host's verdict on the tab summary when there
  // is one, else a coarser form of the host's predicate (`isGoalContinuing`).
  // A stopped or errored session may switch, except one whose resume mark is
  // still pending (after a handover it may read `stopped` or `error`), which
  // reads as continuing — and so does a goal a deploy holds (§5.7), whose
  // mark the head carries on a snapshot.
  const accountSwitchState = {
    isTurnActive: turnActive,
    hasPendingRequest: pending.totalCount > 0,
    queuedCount: slice.queue.length,
    reverting,
    connection: slice.connection,
    backgroundLive: session.backgroundLiveness != null,
    isSending: sending,
    goalContinuing: isGoalContinuing({
      summaryGoal: session.goal,
      goal: slice.goal,
      support: provider?.capabilities?.goals,
      sessionStatus: slice.sessionStatus,
      resumeGoalAfterRestart: slice.head?.resumeGoalAfterRestart === true,
      goalHeldForHandover: slice.head?.goalHeldForHandover === true
    }),
    // A held goal is paused already: the chip names the hold, in the host's
    // words, as the goal chip reads it.
    goalHeldForUpdate,
    // The host refuses a switch for a running compaction first (and the chip
    // then names it, as the host would).
    compacting: status.isCompacting,
    // The host refuses a starting session, busy switch or not.
    sessionStarting: slice.sessionStatus === "starting",
    // Spec 2026-11-14 §3: a busy switch in flight closes both chips — the
    // daemon's, from the tab summary, or this client's request still open.
    busySwitchInFlight: inFlightSwitch !== null || busySwitchRequest !== null
  };
  // The account chip: idle switches at once, busy opens the warning, a busy
  // switch in flight reads "Switching…", and what the host refuses even with
  // `whileBusy` keeps today's closed chip and words.
  const accountGate = paintOnly
    ? ({ kind: "refused", reason: null } as const)
    : chatAccountSwitchGate(accountSwitchState);
  accountPickOpensWarningRef.current = accountGate.kind === "busy";
  const accountSwitchEnabled = accountGate.kind === "idle" || accountGate.kind === "busy";
  const switchingToAccountId = inFlightSwitch?.toAccountId ?? busySwitchRequest;
  const accountLabelFor = (accountId: string | undefined): string =>
    chatAccountLabel({ accountId, accounts: agentAccounts?.accounts, shortLabel: shortAccountLabel });
  const accountSwitchRefusal =
    accountGate.kind === "refused"
      ? accountGate.reason
      : accountGate.kind === "switching" && switchingToAccountId !== null
        ? `Switching to ${accountLabelFor(switchingToAccountId)}…`
        : null;
  const accountChipLabel =
    accountLabel !== null && accountGate.kind === "switching" ? "Switching…" : accountLabel;
  // The modal reads the chat live while it is up; it says what a stop ends.
  const busySwitchWork: BusyAccountSwitchWork = {
    turnActive,
    liveAgents: rosterCounts.liveAgents,
    liveShells: rosterCounts.liveShells,
    pendingApprovals: pending.approvals.length,
    pendingQuestions: pending.userInputs.length,
    queuedCount: slice.queue.length
  };
  const busySwitchGoal = accountGate.kind === "busy" ? accountGate.goal : null;
  const closeBusySwitchDialog = React.useCallback(() => setBusySwitchDialog(null), []);
  const confirmBusySwitch = (): void => {
    if (busySwitchDialog === null || busySwitchRequest !== null) return;
    const { accountId } = busySwitchDialog;
    const confirmed = { work: busySwitchWork, goal: busySwitchGoal };
    setBusySwitchDialog({ accountId, error: null, confirmed });
    setBusySwitchRequest(accountId);
    composerActions.setAccount({ accountId, whileBusy: true }).then(
      () => {
        setBusySwitchRequest(null);
        setBusySwitchDialog((current) => (current?.accountId === accountId ? null : current));
      },
      (error: unknown) => {
        setBusySwitchRequest(null);
        // Said in the dialog while it is up; the thread's banner says it too.
        const text = error instanceof Error ? error.message : "Could not switch the account.";
        setBusySwitchDialog((current) =>
          current?.accountId === accountId ? { accountId, error: text, confirmed } : current
        );
      }
    );
  };

  // The Agent Profile chip (agent profiles §5.3): the head says which profile
  // the thread runs with; switching restarts the agent, so it shares the
  // account switch's idle gate and refusals.
  const profileList = useSessionProfileList();
  const providerAdapter = provider?.id;
  const profileAgent = isSessionProfileAgentId(providerAdapter)
    ? providerAdapter
    : agentForRefId(session.refId, [], REGISTRY.agents as readonly RegistryEntryDef[]);
  // Busy switches are the account chip's only (spec 2026-11-14, non-goals).
  const profileSwitchEnabled = !paintOnly && canSwitchChatAccount(accountSwitchState);
  const profileRefusal = paintOnly ? null : chatAccountSwitchRefusal(accountSwitchState, "profiles");
  const profileSelectedId = slice.head?.profileId ?? null;
  const profileChip = React.useMemo(
    () =>
      profileAgent === null
        ? undefined
        : {
            agent: profileAgent,
            profiles: profileList.profiles,
            selectedId: profileSelectedId,
            canSwitch: profileSwitchEnabled,
            disabledReason: profileRefusal
          },
    [profileAgent, profileList.profiles, profileSelectedId, profileSwitchEnabled, profileRefusal]
  );

  // --- the goal chip (goals §8.2) -------------------------------------------
  // The chip shows whatever unfinished goal the fold holds; which actions its
  // popover offers is the §8.2 matrix over the adapter's own goal block (none
  // on OpenCode, or from a host that predates goals). "Background live" reads
  // both copies — the roster this tab derives and the summary the daemon
  // sends — so a nudge is withheld while either says work is still running.
  const goalSupport = provider?.capabilities?.goals ?? null;
  // `threadGoal` and `goalHeldForUpdate` are read above, beside the account
  // chip, which names a held goal too.
  const goalBackgroundLive = roster.backgroundLiveness !== null || session.backgroundLiveness != null;
  const { goalActionList, goalNote } = React.useMemo(() => {
    const input = {
      goal: threadGoal,
      support: goalSupport,
      turnRunning: turnActive,
      backgroundLive: goalBackgroundLive
    };
    return { goalActionList: goalActions(input), goalNote: goalActionsNote(input) };
  }, [threadGoal, goalSupport, turnActive, goalBackgroundLive]);
  // An action is the user's message, sent by the composer itself: its guards,
  // the thread's mode and model, `/turn` (goals §8.2). A refusal is the
  // composer's own notice, in the composer just below the chip.
  const sendGoalAction = React.useCallback(
    (action: GoalAction) => {
      sendComposerText(sessionId, GOAL_ACTION_TEXT[action]);
    },
    [sessionId]
  );

  const latestCheckpoint = slice.checkpoints.length
    ? slice.checkpoints[slice.checkpoints.length - 1]
    : null;
  const latestTurn = slice.turns.length ? slice.turns[slice.turns.length - 1] : null;
  // The roster's own first row is the THREAD — it is not a task, so it is not
  // in `agents` and its state is handed over here. `turnActive` is also the
  // roster's only turn signal: it drives the fade of finished rows (§7.6).
  const rosterMain: AgentRosterMainRow = {
    turnActive: !paintOnly && turnActive,
    awaitingUser: !paintOnly && pending.totalCount > 0,
    failed: !paintOnly && slice.turnStatus === "failed",
    activityLabel: paintOnly ? null : status.activityLabel,
    turnStartedAt: paintOnly ? null : status.turnStartedAt,
    turnEndedAt: latestTurn?.completedAt ?? null,
    tokensUsed: slice.contextWindow?.usedTokens ?? null,
    model: slice.head?.modelSelection.model ?? null
  };
  // The chats this one delegated tasks to, live off their tab records: the roster lists them
  // beside its own agents. Docked while any of them works, or while this thread's own turn runs.
  const delegatedTabs = useAppStore(useShallow((state) => delegatedChildrenOf(state.sessions, sessionId)));
  const rosterDelegates = React.useMemo(() => delegatedTabs.map(delegateTabView), [delegatedTabs]);
  const rosterHasDelegates =
    rosterDelegates.length > 0 && (rosterMain.turnActive || rosterDelegates.some((view) => isDelegateLive(view.status)));
  // --- the read-only viewer for a full tool output --------------------------
  // A §6.3 read with no store slice behind it: the timeline asks, the shell
  // fetches, and the answer is shown in the app's modal rather than folded
  // back into the thread. Keeping it out of the slice is deliberate — a 200 KB
  // unslimmed payload is something the user asked to look at once, not thread
  // state every later render pays for. A turn diff is `TurnDiffModal`'s.
  const [viewer, setViewer] = React.useState<ChatViewerState | null>(null);
  // One read at a time (`createViewerReads`): opening another, or closing the
  // viewer, retires the one in flight, whose answer is then dropped rather
  // than painted over what the user looks at now — or reopening a viewer they
  // closed — and a streamed output stops asking for its next window.
  const [viewerReads] = React.useState(createViewerReads);
  const closeViewer = React.useCallback(() => {
    viewerReads.retire();
    setViewer(null);
  }, [viewerReads]);
  // The turn diff is read and shown by `TurnDiffModal`, the one the right
  // rail's History opens too.
  const [turnDiff, setTurnDiff] = React.useState<TurnDiffRequest | null>(null);
  const openTurnDiff = React.useCallback(
    (turnCount: number) => setTurnDiff({ sessionId, turnCount }),
    [sessionId]
  );
  const closeTurnDiff = React.useCallback(() => setTurnDiff(null), []);
  const loadFullOutput = React.useCallback(
    (itemId: string, source?: FullOutputSource) => {
      const signal = viewerReads.begin();
      // A drill-in's launch prompt reads the same way, titled for a prompt.
      const copy = fullOutputViewerCopy(source);
      setViewer({ kind: "output", title: copy.title, loading: true });
      void readFullOutput(
        {
          item: (id) => api.agentChatItem(sessionId, id),
          streamedOutput: (id) => api.agentChatItemOutput(sessionId, id, signal)
        },
        itemId,
        source
      )
        .then((output) => {
          if (signal.aborted) return;
          setViewer({
            kind: "output",
            title: copy.title,
            loading: false,
            text: output.kind === "item" ? fullOutputText(output.item) : output.text,
            notes: fullOutputNotes(output)
          });
        })
        .catch((error: unknown) => {
          if (signal.aborted) return;
          setViewer({
            kind: "output",
            title: copy.title,
            loading: false,
            error: errorText(error, copy.missing)
          });
        });
    },
    [api, sessionId, viewerReads]
  );
  // A viewer belongs to the thread that opened it; its read, to the view.
  React.useEffect(() => {
    closeViewer();
    return () => viewerReads.retire();
  }, [closeViewer, sessionId, viewerReads]);
  React.useEffect(() => setTurnDiff(null), [sessionId]);

  /**
   * Click-through from a changed-file row (or a file link) to the file browser,
   * opened on that file. Paths arrive project-relative or absolute.
   *
   * Reuses this project's open Files tab where there is one rather than
   * stacking a new tab per click — clicking six changed files should not leave
   * six identical tabs behind.
   */
  const openFile = React.useCallback(
    (path: string) => {
      const state = useAppStore.getState();
      const source = resolveMarkdownImageSource(path, projectPath || undefined);
      if (source.kind === "local") {
        state.revealInFileBrowser(source.path);
        return;
      }
      const existing = state.fileTabsByProject[projectPath]?.[0];
      if (existing) {
        state.activateTab(existing.id);
        return;
      }
      state.openFileBrowser();
    },
    [projectPath]
  );

  return (
    <div
      data-agent-chat={sessionId}
      className={cn(
        "relative flex h-full min-h-0 min-w-0 flex-col overflow-hidden bg-neutral-950",
        // D's looping indicators are play-state gated on this variable, so a
        // hidden tab's shimmers and pulses stop costing frames without any
        // component knowing it is hidden.
        !active && "[--ac-anim-state:paused]"
      )}
    >
      {/* A resumed conversation's history is still being replayed: the
          loading screen, over the whole tab, until it is in. */}
      {slice.historyImport !== null ? (
        <ChatLoadingScreen
          className="absolute inset-0 z-30"
          title={session.title}
          agentRefId={session.refId}
          agentName={registry.agents.find((a) => a.id === session.refId)?.name ?? session.refId}
          stage={
            slice.historyImport.phase === "importing"
              ? {
                  kind: "importing",
                  done: slice.historyImport.done,
                  total: slice.historyImport.total ?? 0
                }
              : { kind: "reading" }
          }
        />
      ) : null}
      {goneShown ? (
        <ThreadGoneNotice onClose={() => void closeTab(sessionId)} onRetry={retryStream} />
      ) : null}
      {/* Its "Try again" also leaves an open drill-in: the fallback replaced the
          Back button and the roster, and a child row that threw would throw
          again. A child's own crash is caught below, around the drill-in. */}
      <ChatErrorBoundary sessionId={sessionId} onReset={closeDrillIn}>
        {/* Main area — the one thing the drill-in swaps. */}
        <div className="relative flex min-h-0 min-w-0 flex-1 flex-col bg-neutral-950">
          {/* boxes: the box chip and its state's banner, this chat's temporary boxes and its
              config changes to approve — above the transcript and a drill-in alike. */}
          {paintOnly ? null : <BoxChatPanel sessionId={sessionId} view={boxView} />}
          {drillInAgentId ? (
            // One mount per agent — each opens from its own memory — inside a
            // boundary of its own: a child row that throws takes down the
            // child's view alone, the overlay stays, and its fallback offers
            // the way back on any device.
            <DrillInErrorBoundary
              key={drillInAgentId}
              agentId={drillInAgentId}
              onBack={closeDrillIn}
              bottomInset={bottomInset}
            >
              <AgentDrillIn
                remembered={recallDrillIn(drillInMemory.current, drillInAgentId)}
                onRemember={rememberDrillInAgent}
                sessionId={sessionId}
                agentId={drillInAgentId}
                roster={roster.agents}
                projectPath={projectPath}
                onBack={closeDrillIn}
                bottomInset={bottomInset}
                onLoadFullOutput={paintOnly ? noop : loadFullOutput}
                onOpenFile={paintOnly ? noop : openFile}
                // A nested spawn row's member: switch the drill-in to it.
                onOpenAgent={paintOnly ? noop : setDrillInAgentId}
                // The overlay's commands fail through the thread's banner, and
                // the overlay stays live over a child.
                errorBanner={paintOnly ? null : slice.errorBanner}
                onDismissErrorBanner={paintOnly ? noop : actions.dismissErrorBanner}
                skills={skills}
              />
            </DrillInErrorBoundary>
          ) : (
            <>
            {paintOnly ? null : (
              <ThreadLineageBar
                session={session}
                sessions={projectSessions}
                readDefaultMergeText={readMergeText}
                notice={lineageNotice}
                onDismissNotice={() => setLineageNotice(null)}
                onOpenSession={activateTab}
                onMergeBack={mergeBack}
                onMergeAction={actOnMerge}
              />
            )}
            <LiveChatTimeline
              threadSessionId={sessionId}
              loading={loading}
              heldRef={heldRef}
              follow={!paintOnly && slice.follow}
              onFollowChange={paintOnly ? noop : actions.setFollow}
              disclosures={slice.disclosures}
              onDisclosureChange={paintOnly ? noop : actions.setDisclosure}
              bottomInset={bottomInset}
              canRevert={canRevert}
              // "Rewind to here", confirmed in the row's own popover: the whole
              // §5.5 flow, ending with the message back in the composer.
              onRevert={paintOnly ? noop : rewindTo}
              onFork={paintOnly || deviceCopy ? undefined : forkFrom}
              onContinueIn={paintOnly || deviceCopy ? undefined : openContinueIn}
              revertBusy={revertBusy}
              startedTurnCount={startedTurnCount}
              onOpenTurnDiff={paintOnly ? noop : openTurnDiff}
              onOpenFile={paintOnly ? noop : openFile}
              onLoadFullOutput={paintOnly ? noop : loadFullOutput}
              onOpenAgent={paintOnly ? noop : setDrillInAgentId}
              threadReady={!paintOnly && status.connection === "synchronized"}
              emptyThreadPanel={
                projectPath ? (
                  <EmptyThreadPanel
                    sessionId={sessionId}
                    projectPath={projectPath}
                    agentRefId={session.refId}
                    bottomInset={bottomInset}
                  />
                ) : undefined
              }
              onSendQueuedNow={
                paintOnly || boxBlockedReason !== null ? noop : sendQueuedNow
              }
              // The user's Ctrl+B (§4.5): offered on a running command only
              // where the provider can honour it.
              canBackgroundTasks={
                !paintOnly && provider?.capabilities?.supportsBackgroundTasks === true
              }
              onBackgroundTool={
                paintOnly ? noop : backgroundTool
              }
              // The store's action already puts the message's text back in the
              // draft and its attachments back as chips (`appendToDraft`), so the
              // wrapper must not insert anything itself: it only adds the focus.
              onReturnQueuedToComposer={paintOnly ? noop : returnQueuedToComposer}
              errorBanner={paintOnly ? null : slice.errorBanner}
              onDismissErrorBanner={paintOnly ? noop : actions.dismissErrorBanner}
              roster={roster.agents}
              projectPath={projectPath}
              skills={skills}
              scroll={paintOnly ? null : scrollPosition}
              onScrollPositionChange={paintOnly ? noop : rememberScrollPosition}
              historyHasOlder={historyHasOlder}
              historyLoading={!paintOnly && slice.history.loading}
              historyError={paintOnly ? null : slice.history.error}
              onLoadOlderHistory={paintOnly ? noop : loadOlderHistory}
              revealRequest={paintOnly ? null : reveal}
              onRevealHandled={actions.acknowledgeReveal}
            />
            </>
          )}

          {/*
            Docked overlay: status line, then the banner dock, then the
            composer. `pointer-events-none` so the timeline stays clickable
            where the overlay is only reserving space; each band re-enables
            them on its own content column.
          */}
          <div
            ref={setOverlay}
            className="pointer-events-none absolute inset-x-0 bottom-0 z-20 flex max-h-full flex-col pt-1.5 sm:pt-2 short:sm:pt-1 [&>*]:shrink-0"
          >
            {/* The band the overlay sits on: solid under the status line,
                composer and roster, fading out just above, so a transcript the
                user scrolled up past never reads through the composer. */}
            <div
              aria-hidden
              className="pointer-events-none absolute inset-x-0 -top-8 bottom-0 -z-10 bg-gradient-to-t from-neutral-950 via-neutral-950 via-[calc(100%-2rem)] to-transparent"
            />
            <div className="pointer-events-auto mx-auto w-full min-w-0 max-w-3xl px-3 sm:px-5">
              <ChatStatusLine
                sessionId={sessionId}
                // A thread still being created reads as connecting, never as gone.
                connection={gone && !goneShown ? "connecting" : status.connection}
                turnStartedAt={paintOnly ? null : status.turnStartedAt}
                activityLabel={paintOnly ? null : status.activityLabel}
                tokensUsed={slice.contextWindow?.usedTokens ?? null}
                contextMaxTokens={slice.contextWindow?.maxTokens ?? null}
                autoCompactAtTokens={slice.contextWindow?.autoCompactAtTokens ?? null}
                totalProcessedTokens={slice.contextWindow?.totalProcessedTokens ?? null}
                reportsContextWindow={status.reportsContextWindow}
                compactsAutomatically={slice.contextWindow?.compactsAutomatically ?? null}
                activePlan={paintOnly ? null : activePlan}
                onCompact={paintOnly ? noop : () => dispatch(() => actions.compact())}
                onChangeLimit={paintOnly ? null : changeAutoCompact}
                latestCheckpoint={latestCheckpoint}
                modelLabel={slice.head?.modelSelection.model ?? null}
                goal={threadGoal}
                goalHeldForUpdate={goalHeldForUpdate}
                goalActions={goalActionList}
                goalActionsNote={goalNote}
                onGoalAction={paintOnly || boxBlockedReason !== null ? noop : sendGoalAction}
              />
            </div>
            {/* Desktops R2.5: this chat's agent works on a desktop that is not on screen. */}
            {paintOnly ? null : <DesktopFollowChip sessionId={sessionId} />}
            {/* The one band that gives way where the chat is short (a phone's keyboard). */}
            <div className="pointer-events-auto relative z-0 mx-auto flex min-h-0 w-full min-w-0 max-w-3xl !shrink flex-col px-3 sm:px-5">
              <ChatBannerDock
                sessionId={sessionId}
                approvals={paintOnly ? NO_APPROVALS : pending.approvals}
                userInputs={paintOnly ? NO_APPROVALS : pending.userInputs}
                respondingRequestIds={paintOnly ? NO_REQUEST_IDS : dockRespondingRequestIds}
                backgroundLiveness={paintOnly ? null : roster.backgroundLiveness}
                liveAgentCount={paintOnly ? 0 : rosterCounts.liveAgents}
                liveShellCount={paintOnly ? 0 : rosterCounts.liveShells}
                stopping={!paintOnly && roster.stopping}
                // The dock shows the banner on exactly the decision the
                // composer acts on — not on the summary flag alone, which
                // stays true through a running turn, an open question and a
                // staged attachment.
                actionableProposedPlan={planFollowUp !== null}
                onApprove={paintOnly ? noop : (input) => dispatch(() => actions.respondApproval(input))}
                onAnswer={paintOnly ? noop : (input) => dispatch(() => actions.answerQuestion(input))}
                onDismiss={
                  paintOnly ? noop : (requestId) => dispatch(() => actions.dismissQuestion({ requestId }))
                }
                onStopBackgroundWork={
                  paintOnly || deviceCopy ? noop : () => dispatch(() => actions.interrupt())
                }
                // Text displaced by an answer goes back into the draft rather
                // than being silently discarded (§7.5).
                onCarryTextToDraft={
                  paintOnly ? noop : (text) => insertComposerText(sessionId, text, "append")
                }
                isTurnWorking={!paintOnly && turnActive}
                uploadAttachment={actions.uploadAttachment}
                active={active}
                entries={paintOnly ? undefined : approvalEntries}
                planTitle={planFollowUp ? proposedPlanTitle(planFollowUp.planMarkdown) : null}
                notices={paintOnly ? undefined : dockNotices}
                secretRequests={paintOnly ? undefined : secretRequests}
                onAnswerSecret={paintOnly ? undefined : answerSecret}
                // A question's markdown resolves images and opens file links
                // as the timeline's messages do.
                projectPath={projectPath}
                onOpenFile={paintOnly ? noop : openFile}
              />
            </div>
            <div className="pointer-events-auto relative z-10 mx-auto w-full min-w-0 max-w-3xl px-3 sm:px-5">
              {/* boxes: no composer while the box cannot take a message; the draft keeps. */}
              {boxBlockedReason !== null ? (
                <BoxComposerLock reason={boxBlockedReason} />
              ) : (
              <ChatComposer
                sessionId={sessionId}
                provider={catalogProvider}
                modelSelection={slice.head?.modelSelection ?? null}
                runtimeMode={slice.head?.runtimeMode ?? DEFAULT_RUNTIME_MODE}
                interactionMode={slice.interactionMode}
                showPlanModeToggle={provider?.capabilities?.showPlanModeToggle === true}
                accountLabel={accountChipLabel}
                accountOptions={accountOptions}
                accountId={chatAccountSelectionId(threadAccountId)}
                accountSwitchEnabled={accountSwitchEnabled}
                accountSwitchRefusal={accountSwitchRefusal}
                profileChip={profileChip}
                isTurnActive={!paintOnly && turnActive}
                hasPendingRequest={!paintOnly && pending.totalCount > 0}
                pendingRequests={paintOnly ? NO_PENDING_REQUESTS : composerPendingRequests}
                queue={slice.queue}
                activePlan={paintOnly ? null : activePlan}
                actionableProposedPlan={planFollowUp}
                onDraftAttachmentCountChange={setComposerAttachments}
                reverting={reverting}
                // The Esc-Esc picker: the same targets the rows offer.
                rewindTargets={rewindTargets}
                onRewind={paintOnly ? noop : rewindToTarget}
                active={active}
                // Escape in the composer leaves an open drill-in first (§7.6):
                // the composer keeps the shell's precedence inside itself, where
                // the shell's listener stands down, so with a child open its
                // Escape leaves the drill-in before it would stop the parent's
                // turn (`composerEscapeAction`). It gets `closeDrillIn` — Back's
                // own door, so the agent's memory is left as Back leaves it —
                // only while a child is open: that is how it knows one is.
                onLeaveDrillIn={drillInAgentId !== null ? closeDrillIn : undefined}
                actions={composerActions}
                {...(paintOnly ? {} : { onScheduleTurn: scheduleTurn })}
                onHeightChange={setComposerHeight}
                // `/compact` is offered only where there is something to
                // compact (§4.6.7): an empty thread would earn a refusal.
                threadHasContent={hasEntries}
                resumeCompactionTokens={resumeCompactionTokens}
                // boxes: why the account picker offers no System account.
                accountNote={boxView !== null ? BOX_MANAGED_ACCOUNTS_NOTE : undefined}
                // ArrowUp recall reads the thread's own prompts on the keypress.
                readRecallItems={paintOnly ? undefined : readRecallItems}
              />
              )}
            </div>
            {/*
              The roster docks BELOW the composer, inside the same overlay, so
              its height is part of the published bottom inset and the timeline
              reserves room for it instead of scrolling behind it. Absent
              entirely when there is nothing to list, so an ordinary thread
              gives the timeline every pixel. Where the chat is short its
              list gives way before a card that waits for the user does.
            */}
            {(roster.panel.hasAgents || rosterHasDelegates) && !paintOnly ? (
              <div className="ac-roster-band pointer-events-auto mx-auto flex min-h-8 w-full min-w-0 max-w-3xl !shrink-[99] flex-col px-3 coarse:min-h-11 sm:px-5">
                <AgentRoster
                  sessionId={sessionId}
                  agents={roster.agents}
                  panel={roster.panel}
                  expanded={rosterExpanded}
                  collapsed={rosterCollapsed}
                  onCollapsedChange={updateRosterCollapsed}
                  onExpandedChange={setRosterExpanded}
                  onOpenAgent={setDrillInAgentId}
                  onOpenMain={() => setDrillInAgentId(null)}
                  main={rosterMain}
                  activeAgentId={drillInAgentId}
                  // A live workflow run's own Stop, only where the provider
                  // can stop one task; the banner's Stop stays the fleet's.
                  canStopTasks={provider?.capabilities?.supportsTaskStop === true}
                  stoppingTaskIds={roster.stoppingTaskIds}
                  onStopTask={(taskId) => dispatch(() => actions.stopTask({ taskId }))}
                  delegates={rosterDelegates}
                />
              </div>
            ) : null}
          </div>
        </div>
      </ChatErrorBoundary>

      {/* Read-only §6.3 reads, on the app's own modal layer (z-100) — above the
          chat overlays by construction, so the ladder needs no new z-index. */}
      <Modal open={viewer !== null} onClose={closeViewer} className="max-h-[85dvh] max-w-4xl">
        <div className="flex min-w-0 flex-1 flex-col">
          <div className="flex h-12 shrink-0 items-center justify-between gap-3 pl-4 pr-2.5">
            <h2 className="min-w-0 truncate text-sm font-medium text-neutral-100" title={viewer?.title}>{viewer?.title}</h2>
            <ModalCloseButton onClose={closeViewer} />
          </div>
          <div className="ac-scroll-thin min-h-0 flex-1 overflow-auto overscroll-contain">
            {viewer?.error ? (
              <p className="px-4 py-6 text-sm text-danger [overflow-wrap:anywhere]">{viewer.error}</p>
            ) : (
              <FullOutputPane
                loading={viewer?.loading ?? false}
                text={viewer?.text ?? ""}
                notes={viewer?.notes ?? NO_NOTES}
              />
            )}
          </div>
        </div>
      </Modal>
      <TurnDiffModal request={turnDiff} onClose={closeTurnDiff} />
      <BusyAccountSwitchDialog
        open={busySwitchDialog !== null && !paintOnly}
        accountLabel={accountLabelFor(busySwitchDialog?.accountId)}
        work={busySwitchDialog?.confirmed ? busySwitchDialog.confirmed.work : busySwitchWork}
        goal={busySwitchDialog?.confirmed ? busySwitchDialog.confirmed.goal : busySwitchGoal}
        running={busySwitchRequest !== null}
        error={busySwitchDialog?.error ?? null}
        onConfirm={confirmBusySwitch}
        onClose={closeBusySwitchDialog}
      />
      <ContinueInAgentDialog
        open={continueFrom !== null && !paintOnly}
        onClose={() => setContinueFrom(null)}
        source={continueSource}
        pointLabel={
          continueFrom?.input
            ? continueFrom.input.role === "user"
              ? "from before this message"
              : "through this reply"
            : "through the latest finished turn"
        }
        previewFor={continuePreviewFor}
        moreOlder={historyHasOlder}
        onSubmit={continueIn}
        errorText={lineageErrorText}
      />
    </div>
  );
}

export default AgentChatView;
