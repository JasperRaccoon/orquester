import { useMemo, useSyncExternalStore } from "react";
import { create, type StoreApi } from "zustand";
import { ApiClient, ApiError, apiErrorText } from "../lib/api-client";
import { createTransporter } from "../lib/transporters";
import { wakeSessionChannels } from "../lib/transporters/ws-session-channel";
import { wakeBrowserChannels } from "../lib/transporters/ws-browser-channel";
import { wakeStreamChannels } from "../lib/transporters/ws-stream-channel";
import { backoffDelayMs, scheduleRetry, wakeReconnects } from "../lib/connection/backoff";
import { checkHealth, classifyConnectionError, deviceOnline } from "../lib/connection/failure";
import {
  noteConnected,
  noteDaemonStopping,
  noteServerHealth,
  noteServerInfo,
  recordConnectionFailure,
  resetConnectionLog
} from "../lib/connection/connection-log";
import { toRemoteConfig, toUiConnection } from "../lib/connections";
import { errorStatus, errorText } from "../lib/error-text";
import { randomId } from "../lib/random-id";
import { notifyProvidersChanged, setProviderSideEffects } from "../lib/agent-chat/providers";
import { applyComposerDraftEvent, connectDraftSync, stopDraftSync } from "../lib/agent-chat/draft-sync";
import { dropDictations, recoverRecordings, resetDictations, retryLost } from "../lib/voice/dictation";
import { applySavedPromptEvent, resetSavedPrompts } from "../lib/saved-prompts/store";
import { applyRepoIdentityEvent, loadRepoIdentities, resetRepoIdentities } from "../lib/repo-identities/store";
import { applySecretFilesEvent, loadSecretVaults, resetSecretFiles } from "../lib/secret-files/store";
import { applySecretsEvent, invalidateSecrets, resetSecrets } from "../lib/secrets/store";
import { applySecretRequestEvent, resetSecretRequests } from "../lib/agent-chat/secret-requests";
import { clearThreadCache, threadCacheScopeFor } from "../lib/agent-chat/persistent-cache";
import {
  applyAgentToolsEvent,
  applyToolApprovalEvent,
  resetAgentTools,
  resetToolApprovals
} from "../lib/agent-tools/store";
import { consentActivity, mcpAppConsents } from "../lib/agent-chat/mcp-app-consent";
import { SECRET_REQUEST_EVENT_TYPE, TOOL_APPROVAL_EVENT_TYPE } from "@orquester/api/agent-chat";
import { applyAgentProfileEvent, resetAgentProfile } from "../lib/agent-profile/store";
import { applySessionProfileEvent, resetSessionProfiles, sessionProfilesStore } from "../lib/session-profiles/store";
import { applyWorkflowsEvent, resetWorkflows, workflowsStore } from "../lib/workflows/store";
import { observeWorkflowRunEvent, resetWorkflowNotifications } from "../lib/workflows/notifications";
import { observePushEvent } from "../lib/desktop-host";
import { clearDesktopPrefs } from "../lib/desktop-prefs";
import { applyDesktopActionEvent, dropDesktopActions, reloadDesktopActionLogs, resetDesktopActions } from "../lib/desktops/actions-store";
import {
  applyDesktopWindows,
  parseDesktopList,
  parseDesktopSummary,
  parseDesktopWindowsPayload,
  runningDesktopApps,
  upsertDesktopApp,
  upsertDesktopIn
} from "../lib/desktop-state";
import { isGlobalPluginEnabled, parsePluginsResponse, upsertPluginIn } from "../lib/plugins-state";
import {
  NEW_WHITEBOARD_NAME,
  WHITEBOARDS_DIR,
  emptyWhiteboardFile,
  whiteboardTitle,
  whiteboardsDirOf
} from "../lib/whiteboard";
import { asSessionToken, clearStoredToken, loadStoredToken, storeToken, storeUsername } from "../lib/auth";
import { loadViewModes, saveViewModes, type ViewMode } from "../lib/view-mode";
import { loadPreferredAccounts, savePreferredAccounts } from "../lib/preferred-account";
import {
  keepKnownPreferredProfiles,
  loadPreferredProfiles,
  savePreferredProfiles,
  withPreferredProfile,
  withoutPreferredProfile
} from "../lib/preferred-profile";
import {
  launchModelSelection,
  loadPreferredModelSelections,
  loadPreferredModels,
  savePreferredModelSelections,
  savePreferredModels
} from "../lib/preferred-model";
import type { ModelSelection } from "@orquester/api/agent-chat";
import { CONVERSATION_ALREADY_OPEN } from "@orquester/api/agent-chat";
import { loadChatPrefs, saveChatPrefs, type ChatPrefs } from "../lib/chat-prefs";
import {
  hasUnseenCompletion,
  loadThreadVisits,
  markThreadRead,
  markThreadUnread,
  saveThreadVisits,
  type ThreadVisits
} from "../lib/thread-visits";
import {
  clampTerminalFontSize,
  loadTerminalFontSize,
  saveTerminalFontSize
} from "../lib/terminal-font";
import {
  loadThemePrefs,
  resolveMode,
  saveThemePrefs,
  type ColorScheme,
  type ResolvedMode,
  type ThemeMode
} from "../lib/theme";
import {
  clampPaneSize,
  clampPaneWidth,
  clampSidebarWidth,
  loadGridTracks,
  loadPaneSizes,
  loadSidebarWidth,
  normalizeGridTracks,
  persistGridTracks,
  persistGridTracksReset,
  persistPaneSize,
  persistPaneSizeReset,
  saveGridTracks,
  savePaneSizes,
  saveSidebarWidth,
  PANE_DEFAULTS,
  SIDEBAR_DEFAULT,
  type GridTracks,
  type PaneSizeKey,
  type PaneSizes
} from "../lib/panel-sizes";
import { normalizeAgentPrefs, normalizeUsagePrefs, type AppConfigAdapter } from "../lib/app-config";
import { mergeProviderUsageWindows } from "../components/topbar/usage-format";
import type { UsageTab } from "../components/usage/types";
import { isAgentLikeSession } from "../lib/session-kind";
import {
  rememberAgentAuthDismissal,
  shouldRaiseAgentAuthNotice,
  type AgentAuthNotice
} from "../lib/agent-auth-notice";
import { ProjectSetupError } from "../lib/project-setup-error";
import { subscribeProjectGit } from "../components/git/git-watch";
import { cachedProjectIndex, invalidateProjectIndex, refreshProjectIndex } from "../lib/project-index";
import type { HttpClient } from "../lib/http-client";
import type { Transporter } from "../lib/transporter";
import { ForkRetryKeys } from "../lib/agent-chat/lineage.logic";
import type {
  AccountSummary,
  AccountTestResult,
  CreateAccountRequest,
  CreateProjectRequest,
  EventMessage,
  OwnerSummary,
  ProjectSummary,
  RegistryEntry,
  RegistryResponse,
  RepoSummary,
  SessionSummary,
  WorkspaceSummary
} from "@orquester/api";
import type { ConnectionStatus, UiConnection } from "../types";
import type {
  AgentAccountsResponse,
  AgentConversationSummary,
  BrowserSummary,
  ClaudeOAuthLinkStatus,
  CreateAgentChatSessionFields,
  CreateDesktopRequest,
  DesktopAppSummary,
  DesktopHostStatus,
  DesktopSummary,
  DeviceLinkAgent,
  DeviceLinkStatus,
  ForkSessionRequest,
  ForkSessionResponse,
  LaunchAppRequest,
  ProviderUsageWindow,
  ProviderUsageLimitsUpdate,
  RecentProjectSummary,
  SessionActivity,
  SessionActivityEvent,
  SessionKind,
  AgentRuntimeMode,
  TodoListRecord,
  TodoScope,
  UsageResponse,
  UsageTokensResponse
} from "@orquester/api";
import {
  AGENT_PROFILE_CHANNEL,
  AGENT_TOOLS_CHANNEL,
  DESKTOP_CHANNEL,
  PLUGINS_CHANGED_EVENT,
  PLUGINS_CHANNEL,
  PUSH_CHANNEL,
  REPO_IDENTITIES_CHANNEL,
  COMPOSER_DRAFTS_CHANNEL,
  SAVED_PROMPTS_CHANNEL,
  SECRET_FILES_CHANNEL,
  SECRETS_CHANNEL,
  SECRET_FILES_PLUGIN_ID,
  SESSION_PROFILES_CHANNEL,
  WORKFLOWS_CHANNEL,
  WORKSPACES_CHANGED_EVENT,
  type WorkspacesChangedPayload
} from "@orquester/api";
import type { PluginInfo } from "@orquester/api";
// boxes: the Ephemeral AI VMs plugin's module store (own channel, loaded while the plugin is on;
// with it off, only the boxes still running).
import { BOXES_CHANNEL, EPHEMERAL_VMS_PLUGIN_ID } from "@orquester/api";
import { DAEMON_EVENTS_CHANNEL, DAEMON_STOPPING_EVENT, type DaemonStoppingPayload } from "@orquester/api";
import { applyBoxesEvent, loadBoxes, loadBoxesList, resetBoxes, setBoxesPluginOn } from "../lib/boxes/store";
// The Knowledge Graph plugin's module store (status + collections; loaded while the plugin is on).
import { KNOWLEDGE_CHANNEL, KNOWLEDGE_GRAPH_PLUGIN_ID } from "@orquester/api";
import { applyKnowledgeEvent, loadKnowledge, resetKnowledge } from "../lib/knowledge/store";
// The Device simulators plugin's module store (hosts, leases, settings; loaded while the plugin is on).
import { DEVICES_CHANNEL, DEVICES_PLUGIN_ID } from "@orquester/api";
import { TAILNET_CHANNEL } from "@orquester/api";
import { applyTailnetEvent, resetTailnet } from "../lib/tailnet/store";
import { STORAGE_EVENTS_CHANNEL } from "@orquester/api";
import { authErrorCodes, isSecondFactorChallenge } from "@orquester/api";
import { applyStorageEvent } from "../components/system/storage/storage-status";
import { applyDevicesEvent, loadDevices, resetDevices, setDevicesPluginOn } from "../lib/devices/store";
// Machines: tailnet and paired machines (Settings → Machines loads them; no plugin needed).
import { MACHINES_CHANNEL } from "@orquester/api";
import { applyMachinesEvent, resetMachines } from "../lib/machines/store";
import type { AgentPrefs, UsagePrefs } from "@orquester/config";

const delay = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

/**
 * Like {@link delay}, but resolves early on a wake ({@link wakeReconnects}).
 * Used for reconnect backoff only: a hidden tab's setTimeout is throttled/frozen,
 * so on tab return the wake path must be able to retry NOW instead of waiting
 * out a thawed backoff timer. Resolves `true` when a wake cut it short.
 */
const wakeableDelay = (ms: number) => new Promise<boolean>((resolve) => scheduleRetry(ms, resolve));

/**
 * When the last /events line (any event or the daemon's 15s heartbeat) arrived.
 * A frozen tab's dead stream may never error (silent stall), so staleness — not
 * just onEnd — must count as a disconnect signal.
 */
let lastEventAt = 0;
/** /events heartbeats every 15s; three misses ⇒ the stream is dead. */
const EVENTS_STALE_MS = 45_000;
/** Past a missed heartbeat the stream may be dead: ask /health. Before it, the stream itself proves the link. */
const EVENTS_QUIET_MS = 20_000;
/** On a wake, a stream heard this recently needs no /health. */
const EVENTS_FRESH_MS = 5_000;
/** How often the age of the last event is looked at. */
const EVENTS_CHECK_MS = 5_000;

/**
 * A drop shorter than this is not shown: the event stream is reopened where it
 * left off and the app stays "connected".
 */
const QUIET_RESUME_MS = 2_000;
/** How long one attempt to continue the event stream may take. */
const RESUME_TIMEOUT_MS = 10_000;
/** Between quiet attempts; the first is made at once. */
const QUIET_BACKOFF = { baseMs: 250, maxMs: 1_000 };

/**
 * How long a request of the connect flow (/health, the auth info, the
 * credential pre-check) may take before it counts as failed. Without it a
 * request lost on a bad mobile link — the connection wedged, no error ever
 * delivered — held the app on "Connecting…" for good; failed, it goes to the
 * backoff loop and is asked again.
 */
const CONNECT_REQUEST_TIMEOUT_MS = 15_000;

/** An abort signal for one connect-flow request ({@link CONNECT_REQUEST_TIMEOUT_MS}). */
function connectTimeout(): AbortSignal | undefined {
  return typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function"
    ? AbortSignal.timeout(CONNECT_REQUEST_TIMEOUT_MS)
    : undefined;
}

/** Last wakeConnections run — visibilitychange/pageshow/focus/online fire together. */
let lastWakeAt = 0;

const EMPTY_REGISTRY: RegistryResponse = {
  shells: [],
  agents: [],
  ides: [],
  fileExplorers: [],
  browsers: []
};

const DEFAULT_USAGE_PREFS: UsagePrefs = {
  enabled: true,
  agents: {},
  chip: "busiest"
};

const DEFAULT_AGENT_PREFS: AgentPrefs = {
  claudeTimeoutMinutes: 30,
  claudeSubagentCacheTtl: "auto",
  // Continuing after a restart is on by default, per project.
  continueThreadsAfterRestart: true,
  continueThreadsByProject: {},
  // Usage-limit recovery: resuming at the reset is on, moving to another account is opt-in.
  autoResumeLimitedChats: true,
  switchAccountOnUsageLimit: false,
  // Idle Claude compaction: offered when you return, T3 Code's default.
  claudeIdleCompaction: "onReturn",
  claudeIdleCompactionByAccount: {},
  // Autocompact: every model keeps its CLI's own limit until one is set.
  autoCompactLimits: {},
  // Agent SSH: the `Include` line in ~/.ssh/config is opt-in (that file is the owner's).
  sshConfigInclude: false
};

const DEFAULT_APP_CONFIG: UiAppConfig = {
  useTitlebar: false,
  runInBackground: false,
  confirmCloseSession: true,
  desktopNotifications: true,
  usage: DEFAULT_USAGE_PREFS,
  agents: DEFAULT_AGENT_PREFS
};

/**
 * Stable empty pane-sizes object for the {@link usePaneSizes} fallback. A fresh
 * `{}` per render would change the zustand snapshot identity every time and loop
 * React (the #185 trap documented on {@link useCurrentContext}); this shared
 * frozen ref keeps the selector referentially stable when a project has no
 * stored sizes.
 */
const EMPTY_PANE_SIZES: PaneSizes = Object.freeze({});

/**
 * Forget the cached conversation list for one project. Deleting the key (rather
 * than writing `[]`) restores the "never fetched" state, so the next consumer
 * shows a loading state and re-scans instead of rendering a stale empty list.
 */
function dropConversationCache(
  cache: Record<string, AgentConversationSummary[]>,
  projectPath: string
): Record<string, AgentConversationSummary[]> {
  if (!projectPath || !(projectPath in cache)) {
    return cache;
  }
  const next = { ...cache };
  delete next[projectPath];
  return next;
}

/**
 * In-flight `loadAgentConversations` scans, keyed by project path. The scan is
 * ~1s of daemon work and several surfaces ask for the same project in the same
 * frame (the overview plus one section per agent in the "+" menu), so they share
 * one promise instead of stampeding the daemon.
 */
const conversationScans = new Map<string, Promise<AgentConversationSummary[]>>();

/** Fork commands whose outcome is unknown, re-sent on the next fork from the same point (`forkChatTab`). */
const forkRetryKeys = new ForkRetryKeys();

/**
 * Typed-clone setup terminals of `createProjectWithCommand` (`followClone`),
 * by session id. Its project list was loaded while the folder was still empty,
 * so a typed `git clone` only gains its repo (and its sidebar repo group) once
 * the command ran. The project's git status is followed meanwhile (the shell
 * stays open after the clone): every change re-lists the project until it
 * shows a `repoKey`, and the terminal exiting or closing reloads it one last
 * time. Per connection: `stopSetupFollows()` ends them all on a switch.
 */
interface SetupWatch {
  workspace: string;
  projectPath: string;
  stopGit: () => void;
}
const setupSessions = new Map<string, SetupWatch>();

/**
 * A git change in a setup project: reload the list while its workspace is
 * open, else ask the daemon directly (leaving the store alone); once the
 * project shows its repo, stop following.
 */
async function reloadForSetup(id: string): Promise<void> {
  const setup = setupSessions.get(id);
  if (!setup) return;
  const state = useAppStore.getState();
  let listed: ProjectSummary | undefined;
  if (state.currentWorkspace === setup.workspace) {
    await state.loadProjects();
    listed = useAppStore.getState().projects.find((p) => p.path === setup.projectPath);
  } else {
    if (!state.api) return;
    try {
      listed = (await state.api.listProjects(setup.workspace)).find((p) => p.path === setup.projectPath);
    } catch {
      return; // The next change asks again.
    }
  }
  if (listed?.repoKey && setupSessions.get(id) === setup) {
    setupSessions.delete(id);
    setup.stopGit();
  }
}

/** End every setup follow: their streams belong to the connection being left. */
function stopSetupFollows(): void {
  const setups = [...setupSessions.values()];
  setupSessions.clear();
  for (const setup of setups) setup.stopGit();
}

/**
 * `loadProjects` calls, newest last: only the newest one's answer is applied
 * (an older listing landing late must not undo a newer one). Bumped as well
 * where the list is dropped (closing the workspace, switching connection).
 */
let projectsLoadSeq = 0;

/**
 * Is this recents row behind the archive curtain? `isArchived` is absent on
 * daemons predating the field, which means "not archived" (the daemon-side
 * default), so the fallback is deliberately permissive.
 */
export function isArchivedRecent(recent: RecentProjectSummary): boolean {
  return recent.isArchived === true;
}

/** Replace a registry entry (matched by id within its kind) with a fresh copy. */
function applyRegistryEntry(registry: RegistryResponse, entry: RegistryEntry): RegistryResponse {
  const key = (
    {
      shell: "shells",
      agent: "agents",
      // "agent-chat" is a SESSION kind, never a catalog kind: no REGISTRY entry
      // carries it, so there is no list to replace into.
      "agent-chat": null,
      ide: "ides",
      "file-explorer": "fileExplorers",
      browser: "browsers"
    } as const
  )[entry.kind];
  if (key === null) {
    return registry;
  }
  const list = registry[key];
  const index = list.findIndex((e) => e.id === entry.id);
  const next = index === -1 ? [...list, entry] : list.map((e) => (e.id === entry.id ? entry : e));
  return { ...registry, [key]: next };
}

/** Module-level handle so we can drop the events subscription on reconnect. */
let eventsUnsubscribe: (() => void) | null = null;
/** Generation guard so a stale events stream's onEnd doesn't trigger reconnect. */
let eventsGen = 0;
/**
 * The last daemon event this client's state includes, once its snapshots are
 * loaded: an event stream reopened from here brings what was missed, and nothing
 * needs loading again. Null while there is none (connecting, an older daemon).
 */
let eventCursor: { epoch: string; seq: number } | null = null;
/** Periodic health probe that detects a dropped/restarted transport. */
let healthTimer: ReturnType<typeof setInterval> | null = null;
/** Pending delayed reconnect (e.g. after a 429 lockout); cleared before re-arming. */
let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
/** Guards against overlapping reconnect loops. */
let reconnecting = false;
/**
 * Generation guard for the reconnect flow, mirroring {@link eventsGen}. Every
 * reconnect path (the backoff loop, the locked-reconnect path, and the
 * reconnect-driven branch of establish) captures the current value and bails
 * after each `await` if it changed. Bumped by stopReconnect/connect/
 * scheduleLockedReconnect so a new flow preempts any old loop suspended on an
 * untracked `delay()` timer (whose setTimeout we cannot clear directly).
 */
let reconnectGen = 0;
/** Consecutive 429 lockout cycles; resets on any successful connect. */
let lockedCycles = 0;

/** After this many back-to-back lockouts, stop auto-polling and let the user act. */
const MAX_LOCKED_CYCLES = 4;
/** Base delay (ms) for the locked-cycle exponential fallback (no Retry-After). */
const LOCKED_FALLBACK_BASE_MS = 8000;
/** Cap (ms) for the locked-cycle exponential fallback. */
const LOCKED_FALLBACK_CAP_MS = 120000;

/** Log why an attempt to reach the daemon failed (the connection diagnosis reads it). */
function recordFailure(error: unknown): void {
  recordConnectionFailure(classifyConnectionError(error, { online: deviceOnline() }));
}

/**
 * Whether a bearer-gated request was refused because of its credential: a 401, or a 429 (the
 * daemon locks out a dead token's address, and never refuses a valid token for it). Either way
 * re-sending the token can only fail again. The public sign-in routes' 429 (the password
 * throttle) is not this: those carry no credential.
 */
function isRefusedCredential(error: unknown): error is ApiError {
  // Only the bearer lockout's 429 (`TOO_MANY_ATTEMPTS`): other 429s on bearer-gated routes (a
  // GitHub rate limit, the push limit) say nothing about the credential.
  return (
    error instanceof ApiError &&
    (error.status === 401 || (error.status === 429 && (error.body as { code?: unknown } | null | undefined)?.code === "TOO_MANY_ATTEMPTS"))
  );
}

/** Log a refused stored credential: the diagnosis asks for a sign-in, whatever the status. */
function recordRefusedCredential(error: ApiError): void {
  recordConnectionFailure({ ...classifyConnectionError(error, { online: deviceOnline() }), kind: "unauthorized" });
}

/**
 * Failed reconnect probes since the connection was last stable. Unlike the
 * loop's own attempt count it survives a daemon that accepts the connection and
 * drops it again at once, so such a flap keeps backing off instead of redialing
 * at the shortest delay forever.
 */
let reconnectFailures = 0;
/** When the current connection was established; 0 while not connected. */
let connectedAt = 0;
/** A connection that stayed up this long resets {@link reconnectFailures}. */
const STABLE_CONNECTION_MS = 30_000;

/**
 * Capped exponential fallback (ms) for the Nth consecutive locked cycle
 * (0-based) when a 429 carries no Retry-After. Avoids an unbounded fixed 8s
 * poll: `min(base * 2 ** n, cap)`.
 */
function lockedFallbackMs(cycle: number): number {
  return Math.min(LOCKED_FALLBACK_BASE_MS * 2 ** cycle, LOCKED_FALLBACK_CAP_MS);
}

function stopHealthProbe(): void {
  if (healthTimer) {
    clearInterval(healthTimer);
    healthTimer = null;
  }
}

/** Clear any pending delayed reconnect so timers never stack. */
function clearReconnectTimer(): void {
  if (reconnectTimer) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
}

/**
 * Tear down every reconnect mechanism (probe, loop, pending timer). Bumping
 * reconnectGen preempts any loop/establish suspended on an untracked delay() so
 * it returns instead of resuming a now-stale flow.
 */
function stopReconnect(): void {
  stopHealthProbe();
  clearReconnectTimer();
  reconnecting = false;
  reconnectGen += 1;
  eventCursor = null;
}

/**
 * Enter the rate-limited (429) state: surface a clear locked message + the
 * lockout deadline, then schedule a SINGLE delayed reconnect after Retry-After
 * (or a capped exponential fallback). Tears down probes/timers first so backoffs
 * never stack and we never tight-loop on the 429.
 *
 * Guards against an unbounded locked cycle (scheduleLockedReconnect →
 * handleDisconnect → establish → 429 → …): consecutive cycles grow the fallback
 * exponentially, and after {@link MAX_LOCKED_CYCLES} we STOP auto-polling and
 * drop to a terminal state (re-prompt credentials + a Retry affordance) so a
 * client with a wrong stored credential isn't stuck cycling forever.
 *
 * Bumps reconnectGen (mirroring stopReconnect) so any loop/establish suspended
 * on an untracked delay() is preempted rather than resuming into a stale flow.
 */
function scheduleLockedReconnect(
  get: StoreApi<AppState>["getState"],
  set: StoreApi<AppState>["setState"],
  retryAfterSeconds: number | null
): void {
  stopHealthProbe();
  clearReconnectTimer();
  reconnecting = false;
  reconnectGen += 1;
  eventCursor = null;

  const cycle = lockedCycles;
  lockedCycles += 1;

  // Too many back-to-back lockouts: stop polling and drop to a terminal state so
  // a client with a wrong stored credential isn't stuck cycling forever. When
  // auth is in play, re-prompt (AuthModal); otherwise leave authPrompt cleared so
  // the ConnectionStatusToast's Retry button is the escape hatch. Both paths run
  // connect() (resetting lockedCycles) on the user's next action. lockedUntil is
  // cleared because nothing is scheduled to fire.
  if (cycle >= MAX_LOCKED_CYCLES) {
    const api = get().api;
    const authInPlay = get().authRequired && api != null;
    set({
      connectionStatus: "error",
      reconnectAttempt: 0,
      connectionError: authInPlay
        ? "Too many attempts — locked out. Re-enter your credentials to retry."
        : "Too many attempts — locked out. Press Retry to try again.",
      lockedUntil: null,
      authPrompt: authInPlay ? { connectionId: api.connection.id } : get().authPrompt
    });
    return;
  }

  // Honor Retry-After; otherwise grow the fallback exponentially (capped) so a
  // 429 without a header doesn't degenerate into a flat fixed-interval poll.
  const seconds = retryAfterSeconds ?? Math.round(lockedFallbackMs(cycle) / 1000);
  set({
    connectionStatus: "error",
    reconnectAttempt: 0,
    connectionError: `Too many attempts — locked out, retry in ${seconds}s.`,
    lockedUntil: Date.now() + seconds * 1000
  });
  const gen = reconnectGen;
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    if (gen === reconnectGen && get().api) {
      get().handleDisconnect();
    }
  }, seconds * 1000);
}

/** Intentionally drop the events subscription (bumps gen so its onEnd is ignored). */
function closeEvents(): void {
  eventsGen += 1;
  eventsUnsubscribe?.();
  eventsUnsubscribe = null;
}

/** Apply one event and move the cursor past it. */
function applyLiveEvent(get: StoreApi<AppState>["getState"], event: EventMessage): void {
  if (eventCursor && event.seq !== undefined) {
    eventCursor = { ...eventCursor, seq: event.seq };
  }
  get().applyEvent(event);
}

/**
 * Watch the open event stream. Its own traffic (a heartbeat every 15 s) proves
 * the link; only a stream gone quiet costs a /health. A silently stalled stream
 * (killed while the tab was frozen, no error ever delivered) counts as dropped
 * too, also when /health succeeds.
 */
function startHealthProbe(get: StoreApi<AppState>["getState"]): void {
  stopHealthProbe();
  healthTimer = setInterval(() => {
    const current = get().api;
    const quietMs = Date.now() - lastEventAt;
    if (!current || quietMs < EVENTS_QUIET_MS) {
      return;
    }
    if (quietMs > EVENTS_STALE_MS) {
      recordConnectionFailure({ kind: "stalled", detail: "No event or heartbeat for 45 s.", at: Date.now() });
      get().handleDisconnect();
      return;
    }
    probeHealth(get, current);
  }, EVENTS_CHECK_MS);
}

/** One /health; a failure is a disconnect, unless the stream it doubted was heard or replaced meanwhile. */
function probeHealth(get: StoreApi<AppState>["getState"], api: ApiClient): void {
  const gen = eventsGen;
  const askedAt = Date.now();
  void api.health(connectTimeout()).catch((error: unknown) => {
    if (get().api !== api || gen !== eventsGen || lastEventAt > askedAt) return;
    recordFailure(error);
    get().handleDisconnect();
  });
}

/**
 * Reopen the event stream from the cursor. `resumed`: it is live and nothing was
 * missed. `lost`: the daemon cannot continue it (it restarted, or too much
 * happened), so the state must be loaded again. `failed`: no answer.
 */
function resumeEvents(get: StoreApi<AppState>["getState"], api: ApiClient): Promise<"resumed" | "lost" | "failed"> {
  const cursor = eventCursor;
  if (!cursor) {
    return Promise.resolve("lost");
  }
  closeEvents();
  const gen = eventsGen;
  return new Promise((resolve) => {
    let live = false;
    const settle = (outcome: "resumed" | "lost" | "failed"): void => {
      clearTimeout(timer);
      if (outcome === "resumed") {
        live = true;
        startHealthProbe(get);
      } else if (gen === eventsGen) {
        closeEvents();
      }
      resolve(outcome);
    };
    const timer = setTimeout(() => settle("failed"), RESUME_TIMEOUT_MS);
    lastEventAt = Date.now();
    const unsubscribe = api.openEvents(
      (event) => {
        if (gen !== eventsGen) return;
        lastEventAt = Date.now();
        applyLiveEvent(get, event);
      },
      () => {
        if (gen !== eventsGen) {
          settle("failed");
        } else if (live) {
          get().handleDisconnect();
        } else {
          settle("failed");
        }
      },
      { after: cursor, onHello: (hello) => settle(hello.resumed && gen === eventsGen ? "resumed" : "lost") }
    );
    if (gen === eventsGen) eventsUnsubscribe = unsubscribe;
    else unsubscribe();
  });
}

/** The answers a connect needs, asked for at once: one trip instead of three on a long route. */
interface Handshake {
  auth: Promise<Awaited<ReturnType<ApiClient["authInfo"]>> | null>;
  /** `/api/info` with the stored credential; null when there is none to try. */
  info: Promise<Awaited<ReturnType<ApiClient["info"]>>> | null;
  /** The client `info` was asked with. */
  api: ApiClient;
}

/** The credential to try on this connection: the stored session, else one the connection carries. */
function knownCredential(api: ApiClient): string | undefined {
  return loadStoredToken(api.connection.endpoint) ?? asSessionToken(api.connection.password);
}

function startHandshake(api: ApiClient): Handshake {
  const credential = knownCredential(api);
  const active = credential && api.connection.password !== credential ? apiWithCredential(api, credential) : api;
  // A daemon that answered without auth info (an older build's 404) needs no
  // sign-in. A request that never got an answer is not that: proceeding
  // without the stored token would make the pre-check 401 and drop the
  // user's sign-in over a bad link — it goes to the backoff loop instead.
  const auth = active.authInfo(connectTimeout()).catch((error: unknown) => {
    if (error instanceof ApiError) return null;
    throw error;
  });
  const info = credential ? active.info(connectTimeout()) : null;
  // Awaited later, or never when /health fails first.
  auth.catch(() => undefined);
  info?.catch(() => undefined);
  if (credential) active.warmStreams();
  return { auth, info, api: active };
}

/** Host-provided connection wiring, set once via initConnections(). */
interface ConnectionSetup {
  localConnection: UiConnection;
  /** Injected transport for the local connection (desktop unix socket). */
  localTransporter?: Transporter;
  /** Custom HTTP client for remote transporters (rarely needed). */
  httpClient?: HttpClient;
  /**
   * App-config persistence. Web injects a localStorage adapter; desktop omits
   * it, so app config is read/written on the daemon (app.json), while remotes
   * always live on the daemon (shared).
   */
  appConfigAdapter?: AppConfigAdapter;
  /** Fallback for useTitlebar when app config doesn't specify it. */
  defaultUseTitlebar: boolean;
}

let setup: ConnectionSetup | null = null;

/**
 * The "home" daemon (the initial/local connection). App config and the remote
 * server list are persisted here so every client of this daemon shares them,
 * independent of which connection is currently active.
 */
let homeApi: ApiClient | null = null;

export interface UiAppConfig {
  useTitlebar: boolean;
  runInBackground: boolean;
  confirmCloseSession: boolean;
  desktopNotifications: boolean;
  usage: UsagePrefs;
  agents: AgentPrefs;
}

/** The overlapping saves of one setting: which value to show once the newest change was refused. */
class OverlappingSaves<T> {
  private newest = 0;
  private newestFailed = false;
  private savedBy = 0;
  private waiting = 0;

  /** `saved` is the value of the newest change that was taken; at first the one before any of them. */
  constructor(public saved: T) {}

  /** A save sets off; the number names it when it is answered. */
  begin(): number {
    this.waiting += 1;
    this.newestFailed = false;
    return (this.newest += 1);
  }

  /** A save was taken. True when `saved` is to be shown: every newer change was refused. */
  taken(edit: number, value: T): boolean {
    this.waiting -= 1;
    if (edit < this.savedBy) return false;
    this.savedBy = edit;
    this.saved = value;
    return this.newestFailed;
  }

  /** A save was refused. True when it was the newest: `saved` is to be shown. */
  refused(edit: number): boolean {
    this.waiting -= 1;
    if (edit !== this.newest) return false;
    this.newestFailed = true;
    return true;
  }

  /** No answer still to come changes anything. */
  get over(): boolean {
    return this.waiting === 0 || this.savedBy === this.newest;
  }
}

/** The app settings with a save on its way. */
const appConfigSaves = new Map<keyof UiAppConfig, OverlappingSaves<unknown>>();

/** The agent-settings saves on their way. A new object per run of saves, so a server switch cuts off the late ones. */
let agentPrefsSaves: OverlappingSaves<AgentPrefs> | null = null;

/**
 * The client for the home daemon's remote-server list. While the home
 * connection is the active one that is the active client: it carries the sign-in, and `homeApi`
 * (built before auth) does not. Otherwise `homeApi`: a local socket needs no sign-in, and a
 * remote home is asked with its stored one, or left alone without it.
 */
function homeClient(get: StoreApi<AppState>["getState"]): ApiClient | null {
  const active = get().api;
  if (active && setup && active.connection.id === setup.localConnection.id) return active;
  if (!homeApi || homeApi.connection.kind === "local") return homeApi;
  const token = loadStoredToken(homeApi.connection.endpoint);
  return token ? apiWithCredential(homeApi, token) : null;
}

/**
 * Save the remote-server list on the home daemon (shared across clients), without the home
 * connection itself. Answers whether it was saved; a failure raises a notice.
 */
async function persistRemotes(get: StoreApi<AppState>["getState"], connections: UiConnection[]): Promise<boolean> {
  const remotes = connections.filter((c) => c.kind === "remote" && c.id !== setup?.localConnection.id);
  try {
    // A home without a stored sign-in may need none: asked once here, for the user's own change.
    await (homeClient(get) ?? homeApi)?.saveRemotes(remotes.map(toRemoteConfig));
    return true;
  } catch (error) {
    get().setNotice({ title: "Servers", message: `Could not save the server list: ${errorText(error)}` });
    return false;
  }
}

/**
 * Forget the active connection's bearer (stored and in memory) and show the
 * sign-in prompt: a 401 means the token was revoked or lapsed, so retrying it
 * can only fail again. Stops reconnecting; the prompt's sign-in reconnects.
 */
function dropCredential(
  get: StoreApi<AppState>["getState"],
  set: StoreApi<AppState>["setState"],
  api: ApiClient,
  message: string | null = "Your session ended. Sign in again."
): void {
  stopReconnect();
  stopDraftSync();
  clearStoredToken(api.connection.endpoint);
  // The chats this device saved from that daemon go with the credential they were read under.
  void clearThreadCache(threadCacheScopeFor(api.connection));
  set({
    api: get().api === api ? apiWithCredential(api, "") : get().api,
    connectionStatus: "error",
    reconnectAttempt: 0,
    connectionError: message,
    authError: message,
    lockedUntil: null,
    authPrompt: { connectionId: api.connection.id }
  });
}

/** The daemon's browser tabs; a list that cannot be read gives `fallback`, or leaves them as they are. */
async function loadBrowsers(
  get: StoreApi<AppState>["getState"],
  set: StoreApi<AppState>["setState"],
  api: ApiClient,
  fallback?: BrowserSummary[]
): Promise<void> {
  const browsers = await api.listBrowsers().catch(() => fallback);
  if (browsers && get().api === api) set({ browsers });
}

/** A sign-in waiting for its authentication code (see `AppState.authPrompt`). */
export interface PendingSecondFactor {
  challenge: string;
  /** The normalized username the password was checked for (stored once the sign-in completes). */
  username: string;
}

const SIGN_IN_TIMED_OUT = "Sign-in timed out. Enter your password again.";

/**
 * Keep the session token a login answered: only a well-formed one is stored (with the username,
 * to pre-fill the next sign-in), then the client reconnects with it. Nothing happens when the
 * active client changed while the login was in flight.
 */
async function completeSignIn(
  get: StoreApi<AppState>["getState"],
  set: StoreApi<AppState>["setState"],
  api: ApiClient,
  username: string,
  token: string
): Promise<void> {
  if (get().api !== api || !asSessionToken(token)) {
    if (get().api === api) set({ authError: "The server sent an invalid session token." });
    return;
  }
  storeToken(api.connection.endpoint, token);
  storeUsername(api.connection.endpoint, username);
  set({ api: apiWithCredential(api, token), authPrompt: null, authError: null });
  await get().connect();
}

/** The `code` of a daemon error body (`{ code, message }`), if any. */
function apiErrorCode(error: ApiError): unknown {
  const body = error.body;
  return typeof body === "object" && body !== null ? (body as { code?: unknown }).code : undefined;
}

/** Whether the second-factor route refused the challenge itself: the sign-in restarts at the password. */
function isChallengeExpired(error: unknown): boolean {
  return error instanceof ApiError && error.status === 401 && apiErrorCode(error) === authErrorCodes.challengeExpired;
}

/** The sign-in prompt's message for a failed login (password or code step). */
function signInError(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.status === 401) {
      const code = apiErrorCode(error);
      if (code === authErrorCodes.invalidCode) return "That code didn't work.";
      if (code === authErrorCodes.challengeExpired) return SIGN_IN_TIMED_OUT;
      return "Incorrect username or password.";
    }
    if (error.status === 429) {
      const seconds = error.retryAfterSeconds;
      return seconds ? `Too many failed attempts. Try again in ${seconds}s.` : "Too many failed attempts. Try again later.";
    }
    // A 503 `SECOND_FACTOR_UNAVAILABLE` carries the remedy (`deploy.sh reset-2fa`) in its message.
    if (error.serverMessage) return error.serverMessage;
  }
  return "Could not reach the server. Try again.";
}

/** Rebuild an ApiClient for the same connection but with a bearer credential. */
function apiWithCredential(api: ApiClient, credential: string): ApiClient {
  const connection: UiConnection = { ...api.connection, password: credential };
  return new ApiClient(connection, buildTransporter(connection));
}

/** Build the transporter for a connection: local uses the injected one. */
function buildTransporter(connection: UiConnection): Transporter {
  if (setup && connection.id === setup.localConnection.id && setup.localTransporter) {
    return setup.localTransporter;
  }
  return createTransporter(connection, { httpClient: setup?.httpClient });
}

/**
 * A request for a file browser to open `path`; `nonce` changes on every request
 * so asking for the same file twice still re-opens it.
 */
export interface FileReveal {
  path: string;
  nonce: number;
  /** 1-based line (and column) to jump to in the opened file. */
  line?: number;
  column?: number;
}

/** A client-local, non-PTY tab (e.g. the file browser). */
export interface FileTab {
  id: string;
  projectPath: string;
  title: string;
  /** The latest file this tab was asked to open, if any. */
  reveal?: FileReveal;
}

/** A client-local Git tab (GitHub-Desktop-style), one per project. */
export interface GitTab {
  id: string;
  projectPath: string;
  title: string;
}

/** A client-local to-do tab. Bound to a TodoListRecord by `todoId`; `title` mirrors
 *  the record's name (kept in sync by the todo.* event handler + rename). */
export interface TodoTab {
  id: string;         // tab id
  todoId: string;
  title: string;
}

/**
 * A client-local whiteboard tab (the Excalidraw plugin): one `.excalidraw`
 * file of the project, one tab per file; `title` is the file name without the
 * extension.
 */
export interface WhiteboardTab {
  id: string;
  projectPath: string;
  path: string;
  title: string;
}

/**
 * A client-local automated-workflow editor tab. Bound to
 * a workflow by `workflowId`, one per workflow per project; `title` mirrors
 * the workflow's name (kept in sync by `workflow.upserted`), and `runId` is the
 * run the editor shows in its run view, when one was asked for. The tab is a
 * view, not a binding: it opens in the project the rail is on, whatever
 * project the workflow runs in.
 */
export interface WorkflowTab {
  id: string;
  projectPath: string;
  workflowId: string;
  title: string;
  runId?: string | null;
}

/**
 * What the Knowledge view is asked to show: an entry or a concept, selected in
 * its side panel. `nonce` moves with every request, so asking for the same item
 * again (a citation clicked twice) selects it again after the panel closed.
 */
export interface KnowledgeFocus {
  kind: "entry" | "concept";
  id: string;
  nonce: number;
}

/**
 * The Knowledge view (the Knowledge Graph plugin): the server's one knowledge
 * base, so a server-level view rather than a project tab. While `open` it fills
 * the main area — the project's tab strip and tabs included — whichever project
 * (or none) is current; `focus` is what it was last asked to show. Client-local
 * and in memory only, never persisted.
 */
export interface KnowledgeViewState {
  open: boolean;
  focus: KnowledgeFocus | null;
}

/**
 * Whether a server-level view (Knowledge, the Devices fleet, or Usage) covers
 * the main area: the project's tabs are hidden and inactive under it, and the
 * right rail and the phone's bottom bars step aside. At most one shows.
 */
export function serverViewOpen(state: Pick<AppState, "knowledgeView" | "devicesFleetOpen" | "usageViewOpen">): boolean {
  return state.knowledgeView.open || state.devicesFleetOpen || state.usageViewOpen;
}

/**
 * A tab in the current project. `agent-chat` is its own arm, not a `kind` check, because
 * PTY-only surfaces (the mobile key bar) key off `type === "session"`. Chat tabs read the
 * summary only, never the thread.
 */
export type ProjectTab =
  | { id: string; type: "session"; session: SessionSummary }
  | { id: string; type: "agent-chat"; sessionId: string; session: SessionSummary }
  | { id: string; type: "files"; title: string; reveal?: FileReveal }
  | { id: string; type: "git"; title: string }
  | { id: string; type: "todo"; todoId: string; title: string }
  | { id: string; type: "workflow"; workflowId: string; title: string; runId?: string | null }
  | { id: string; type: "whiteboard"; path: string; title: string }
  | { id: string; type: "browser"; browser: BrowserSummary }
  | { id: string; type: "desktop"; desktop: DesktopSummary };

/** Where the launch dialog opens: a project, and a running desktop or "New desktop" (null). */
export interface LaunchDialogTarget {
  projectPath: string;
  targetDesktopId: string | null;
}

/** The two arms that carry a daemon session. */
export type SessionProjectTab = Extract<ProjectTab, { type: "session" } | { type: "agent-chat" }>;

/** True for both session arms — what rename, reorder and drag are offered on. */
export function isSessionTab(tab: ProjectTab): tab is SessionProjectTab {
  return tab.type === "session" || tab.type === "agent-chat";
}

/** Either session arm's summary; `null` for a client-local tool tab. */
export function tabSession(tab: ProjectTab): SessionSummary | null {
  return isSessionTab(tab) ? tab.session : null;
}

/**
 * Everything a launch collects, in one object (see `openTab`).
 */
export interface OpenTabRequest {
  kind: SessionKind;
  refId: string;
  title?: string;
  accountId?: string;
  /**
   * A first line TYPED into the new session's PTY by the daemon right after
   * spawn (see `createProjectWithCommand`). Terminals only.
   */
  initialCommand?: string;
  /** The chat block. Required in practice for `kind: "agent-chat"`. */
  chat?: CreateAgentChatSessionFields;
  // boxes: a shell attached to one of a chat's temporary boxes (its "Watch" button).
  /** Start the shell in this box instead of on this host (`CreateSessionRequest.boxId`). */
  boxId?: string;
}

/** What the tab strip + MainView are showing. A project (full tab set) or a
 *  workspace (to-do tabs only). The `key` is the map key for all per-context tab state:
 *  project path (never collides with) workspace name (names have no "/"; paths are absolute). */
export type TabContext =
  | { kind: "project"; key: string; project: ProjectSummary }
  | { kind: "workspace"; key: string; workspace: string };

/** Resolve the active context from navigation. Project wins when both are set. */
function currentContext(state: Pick<AppState, "currentProject" | "currentWorkspace">): TabContext | null {
  if (state.currentProject) {
    return { kind: "project", key: state.currentProject.path, project: state.currentProject };
  }
  if (state.currentWorkspace) {
    return { kind: "workspace", key: state.currentWorkspace, workspace: state.currentWorkspace };
  }
  return null;
}

// Monotonic sequence bumped on every "session.activity" event. `loadSessions`
// snapshots the counter before its (awaited) fetch, then refuses to let the
// snapshot overwrite any activity entry an event freshened *while the fetch was
// in flight* — otherwise a "needs your input" dot that arrived mid-fetch would
// revert to the older listSessions state until the next event. Module-level (the
// store is a singleton) and read at set-time, so overlapping loadSessions calls
// each compare against their own start marker and race safely.
let activityEventSeq = 0;
const activityEventSeqById = new Map<string, number>();

function bumpActivityEventSeq(id: string): number {
  activityEventSeq += 1;
  activityEventSeqById.set(id, activityEventSeq);
  return activityEventSeq;
}

/** Drop a session's activity entry (returns the same ref when absent → no-op set). */
function dropActivity(
  activityById: Record<string, SessionActivity>,
  id: string
): Record<string, SessionActivity> {
  // A session id is a UUID (never reused), so a leftover seq entry can't cause a
  // false "keep" later; we prune here only to bound the map's growth.
  activityEventSeqById.delete(id);
  if (!(id in activityById)) {
    return activityById;
  }
  const next = { ...activityById };
  delete next[id];
  return next;
}

function upsertSession(sessions: SessionSummary[], next: SessionSummary): SessionSummary[] {
  const index = sessions.findIndex((s) => s.id === next.id);
  if (index === -1) {
    return [...sessions, next];
  }
  const copy = [...sessions];
  copy[index] = { ...copy[index], ...next };
  return copy;
}

/**
 * Record a visit to a chat thread the user is **currently looking at**.
 * The rule — stamp the turn's completion, never `now()` — lives in
 * `lib/thread-visits.ts`; this is only the `SessionSummary` adapter.
 */
function visitChatThread(visits: ThreadVisits, session: SessionSummary): ThreadVisits {
  return markThreadRead(visits, session.id, session.latestTurn?.completedAt);
}

function upsertBrowser(browsers: BrowserSummary[], browser: BrowserSummary): BrowserSummary[] {
  const at = browsers.findIndex((b) => b.id === browser.id);
  if (at === -1) return [...browsers, browser];
  const next = browsers.slice();
  next[at] = browser;
  return next;
}

/** Replace a to-do record by id (or append if new). */
function upsertTodo(todos: TodoListRecord[], next: TodoListRecord): TodoListRecord[] {
  const index = todos.findIndex((t) => t.id === next.id);
  if (index === -1) {
    return [...todos, next];
  }
  const copy = [...todos];
  copy[index] = next;
  return copy;
}

/** Retitle every open tab `isBound` picks (across every context); the same map when nothing changed, so `useProjectTabs`' memo holds. */
function retitleTabs<T extends { title: string }>(
  map: Record<string, T[]>,
  isBound: (tab: T) => boolean,
  title: string
): Record<string, T[]> {
  let changed = false;
  const next: Record<string, T[]> = {};
  for (const [key, tabs] of Object.entries(map)) {
    const hit = tabs.some((t) => isBound(t) && t.title !== title);
    next[key] = hit ? tabs.map((t) => (isBound(t) ? { ...t, title } : t)) : tabs;
    if (hit) changed = true;
  }
  return changed ? next : map;
}

export interface CreateProjectWithCommandOptions {
  /**
   * The command is a typed `git clone`: follow the project's git status until
   * it shows its repo, so it moves into its sidebar repo group when it lands.
   */
  followClone?: boolean;
}

export interface AppState {
  api: ApiClient | null;
  connectionStatus: ConnectionStatus;
  /** >0 while auto-reconnecting (drives the "Reconnecting… attempt N" toast). */
  reconnectAttempt: number;
  /** Human-readable reason for an errored/locked connection (UI message). */
  connectionError: string | null;
  /** Epoch ms until which we're rate-limited (429); reconnect waits past this. */
  lockedUntil: number | null;

  // connections (local daemon + user-added remotes)
  connections: UiConnection[];
  /** The connection the client started with (on web a "remote" one), which cannot be removed. */
  homeConnectionId: string | null;
  activeConnectionId: string | null;

  // app config + settings modal
  appConfig: UiAppConfig;
  settingsOpen: boolean;
  /** Tab id awaiting a close-confirm prompt (null = no prompt open). */
  pendingCloseTabId: string | null;
  /** Mobile off-canvas sidebar drawer. */
  sidebarDrawerOpen: boolean;

  // auth (web → password-protected HTTP daemon)
  /**
   * The open sign-in prompt. `secondFactor` is set while it asks for an authentication code: the
   * daemon accepted the password and answered a challenge. It lives only here (never stored), and
   * any prompt opened anew (`{ connectionId }`) starts back at the password.
   */
  authPrompt: { connectionId: string; secondFactor?: PendingSecondFactor } | null;
  /** Whether the active connection requires a sign-in (its `/api/auth/info`). */
  authRequired: boolean;
  /** Whether the active connection's auth needs a username (UI hint). */
  authRequiresUsername: boolean;
  /** Why the last sign-in failed or the session ended (shown in the sign-in prompt). */
  authError: string | null;

  // navigation
  currentWorkspace: string | null;
  currentProject: ProjectSummary | null;

  // data
  registry: RegistryResponse;
  usage: UsageResponse | null;
  /** This device's clock when {@link usage} arrived (never compared with the daemon's `asOf`). */
  usageReceivedAt: number | null;
  usageTokens: UsageTokensResponse | null;
  agentAccounts: AgentAccountsResponse | null;
  /**
   * The Grok and Codex device-code links as the daemon reports them, each null
   * before first load; live via `<agent>-link.changed` on the agent-accounts
   * channel.
   */
  deviceLinks: Record<DeviceLinkAgent, DeviceLinkStatus | null>;
  /** Claude's sign-in link, likewise; live via `claude-link.changed`. */
  claudeOAuthLink: ClaudeOAuthLinkStatus | null;
  workspaces: WorkspaceSummary[];
  /** "Protect archived data" daemon flag (UI curtain; loaded on connect). */
  protectArchived: boolean;
  /**
   * Whether `protectArchived` reflects a value actually read from this daemon.
   * False while the connect-time fetch is in flight and after a failed fetch —
   * consumers must treat "not yet known" as protected (fail closed) rather than
   * as off, and may re-run `loadProtectArchived()` to self-heal.
   */
  protectArchivedLoaded: boolean;
  accounts: AccountSummary[];
  workspacesLoading: boolean;
  projects: ProjectSummary[];
  projectsLoading: boolean;
  /** Daemon-owned recent-projects list (newest first); live via `recentProjects.changed`. */
  recentProjects: RecentProjectSummary[];
  /**
   * Past agent conversations per project path. A missing key means "never
   * fetched" (the scan is ~1s, so consumers render a loading state for it); an
   * empty array means "fetched, none". Invalidated when a session is opened or
   * closed in that project.
   */
  agentConversationsByProject: Record<string, AgentConversationSummary[]>;

  /** All daemon sessions; a project's sessions are its tabs. */
  sessions: SessionSummary[];
  /** All server-side browser tabs; a project's browsers are its tabs (after sessions). */
  browsers: BrowserSummary[];
  /** All server-side desktops; a project's desktops are its tabs (after browsers). */
  desktops: DesktopSummary[];
  /**
   * The daemon's desktop prerequisites, or null before the first fetch, on a
   * daemon without desktops (404) and after a failed fetch.
   */
  desktopHost: DesktopHostStatus | null;
  /** Installing this host's missing desktop packages: in progress, or why the last try failed. */
  desktopHostInstall: { installing: boolean; error: string | null };
  /**
   * Built-in plugins (Settings → Plugins), or null until the section first
   * loads them on this connection; live via `plugins.changed`.
   */
  plugins: PluginInfo[] | null;
  /** The open launch dialog, or null. */
  launchDialog: LaunchDialogTarget | null;
  /** Client-derived working/idle + attention per session id (drives the status dot). */
  activityById: Record<string, SessionActivity>;
  /**
   * A resume launch in flight (`openTab` with `chat.resume`): its project's
   * main view shows the chat loading screen over everything until the tab
   * exists, and the same conversation cannot be launched a second time.
   */
  openingChat: {
    projectPath: string;
    conversationId: string;
    title: string;
    refId: string;
  } | null;
  /**
   * Transient notice for a refused resume: the daemon answered
   * `RESUME_UNAVAILABLE` (the conversation id is unusable, or this agent has no
   * resume flag), so NO session was created. Carries what's needed to offer a
   * fresh session instead. Advisory, dismissible, never persisted.
   */
  resumeError: {
    agentId: string;
    agentName: string;
    message: string;
    /**
     * The exact launch parameters of the refused attempt. "Start fresh" replays
     * them (same identity, same project) instead of inheriting whatever happens
     * to be current when the user clicks — a resume refused in project A must
     * not silently open a session in project B.
     */
    accountId?: string;
    projectPath: string;
    /** Which kind the refused attempt was, so "Start fresh" opens the same one. */
    kind: SessionKind;
    /** The chat launch fields of the refused attempt, minus its `resume`. */
    chat?: CreateAgentChatSessionFields;
  } | null;
  /**
   * Auth-error toasts the user has closed, as `sessionId\u0000message`. The
   * publisher re-fires on every coarse `agent.providers.changed` while a
   * provider stays signed out, so without this a dismissal never sticks.
   */
  dismissedAgentAuthErrors: string[];
  /**
   * Notice that a chat provider's credential is missing or expired. It carries its own
   * "Open Settings → Accounts" action, so it is separate from `notice`. Dismissible, never persisted.
   */
  agentAuthError: AgentAuthNotice | null;
  /**
   * Provider rate-limit windows harvested from the chat streams'
   * `account.rate-limits.updated`, merged **by window id** per agent so a
   * sparse update only replaces the windows it names. Read by the Settings usage
   * overview alongside the daemon's own `usage` snapshot; never persisted (a
   * window is only as good as the live thread that reported it).
   */
  providerRateLimits: Record<string, ProviderUsageWindow[]>;
  /**
   * Which Settings section to open on. `null` = the default landing section.
   * Set by the surfaces that deep-link into Settings (the agent-auth toast).
   */
  settingsSection: string | null;
  /** The setting of that section to bring into view, by its label. */
  settingsSetting: string | null;
  /**
   * Transient after-the-fact notice with no action of its own (e.g. "the
   * project was created, but its setup command could not be started"). Rendered
   * by the shared toast stack; advisory, dismissible, never persisted.
   */
  notice: { title?: string; message: string } | null;
  /** Client-local tool tabs (file browser) per project path. */
  fileTabsByProject: Record<string, FileTab[]>;
  /** Client-local Git tabs (GitHub-Desktop-style) per project path. */
  gitTabsByProject: Record<string, GitTab[]>;
  /** Client-local to-do tabs per context key (project path *or* workspace name). */
  todoTabsByContext: Record<string, TodoTab[]>;
  /** Client-local automated-workflow editor tabs per project path. */
  workflowTabsByProject: Record<string, WorkflowTab[]>;
  whiteboardTabsByProject: Record<string, WhiteboardTab[]>;
  /** The server-level Knowledge view: whether it covers the main area, and what it shows. */
  knowledgeView: KnowledgeViewState;
  /** The server-level Devices fleet view covers the main area; client-local, in memory. */
  devicesFleetOpen: boolean;
  /** The server-level Usage view (history, cost and limits) covers the main area; client-local, in memory. */
  usageViewOpen: boolean;
  /** The tab the Usage view was asked to open on (overrides its saved tab for that opening), or null. */
  usageViewTab: UsageTab | null;
  /** Server cache of to-do records (all loaded scopes/refs). */
  todos: TodoListRecord[];
  /**
   * Client-local active tab id per **context key** — a project path *or* a
   * workspace name (they can't collide: paths are absolute, names have no "/").
   */
  activeTabByProject: Record<string, string | null>;
  /** Per-project layout choice (tab view vs grid view); persisted client-side. */
  viewModeByProject: Record<string, ViewMode>;
  /** Last account chosen per agent in the launcher (client-local, persisted). */
  preferredAccountByAgent: Record<string, string>;
  /** Last model chosen per agent in the launcher (client-local, persisted). */
  preferredModelByAgent: Record<string, string>;
  /** The last full model selection (model + options) per agent, from the composer's pickers too. */
  preferredModelSelectionByAgent: Record<string, ModelSelection>;
  /**
   * The Agent Profile last picked per agent, from the composer's
   * profile chip; an agent with no entry is Global. A new chat and a resume launch with it.
   * Per daemon connection (loaded on a switch); pruned to the ids the daemon's profile list
   * has, and an agent's pick is forgotten when a launch with it is refused as gone.
   */
  preferredProfileByAgent: Record<string, string>;
  /**
   * Agent-chat composer + launcher preferences, per device:
   * steer-vs-queue, skills under `/`, and the last permission mode
   * picked per agent. Persisted client-side through a validating loader.
   */
  chatPrefs: ChatPrefs;
  /**
   * Per-device last-visit stamps for chat tabs. Unread is derived from
   * these and `SessionSummary.latestTurn.completedAt`; it is deliberately NOT
   * the same thing as needs-attention, which the daemon owns.
   */
  threadVisits: ThreadVisits;
  /** Global terminal font size (px); persisted client-side, per device. */
  terminalFontSize: number;
  /** Colour scheme; persisted client-side, per device. See lib/theme.ts. */
  colorScheme: ColorScheme;
  /** Light/dark preference (may be "system"/"dynamic"); persisted client-side. */
  themeMode: ThemeMode;
  /** {@link themeMode} collapsed to the two values the CSS knows. Not persisted. */
  resolvedMode: ResolvedMode;
  /** Global sidebar width (px); persisted client-side, per device. */
  sidebarWidth: number;
  /** Per-project pane-split widths (px); persisted client-side, per device. */
  paneSizesByProject: Record<string, PaneSizes>;
  /** Per-project grid-view track fraction weights; persisted client-side, per device. */
  gridTracksByProject: Record<string, GridTracks>;

  connect: () => Promise<void>;
  /** Establish a connected session on an ApiClient (auth, load, subscribe, probe). */
  establish: (api: ApiClient, handshake?: Handshake) => Promise<void>;
  /** Called when the transport drops; runs the reconnect loop. */
  handleDisconnect: () => void;
  /**
   * The page regained visibility/focus/network (tab return, PWA resume, radio
   * back). Mobile browsers freeze hidden tabs and kill their connections, so
   * every timer-driven recovery path stalls until now — probe/short-circuit
   * everything immediately instead of waiting for thawed backoff timers.
   */
  wakeConnections: () => void;

  // connection management
  initConnections: (setup: ConnectionSetup) => Promise<void>;
  selectConnection: (id: string) => Promise<void>;
  /** Add a server and answer its id, or null (with a notice) when the list could not be saved. */
  addRemote: (input: { name: string; baseUrl: string }) => Promise<string | null>;
  /** Remove a server (going home when it is the active one); the home itself cannot be removed. It stays, with a notice, when the list could not be saved. */
  removeRemote: (id: string) => Promise<void>;
  loadRemotes: () => Promise<void>;
  /**
   * A bearer-gated request `api` made was refused for its credential (401, or a 429: the daemon
   * locks out only dead tokens): forget the credential and show the sign-in prompt. Ignored for
   * any other error, a replaced client, or one without a credential.
   */
  credentialRefused: (api: ApiClient, error: unknown) => void;

  // git accounts (daemon-persisted; shared across clients of this daemon)
  loadAccounts: () => Promise<void>;
  /** Connect a provider account (GitHub PAT, Bitbucket Cloud/DC token). */
  addAccount: (input: CreateAccountRequest) => Promise<AccountSummary>;
  removeAccount: (id: string) => Promise<void>;
  testAccount: (id: string) => Promise<AccountTestResult>;
  /** Repos the account can reach (for the clone picker). */
  listRepos: (accountId: string) => Promise<RepoSummary[]>;
  /** Owners the account can create repos under (for the create-owner picker). */
  listOwners: (accountId: string) => Promise<OwnerSummary[]>;
  /**
   * Persist a token (enables repo access); refetches accounts so repoAccess
   * flips. `tokenExpiresAt` is user-entered (Bitbucket tokens always expire).
   */
  setAccountToken: (accountId: string, token: string, tokenExpiresAt?: string) => Promise<void>;
  /** Bitbucket DC manual-key flow: verify the pasted key landed; refetches accounts. */
  confirmAccountKey: (accountId: string) => Promise<void>;

  // app config + settings
  loadAppConfig: () => Promise<void>;
  setSettingsOpen: (open: boolean) => void;
  setSidebarDrawer: (open: boolean) => void;
  updateAppConfig: (patch: Partial<UiAppConfig>) => Promise<void>;
  /** Read `appConfig.agents` from the connected daemon (see updateAgentPrefs). */
  loadAgentPrefs: () => Promise<void>;
  /** Persist `appConfig.agents` to the connected daemon (see updateAgentPrefs). */
  updateAgentPrefs: (next: AgentPrefs) => Promise<void>;

  // auth
  /**
   * Sign in with the password: the daemon returns a session token, the only thing stored — or,
   * with its second factor on, a challenge that switches the prompt to the code step.
   */
  submitCredentials: (username: string, password: string) => Promise<void>;
  /** Finish a challenged sign-in with an authenticator or recovery code. */
  submitSecondFactor: (code: string) => Promise<void>;
  /** Revoke this client's session on the daemon, forget its token and show the sign-in prompt. */
  signOut: () => Promise<void>;

  loadWorkspaces: () => Promise<void>;
  createWorkspace: (name: string, gitAccountId?: string) => Promise<void>;
  deleteWorkspace: (name: string) => Promise<void>;
  openWorkspace: (name: string) => Promise<void>;
  closeWorkspace: () => void;

  loadProjects: () => Promise<void>;
  createProject: (req: CreateProjectRequest) => Promise<void>;
  /**
   * Create the project, open it, then TYPE `command` into a fresh shell tab in
   * its directory. The scaffolder/clone runs in front of the user (interactive
   * prompts included) — the daemon never executes it.
   */
  createProjectWithCommand: (
    req: CreateProjectRequest,
    command: string,
    options?: CreateProjectWithCommandOptions
  ) => Promise<void>;
  deleteProject: (project: ProjectSummary) => Promise<void>;
  openProject: (project: ProjectSummary) => void;
  /** Fetch the daemon-owned recent-projects list into the store. */
  loadRecentProjects: () => Promise<void>;
  /**
   * Record an interaction with `project` (defaults to the current one). The
   * single choke point every navigation path funnels through — fire-and-forget,
   * never blocks or fails a navigation.
   */
  markProjectInteracted: (project?: ProjectSummary | { path: string }) => void;
  /** Navigate to a recent entry: select its workspace, then open the project. */
  openRecentProject: (recent: RecentProjectSummary) => Promise<void>;
  /** Cached per project; pass `force` to bypass the cache (e.g. a manual refresh). */
  loadAgentConversations: (
    projectPath: string,
    force?: boolean
  ) => Promise<AgentConversationSummary[]>;
  setWorkspaceArchived: (name: string, isArchived: boolean) => Promise<void>;
  setProjectArchived: (project: ProjectSummary, isArchived: boolean) => Promise<void>;
  loadProtectArchived: () => Promise<void>;
  setProtectArchived: (enabled: boolean) => Promise<void>;

  loadSessions: () => Promise<void>;
  loadRegistry: () => Promise<void>;
  loadUsage: (force?: boolean) => Promise<void>;
  /** True when an answer landed; false when the request failed or the app left that daemon. */
  loadUsageTokens: (force?: boolean) => Promise<boolean>;
  loadAgentAccounts: () => Promise<void>;
  /** Fetch a device-code link's state into the store. */
  loadDeviceLink: (agent: DeviceLinkAgent) => Promise<void>;
  /** Fetch Claude's sign-in link state into the store. */
  loadClaudeOAuthLink: () => Promise<void>;
  installAgent: (id: string) => Promise<void>;
  updateAgent: (id: string) => Promise<void>;
  /**
   * Launch a tab in the current project.
   *
   * An options object rather than positionals: the terminal path already took
   * seven, and a chat launch adds a whole `chat` block on top —
   * account, model selection, runtime mode and an optional resume cursor.
   *
   * Resolves to the created session, or `undefined` when nothing launched (no
   * api, or a refused resume).
   */
  openTab: (request: OpenTabRequest) => Promise<SessionSummary | undefined>;
  /**
   * Thread lineage: fork a chat tab from a message into a
   * new tab of the same project, and open it. Rejects with the daemon's
   * refusal (an `ApiError`) — a reply still being written, a host that needs
   * its update — for the caller to show.
   */
  forkChatTab: (sessionId: string, request: ForkSessionRequest) => Promise<ForkSessionResponse>;
  /**
   * "Continue in another agent…" asked for a whole chat from outside its view (the tab's menu):
   * the tab is opened and its view, once it sees this, opens the picker and clears it.
   */
  continueInRequest: { sessionId: string } | null;
  requestContinueIn: (sessionId: string) => void;
  clearContinueInRequest: () => void;
  /** Dismiss the transient refused-resume notice. */
  dismissResumeError: () => void;
  /** Raise the chat provider auth-error toast. Replaces any current one. */
  reportAgentAuthError: (error: AgentAuthNotice) => void;
  /** Dismiss the chat provider auth-error toast. */
  dismissAgentAuthError: () => void;
  /**
   * Merge a chat stream's `account.rate-limits.updated` into the usage overview
   * **by window id**: windows the update does not name stay as they were.
   */
  applyProviderRateLimits: (agentRefId: string, update: ProviderUsageLimitsUpdate) => void;
  /** Open Settings, optionally on a named section (the auth toast's action) and at one of its settings. */
  openSettings: (section?: string, setting?: string) => void;
  /**
   * Act on `resumeError`: start a FRESH session with the same agent, account and
   * model, in the project the refused resume targeted (navigating there first
   * when the user has moved on since).
   */
  startFreshFromResumeError: () => Promise<void>;
  /** Raise the transient after-the-fact notice (replaces any current one). */
  setNotice: (notice: { title?: string; message: string }) => void;
  /** Dismiss the transient after-the-fact notice. */
  dismissNotice: () => void;
  openFileBrowser: () => void;
  /**
   * Open absolute `path` in the current project's file browser: its first Files
   * tab when there is one, otherwise a new one. `position` jumps to a line.
   */
  revealInFileBrowser: (path: string, position?: { line?: number; column?: number }) => void;
  openGit: () => void;
  /** Open (or focus) the whiteboard tab of `.excalidraw` file `path` in the current project. */
  openWhiteboard: (path: string) => void;
  /**
   * Create a new empty whiteboard file in `<project>/whiteboards/` (the daemon
   * picks a free name) and open it. Raises a notice when it cannot.
   */
  createWhiteboard: () => Promise<void>;
  /**
   * Show the server-level Knowledge view over the main area, keeping what it
   * showed last. Works with or without a project; closes the mobile drawer.
   * Going to a project, a tab or a session (or opening one) leaves it again.
   */
  openKnowledge: () => void;
  /** Show the Knowledge view like {@link openKnowledge}, with entry `entryId` selected in its side panel. */
  openKnowledgeEntry: (entryId: string) => void;
  /** Leave the Knowledge view: the main area shows the current project (or landing view) again. */
  closeKnowledge: () => void;
  /**
   * Show the server-level Devices fleet view over the main area (in Knowledge's
   * place when that shows), with or without a project; closes the mobile drawer.
   * Going to a project, a tab or a session leaves it, as it leaves Knowledge.
   */
  openDevicesFleet: () => void;
  /** Leave the Devices fleet view: the main area shows the current project (or landing view) again. */
  closeDevicesFleet: () => void;
  /**
   * Show the server-level Usage view over the main area (in another server
   * view's place), on `tab` when given, else on its saved tab; closes the
   * mobile drawer. Going to a project, a tab or a session leaves it.
   */
  openUsageView: (tab?: UsageTab) => void;
  /** Leave the Usage view: the main area shows the current project (or landing view) again. */
  closeUsageView: () => void;
  /**
   * Open (or focus) the editor tab of workflow `workflowId` in project
   * `projectPath` — one per workflow, reused when open; `runId` selects a run
   * in its run view (`null` clears it; absent leaves it). `title` is used only
   * when the workflows store does not know the workflow's name yet.
   */
  openWorkflowTab: (
    projectPath: string,
    workflowId: string,
    opts?: { runId?: string | null; title?: string }
  ) => void;
  openBrowser: (url?: string) => Promise<void>;
  /** Refetch the daemon's desktop prerequisites (on connect and when the "+" menu opens). */
  loadDesktopHost: () => Promise<void>;
  /** Have the daemon install this host's missing desktop packages, then take the new status. */
  installDesktopHost: () => Promise<void>;
  upsertDesktop: (desktop: DesktopSummary) => void;
  /** Drop a desktop (and its tab and viewer prefs); the daemon side is not touched. */
  removeDesktop: (id: string) => void;
  /** `GET /api/plugins` into `plugins`. Rejects with the request's error so the section can show it. */
  loadPlugins: () => Promise<void>;
  /** Apply one plugin's state as a plugin route answered it. */
  upsertPlugin: (plugin: PluginInfo) => void;
  openLaunchDialog: (target: LaunchDialogTarget) => void;
  closeLaunchDialog: () => void;
  /**
   * `POST /api/desktops` (with its first app), then open its tab. Rejects with
   * the daemon's error so the launch dialog can show it.
   */
  createDesktopWithApp: (request: CreateDesktopRequest) => Promise<DesktopSummary>;
  /** `POST /api/desktops/:id/apps`, then focus that desktop's tab. Rejects like above. */
  launchIntoDesktop: (desktopId: string, request: LaunchAppRequest) => Promise<DesktopAppSummary>;
  closeTab: (id: string) => Promise<void>;
  /**
   * Guarded close: opens a confirm for live sessions (when enabled) and for
   * desktops with running apps (always) and returns true; else closes now.
   */
  requestCloseTab: (id: string) => boolean;
  confirmCloseTab: () => void;
  cancelCloseTab: () => void;
  activateTab: (id: string) => void;
  /** Mark a chat tab unread again: a last-visit stamp 1 ms before its latest completion. */
  markTabUnread: (id: string) => void;
  setViewMode: (mode: ViewMode) => void;
  setPreferredAccount: (agent: string, accountId: string) => void;
  /** Remember `agent`'s profile; `null` is Global. */
  setPreferredProfile: (agent: string, profileId: string | null) => void;
  setPreferredModel: (agent: string, model: string) => void;
  /** Remember model AND options; also updates `preferredModelByAgent`. */
  setPreferredModelSelection: (agent: string, selection: ModelSelection) => void;
  /** The selection a launch of `model` for `agent` should carry (remembered options ride along). */
  launchSelectionFor: (agent: string, model: string) => ModelSelection;
  /** Patch the per-device agent-chat preferences and persist them. */
  setChatPrefs: (patch: Partial<ChatPrefs>) => void;
  /** Remember the permission mode a launcher row will start this agent in. */
  setPreferredRuntimeMode: (agent: string, mode: AgentRuntimeMode) => void;
  nudgeTerminalFontSize: (delta: number) => void;
  setColorScheme: (scheme: ColorScheme) => void;
  setThemeMode: (mode: ThemeMode) => void;
  /** Called by useTheme() once the settable mode has been resolved. */
  setResolvedMode: (mode: ResolvedMode) => void;
  /**
   * Set the sidebar width (clamped). Pass `persist=false` for live drag frames
   * (store-only, no localStorage write); the default `true` commits + persists.
   */
  setSidebarWidth: (px: number, persist?: boolean) => void;
  /** Reset the sidebar to its default width and persist. */
  resetSidebarWidth: () => void;
  /**
   * Set one pane split for a project (clamped). Pass `persist=false` for live
   * drag frames; the default `true` commits + persists.
   */
  setPaneSize: (projectPath: string, key: PaneSizeKey, px: number, persist?: boolean) => void;
  /** Clear one pane split for a project (falls back to its default) and persist. */
  resetPaneSize: (projectPath: string, key: PaneSizeKey) => void;
  /**
   * Set a project's grid-view track weights. Pass `persist=false` for live drag
   * frames; the default `true` commits + persists.
   */
  setGridTracks: (projectPath: string, tracks: GridTracks, persist?: boolean) => void;
  /** Clear a project's grid tracks (falls back to uniform) and persist. */
  resetGridTracks: (projectPath: string) => void;
  /**
   * Rename a session tab.
   *
   * `opts.seed` says the title is the chat shell's auto-seed from the thread's
   * first message, not something the user typed — the host keeps such a
   * title replaceable by a provider retitle. Every other caller omits it and
   * gets the manual-rename semantics.
   */
  renameTab: (id: string, title: string, opts?: { seed?: boolean }) => Promise<void>;
  reorderTabs: (orderedSessionIds: string[]) => Promise<void>;

  // to-do lists (daemon-owned, synced; scoped to a workspace name or project path)
  loadTodos: (scope: TodoScope, refKey: string) => Promise<void>;
  createTodo: (scope: TodoScope, refKey: string, name?: string) => Promise<void>;
  openTodo: (rec: TodoListRecord) => void;
  renameTodo: (id: string, name: string) => Promise<void>;
  /** Saves through `client`, by default the active one. */
  saveTodoBody: (id: string, body: string, client?: ApiClient | null) => Promise<void>;
  deleteTodo: (id: string) => Promise<void>;

  /** Locally acknowledge a session's attention (focus-on-tab; server clears on input). */
  clearSessionAttention: (id: string) => void;

  applyEvent: (event: EventMessage) => void;
}

// Read once at module load so the initial render already has the right scheme
// (useTheme only stamps the attributes; it never picks a different value).
const initialThemePrefs = loadThemePrefs();

export const useAppStore = create<AppState>((set, get) => ({
  api: null,
  connectionStatus: "connecting",
  reconnectAttempt: 0,
  connectionError: null,
  lockedUntil: null,
  connections: [],
  homeConnectionId: null,
  activeConnectionId: null,
  appConfig: DEFAULT_APP_CONFIG,
  settingsOpen: false,
  pendingCloseTabId: null,
  sidebarDrawerOpen: false,
  authPrompt: null,
  authRequired: false,
  authRequiresUsername: false,
  authError: null,
  currentWorkspace: null,
  currentProject: null,
  registry: EMPTY_REGISTRY,
  usage: null,
  usageReceivedAt: null,
  usageTokens: null,
  agentAccounts: null,
  deviceLinks: { grok: null, codex: null },
  claudeOAuthLink: null,
  workspaces: [],
  protectArchived: false,
  protectArchivedLoaded: false,
  accounts: [],
  workspacesLoading: false,
  projects: [],
  projectsLoading: false,
  recentProjects: [],
  agentConversationsByProject: {},
  sessions: [],
  browsers: [],
  desktops: [],
  desktopHost: null,
  desktopHostInstall: { installing: false, error: null },
  plugins: null,
  launchDialog: null,
  activityById: {},
  resumeError: null,
  openingChat: null,
  continueInRequest: null,
  agentAuthError: null,
  dismissedAgentAuthErrors: [],
  providerRateLimits: {},
  settingsSection: null,
  settingsSetting: null,
  notice: null,
  fileTabsByProject: {},
  gitTabsByProject: {},
  todoTabsByContext: {},
  workflowTabsByProject: {},
  whiteboardTabsByProject: {},
  knowledgeView: { open: false, focus: null },
  devicesFleetOpen: false,
  usageViewOpen: false,
  usageViewTab: null,
  todos: [],
  activeTabByProject: {},
  viewModeByProject: loadViewModes(),
  preferredAccountByAgent: loadPreferredAccounts(),
  preferredModelByAgent: loadPreferredModels(),
  preferredModelSelectionByAgent: loadPreferredModelSelections(),
  preferredProfileByAgent: {},
  chatPrefs: loadChatPrefs(),
  threadVisits: loadThreadVisits(),
  terminalFontSize: loadTerminalFontSize(),
  colorScheme: initialThemePrefs.scheme,
  themeMode: initialThemePrefs.mode,
  resolvedMode: resolveMode(initialThemePrefs.mode),
  sidebarWidth: loadSidebarWidth(),
  paneSizesByProject: loadPaneSizes(),
  gridTracksByProject: loadGridTracks(),

  connect: async () => {
    const initial = get().api;
    if (!initial) {
      return;
    }
    // A manual connect (or fresh credentials) clears any lockout/backoff state.
    // stopReconnect() bumps reconnectGen, preempting any loop suspended on an
    // untracked delay(); reset the locked-cycle counter so a fresh attempt
    // starts from a clean exponential fallback.
    stopReconnect();
    const gen = reconnectGen;
    lockedCycles = 0;
    reconnectFailures = 0;
    set({ connectionStatus: "connecting", reconnectAttempt: 0, connectionError: null, lockedUntil: null });

    // The embedded daemon is spawned asynchronously: poll /health first.
    let handshake: Handshake | undefined;
    for (let attempt = 0; attempt < 60; attempt += 1) {
      try {
        handshake = startHandshake(initial);
        const health = await initial.health(connectTimeout());
        // A late answer of a daemon the app has since left starts nothing.
        if (gen !== reconnectGen) {
          return;
        }
        noteServerHealth(checkHealth(health));
        break;
      } catch (error) {
        if (gen !== reconnectGen) {
          return;
        }
        recordFailure(error);
        await delay(500);
        if (gen !== reconnectGen) {
          return;
        }
        if (attempt === 59) {
          set({ connectionStatus: "error" });
          return;
        }
      }
    }

    try {
      await get().establish(initial, handshake);
    } catch (error) {
      // A network error during establish (after /health came back) is a
      // transient disconnect: hand off to the exponential-backoff reconnect.
      // 401/429 are handled inside establish() and never reach here.
      if (gen !== reconnectGen) {
        return;
      }
      recordFailure(error);
      get().handleDisconnect();
    }
  },

  establish: async (api, handshake = startHandshake(api)) => {
    // Reconnect-generation guard (mirrors eventsGen): capture the current gen and
    // bail after every await if a newer flow (Retry/credentials/teardown) bumped
    // it. This is what lets connect()/stopReconnect()/scheduleLockedReconnect()
    // preempt an establish that was kicked off by a reconnect loop suspended on an
    // untracked delay() — without it, the resumed loop would run a SECOND
    // establish (duplicate fan-out + double events subscription).
    const reconnectGenAtStart = reconnectGen;
    // Auth gate: restore the session token (web) or prompt.
    let active = api;
    const info = await handshake.auth;
    if (reconnectGenAtStart !== reconnectGen) {
      return;
    }
    set({ authRequired: info?.authRequired ?? false, authRequiresUsername: info?.requiresUsername ?? false });
    if (info?.authRequired) {
      // The bearer is a session token from the daemon's login: the endpoint's
      // stored one (validated) first, else one already on the connection (a
      // sign-in just now, or a token configured for this remote). Anything
      // that cannot be a token — an older build's base64("<user>:<hash>") —
      // is never sent.
      const credential = knownCredential(active);
      if (!credential) {
        stopReconnect();
        recordConnectionFailure({ kind: "unauthorized", detail: "This server needs a sign-in.", at: Date.now() });
        set({
          connectionStatus: "error",
          reconnectAttempt: 0,
          connectionError: null,
          lockedUntil: null,
          authPrompt: { connectionId: active.connection.id }
        });
        return;
      }
      if (active.connection.password !== credential) {
        // The client the handshake already asked with, unless the token changed since.
        active = handshake.api.connection.password === credential ? handshake.api : apiWithCredential(active, credential);
        set({ api: active });
      }
    }

    // CREDENTIAL PRE-CHECK: one lightweight authenticated request (GET /api/info)
    // *before* the parallel fan-out. A bad/stale credential then yields a single
    // 401 (not five), and a locked-out client a single 429 — and we never enter
    // the reconnect loop on either. Only network errors fall through to retry.
    let serverInfo: Awaited<ReturnType<ApiClient["info"]>>;
    try {
      serverInfo = await (handshake.info && active === handshake.api ? handshake.info : active.info(connectTimeout()));
    } catch (error) {
      // A newer flow preempted us while the pre-check was in flight: don't act on
      // this stale response (no creds-clear, no reschedule, no rethrow-to-retry).
      if (reconnectGenAtStart !== reconnectGen) {
        return;
      }
      if (active.connection.password && isRefusedCredential(error)) {
        // The token was revoked or lapsed (or is an old build's credential): a
        // 401, or a 429 once its refusals locked this address out — the daemon
        // never locks out a valid token. Drop it and re-prompt: the sign-in
        // goes to the public login route, under its own password throttle.
        // Do NOT fan out and do NOT reconnect (waiting out the lockout would
        // only send the dead token again).
        recordRefusedCredential(error);
        dropCredential(get, set, active);
        return;
      }
      if (error instanceof ApiError && error.status === 401) {
        // No credential to drop (a daemon that asked for none): re-prompt.
        recordFailure(error);
        dropCredential(get, set, active);
        return;
      }
      if (error instanceof ApiError && error.status === 429) {
        // Rate-limited without a credential of ours: back off until Retry-After
        // (or a capped exponential fallback) — never tight-loop.
        recordFailure(error);
        scheduleLockedReconnect(get, set, error.retryAfterSeconds);
        return;
      }
      // Transient/network error: rethrow so the caller routes it to the
      // exponential-backoff reconnect (handleDisconnect's loop, or connect()).
      // Rethrowing — rather than calling handleDisconnect() here — keeps this
      // safe when establish() is itself invoked from inside that loop.
      throw error;
    }

    // Pre-check passed: still our flow? If a newer one preempted us, bail before
    // claiming "connected" / fanning out.
    if (reconnectGenAtStart !== reconnectGen) {
      return;
    }
    noteServerInfo(serverInfo);
    // Successful connect resets the consecutive-lockout counter.
    lockedCycles = 0;
    connectedAt = Date.now();
    noteConnected(connectedAt);
    // After an outage the terminal and browser WebSockets may be deep in their
    // own backoff: the daemon answers again, so redial (or ping) them now.
    wakeSessionChannels();
    wakeBrowserChannels();
    // agentConversationsByProject: a (re)connect may be a restarted or upgraded
    // daemon, and the cache is the only place a failed scan settles as "none" —
    // dropping it here is what makes that recoverable.
    set({ connectionStatus: "connected", reconnectAttempt: 0, connectionError: null, lockedUntil: null, authPrompt: null, agentConversationsByProject: {} });

    // Live event sync — opened BEFORE the snapshot fan-out, buffering into a
    // queue until the snapshots are installed. It continues from the position
    // `/api/info` named, so whatever is published while the snapshots are being
    // read is delivered however late the stream opens. (An older daemon names
    // none: there the stream only carries what follows its opening.) Applying
    // those events after the snapshots converges: the last one of each kind is
    // same-age or newer. The stream ending unexpectedly is the primary
    // disconnect signal.
    closeEvents();
    eventCursor = null;
    let position = serverInfo.events ?? null;
    const gen = eventsGen;
    lastEventAt = Date.now();
    let eventBuffer: EventMessage[] | null = [];
    eventsUnsubscribe = active.openEvents(
      (event) => {
        lastEventAt = Date.now();
        if (eventBuffer) {
          eventBuffer.push(event);
        } else {
          applyLiveEvent(get, event);
        }
      },
      () => {
        if (gen === eventsGen) {
          get().handleDisconnect();
        }
      },
      position
        ? {
            after: position,
            onHello: (hello) => {
              if (hello.resumed) return;
              // Not continued from there (the daemon restarted since): count from here.
              position = { epoch: hello.epoch, seq: hello.seq };
              if (!eventBuffer && gen === eventsGen) eventCursor = position;
            }
          }
        : undefined
    );
    // Desktop action logs: the daemon keeps them in memory and the stream has no replay, so each
    // desktop view loads its log again (a restarted daemon's is empty).
    reloadDesktopActionLogs();

    // Started BEFORE the fan-out below: a link that dies while one of its
    // requests is in flight leaves that request hanging with no error, and the
    // fan-out — and this connect — would wait on it for good with nothing
    // watching. A disconnect it detects preempts the fan-out (`reconnectGen`),
    // which then drops its buffer and bails.
    startHealthProbe(get);

    const secretFilesWasOn = secretFilesOn(get().plugins);
    // boxes: same rule as the secret files — a reconnect with the plugin on reloads.
    const boxesWasOn = boxesOn(get().plugins);
    const knowledgeWasOn = knowledgeOn(get().plugins);
    const devicesWasOn = devicesOn(get().plugins);
    await Promise.all([
      get().loadWorkspaces(),
      get().loadRecentProjects(),
      get().loadProtectArchived(),
      get().loadSessions(),
      // Browser tabs are optional (older daemons return 404) — tolerate absence.
      loadBrowsers(get, set, active, []),
      // Desktops too (older daemons 404): tolerated the same way.
      active
        .listDesktops()
        .then(parseDesktopList, () => [])
        .then((desktops) => {
          if (get().api === active) set({ desktops });
        }),
      get().loadDesktopHost(),
      get().loadRegistry(),
      get().loadUsage(),
      get().loadAgentAccounts(),
      // Daemon-side agent prefs (Claude stream timeout). Loaded per connect so the
      // panel shows the value of the daemon that will actually launch the session
      // — including after a connection switch or a daemon restart.
      get().loadAgentPrefs(),
      // Git accounts: reloaded per connect, a restarted daemon has its own.
      get().loadAccounts(),
      // Only after the pre-check: each unauthenticated 401 counts against the login throttle.
      get().loadAppConfig(),
      get().loadRemotes(),
      // Built-in plugins gate tools (the whiteboard) outside Settings too. Fail-soft:
      // an older daemon has no plugin routes.
      get()
        .loadPlugins()
        .catch(() => undefined)
        .then(() => {
          // Secret-file vaults (own module store), only while that plugin is on. Its
          // turning on (the first list of a connection included) loads them through
          // the plugins subscription below; a reconnect with it already on reloads
          // here — the event stream has no replay.
          if (secretFilesWasOn && secretFilesOn(get().plugins) && get().api === active) {
            void loadSecretVaults(active).catch(() => undefined);
            // The named secrets (same plugin): lists on screen reload — the stream has no replay.
            invalidateSecrets();
          }
          // boxes: the plugin's boxes, providers, kinds and config changes, likewise.
          if (boxesWasOn && boxesOn(get().plugins) && get().api === active) {
            void loadBoxes(active).catch(() => undefined);
          }
          // The knowledge status and collections, likewise.
          if (knowledgeWasOn && knowledgeOn(get().plugins) && get().api === active) {
            void loadKnowledge(active).catch(() => undefined);
          }
          // The devices' hosts, leases and settings, likewise.
          if (devicesWasOn && devicesOn(get().plugins) && get().api === active) {
            void loadDevices(active).catch(() => undefined);
          }
          // boxes: with the plugin off, boxes may still be running (and billing): the list
          // is read to find them (the store keeps it only while one is). An older daemon
          // refuses the route while the plugin is off — nothing to show then.
          if (get().plugins !== null && !boxesOn(get().plugins) && get().api === active) {
            void loadBoxesList(active).catch(() => undefined);
          }
        }),
      // Repo icons + labels (own module store). Every (re)connect: the event
      // stream has no replay, so a reconnect reloads them. Fail-soft: an older
      // daemon has no route, and repos then show their defaults.
      loadRepoIdentities(active).catch(() => undefined)
    ]);
    // Preempted during the fan-out. A newer establish() tears our stream down
    // via closeEvents(), but stopReconnect()/scheduleLockedReconnect() bump
    // reconnectGen WITHOUT closing — that would leave this stream live,
    // pushing into a buffer nobody ever flushes. Drop the buffer and, if our
    // subscription is still the current one, close it ourselves.
    if (reconnectGenAtStart !== reconnectGen) {
      eventBuffer = null;
      if (gen === eventsGen) {
        closeEvents();
      }
      return;
    }

    // Snapshots installed: replay events buffered during the fan-out, then
    // switch the stream to direct delivery.
    const buffered = eventBuffer;
    eventBuffer = null;
    eventCursor = position;
    for (const event of buffered) {
      applyLiveEvent(get, event);
    }
    const hasSession = (id: string): boolean => get().sessions.some((session) => session.id === id);
    retryLost();
    void recoverRecordings(active.connection.id, hasSession);
    void connectDraftSync(active, hasSession);
  },

  handleDisconnect: () => {
    // Tear down the probe + any pending delayed reconnect so a stream `onEnd`
    // can't stack a second loop/timer; a single backoff loop owns reconnection.
    stopHealthProbe();
    clearReconnectTimer();
    if (reconnecting || get().api === null) {
      return;
    }
    reconnecting = true;
    // Only a connection that stayed up resets the backoff (see reconnectFailures).
    if (connectedAt !== 0 && Date.now() - connectedAt >= STABLE_CONNECTION_MS) {
      reconnectFailures = 0;
    }
    connectedAt = 0;

    /** The event stream continued where it left off: everything on screen is current. */
    const resumed = (): void => {
      reconnecting = false;
      connectedAt = Date.now();
      // Whatever dropped with the stream redials now instead of waiting out its own backoff.
      wakeReconnects();
      retryLost();
      if (get().connectionStatus !== "connected") {
        noteConnected(connectedAt);
        set({ connectionStatus: "connected", reconnectAttempt: 0, connectionError: null });
      }
    };

    const loop = async () => {
      // Own this reconnect generation (mirrors eventsGen). Any newer flow
      // (Retry/credentials/teardown/locked) bumps reconnectGen; after each await
      // we bail so a loop resumed from an untracked delay() can't run a SECOND
      // establish concurrently with the new flow.
      const gen = ++reconnectGen;
      // Most drops are a connection that died on a working network: the event
      // stream continues over a new one before anybody notices, and nothing is
      // loaded again. Only a drop that lasts is shown.
      if (eventCursor) {
        const quietUntil = Date.now() + QUIET_RESUME_MS;
        const show = setTimeout(() => {
          if (gen === reconnectGen) set({ connectionStatus: "connecting", reconnectAttempt: 1, connectionError: null });
        }, QUIET_RESUME_MS);
        try {
          for (let tries = 0; Date.now() < quietUntil; tries += 1) {
            const current = get().api;
            if (!current) break;
            const outcome = await resumeEvents(get, current);
            if (gen !== reconnectGen) return;
            if (outcome === "resumed") {
              resumed();
              return;
            }
            if (outcome === "lost") {
              eventCursor = null;
              break;
            }
            await wakeableDelay(backoffDelayMs(tries, QUIET_BACKOFF));
            if (gen !== reconnectGen) return;
          }
        } finally {
          clearTimeout(show);
        }
      }
      for (let attempt = 1; ; attempt += 1) {
        const current = get().api;
        if (!current) {
          break;
        }
        // Respect an active lockout (429): wait past it before probing again so
        // we don't hammer the rate-limited daemon.
        const lockedUntil = get().lockedUntil;
        if (lockedUntil && lockedUntil > Date.now()) {
          await delay(Math.min(lockedUntil - Date.now(), 8000));
          if (gen !== reconnectGen) {
            return;
          }
          continue;
        }
        set({ connectionStatus: "connecting", reconnectAttempt: attempt, connectionError: null });
        try {
          const handshake = eventCursor ? undefined : startHandshake(current);
          const health = await current.health(connectTimeout());
          if (gen !== reconnectGen) {
            return;
          }
          noteServerHealth(checkHealth(health));
          if (eventCursor) {
            const outcome = await resumeEvents(get, current);
            if (gen !== reconnectGen) return;
            if (outcome === "resumed") {
              resumed();
              return;
            }
            // Load everything again, also after no answer: /health just had one.
            eventCursor = null;
          }
          // Daemon is back: rebuild the client so terminals + event streams
          // re-subscribe to the (intact) sessions, then re-establish. establish()
          // runs its own auth pre-check — a 401 re-prompts and a 429 reschedules
          // its own backoff, so either way we stop looping here.
          const fresh = apiWithCredential(current, current.connection.password ?? "");
          set({ api: fresh });
          await get().establish(fresh, handshake && { ...handshake, api: fresh });
          break;
        } catch (error) {
          if (gen !== reconnectGen) {
            return;
          }
          recordFailure(error);
          // Even /health can 429 if the limiter is broadened: honor Retry-After.
          if (error instanceof ApiError && error.status === 429) {
            reconnecting = false;
            scheduleLockedReconnect(get, set, error.retryAfterSeconds);
            return;
          }
          // Wakeable: a tab-return/online event short-circuits the backoff so
          // the next probe runs immediately instead of when the timer thaws —
          // and starts the backoff over, since what made it wait has changed.
          const woken = await wakeableDelay(backoffDelayMs(reconnectFailures));
          reconnectFailures = woken ? 0 : reconnectFailures + 1;
          if (gen !== reconnectGen) {
            return;
          }
        }
      }
      reconnecting = false;
    };
    void loop();
  },

  wakeConnections: () => {
    // visibilitychange + pageshow + focus (+ online) typically fire together on
    // tab return — run the probe once, not four times.
    const now = Date.now();
    if (now - lastWakeAt < 1000) {
      return;
    }
    lastWakeAt = now;

    // Terminal WS: redial a dead socket now, ping-probe a half-dead one (mobile
    // kills sockets without a close event; readyState lies).
    wakeSessionChannels();
    // Browser screencast WS: same redial/ping-probe on visibility regain.
    wakeBrowserChannels();
    wakeStreamChannels();
    // Every other pending retry (this store's backoff loop, chat streams, git
    // watches, desktop streams) runs now instead of when its timer thaws.
    wakeReconnects();

    const api = get().api;
    if (!api) {
      return;
    }
    if (reconnecting) {
      // A backoff loop is mid-wait: wakeReconnects() above retried it NOW.
      return;
    }
    const status = get().connectionStatus;
    if (status === "connected") {
      // The tab may have been frozen: the /events stream can be dead without its
      // onEnd having been delivered yet. Probe immediately rather than waiting
      // for the 4s interval (throttled to ≥60s while hidden) to notice.
      if (now - lastEventAt > EVENTS_STALE_MS) {
        recordConnectionFailure({ kind: "stalled", detail: "No event or heartbeat for 45 s.", at: now });
        get().handleDisconnect();
      } else if (now - lastEventAt > EVENTS_FRESH_MS) {
        probeHealth(get, api);
      }
      return;
    }
    if (status === "error") {
      // Auto-retry the transient give-up state, but never past an auth prompt
      // (needs the user) or an active 429 lockout (would hammer the limiter).
      const lockedUntil = get().lockedUntil;
      if (get().authPrompt || (lockedUntil && lockedUntil > Date.now())) {
        return;
      }
      void get().connect();
    }
    // "connecting": connect()'s own poll loop resumed with the page — let it run.
  },

  initConnections: async (nextSetup) => {
    setup = nextSetup;
    homeApi = new ApiClient(nextSetup.localConnection, buildTransporter(nextSetup.localConnection));
    set({
      connections: [nextSetup.localConnection],
      homeConnectionId: nextSetup.localConnection.id,
      activeConnectionId: nextSetup.localConnection.id,
      preferredProfileByAgent: loadPreferredProfiles(nextSetup.localConnection.id),
      appConfig: { ...DEFAULT_APP_CONFIG, useTitlebar: nextSetup.defaultUseTitlebar },
      api: homeApi
    });
    await get().connect();
  },

  loadAppConfig: async () => {
    try {
      const adapter = setup?.appConfigAdapter;
      const config = adapter ? await adapter.load() : await homeApi?.getAppConfig();
      if (config) {
        set((state) => ({
          appConfig: {
            useTitlebar: config.useTitlebar ?? state.appConfig.useTitlebar,
            runInBackground: config.runInBackground ?? state.appConfig.runInBackground,
            confirmCloseSession: config.confirmCloseSession ?? state.appConfig.confirmCloseSession,
            desktopNotifications: config.desktopNotifications ?? state.appConfig.desktopNotifications,
            usage: normalizeUsagePrefs(config.usage, state.appConfig.usage),
            // `agents` is deliberately NOT taken from `config`: it is daemon-side
            // (the daemon reads app.json at session launch), so it is owned by
            // loadAgentPrefs/updateAgentPrefs against the connected daemon, never
            // by the per-client adapter. Reading the adapter's copy here would
            // clobber the authoritative value fetched during connect.
            agents: state.appConfig.agents
          }
        }));
      }
    } catch {
      /* keep defaults */
    }
  },

  // The `agents` group is the one app-config field the DAEMON consumes: it reads
  // app.json when launching a Claude session. The other fields are client-local
  // and on web are persisted to localStorage by an AppConfigAdapter that cannot
  // reach the daemon at all — so this group gets its own load/save pair, routed
  // over the API of the currently connected daemon (the one that will run the
  // session), not through the adapter and not through `homeApi` (which is built
  // before auth and carries no credential on web).
  loadAgentPrefs: async () => {
    const api = get().api;
    if (!api) {
      return;
    }
    try {
      const config = await api.getAppConfig();
      if (get().api !== api) return;
      set((state) => ({
        appConfig: {
          ...state.appConfig,
          agents: normalizeAgentPrefs(config.agents, DEFAULT_AGENT_PREFS)
        }
      }));
    } catch {
      /* keep current (older daemon / transient failure) */
    }
  },

  updateAgentPrefs: async (next) => {
    const api = get().api;
    const saves = (agentPrefsSaves ??= new OverlappingSaves(get().appConfig.agents));
    const edit = saves.begin();
    const showSaved = () => set((state) => ({ appConfig: { ...state.appConfig, agents: saves.saved } }));
    set((state) => ({ appConfig: { ...state.appConfig, agents: next } }));
    try {
      // The PUT merges `{...current, ...body}` server-side, so sending just this
      // group leaves every other app.json field untouched.
      await api?.updateAppConfig({ agents: next });
    } catch (error) {
      // Every save carries the whole group: a newer one holds this change too, and speaks for both.
      const newest = saves.refused(edit);
      if (agentPrefsSaves !== saves) return;
      if (saves.over) agentPrefsSaves = null;
      if (!newest) return;
      // Don't leave the UI showing a value the daemon never accepted.
      showSaved();
      // The control that made the change says so.
      throw error;
    }
    const show = saves.taken(edit, next);
    if (agentPrefsSaves !== saves) return;
    if (saves.over) agentPrefsSaves = null;
    if (show) showSaved();
  },

  loadRemotes: async () => {
    const client = homeClient(get);
    if (!client || !setup) {
      return;
    }
    try {
      const home = setup.localConnection;
      // A list saved by an older build may name the home connection too.
      const remotes = (await client.listRemotes()).filter((remote) => remote.id !== home.id).map(toUiConnection);
      set({ connections: [home, ...remotes] });
    } catch (error) {
      // A refused sign-in asks for a new one; anything else keeps local only.
      get().credentialRefused(client, error);
    }
  },

  credentialRefused: (api, error) => {
    // Only the live client's own credential: a late answer to a replaced
    // client, or a client that sent none, has nothing to drop.
    if (get().api !== api || !api.connection.password || !isRefusedCredential(error)) {
      return;
    }
    recordRefusedCredential(error);
    dropCredential(get, set, api);
  },

  // A plain open drops any earlier deep link, so it lands on the last page.
  setSettingsOpen: (open) =>
    set(open ? { settingsOpen: true, settingsSection: null, settingsSetting: null } : { settingsOpen: false }),


  setSidebarDrawer: (open) => set({ sidebarDrawerOpen: open }),

  updateAppConfig: async (patch) => {
    const before = get().appConfig;
    const appConfig = { ...before, ...patch };
    const edits = (Object.keys(patch) as Array<keyof UiAppConfig>).map((key) => {
      const saves = appConfigSaves.get(key) ?? new OverlappingSaves<unknown>(before[key]);
      appConfigSaves.set(key, saves);
      return { key, saves, edit: saves.begin() };
    });
    const settle = (toShow: (change: (typeof edits)[number]) => boolean) => {
      const shown = edits.filter(toShow);
      for (const { key, saves } of edits) {
        if (saves.over && appConfigSaves.get(key) === saves) appConfigSaves.delete(key);
      }
      const saved = Object.fromEntries(shown.map(({ key, saves }) => [key, saves.saved]));
      set((state) => ({ appConfig: { ...state.appConfig, ...saved } }));
    };
    set({ appConfig });
    const adapter = setup?.appConfigAdapter;
    const full = {
      version: 1 as const,
      activeConnectionId: get().activeConnectionId ?? "local",
      ...appConfig
    };
    // `agents` belongs to the CONNECTED daemon (loadAgentPrefs/updateAgentPrefs
    // own it), while `homeApi` is the local one. Sending it here would copy a
    // remote's claudeTimeoutMinutes into the local app.json whenever any other
    // app setting is toggled while connected to that remote. The adapter branch
    // keeps it as the documented write-only cache (nothing reads it back).
    const { agents: _agents, ...localPersisted } = appConfig;
    try {
      await (adapter ? adapter.save(full) : homeApi?.updateAppConfig(localPersisted));
    } catch (error) {
      // Nothing took these values: back to the saved ones, except where a newer change is on its way.
      settle(({ saves, edit }) => saves.refused(edit));
      // The control that made the change says so.
      throw error;
    }
    settle(({ key, saves, edit }) => saves.taken(edit, patch[key]));
  },

  submitCredentials: async (username, password) => {
    const api = get().api;
    if (!api) {
      return;
    }
    // The password goes to the daemon once; what comes back is a revocable
    // session token, the only thing kept (with the username, to pre-fill the
    // next sign-in). The login route is public, so `api`'s own (dead) bearer is
    // irrelevant here.
    const normalizedUser = username.trim().toLowerCase();
    let token: string;
    try {
      const answer = await api.login({ username: normalizedUser, password });
      if (isSecondFactorChallenge(answer)) {
        // The password was right; the code step finishes the sign-in. The challenge stays in
        // memory with the prompt (never stored) and dies with it.
        if (get().api !== api) return;
        set({
          authPrompt: { connectionId: api.connection.id, secondFactor: { challenge: answer.challenge, username: normalizedUser } },
          authError: null
        });
        return;
      }
      token = answer.token;
    } catch (error) {
      // A login route's 401 is a wrong password, never a dead session: no credential is dropped.
      if (get().api !== api) return;
      set({ authError: signInError(error) });
      return;
    }
    await completeSignIn(get, set, api, normalizedUser, token);
  },

  submitSecondFactor: async (code) => {
    const api = get().api;
    const pending = get().authPrompt?.secondFactor;
    const entered = code.trim();
    if (!api || !pending || get().authPrompt?.connectionId !== api.connection.id || !entered) {
      return;
    }
    // Expiry is the daemon's call (`CHALLENGE_EXPIRED`): its `expiresAt` is on the server's clock,
    // which this device's need not match.
    let token: string;
    try {
      token = (await api.loginSecondFactor({ challenge: pending.challenge, code: entered })).token;
    } catch (error) {
      // Only the prompt that sent this code takes its answer (not one the user left with Back or
      // Cancel, or another server's).
      if (get().api !== api || get().authPrompt?.secondFactor !== pending) return;
      if (isChallengeExpired(error)) set({ authPrompt: { connectionId: api.connection.id }, authError: SIGN_IN_TIMED_OUT });
      else set({ authError: signInError(error) });
      return;
    }
    await completeSignIn(get, set, api, pending.username, token);
  },

  signOut: async () => {
    const api = get().api;
    if (!api || api.connection.kind === "local") {
      return;
    }
    // Close the event stream first: the daemon ends it when the session is
    // revoked, and that end must not read as a disconnect to recover from.
    // Then revoke (best effort: an unreachable daemon still loses this
    // client's copy, and the session lapses on its own).
    stopReconnect();
    closeEvents();
    await api.logout().catch(() => undefined);
    if (get().api !== api) {
      return;
    }
    dropCredential(get, set, api, null);
    resetDictations();
  },

  selectConnection: async (id) => {
    const connection = get().connections.find((c) => c.id === id);
    if (!connection || id === get().activeConnectionId) {
      return;
    }
    stopReconnect();
    closeEvents();
    // What was learned about the old daemon's connection says nothing about the new one.
    resetConnectionLog();
    // The verified project index is daemon-scoped too, and it lives outside the
    // store (module cache) — reset it by hand with the rest. So are the saved
    // prompts (`lib/saved-prompts/store.ts`).
    invalidateProjectIndex();
    stopDraftSync();
    resetSavedPrompts();
    resetRepoIdentities();
    resetSecretFiles();
    resetSecrets();
    // Tailnet: another daemon's tailnet address and previews.
    resetTailnet();
    // boxes: another daemon's boxes.
    resetBoxes();
    resetKnowledge();
    resetDevices();
    stopSetupFollows();
    conversationScans.clear();
    agentPrefsSaves = null;
    projectsLoadSeq += 1;
    resetSecretRequests();
    resetToolApprovals();
    resetAgentTools();
    resetAgentProfile();
    resetSessionProfiles();
    resetWorkflows();
    resetWorkflowNotifications();
    resetDesktopActions();
    // Reset all daemon-scoped state: a different server has its own data.
    set({
      api: new ApiClient(connection, buildTransporter(connection)),
      activeConnectionId: id,
      // Profile ids belong to one daemon: this one's remembered picks.
      preferredProfileByAgent: loadPreferredProfiles(id),
      currentWorkspace: null,
      currentProject: null,
      workspaces: [],
      workspacesLoading: false,
      projects: [],
      projectsLoading: false,
      recentProjects: [],
      agentConversationsByProject: {},
      // Transient per-daemon notices reference the previous
      // daemon's session/project, so they must not survive the switch.
      resumeError: null,
      openingChat: null,
      agentAuthError: null,
      dismissedAgentAuthErrors: [],
      providerRateLimits: {},
      // The popover's cost rows (an older daemon's fallback) are the previous daemon's.
      usageTokens: null,
      // Its quota snapshot is no reason to skip reading the next daemon's.
      usageReceivedAt: null,
      notice: null,
      // Per-daemon flag: never let one server's curtain setting apply to the
      // next one. connect() reloads it from the newly selected daemon.
      protectArchived: false,
      protectArchivedLoaded: false,
      // Workflow editor and to-do tabs name the previous daemon's records, whiteboard
      // tabs its files, and the Knowledge view its knowledge base.
      ...withoutDaemonTabs(get()),
      todos: [],
      sessions: [],
      browsers: [],
      desktops: [],
      desktopHost: null,
      desktopHostInstall: { installing: false, error: null },
      plugins: null,
      launchDialog: null,
      accounts: []
    });
    await get().connect();
  },

  addRemote: async (input) => {
    // No credential is captured at add-time: the AuthModal signs in on first
    // connect and the session token is stored per endpoint, exactly like the
    // seeded-VPS remote (apps/desktop/src/main.ts). The password is never
    // stored, nor persisted to remotes.json.
    const connection: UiConnection = {
      id: randomId(),
      name: input.name.trim() || input.baseUrl,
      kind: "remote",
      endpoint: input.baseUrl.trim().replace(/\/$/, ""),
      status: "disconnected"
    };
    if (!(await persistRemotes(get, [...get().connections, connection]))) return null;
    set((state) => ({ connections: [...state.connections, connection] }));
    return connection.id;
  },

  removeRemote: async (id) => {
    if (id === get().homeConnectionId) return;
    if (!(await persistRemotes(get, get().connections.filter((c) => c.id !== id)))) return;
    // The chats this device saved from that daemon go with it.
    const removed = get().connections.find((c) => c.id === id);
    if (removed) void clearThreadCache(threadCacheScopeFor(removed));
    set((state) => ({ connections: state.connections.filter((c) => c.id !== id) }));
    if (get().activeConnectionId === id && setup) {
      await get().selectConnection(setup.localConnection.id);
    }
  },

  loadAccounts: async () => {
    const api = get().api;
    if (!api) {
      return;
    }
    try {
      const accounts = await api.listAccounts();
      if (get().api === api) set({ accounts });
    } catch {
      /* keep current (e.g. transport without the endpoint) */
    }
  },

  addAccount: async (input) => {
    const api = get().api;
    if (!api) {
      throw new Error("Not connected.");
    }
    // Trim the fields every variant shares; provider-specific fields (email,
    // baseUrl, username, CA PEM, expiry) pass through as the caller built them.
    const account = await api.createAccount({
      ...input,
      label: input.label.trim(),
      token: input.token.trim()
    });
    await get().loadAccounts();
    return account;
  },

  removeAccount: async (id) => {
    await get().api?.removeAccount(id);
    await get().loadAccounts();
  },

  testAccount: async (id) => {
    const api = get().api;
    if (!api) {
      return { ok: false, message: "Not connected." };
    }
    return api.testAccount(id);
  },

  listRepos: async (accountId) => {
    const api = get().api;
    if (!api) {
      throw new Error("Not connected.");
    }
    return api.listRepos(accountId);
  },

  listOwners: async (accountId) => {
    const api = get().api;
    if (!api) {
      throw new Error("Not connected.");
    }
    return api.listOwners(accountId);
  },

  setAccountToken: async (accountId, token, tokenExpiresAt) => {
    const api = get().api;
    if (!api) {
      throw new Error("Not connected.");
    }
    await api.setAccountToken(accountId, token.trim(), tokenExpiresAt);
    // Refetch so repoAccess flips in the UI (no broadcast; single-user).
    await get().loadAccounts();
  },

  confirmAccountKey: async (accountId) => {
    const api = get().api;
    if (!api) {
      throw new Error("Not connected.");
    }
    await api.confirmAccountKey(accountId);
    // Refetch so the pending-key banner clears (no broadcast; single-user).
    await get().loadAccounts();
  },

  loadWorkspaces: async () => {
    const api = get().api;
    if (!api) {
      return;
    }
    const server = get().activeConnectionId;
    set({ workspacesLoading: true });
    try {
      const workspaces = await api.listWorkspaces();
      if (get().api === api) set({ workspaces });
    } catch (error) {
      // The credential of a daemon the app has since left is not this one's.
      if (get().api !== api) return;
      // A wrong/stale token surfaces here — clear it and re-prompt. (Normally the
      // establish() pre-check catches this first; this is the defensive fallback
      // for a credential revoked mid-fan-out.)
      if (error instanceof ApiError && error.status === 401) {
        recordFailure(error);
        dropCredential(get, set, api);
      } else {
        console.error("[orquester] failed to load workspaces", error);
      }
    } finally {
      if (get().activeConnectionId === server) set({ workspacesLoading: false });
    }
  },

  createWorkspace: async (name, gitAccountId) => {
    const api = get().api;
    if (!api) {
      return;
    }
    await api.createWorkspace({ name, gitAccountId });
    await get().loadWorkspaces();
  },

  deleteWorkspace: async (name) => {
    const api = get().api;
    if (!api) {
      return;
    }
    // The deleted workspace's directory prefix; every project path under it is
    // `<wsPath>/<project>`. Used to purge path-keyed client-local tab state.
    const ws = get().workspaces.find((w) => w.name === name);
    const prefix = ws?.path;
    const server = get().activeConnectionId;
    await api.deleteWorkspace(name);
    // Another server may have a workspace of the same name and path open.
    if (get().activeConnectionId !== server) return;
    if (get().currentWorkspace === name) {
      get().closeWorkspace();
    }
    if (prefix) {
      const match = (path: string) => path === prefix || path.startsWith(`${prefix}/`);
      set((state) => {
        const next = clearProjectLocalState(state, match);
        // If the open project lived under the deleted workspace, drop it from
        // the main view (closeWorkspace keeps currentProject sticky, and the
        // delete can fire while currentWorkspace is already null).
        if (state.currentProject && match(state.currentProject.path)) {
          next.currentProject = null;
        }
        return next;
      });
    }
    await get().loadWorkspaces();
  },

  openWorkspace: async (name) => {
    set({ currentWorkspace: name, projects: [] });
    // Fire-and-forget: workspace-scoped to-do lists for the sidebar + "+" menu.
    void get().loadTodos("workspace", name);
    await get().loadProjects();
  },

  closeWorkspace: () => {
    projectsLoadSeq += 1;
    set({ currentWorkspace: null, projects: [], projectsLoading: false });
  },

  loadProjects: async () => {
    const seq = (projectsLoadSeq += 1);
    const api = get().api;
    const workspace = get().currentWorkspace;
    if (!api || !workspace) {
      set({ projects: [], projectsLoading: false });
      return;
    }
    set({ projectsLoading: true });
    try {
      const projects = await api.listProjects(workspace);
      if (seq === projectsLoadSeq) set({ projects });
    } catch (error) {
      if (seq === projectsLoadSeq) console.error("[orquester] failed to load projects", error);
    } finally {
      if (seq === projectsLoadSeq) set({ projectsLoading: false });
    }
  },

  createProject: async (req) => {
    const api = get().api;
    const workspace = get().currentWorkspace;
    if (!api || !workspace) {
      return;
    }
    const project = await api.createProject(workspace, req);
    // A clone that fell back to HTTPS (the SSH key was refused) works, but the user should know.
    if (project?.clone?.transport === "https" && typeof project.clone.notice === "string" && project.clone.notice) {
      get().setNotice({ title: "Cloned over HTTPS", message: project.clone.notice });
    }
    await get().loadProjects();
  },

  createProjectWithCommand: async (req, command, options) => {
    const api = get().api;
    const workspace = get().currentWorkspace;
    if (!api || !workspace) {
      return;
    }
    // Phase 1 — the directory. A failure here is a plain create failure and
    // propagates as-is (nothing exists yet, so the caller may retry).
    const server = get().activeConnectionId;
    const project = await api.createProject(workspace, req);
    await get().loadProjects();
    // The command must never be typed on a server it was not meant for.
    if (get().activeConnectionId !== server) {
      throw new ProjectSetupError("you switched to another server first", project);
    }
    get().openProject(project);

    // Phase 2 — the setup tab. From here the project EXISTS: every failure is
    // wrapped so the caller can say so instead of "could not create the
    // project", and must never be retried as a create.
    try {
      // Scaffold/clone commands are POSIX shell syntax, so prefer a POSIX shell
      // over whatever happens to be first in `registry.shells`: nushell/fish/pwsh
      // parse `--`, quoting and `&&` differently and would mangle them.
      const enabled = get().registry.shells.filter((s) => s.enabled);
      const shellId =
        ["bash", "zsh", "sh"].find((id) => enabled.some((s) => s.id === id)) ?? enabled[0]?.id;
      if (!shellId) {
        throw new Error("no shell is available on the server");
      }
      // Typed, not executed: the user watches it and answers its prompts. The daemon types it
      // (`initialCommand`) right after the spawn.
      // A typed clone: follow the project's git status from BEFORE the
      // command runs, so the daemon's watcher takes its baseline on the empty
      // folder and even a clone that finishes at once is announced as a
      // change. Other setups (templates) are not followed: one that only
      // initialises a repo never gains a repoKey to stop on.
      let setupId: string | null = null;
      let pendingChange = false;
      const stopGit = options?.followClone
        ? subscribeProjectGit(api, project.path, {
            onChange: (payload) => {
              if (!payload.status.isRepo) return;
              if (setupId === null) pendingChange = true;
              else void reloadForSetup(setupId);
            },
            onState: () => undefined
          })
        : null;
      let session: SessionSummary | undefined;
      try {
        session = await get().openTab({
          kind: "shell",
          refId: shellId,
          title: "Setup",
          initialCommand: command
        });
      } finally {
        if (!session) stopGit?.();
      }
      if (!session) {
        throw new Error("the setup terminal could not be opened");
      }
      if (stopGit) {
        // The connection may have switched while the tab opened: its streams are gone.
        if (get().api !== api) {
          stopGit();
        } else {
          setupId = session.id;
          setupSessions.set(session.id, { workspace, projectPath: project.path, stopGit });
          if (pendingChange) void reloadForSetup(session.id);
        }
      }
    } catch (error) {
      const reason = apiErrorText(error, error instanceof Error ? error.message : "the setup command could not be started");
      throw new ProjectSetupError(reason, project);
    }
  },

  deleteProject: async (project) => {
    const api = get().api;
    if (!api) {
      return;
    }
    const server = get().activeConnectionId;
    await api.deleteProject(project.workspace, project.name);
    if (get().activeConnectionId !== server) return;
    set((state) => {
      const next = clearProjectLocalState(state, (path) => path === project.path);
      // If the open project was deleted, drop it from the main view.
      if (state.currentProject?.path === project.path) {
        next.currentProject = null;
      }
      return next;
    });
    await get().loadProjects();
  },

  // Archive = navigation reset only. Unlike delete, do NOT call
  // clearProjectLocalState: tab layout, pane sizes, and view mode must survive
  // an unarchive. Sessions keep running server-side.
  setWorkspaceArchived: async (name, isArchived) => {
    const api = get().api;
    if (!api) {
      return;
    }
    const ws = get().workspaces.find((w) => w.name === name);
    const server = get().activeConnectionId;
    await api.updateWorkspace(name, { isArchived });
    if (get().activeConnectionId !== server) return;
    if (isArchived) {
      if (get().currentWorkspace === name) {
        get().closeWorkspace();
      }
      const prefix = ws?.path;
      const current = get().currentProject;
      if (prefix && current && (current.path === prefix || current.path.startsWith(`${prefix}/`))) {
        set({ currentProject: null });
      }
    }
    invalidateProjectIndex();
    await Promise.all([get().loadWorkspaces(), get().loadRecentProjects()]);
  },

  setProjectArchived: async (project, isArchived) => {
    const api = get().api;
    if (!api) {
      return;
    }
    const server = get().activeConnectionId;
    await api.updateProject(project.workspace, project.name, { isArchived });
    if (get().activeConnectionId !== server) return;
    if (isArchived && get().currentProject?.path === project.path) {
      set({ currentProject: null });
    }
    // The curtain moved: drop the verified project index (attention center,
    // command palette) and re-pull recents, which the daemon does not touch on
    // an archive and so would keep showing the row until something else did.
    invalidateProjectIndex();
    await Promise.all([get().loadProjects(), get().loadRecentProjects()]);
  },

  loadProtectArchived: async () => {
    const api = get().api;
    if (!api) {
      return;
    }
    try {
      const config = await api.getDaemonConfig();
      if (get().api !== api) return;
      // An older daemon simply omits the field — that (and only that) is the
      // documented default-off case.
      set({
        protectArchived: config.protectArchivedData ?? false,
        protectArchivedLoaded: true
      });
    } catch {
      if (get().api !== api) return;
      // The request itself failed (throttle, 5xx, network blip). Leave the
      // value at the daemon default (off) so it can never drift ahead of
      // daemon.json — the Settings switch renders this value — but keep
      // `protectArchivedLoaded` false: consumers treat "unknown" as protected,
      // so the curtain still does not drop open, and they can retry the load.
      set({ protectArchived: false, protectArchivedLoaded: false });
    }
  },

  setProtectArchived: async (enabled) => {
    const api = get().api;
    if (!api) {
      return;
    }
    const server = get().activeConnectionId;
    const config = await api.setProtectArchived(enabled);
    if (get().activeConnectionId !== server) return;
    set({
      protectArchived: config.protectArchivedData ?? enabled,
      protectArchivedLoaded: true
    });
  },

  openProject: (project) => {
    // Re-selecting the project that is already open is not a new interaction:
    // marking it again would POST (and reshuffle the shared recents list) on
    // every stray click of the row that is already active.
    const alreadyOpen = get().currentProject?.path === project.path;
    set((state) => {
      const active = state.activeTabByProject[project.path];
      const fallback = firstTabId(state, project.path);
      return {
        currentProject: project,
        // Opening a project reveals the main view — close the mobile drawer,
        // and the Knowledge view if it was covering it (the same project included).
        sidebarDrawerOpen: false,
        ...leaveServerViews(state),
        activeTabByProject: {
          ...state.activeTabByProject,
          [project.path]: active ?? fallback
        }
      };
    });
    // Fire-and-forget (keeps openProject synchronous): project-scoped to-do lists.
    void get().loadTodos("project", project.path);
    // Every client navigation path into a project funnels through here (sidebar,
    // recents, command palette, project switcher), so this is the one place the
    // daemon needs told about a pure-navigation interaction. Session create is
    // marked daemon-side already.
    if (!alreadyOpen) {
      get().markProjectInteracted(project);
    }
  },

  loadRecentProjects: async () => {
    const api = get().api;
    if (!api) {
      return;
    }
    // Generation guard (see establish): a list fetched from daemon A must never
    // land in daemon B's state after a selectConnection in flight.
    const gen = reconnectGen;
    try {
      const list = await api.listRecentProjects();
      if (gen === reconnectGen) {
        set({ recentProjects: list });
      }
    } catch {
      // Best-effort surface: an older daemon 404s here, and a blip must not
      // block the connect fan-out. Leave whatever we had.
    }
  },

  markProjectInteracted: (project) => {
    const api = get().api;
    const target = project ?? get().currentProject;
    if (!api || !target?.path) {
      return;
    }
    // The daemon broadcasts `recentProjects.changed` too; applying the response
    // just makes our own click feel instant. Generation-guarded like every other
    // post-await write (this one can land seconds after a connection switch).
    const gen = reconnectGen;
    void api
      .markProjectInteracted(target.path)
      .then((list) => {
        if (gen === reconnectGen) {
          set({ recentProjects: list });
        }
      })
      .catch(() => undefined);
  },

  openRecentProject: async (recent) => {
    // An archived project is hidden from every navigable surface (the sidebar
    // reveals it only behind the archived curtain), so a stale recents row must
    // not be a way around that.
    if (isArchivedRecent(recent)) {
      return;
    }
    // Re-verify with the daemon BEFORE anything navigational: the row may have
    // been archived since it was painted, and `openWorkspace` would then strand
    // the user in a switched-to workspace with nothing to open — a dead end the
    // archived curtain is supposed to prevent, not create. An older daemon
    // (no such route) leaves the list untouched and stays permissive.
    await get().loadRecentProjects();
    const fresh = get().recentProjects.find((r) => r.path === recent.path);
    if (!fresh || isArchivedRecent(fresh)) {
      return;
    }
    // Switching workspaces reloads `projects`; the entry we want is only in the
    // store after that await. Also load when the workspace is already current
    // but the list doesn't hold the path yet (first paint, or a stale list).
    const find = () => get().projects.find((p) => p.path === recent.path);
    if (get().currentWorkspace !== recent.workspace || !find()) {
      await get().openWorkspace(recent.workspace);
    }
    // A path that no longer resolves to a listed project (deleted, or archived
    // out from under the list) just leaves its workspace open — no error state
    // to invent, the sidebar now shows what actually exists.
    const project = find();
    if (project && !project.isArchived) {
      get().openProject(project);
    }
  },

  loadAgentConversations: async (projectPath, force) => {
    const cached = get().agentConversationsByProject[projectPath];
    if (cached && !force) {
      return cached;
    }
    const api = get().api;
    if (!api || !projectPath) {
      return cached ?? [];
    }
    // Dedup: the overview and every open "+"-menu resume section ask for the
    // same project at once, and the scan is ~1s of daemon work per call.
    const inFlight = conversationScans.get(projectPath);
    if (inFlight && !force) {
      return inFlight;
    }
    const gen = reconnectGen;
    const scan = (async () => {
      let conversations: AgentConversationSummary[] = [];
      try {
        conversations = (await api.listAgentConversations(projectPath)).conversations;
      } catch {
        // Best-effort (the daemon already swallows per-agent scan failures), and a
        // daemon predating the route 404s outright. Cache the empty result anyway
        // so consumers settle into their quiet empty state instead of showing a
        // loading skeleton forever; connect() drops the whole map, and any session
        // open/close in the project drops this key, so a retry is never far off.
      }
      // Same generation guard as the other loaders: one daemon's conversations
      // must never be cached under another's project path.
      if (gen === reconnectGen) {
        set((state) => ({
          agentConversationsByProject: {
            ...state.agentConversationsByProject,
            [projectPath]: conversations
          }
        }));
      }
      return conversations;
    })();
    conversationScans.set(projectPath, scan);
    try {
      return await scan;
    } finally {
      // Only clear our own entry: a `force` scan started later owns the slot.
      if (conversationScans.get(projectPath) === scan) {
        conversationScans.delete(projectPath);
      }
    }
  },

  loadSessions: async () => {
    const api = get().api;
    if (!api) {
      return;
    }
    // Capture the activity-event counter *before* the awaited fetch: any
    // "session.activity" event applied during the await is fresher than this
    // snapshot and must survive it.
    const fetchStartSeq = activityEventSeq;
    try {
      const sessions = await api.listSessions();
      if (get().api !== api) return;
      // REBUILD the activity map solely from the snapshots the daemon ships on
      // running sessions (dots correct on first paint / reload). Never copy the
      // old map wholesale: a session that exited while we were disconnected
      // arrives without `activity`, and a carried-over entry would show it
      // working or waiting forever. But for a session an event freshened *during*
      // this fetch, keep the current (event-driven) entry instead of the older
      // snapshot value.
      set((state) => {
        const activityById: Record<string, SessionActivity> = {};
        for (const s of sessions) {
          const eventSeq = activityEventSeqById.get(s.id) ?? 0;
          if (eventSeq > fetchStartSeq && s.id in state.activityById) {
            activityById[s.id] = state.activityById[s.id];
          } else if (s.activity) {
            activityById[s.id] = s.activity;
          }
        }
        return { sessions, activityById };
      });
    } catch (error) {
      console.error("[orquester] failed to load sessions", error);
    }
  },

  loadRegistry: async () => {
    const api = get().api;
    if (!api) {
      return;
    }
    try {
      const registry = await api.listRegistry();
      if (get().api === api) set({ registry });
    } catch {
      /* keep current */
    }
  },

  loadUsage: async (force) => {
    const api = get().api;
    if (!api) {
      return;
    }
    try {
      const usage = await api.getUsage(force);
      // A late answer from the daemon the app has since left is not this one's.
      if (get().api !== api) return;
      // Only a forced read is fresh: a plain one may answer with the daemon's cached (even
      // restored-from-disk) snapshot, whose age the client cannot know.
      set(force ? { usage, usageReceivedAt: Date.now() } : { usage });
    } catch {
      /* keep current */
    }
  },

  loadUsageTokens: async (force) => {
    const api = get().api;
    if (!api) {
      return false;
    }
    try {
      const usageTokens = await api.getUsageTokens(force);
      if (get().api !== api) return false;
      set({ usageTokens });
      return true;
    } catch {
      /* keep current */
      return false;
    }
  },

  loadAgentAccounts: async () => {
    const api = get().api;
    if (!api) {
      return;
    }
    try {
      const agentAccounts = await api.getAgentAccounts();
      if (get().api === api) set({ agentAccounts });
    } catch {
      /* keep current */
    }
  },

  loadDeviceLink: async (agent) => {
    const api = get().api;
    if (!api) {
      return;
    }
    const server = get().activeConnectionId;
    try {
      const status = await api.getDeviceLink(agent);
      if (get().activeConnectionId !== server) return;
      set((state) => ({ deviceLinks: { ...state.deviceLinks, [agent]: status } }));
    } catch {
      /* keep current */
    }
  },

  loadClaudeOAuthLink: async () => {
    const api = get().api;
    if (!api) {
      return;
    }
    const server = get().activeConnectionId;
    try {
      const claudeOAuthLink = await api.getClaudeOAuthLink();
      if (get().activeConnectionId === server) set({ claudeOAuthLink });
    } catch {
      /* keep current */
    }
  },

  // Status (installing/installed/error) arrives via the "registry" event bus; a request that
  // started nothing sends no event there, so it is told here.
  installAgent: async (id) => {
    const server = get().activeConnectionId;
    try {
      const answer = await get().api?.installRegistryEntry(id);
      if (answer?.started !== false || get().activeConnectionId !== server) return;
      get().setNotice({
        title: "Agents",
        message: "No install was started: one is already running, or this agent has no install command."
      });
    } catch (error) {
      if (get().activeConnectionId !== server) return;
      get().setNotice({ title: "Agents", message: `Could not start the install: ${errorText(error)}` });
    }
  },

  updateAgent: async (id) => {
    const server = get().activeConnectionId;
    try {
      const answer = await get().api?.updateRegistryEntry(id);
      if (answer?.started !== false || get().activeConnectionId !== server) return;
      get().setNotice({
        title: "Agents",
        message: "No update was started: an install or update is already running, or this agent has no update command."
      });
    } catch (error) {
      if (get().activeConnectionId !== server) return;
      get().setNotice({ title: "Agents", message: `Could not start the update: ${errorText(error)}` });
    }
  },

  openTab: async (request) => {
    const { kind, refId, title, accountId, initialCommand } = request;
    // A new chat and a resumed conversation launch with the
    // agent's remembered profile (none = Global) unless the caller named one.
    const profileId = kind === "agent-chat" ? (request.chat?.profileId ?? get().preferredProfileByAgent[refId]) : undefined;
    const chat = request.chat && profileId !== undefined ? { ...request.chat, profileId } : request.chat;
    const api = get().api;
    if (!api) {
      return;
    }
    const project = get().currentProject;
    // The new tab (or its loading screen) is what the user asked to see.
    if (get().knowledgeView.open) get().closeKnowledge();
    if (get().devicesFleetOpen) get().closeDevicesFleet();
    if (get().usageViewOpen) get().closeUsageView();
    // A slow resume used to leave the clicked row looking inert, so a second
    // click launched the same conversation again and was refused. The first
    // one now owns the screen (`openingChat`) until it lands.
    const resume = chat?.resume;
    if (resume && get().openingChat?.conversationId === resume.conversationId) {
      return undefined;
    }
    const opening = resume
      ? {
          projectPath: project?.path ?? "",
          conversationId: resume.conversationId,
          title: title ?? refId,
          refId
        }
      : null;
    if (opening) {
      set({ openingChat: opening });
    }
    const server = get().activeConnectionId;
    try {
      let session: SessionSummary;
      try {
        session = await api.createSession({
          kind,
          refId,
          title,
          projectPath: project?.path ?? "",
          cwd: project?.path,
          accountId,
          initialCommand,
          chat,
          ...(profileId !== undefined ? { profileId } : {}),
          // boxes: a temporary box's terminal.
          ...(request.boxId !== undefined ? { boxId: request.boxId } : {})
        });
      } catch (error) {
        if (get().activeConnectionId !== server) throw error;
        // A refused RESUME is the one create failure with a useful recovery ("open
        // a fresh one instead"), and the daemon guarantees no session was created,
        // so it becomes a toast rather than an unhandled rejection in the
        // fire-and-forget callers. Every other failure keeps the old behaviour.
        const body =
          error instanceof ApiError && error.body && typeof error.body === "object"
            ? (error.body as { code?: unknown; ownerSessionId?: unknown })
            : undefined;
        const code = body?.code;
        // The conversation is already open in a tab of this project — typically
        // the same resume clicked twice while the first was still loading. Going
        // to that tab is what the user wanted; anywhere else it stays a refusal.
        if (code === CONVERSATION_ALREADY_OPEN && typeof body?.ownerSessionId === "string") {
          const owner = get().sessions.find((s) => s.id === body.ownerSessionId);
          if (owner && project && owner.projectPath === project.path) {
            get().activateTab(owner.id);
            return owner;
          }
        }
        if (code === "RESUME_UNAVAILABLE" || code === CONVERSATION_ALREADY_OPEN) {
          set({
            resumeError: {
              agentId: refId,
              agentName: title ?? refId,
              message:
                (error as ApiError).serverMessage ??
                "That conversation cannot be resumed with this agent.",
              // Replay material for "Start fresh": the identity, kind and project
              // this attempt targeted, not whatever is current when it is clicked.
              accountId,
              projectPath: project?.path ?? "",
              kind,
              // Drop the cursor the daemon just refused; everything else about the
              // chat launch (model selection, runtime mode) replays as-is.
              chat: chat ? { ...chat, resume: undefined } : undefined
            }
          });
          // The refusal means our cached list offered an id the daemon rejects —
          // the transcript is gone or moved. Re-scan so the stale row disappears
          // instead of inviting the same failure again. (An already-open refusal
          // says nothing about the transcript, so it keeps the list.)
          if (project?.path && code === "RESUME_UNAVAILABLE") {
            void get().loadAgentConversations(project.path, true);
          }
          return;
        }
        // The launch carried the agent's REMEMBERED profile and the daemon
        // refused it. Gone: forget the pick (the next chat is Global) and say so — this launch is
        // not retried as Global behind the user's back. Not ready: keep it, say why and how to
        // pick another. A profile the caller named itself stays a plain failure.
        if (
          (code === "PROFILE_NOT_FOUND" || code === "PROFILE_NOT_READY") &&
          profileId !== undefined &&
          request.chat?.profileId === undefined &&
          get().preferredProfileByAgent[refId] === profileId
        ) {
          const agentName = get().registry.agents.find((entry) => entry.id === refId)?.name ?? refId;
          const profileName = sessionProfilesStore.getState().list.profiles?.find((entry) => entry.id === profileId)?.name;
          const named = profileName !== undefined ? `"${profileName}"` : "the Agent Profile remembered for it";
          if (code === "PROFILE_NOT_FOUND") {
            get().setPreferredProfile(refId, null);
            get().setNotice({
              title: `Could not start ${agentName}`,
              message: `${profileName !== undefined ? `Profile "${profileName}"` : "The Agent Profile remembered for it"} no longer exists; new chats for ${agentName} now use Global. Start the chat again.`
            });
          } else {
            const reason = (error as ApiError).serverMessage ?? "Its preparation failed.";
            get().setNotice({
              title: `Could not start ${agentName} with ${named}`,
              message: `${reason} New ${agentName} chats keep using it until it is fixed in Agent Profiles, or until you pick another profile (or Global) on the profile chip of an open ${agentName} chat.`
            });
          }
          return;
        }
        throw error;
      }
      // Its tab belongs to the server it was opened on.
      if (get().activeConnectionId !== server) return session;
      set((state) => ({
        sessions: upsertSession(state.sessions, session),
        activeTabByProject: project
          ? { ...state.activeTabByProject, [project.path]: session.id }
          : state.activeTabByProject,
        resumeError: null,
        // The agent this just launched is about to write a new conversation (or
        // extend the resumed one), so the cached list for its project is stale.
        agentConversationsByProject: dropConversationCache(
          state.agentConversationsByProject,
          session.projectPath
        )
      }));
      return session;
    } finally {
      if (opening && get().openingChat === opening) {
        set({ openingChat: null });
      }
    }
  },

  forkChatTab: async (sessionId, request) => {
    const api = get().api;
    if (!api) {
      throw new Error("Not connected to Orquester.");
    }
    // The idempotency key: a retried POST of this same fork answers the same tab. A fork whose
    // outcome was unknown (the host unavailable, no answer) leaves its id for the next click on
    // the same point, so that retry converges on the fork the daemon may already hold.
    const retryKey = ForkRetryKeys.keyFor(sessionId, request);
    const commandId =
      request.commandId ??
      forkRetryKeys.commandIdFor(retryKey, () => randomId("fork"));
    const server = get().activeConnectionId;
    let result: ForkSessionResponse;
    try {
      result = await api.forkSession(sessionId, { ...request, commandId });
    } catch (error) {
      forkRetryKeys.settle(retryKey, commandId, error);
      throw error;
    }
    forkRetryKeys.settle(retryKey, commandId, null);
    if (get().activeConnectionId !== server) return result;
    const session = result.session;
    set((state) => ({
      sessions: upsertSession(state.sessions, session),
      ...(state.currentProject?.path === session.projectPath
        ? { activeTabByProject: { ...state.activeTabByProject, [session.projectPath]: session.id }, ...leaveServerViews(state) }
        : {})
    }));
    return result;
  },

  requestContinueIn: (sessionId) => {
    get().activateTab(sessionId);
    set({ continueInRequest: { sessionId } });
  },
  clearContinueInRequest: () => set({ continueInRequest: null }),

  dismissResumeError: () => set({ resumeError: null }),

  startFreshFromResumeError: async () => {
    const error = get().resumeError;
    if (!error) {
      return;
    }
    // Clear first: openTab clears it on success anyway, but a second failure
    // must be able to install a fresh one.
    set({ resumeError: null });
    const { projectPath } = error;
    if (projectPath && get().currentProject?.path !== projectPath) {
      // The user navigated away between the refusal and the click. Go back to
      // the project the conversation belongs to — a fresh session anywhere else
      // is not what the button offered.
      let project = get().projects.find((p) => p.path === projectPath);
      if (!project) {
        const workspace = get().workspaces.find(
          (w) => projectPath === w.path || projectPath.startsWith(`${w.path}/`)
        );
        if (!workspace) {
          return;
        }
        await get().openWorkspace(workspace.name);
        project = get().projects.find((p) => p.path === projectPath);
      }
      if (!project) {
        return;
      }
      get().openProject(project);
    }
    await get().openTab({
      kind: error.kind,
      refId: error.agentId,
      title: error.agentName,
      accountId: error.accountId,
      chat: error.chat
    });
  },

  reportAgentAuthError: (error) =>
    set((state) =>
      // A dismissal sticks until something CHANGES: the publisher re-fires on
      // every `agent.providers.changed` while the provider stays signed out,
      // so a plain overwrite made the toast un-dismissable.
      shouldRaiseAgentAuthNotice(error, state.dismissedAgentAuthErrors)
        ? { agentAuthError: error }
        : state
    ),

  dismissAgentAuthError: () =>
    set((state) => {
      const current = state.agentAuthError;
      if (!current) {
        return state;
      }
      return {
        agentAuthError: null,
        dismissedAgentAuthErrors: rememberAgentAuthDismissal(
          current,
          state.dismissedAgentAuthErrors
        )
      };
    }),

  applyProviderRateLimits: (agentRefId, update) =>
    set((state) => ({
      providerRateLimits: {
        ...state.providerRateLimits,
        [agentRefId]: mergeProviderUsageWindows(state.providerRateLimits[agentRefId], update.windows)
      }
    })),

  openSettings: (section, setting) =>
    set({ settingsOpen: true, settingsSection: section ?? null, settingsSetting: setting ?? null }),

  setNotice: (notice) => set({ notice }),

  dismissNotice: () => set({ notice: null }),

  openFileBrowser: () =>
    set((state) => {
      const project = state.currentProject;
      if (!project) {
        return state;
      }
      const tab: FileTab = { id: randomId(), projectPath: project.path, title: "Files" };
      return {
        ...leaveServerViews(state),
        fileTabsByProject: {
          ...state.fileTabsByProject,
          [project.path]: [...(state.fileTabsByProject[project.path] ?? []), tab]
        },
        activeTabByProject: { ...state.activeTabByProject, [project.path]: tab.id }
      };
    }),

  revealInFileBrowser: (path, position) =>
    set((state) => {
      const project = state.currentProject;
      if (!project) {
        return state;
      }
      const tabs = state.fileTabsByProject[project.path] ?? [];
      const existing = tabs[0];
      const reveal: FileReveal = {
        path,
        nonce: (existing?.reveal?.nonce ?? 0) + 1,
        ...(position?.line ? { line: position.line } : {}),
        ...(position?.column ? { column: position.column } : {})
      };
      const tab: FileTab = existing
        ? { ...existing, reveal }
        : { id: randomId(), projectPath: project.path, title: "Files", reveal };
      return {
        ...leaveServerViews(state),
        fileTabsByProject: {
          ...state.fileTabsByProject,
          [project.path]: existing ? [tab, ...tabs.slice(1)] : [tab]
        },
        activeTabByProject: { ...state.activeTabByProject, [project.path]: tab.id }
      };
    }),

  // A Git tab is a singleton per project: reuse the existing one if present,
  // otherwise create it (unlike the file browser, which allows multiple).
  openGit: () =>
    set((state) => {
      const project = state.currentProject;
      if (!project) {
        return state;
      }
      const existing = state.gitTabsByProject[project.path]?.[0];
      if (existing) {
        return { ...leaveServerViews(state), activeTabByProject: { ...state.activeTabByProject, [project.path]: existing.id } };
      }
      const tab: GitTab = { id: randomId(), projectPath: project.path, title: "Git" };
      return {
        ...leaveServerViews(state),
        gitTabsByProject: {
          ...state.gitTabsByProject,
          [project.path]: [tab]
        },
        activeTabByProject: { ...state.activeTabByProject, [project.path]: tab.id }
      };
    }),

  openWhiteboard: (path) =>
    set((state) => {
      const project = state.currentProject;
      if (!project) {
        return state;
      }
      const tabs = state.whiteboardTabsByProject[project.path] ?? [];
      const existing = tabs.find((t) => t.path === path);
      if (existing) {
        return { ...leaveServerViews(state), activeTabByProject: { ...state.activeTabByProject, [project.path]: existing.id } };
      }
      const tab: WhiteboardTab = { id: randomId(), projectPath: project.path, path, title: whiteboardTitle(path) };
      return {
        ...leaveServerViews(state),
        whiteboardTabsByProject: { ...state.whiteboardTabsByProject, [project.path]: [...tabs, tab] },
        activeTabByProject: { ...state.activeTabByProject, [project.path]: tab.id }
      };
    }),

  createWhiteboard: async () => {
    const { api, currentProject: project } = get();
    if (!api || !project) {
      return;
    }
    try {
      // "error" first: the daemon's "rename" numbers the name even when it is free.
      const upload = (onConflict: "error" | "rename") =>
        api.uploadFsEntry(
          { destDir: whiteboardsDirOf(project.path), relativePath: NEW_WHITEBOARD_NAME, onConflict },
          new Blob([emptyWhiteboardFile()], { type: "application/json" })
        );
      let created = await upload("error");
      if (created.conflict && created.conflictKind === "file") {
        created = await upload("rename");
      }
      // "rename" always finds a free name, so a conflict left means the folder itself is a file.
      if (created.conflict || !created.path) {
        throw new Error(`a file named "${WHITEBOARDS_DIR}" is in the way.`);
      }
      // Still the project it was created for, else it opens there on the next visit.
      if (get().currentProject?.path === project.path) {
        get().openWhiteboard(created.path);
      }
    } catch (error) {
      get().setNotice({
        title: "Whiteboard",
        message: `Could not create a whiteboard: ${errorText(error)}`
      });
    }
  },

  openKnowledge: () => set((state) => showKnowledge(state, null)),

  openKnowledgeEntry: (entryId) => set((state) => showKnowledge(state, { kind: "entry", id: entryId })),

  closeKnowledge: () =>
    set((state) => (state.knowledgeView.open ? revealProject(state) : state)),

  openDevicesFleet: () =>
    set((state) => ({
      // One server-level view at a time: the fleet takes the open one's place.
      ...leaveServerViews(state),
      devicesFleetOpen: true,
      // On a phone it opens from the drawer, which would otherwise stay over it.
      sidebarDrawerOpen: false
    })),

  closeDevicesFleet: () => set((state) => (state.devicesFleetOpen ? revealProject(state) : state)),

  openUsageView: (tab) =>
    set((state) => ({
      // One server-level view at a time: Usage takes the open one's place.
      ...leaveServerViews(state),
      usageViewOpen: true,
      usageViewTab: tab ?? null,
      // On a phone it opens from the drawer, which would otherwise stay over it.
      sidebarDrawerOpen: false
    })),

  closeUsageView: () => set((state) => (state.usageViewOpen ? revealProject(state) : state)),

  openWorkflowTab: (projectPath, workflowId, opts) =>
    set((state) => {
      const known = workflowsStore.getState().summaries.get(workflowId)?.name;
      const tabs = state.workflowTabsByProject[projectPath] ?? [];
      const existing = tabs.find((t) => t.workflowId === workflowId);
      const activeTabByProject = { ...state.activeTabByProject };
      // The editor shows only in its project: leave a server-level view when that is the open one.
      const knowledge = state.currentProject?.path === projectPath ? leaveServerViews(state) : {};
      if (existing) {
        activeTabByProject[projectPath] = existing.id;
        const runId = opts && "runId" in opts ? (opts.runId ?? null) : existing.runId;
        const title = known ?? existing.title;
        if (runId === existing.runId && title === existing.title) {
          return { ...knowledge, activeTabByProject };
        }
        return {
          ...knowledge,
          activeTabByProject,
          workflowTabsByProject: {
            ...state.workflowTabsByProject,
            [projectPath]: tabs.map((t) => (t.id === existing.id ? { ...t, runId, title } : t))
          }
        };
      }
      const tab: WorkflowTab = {
        id: randomId(),
        projectPath,
        workflowId,
        title: known ?? opts?.title?.trim() ?? "Workflow",
        runId: opts?.runId ?? null
      };
      if (!tab.title) tab.title = "Workflow";
      activeTabByProject[projectPath] = tab.id;
      return {
        ...knowledge,
        activeTabByProject,
        workflowTabsByProject: { ...state.workflowTabsByProject, [projectPath]: [...tabs, tab] }
      };
    }),

  openBrowser: async (url) => {
    const { api, currentProject } = get();
    if (!api || !currentProject) return;
    // Browser tabs stream frames over the WS browser channel; a transport without
    // it (the desktop unix socket) would create a dead blank tab. Refuse rather
    // than open one with no way to render.
    if (!api.browserChannel()) return;
    const server = get().activeConnectionId;
    try {
      const browser = await api.createBrowser({ projectPath: currentProject.path, url });
      if (get().activeConnectionId !== server) return;
      set((state) => ({
        ...leaveServerViews(state),
        browsers: upsertBrowser(state.browsers, browser),
        activeTabByProject: { ...state.activeTabByProject, [currentProject.path]: browser.id }
      }));
    } catch (error) {
      // Callers fire-and-forget (void openBrowser()); don't leak an unhandled
      // rejection. The daemon's 409 carries a useful message (no chromium on
      // host) — log it so the failure is at least diagnosable.
      console.error("Browser tab create failed:", error);
    }
  },

  loadDesktopHost: async () => {
    const api = get().api;
    // Desktops stream over WebSockets; a transport without them has no use for the status.
    if (!api || api.desktopSocketUrl("/") === null) {
      set({ desktopHost: null });
      return;
    }
    try {
      const host = await api.desktopHostStatus();
      if (get().api === api) set({ desktopHost: host });
    } catch {
      // Older daemons 404; any failure reads as "no desktops here".
      if (get().api === api) set({ desktopHost: null });
    }
  },

  installDesktopHost: async () => {
    const api = get().api;
    if (!api || get().desktopHostInstall.installing) return;
    set({ desktopHostInstall: { installing: true, error: null } });
    try {
      const host = await api.installDesktopHost();
      if (get().api === api) set({ desktopHost: host, desktopHostInstall: { installing: false, error: null } });
    } catch (error) {
      if (get().api !== api) return;
      set({ desktopHostInstall: { installing: false, error: errorText(error) } });
      // The install may have got part of the way: show what is still missing.
      void get().loadDesktopHost();
    }
  },

  upsertDesktop: (desktop) => set((state) => ({ desktops: upsertDesktopIn(state.desktops, desktop) })),

  loadPlugins: async () => {
    const api = get().api;
    if (!api) {
      return;
    }
    const { plugins } = await api.getPlugins();
    // An answer from the previous connection's daemon is not this one's state.
    if (get().api === api) set({ plugins });
  },

  upsertPlugin: (plugin) => set((state) => ({ plugins: upsertPluginIn(state.plugins, plugin) })),

  removeDesktop: (id) => {
    clearDesktopPrefs(id);
    set((state) => removeDesktopState(state, id));
  },

  openLaunchDialog: (target) => set({ launchDialog: target }),

  closeLaunchDialog: () => set({ launchDialog: null }),

  createDesktopWithApp: async (request) => {
    const api = get().api;
    if (!api) throw new Error("Not connected");
    const server = get().activeConnectionId;
    const desktop = await api.createDesktop(request);
    if (get().activeConnectionId !== server) return desktop;
    set((state) => ({
      ...leaveServerViews(state),
      desktops: upsertDesktopIn(state.desktops, desktop),
      activeTabByProject: { ...state.activeTabByProject, [desktop.projectPath]: desktop.id }
    }));
    return desktop;
  },

  launchIntoDesktop: async (desktopId, request) => {
    const api = get().api;
    if (!api) throw new Error("Not connected");
    const server = get().activeConnectionId;
    const app = await api.launchDesktopApp(desktopId, request);
    if (get().activeConnectionId !== server) return app;
    set((state) => {
      const desktop = state.desktops.find((d) => d.id === desktopId);
      return {
        ...leaveServerViews(state),
        // The app's `desktop.updated` follows; recording it now keeps the
        // close confirm accurate in between.
        desktops: upsertDesktopApp(state.desktops, desktopId, app),
        activeTabByProject: desktop
          ? { ...state.activeTabByProject, [desktop.projectPath]: desktopId }
          : state.activeTabByProject
      };
    });
    return app;
  },

  closeTab: async (id) => {
    const api = get().api;
    if (get().desktops.some((d) => d.id === id)) {
      // Unlike a browser, the tab stays until the daemon has stopped the
      // desktop: a failed stop must not hide apps that are still running.
      try {
        await api?.closeDesktop(id);
      } catch (error) {
        if (!(error instanceof ApiError && error.status === 404)) {
          get().setNotice({
            title: "Desktop",
            message: `Could not stop the desktop: ${errorText(error)}`
          });
          return;
        }
      }
      get().removeDesktop(id);
      return;
    }
    const session = get().sessions.find((s) => s.id === id);
    const isSession = Boolean(session);
    // A fork tab the user closes (a stray one included) frees the fork ids kept for its point.
    if (session) forkRetryKeys.forgetTab(session);
    const isBrowser = !isSession && get().browsers.some((b) => b.id === id);
    set((state) => {
      const next = isSession
        ? removeSession(state, id)
        : isBrowser
          ? removeBrowser(state, id)
          : removeLocalTab(state, id);
      // The agent it just ran most likely wrote/extended a conversation on disk
      // — drop the cache so the next overview/menu open re-scans. Same `set` as
      // the removal so the tab and its stale cache never disagree mid-render.
      if (session && isAgentLikeSession(session)) {
        return {
          ...next,
          agentConversationsByProject: dropConversationCache(
            next.agentConversationsByProject ?? state.agentConversationsByProject,
            session.projectPath
          )
        };
      }
      return next;
    });
    if (!api || (!isSession && !isBrowser)) return;
    const server = get().activeConnectionId;
    try {
      await (isSession ? api.closeSession(id) : api.closeBrowser(id));
    } catch (error) {
      if (errorStatus(error) === 404 || get().activeConnectionId !== server) return;
      // It may still be running: say so, and show it again if the daemon still has it.
      get().setNotice({
        title: isSession ? "Session" : "Browser",
        message: `Could not close the ${isSession ? "session" : "browser"}: ${errorText(error)}`
      });
      await (isSession ? get().loadSessions() : loadBrowsers(get, set, api));
    }
  },

  requestCloseTab: (id) => {
    const state = get();
    const desktop = state.desktops.find((d) => d.id === id);
    if (desktop) {
      // Closing terminates its apps, so running ones are always confirmed,
      // whatever `confirmCloseSession` says; an idle desktop just closes.
      if (runningDesktopApps(desktop).length > 0) {
        set({ pendingCloseTabId: id });
        return true;
      }
      void state.closeTab(id);
      return false;
    }
    const isSession = state.sessions.some((s) => s.id === id);
    // Only live sessions are worth confirming — closing one kills the process.
    if (isSession && state.appConfig.confirmCloseSession) {
      set({ pendingCloseTabId: id });
      return true;
    }
    void state.closeTab(id);
    return false;
  },

  confirmCloseTab: () => {
    const id = get().pendingCloseTabId;
    set({ pendingCloseTabId: null });
    if (id) {
      void get().closeTab(id);
    }
  },

  cancelCloseTab: () => set({ pendingCloseTabId: null }),

  activateTab: (id) =>
    set((state) => {
      // Context key: project path, else workspace name (workspace-context to-do tabs).
      const key = state.currentProject?.path ?? state.currentWorkspace ?? null;
      if (!key) {
        return state;
      }
      // Looking at a chat tab IS the visit that clears its unread mark.
      // Only chat sessions carry one: a terminal has no "latest turn completed"
      // to be newer than a visit.
      const session = state.sessions.find((s) => s.id === id);
      const threadVisits =
        session && session.kind === "agent-chat"
          ? visitChatThread(state.threadVisits, session)
          : state.threadVisits;
      if (threadVisits !== state.threadVisits) {
        saveThreadVisits(threadVisits);
      }
      return { ...leaveServerViews(state), activeTabByProject: { ...state.activeTabByProject, [key]: id }, threadVisits };
    }),

  markTabUnread: (id) =>
    set((state) => {
      const session = state.sessions.find((s) => s.id === id);
      const threadVisits = markThreadUnread(
        state.threadVisits,
        id,
        session?.latestTurn?.completedAt
      );
      if (threadVisits === state.threadVisits) {
        return state;
      }
      saveThreadVisits(threadVisits);
      return { threadVisits };
    }),

  setViewMode: (mode) =>
    set((state) => {
      const project = state.currentProject;
      if (!project) {
        return state;
      }
      const viewModeByProject = { ...state.viewModeByProject, [project.path]: mode };
      saveViewModes(viewModeByProject);
      return { viewModeByProject };
    }),

  setPreferredAccount: (agent, accountId) =>
    set((state) => {
      const preferredAccountByAgent = { ...state.preferredAccountByAgent, [agent]: accountId };
      savePreferredAccounts(preferredAccountByAgent);
      return { preferredAccountByAgent };
    }),

  setPreferredProfile: (agent, profileId) =>
    set((state) => {
      const preferredProfileByAgent = withPreferredProfile(state.preferredProfileByAgent, agent, profileId);
      if (preferredProfileByAgent === state.preferredProfileByAgent) return {};
      savePreferredProfiles(state.activeConnectionId, preferredProfileByAgent);
      return { preferredProfileByAgent };
    }),

  setChatPrefs: (patch) =>
    set((state) => {
      const chatPrefs = { ...state.chatPrefs, ...patch };
      saveChatPrefs(chatPrefs);
      return { chatPrefs };
    }),

  setPreferredRuntimeMode: (agent, mode) =>
    set((state) => {
      const chatPrefs = {
        ...state.chatPrefs,
        runtimeModeByAgent: { ...state.chatPrefs.runtimeModeByAgent, [agent]: mode }
      };
      saveChatPrefs(chatPrefs);
      return { chatPrefs };
    }),

  setPreferredModelSelection: (agent, selection) =>
    set((state) => {
      const preferredModelByAgent = { ...state.preferredModelByAgent, [agent]: selection.model };
      const preferredModelSelectionByAgent = {
        ...state.preferredModelSelectionByAgent,
        [agent]: { model: selection.model, ...(selection.options ? { options: selection.options } : {}) }
      };
      savePreferredModels(preferredModelByAgent);
      savePreferredModelSelections(preferredModelSelectionByAgent);
      return { preferredModelByAgent, preferredModelSelectionByAgent };
    }),
  launchSelectionFor: (agent, model) =>
    launchModelSelection(model, get().preferredModelSelectionByAgent[agent]),
  setPreferredModel: (agent, model) =>
    set((state) => {
      const preferredModelByAgent = { ...state.preferredModelByAgent, [agent]: model };
      savePreferredModels(preferredModelByAgent);
      return { preferredModelByAgent };
    }),

  nudgeTerminalFontSize: (delta) =>
    set((state) => {
      const next = clampTerminalFontSize(state.terminalFontSize + delta);
      saveTerminalFontSize(next);
      return { terminalFontSize: next };
    }),

  setColorScheme: (scheme) =>
    set((state) => {
      saveThemePrefs({ scheme, mode: state.themeMode });
      return { colorScheme: scheme };
    }),

  setThemeMode: (mode) =>
    set((state) => {
      saveThemePrefs({ scheme: state.colorScheme, mode });
      return { themeMode: mode };
    }),

  setResolvedMode: (mode) =>
    set((state) => (state.resolvedMode === mode ? {} : { resolvedMode: mode })),

  setSidebarWidth: (px, persist = true) =>
    set(() => {
      const sidebarWidth = clampSidebarWidth(px);
      if (persist) {
        saveSidebarWidth(sidebarWidth);
      }
      return { sidebarWidth };
    }),

  resetSidebarWidth: () =>
    set(() => {
      saveSidebarWidth(SIDEBAR_DEFAULT);
      return { sidebarWidth: SIDEBAR_DEFAULT };
    }),

  setPaneSize: (projectPath, key, px, persist = true) =>
    set((state) => {
      const current = state.paneSizesByProject[projectPath];
      const paneSizesByProject = {
        ...state.paneSizesByProject,
        [projectPath]: { ...current, [key]: clampPaneSize(px) }
      };
      // Persist via a read-merge-write so a commit here can't clobber another
      // tab's freshly-persisted field for the same project.
      if (persist) {
        persistPaneSize(projectPath, key, px);
      }
      return { paneSizesByProject };
    }),

  resetPaneSize: (projectPath, key) =>
    set((state) => {
      const current = state.paneSizesByProject[projectPath];
      if (!current || current[key] === undefined) {
        return state;
      }
      const entry = { ...current };
      delete entry[key];
      const paneSizesByProject = { ...state.paneSizesByProject };
      if (Object.keys(entry).length === 0) {
        delete paneSizesByProject[projectPath];
      } else {
        paneSizesByProject[projectPath] = entry;
      }
      persistPaneSizeReset(projectPath, key);
      return { paneSizesByProject };
    }),

  setGridTracks: (projectPath, tracks, persist = true) =>
    set((state) => {
      // On commit, normalize so stored magnitudes stay bounded (mean 1) no matter
      // how many drags accumulate; the preview (persist=false) keeps raw weights
      // and renders identically (weights are normalized at render either way).
      const entry = persist ? normalizeGridTracks(tracks) : tracks;
      const gridTracksByProject = { ...state.gridTracksByProject, [projectPath]: entry };
      if (persist) {
        persistGridTracks(projectPath, tracks);
      }
      return { gridTracksByProject };
    }),

  resetGridTracks: (projectPath) =>
    set((state) => {
      if (!state.gridTracksByProject[projectPath]) {
        return state;
      }
      const gridTracksByProject = { ...state.gridTracksByProject };
      delete gridTracksByProject[projectPath];
      persistGridTracksReset(projectPath);
      return { gridTracksByProject };
    }),

  renameTab: async (id, title, opts) => {
    const trimmed = title.trim();
    // Optimistic only when non-empty; an empty title is resolved to the default
    // name on the daemon and arrives back via the session.updated broadcast.
    if (trimmed) {
      set((state) => ({
        sessions: state.sessions.map((s) => (s.id === id ? { ...s, title: trimmed } : s))
      }));
    }
    const server = get().activeConnectionId;
    try {
      const updated = await get().api?.renameSession(id, trimmed, opts);
      if (updated && get().activeConnectionId === server) {
        set((state) => ({ sessions: upsertSession(state.sessions, updated) }));
      }
    } catch {
      await get().loadSessions();
    }
  },

  reorderTabs: async (orderedSessionIds) => {
    const project = get().currentProject;
    if (!project) {
      return;
    }
    // Optimistic: assign order by index for this project's sessions.
    set((state) => ({
      sessions: state.sessions.map((s) => {
        const index = orderedSessionIds.indexOf(s.id);
        return s.projectPath === project.path && index !== -1 ? { ...s, order: index } : s;
      })
    }));
    try {
      await get().api?.reorderSessions(project.path, orderedSessionIds);
    } catch {
      await get().loadSessions();
    }
  },

  loadTodos: async (scope, refKey) => {
    const api = get().api;
    if (!api) {
      return;
    }
    const server = get().activeConnectionId;
    try {
      const fetched = await api.listTodos(scope, refKey);
      // By server, not by client: a reconnect replaces the client and does not load these again.
      if (get().activeConnectionId !== server) return;
      // Replace any cached records for this (scope, refKey); keep all others.
      set((state) => ({
        todos: [...state.todos.filter((t) => !(t.scope === scope && t.refKey === refKey)), ...fetched]
      }));
    } catch {
      /* keep current cache (never throw into navigation) */
    }
  },

  createTodo: async (scope, refKey, name) => {
    const api = get().api;
    if (!api) {
      return;
    }
    const server = get().activeConnectionId;
    const rec = await api.createTodo({ scope, refKey, name });
    if (get().activeConnectionId !== server) return;
    set((state) => ({ todos: upsertTodo(state.todos, rec) }));
    get().openTodo(rec);
  },

  // A to-do tab is a singleton per record: reuse the existing tab for this
  // todoId if present, otherwise create it (modeled on openGit).
  openTodo: (rec) =>
    set((state) => {
      const key = rec.refKey;
      // Workspace-scoped lists live in the workspace context. If a project is open, the
      // workspace main view is hidden behind it, so deselect the project (its tabs are
      // preserved — reopening the project restores them) to bring the list into view.
      const nav = {
        ...leaveServerViews(state),
        ...(rec.scope === "workspace" && state.currentProject ? { currentProject: null } : {})
      };
      const existing = state.todoTabsByContext[key]?.find((t) => t.todoId === rec.id);
      if (existing) {
        return { ...nav, activeTabByProject: { ...state.activeTabByProject, [key]: existing.id } };
      }
      const tab: TodoTab = {
        id: randomId(),
        todoId: rec.id,
        title: rec.name
      };
      return {
        ...nav,
        todoTabsByContext: {
          ...state.todoTabsByContext,
          [key]: [...(state.todoTabsByContext[key] ?? []), tab]
        },
        activeTabByProject: { ...state.activeTabByProject, [key]: tab.id }
      };
    }),

  renameTodo: async (id, name) => {
    const api = get().api;
    if (!api) {
      return;
    }
    const trimmed = name.trim();
    const record = get().todos.find((t) => t.id === id);
    // Optimistic: update the cached record's name + any open tab's title.
    set((state) => ({
      todos: state.todos.map((t) => (t.id === id ? { ...t, name: trimmed || "Untitled" } : t)),
      todoTabsByContext: retitleTabs(state.todoTabsByContext, (t) => t.todoId === id, trimmed || "Untitled")
    }));
    try {
      await api.updateTodo(id, { name });
    } catch {
      // Roll back to the server's truth for this record's scope/ref.
      if (record) {
        await get().loadTodos(record.scope, record.refKey);
      }
    }
  },

  saveTodoBody: async (id, body, client) => {
    const api = client ?? get().api;
    if (!api) {
      return;
    }
    const record = get().todos.find((t) => t.id === id);
    // Optimistic: the component already shows the new items; mirror into the cache.
    // `updatedAt` stays the daemon's, which orders its answers and events.
    set((state) => ({ todos: state.todos.map((t) => (t.id === id ? { ...t, body } : t)) }));
    try {
      const saved = await api.updateTodo(id, { body });
      set((state) => (state.todos.some((t) => t.id === id) ? applyTodoUpsert(state, saved) : {}));
    } catch {
      // A failed save shouldn't leave a stale optimistic body in the cache: reload the
      // server's truth (the editor reconciles to it, since no save is pending).
      if (record) {
        await get().loadTodos(record.scope, record.refKey);
      }
    }
  },

  deleteTodo: async (id) => {
    const api = get().api;
    if (!api) {
      return;
    }
    await api.deleteTodo(id);
    set((state) => removeTodoEverywhere(state, id));
  },

  clearSessionAttention: (id) => {
    // The daemon clears attention on input; focusing a tab sends no input, so
    // acknowledgment-on-focus is client-local. Null out the local rendering — a
    // later server event overwrites it with the authoritative snapshot.
    const current = get().activityById[id];
    if (!current || current.attention === null) {
      return;
    }
    set((state) => ({
      activityById: { ...state.activityById, [id]: { ...current, attention: null } }
    }));
  },

  applyEvent: (event) => {
    if (event.channel === DAEMON_EVENTS_CHANNEL && event.type === DAEMON_STOPPING_EVENT) {
      // The disconnect that follows is a restart, not a network failure. An HTTP
      // listener restart drops only clients that came in over HTTP.
      const reason = (event.payload as Partial<DaemonStoppingPayload> | undefined)?.reason;
      if (reason !== "http-restart" || get().api?.transportKind === "http") {
        noteDaemonStopping();
      }
      return;
    }
    if (event.channel === "usage") {
      set({ usage: event.payload as UsageResponse, usageReceivedAt: Date.now() });
      return;
    }
    if (event.channel === "agent-accounts") {
      if (event.type === "grok-link.changed" || event.type === "codex-link.changed") {
        const agent: DeviceLinkAgent = event.type === "grok-link.changed" ? "grok" : "codex";
        const status = event.payload as DeviceLinkStatus;
        set((state) => ({ deviceLinks: { ...state.deviceLinks, [agent]: status } }));
      } else if (event.type === "claude-link.changed") {
        set({ claudeOAuthLink: event.payload as ClaudeOAuthLinkStatus });
      } else {
        set({ agentAccounts: event.payload as AgentAccountsResponse });
      }
      return;
    }
    if (event.channel === "registry" && event.type === "registry.changed") {
      const entry = event.payload as RegistryEntry;
      set((state) => ({ registry: applyRegistryEntry(state.registry, entry) }));
      return;
    }
    if (event.type === "agent.providers.changed") {
      // Coarse by design: the payload names at most the adapter, and the
      // client re-reads `GET /api/agent/providers`. The snapshot cache is
      // process-wide, so one re-read serves every open chat tab.
      notifyProvidersChanged();
      return;
    }
    if (event.channel === "todos") {
      const rec = event.payload as TodoListRecord;
      if (event.type === "todo.created" || event.type === "todo.updated") {
        set((state) => applyTodoUpsert(state, rec)); // upsert cache + sync any open tab's title
      } else if (event.type === "todo.deleted") {
        set((state) => removeTodoEverywhere(state, rec.id)); // drop from cache + close the tab
      }
      return;
    }
    if (event.channel === "projects" && event.type === WORKSPACES_CHANGED_EVENT) {
      const known = get().workspaces.length;
      void get()
        .loadWorkspaces()
        .then(() => {
          const { api, workspaces } = get();
          // A workspace more or less has the sidebar read the index again by itself.
          if (api && workspaces.length === known && cachedProjectIndex() !== null) void refreshProjectIndex(api, workspaces);
        });
      const { workspace } = event.payload as WorkspacesChangedPayload;
      if (workspace === get().currentWorkspace) void get().loadProjects();
      return;
    }
    if (event.channel === "projects" && event.type === "recentProjects.changed") {
      // The daemon marks interactions itself (session create) as well as on our
      // POST, so this event — not the POST response — is the authoritative feed.
      // Guard the shape: an older/newer daemon must not put a non-array here.
      // A malformed payload is IGNORED rather than applied as an empty list —
      // clearing a good list because one event was garbage is strictly worse
      // than keeping the last known-good one until the next event/refetch.
      const list = event.payload;
      if (Array.isArray(list)) {
        set({ recentProjects: list as RecentProjectSummary[] });
      }
      return;
    }
    if (event.channel === "browser") {
      if (event.type === "browser.created" || event.type === "browser.updated") {
        const summary = event.payload as BrowserSummary;
        set((state) => ({ browsers: upsertBrowser(state.browsers, summary) }));
      } else if (event.type === "browser.closed") {
        const { id } = event.payload as { id: string };
        set((state) => removeBrowser(state, id));
      }
      return;
    }
    if (event.channel === DESKTOP_CHANNEL) {
      // Shape-checked before it reaches state; a malformed payload is ignored.
      if (event.type === "desktop.created" || event.type === "desktop.updated") {
        const desktop = parseDesktopSummary(event.payload);
        if (desktop) get().upsertDesktop(desktop);
      } else if (event.type === "desktop.closed") {
        const id = (event.payload as { id?: unknown } | null)?.id;
        if (typeof id === "string") {
          get().removeDesktop(id);
          dropDesktopActions(id);
        }
      } else if (event.type === "desktop.windows") {
        const payload = parseDesktopWindowsPayload(event.payload);
        if (payload) set((state) => ({ desktops: applyDesktopWindows(state.desktops, payload) }));
      } else if (event.type === "desktop.action") {
        // Agent automation: the overlay's and the Activity popover's ring.
        applyDesktopActionEvent(event.payload);
      }
      return;
    }
    if (event.channel === PLUGINS_CHANNEL) {
      // Every change carries the whole list; a malformed payload is ignored,
      // keeping the last good list until the next event or refetch.
      if (event.type === PLUGINS_CHANGED_EVENT) {
        const response = parsePluginsResponse(event.payload);
        if (response) set({ plugins: response.plugins });
      }
      return;
    }
    if (event.channel === WORKFLOWS_CHANNEL) {
      // The rail's workflows live in their own module store (idempotent,
      // sanitised); this store mirrors only what its editor tabs show — a
      // renamed workflow's title, a deleted workflow's tab closing.
      const effect = applyWorkflowsEvent(event);
      // A finished run raises its toast / Attention Center entry — unless a
      // run view shows that very run right now (Runs mode, shown, the
      // document visible: `setRunOnScreen`). A tab's remembered `runId` is
      // not enough — it stays set while the tab is in Editor mode.
      observeWorkflowRunEvent(event);
      if (effect?.kind === "upserted") {
        const { id, name } = effect.workflow;
        set((state) => ({ workflowTabsByProject: retitleTabs(state.workflowTabsByProject, (t) => t.workflowId === id, name) }));
      } else if (effect?.kind === "deleted") {
        set((state) => closeWorkflowTabs(state, effect.id));
      }
      return;
    }
    if (event.channel === COMPOSER_DRAFTS_CHANNEL) {
      applyComposerDraftEvent(event);
      return;
    }
    if (event.channel === SAVED_PROMPTS_CHANNEL) {
      // The right rail's saved prompts live in their own module store; every
      // client's change lands there (idempotently — a mutation's own answer
      // may already have applied it, and a malformed payload is ignored).
      applySavedPromptEvent(event);
      return;
    }
    if (event.channel === REPO_IDENTITIES_CHANNEL) {
      // Repo icons + labels live in their own module store (validated, never
      // going backwards by `updatedAt`).
      applyRepoIdentityEvent(event);
      return;
    }
    if (event.channel === SECRET_FILES_CHANNEL) {
      // Secret-file vaults live in their own module store (validated, never going
      // backwards by `updatedAt`); held only while the plugin is on.
      if (secretFilesOn(get().plugins)) applySecretFilesEvent(event);
      return;
    }
    if (event.channel === SECRETS_CHANNEL) {
      // The named secrets (same plugin): a change reloads the lists on screen.
      if (secretFilesOn(get().plugins)) applySecretsEvent(event);
      return;
    }
    // boxes: box, provider and config-change snapshots (validated in their module store,
    // which holds only the boxes still running while the plugin is off).
    if (event.channel === BOXES_CHANNEL) {
      if (get().plugins !== null) applyBoxesEvent(event);
      return;
    }
    // Devices: hosts, leases, action logs, setup jobs and settings (validated in their module store;
    // held only while the plugin is on).
    if (event.channel === DEVICES_CHANNEL) {
      if (devicesOn(get().plugins)) applyDevicesEvent(event);
      return;
    }
    // Machines: the owner's whole list on every change (validated in its module store).
    if (event.channel === MACHINES_CHANNEL) {
      applyMachinesEvent(event);
      return;
    }
    // Tailnet: the daemon's tailnet HTTPS status and shared previews (Settings → Server), validated in their module store.
    if (event.channel === TAILNET_CHANNEL) {
      applyTailnetEvent(event);
      return;
    }
    if (event.channel === KNOWLEDGE_CHANNEL) {
      // Knowledge status and collections live in their own module store (validated); held only
      // while the plugin is on.
      if (knowledgeOn(get().plugins)) applyKnowledgeEvent(event);
      return;
    }
    if (event.channel === AGENT_PROFILE_CHANNEL) {
      // Agent config (Settings) keeps each agent's snapshot in its own module store: a
      // change refetches that agent when it was loaded and its revision moved
      // (a malformed payload is ignored).
      applyAgentProfileEvent(event);
      return;
    }
    if (event.channel === SESSION_PROFILES_CHANNEL) {
      // Agent Profiles live in their own module store (the rail's panel, the
      // composer chips). A deleted profile also stops being any agent's
      // remembered pick: the next chat of that agent is Global again.
      applySessionProfileEvent(event);
      const deleted =
        event.type === "sessionProfile.deleted" && typeof event.payload === "object" && event.payload !== null
          ? (event.payload as { profileId?: unknown }).profileId
          : undefined;
      if (typeof deleted === "string" && deleted.length > 0) {
        set((state) => {
          const preferredProfileByAgent = withoutPreferredProfile(state.preferredProfileByAgent, deleted);
          if (preferredProfileByAgent === state.preferredProfileByAgent) return {};
          savePreferredProfiles(state.activeConnectionId, preferredProfileByAgent);
          return { preferredProfileByAgent };
        });
      }
      return;
    }
    if (event.channel === PUSH_CHANNEL) {
      // The daemon's pushes, for the desktop shell's system notifications
      // (`lib/desktop-host.ts`); parsed there, and nothing here keeps them.
      observePushEvent(event);
      return;
    }
    if (event.channel === STORAGE_EVENTS_CHANNEL) {
      // Settings › Host status › Storage hears scan progress and finished scans
      // only while it is on screen; nothing is kept here (a malformed payload is ignored).
      applyStorageEvent(event);
      return;
    }
    if (event.channel === AGENT_TOOLS_CHANNEL) {
      // Settings › Agent tools and the chats' Tools chips live in their own
      // module store; the coarse `agentTools.changed` re-reads what is shown
      // (a malformed payload is ignored).
      applyAgentToolsEvent(event);
      return;
    }
    if (event.channel !== "sessions") {
      return;
    }
    if (event.type === TOOL_APPROVAL_EVENT_TYPE) {
      // An Orquester approval card opened or closed (never a secret value):
      // its own module store, which the chat view's dock reads. Parsed and
      // sanitised there before it reaches state.
      applyToolApprovalEvent(event);
      return;
    }
    if (event.type === SECRET_REQUEST_EVENT_TYPE) {
      // A `request_secret` card opened or closed (never a value): its own
      // module store, which the chat view's dock reads.
      applySecretRequestEvent(event);
      return;
    }
    if (event.type === "session.activity") {
      const { id, activity } = event.payload as SessionActivityEvent;
      // Mark this entry as event-freshened so an in-flight loadSessions snapshot
      // can't revert it (see activityEventSeq).
      bumpActivityEventSeq(id);
      set((state) => ({ activityById: { ...state.activityById, [id]: activity } }));
      return;
    }
    if (event.type === "session.exited" || event.type === "session.closed") {
      const id = (event.payload as { id?: unknown } | null)?.id;
      const setup = typeof id === "string" ? setupSessions.get(id) : undefined;
      if (typeof id === "string" && setup !== undefined) {
        setupSessions.delete(id);
        setup.stopGit();
        // Another open workspace reloads its own list when it is opened again.
        if (get().currentWorkspace === setup.workspace) void get().loadProjects();
      }
    }
    if (
      event.type === "session.created" ||
      event.type === "session.exited" ||
      event.type === "session.updated"
    ) {
      const summary = event.payload as SessionSummary;
      // Reset activity on exit: the `session.exited` summary deliberately
      // carries none (the daemon drops it for a non-running session), so a
      // working/waiting entry left behind would keep a live-looking dot on a
      // dead session. This is NOT the end of the story — the daemon re-stamps
      // `attention: "finished"` immediately after this broadcast, and that
      // `session.activity` event lands here next and puts the session in the
      // Attention Center's Finished group. Dropping first is what makes the
      // re-stamp's `needsAttentionAt` the moment of the exit.
      if (event.type === "session.exited") {
        set((state) => ({
          sessions: upsertSession(state.sessions, summary),
          activityById: dropActivity(state.activityById, summary.id)
        }));
        return;
      }
      // Seed the activity snapshot the daemon ships on the summary (running
      // sessions only); server "session.activity" events keep it fresh after.
      set((state) => {
        // A completion that lands WHILE the user is on the tab is already read
        // (T3 `ChatView.tsx:2108-2125` — the effect keyed on
        // `latestTurn.completedAt`, not just on mount). Without this, only the
        // activation stamps, so finishing a turn in front of the user left the
        // tab marked unread.
        const key = state.currentProject?.path ?? state.currentWorkspace ?? null;
        // Under a server-level view (Knowledge, the Devices fleet) the active tab is hidden: not looked at.
        const looking =
          key !== null &&
          !serverViewOpen(state) &&
          state.activeTabByProject[key] === summary.id &&
          summary.kind === "agent-chat";
        const threadVisits = looking
          ? visitChatThread(state.threadVisits, summary)
          : state.threadVisits;
        if (threadVisits !== state.threadVisits) {
          saveThreadVisits(threadVisits);
        }
        return {
          sessions: upsertSession(state.sessions, summary),
          threadVisits,
          ...(summary.activity
            ? { activityById: { ...state.activityById, [summary.id]: summary.activity } }
            : {})
        };
      });
    } else if (event.type === "session.closed") {
      const { id } = event.payload as { id: string };
      const closed = get().sessions.find((s) => s.id === id);
      if (closed) forkRetryKeys.forgetTab(closed);
      set((state) => removeSession(state, id));
      dropDictations(id);
    }
  }
}));

/** Whether the "Secret files" plugin is on in a plugins list. */
function secretFilesOn(plugins: readonly PluginInfo[] | null): boolean {
  return isGlobalPluginEnabled(plugins, SECRET_FILES_PLUGIN_ID);
}

// Secret files: the vaults load when the plugin turns on (a connection's first
// plugins list included; `establish` reloads them on a reconnect with it already
// on) and are forgotten when it turns off — or the plugins list goes away with a
// connection switch.
useAppStore.subscribe((state, previous) => {
  if (state.plugins === previous.plugins) return;
  const on = secretFilesOn(state.plugins);
  if (on === secretFilesOn(previous.plugins)) return;
  if (!on) {
    resetSecretFiles();
    resetSecrets();
  } else if (state.api) void loadSecretVaults(state.api).catch(() => undefined);
});

// boxes: the Ephemeral AI VMs plugin, wired like the secret files above — its
// state loads when the plugin turns on. When it turns off the store keeps only
// the boxes still running (they bill until destroyed), and a connection switch's
// empty plugins list forgets everything.
function boxesOn(plugins: readonly PluginInfo[] | null): boolean {
  return isGlobalPluginEnabled(plugins, EPHEMERAL_VMS_PLUGIN_ID);
}

useAppStore.subscribe((state, previous) => {
  if (state.plugins === previous.plugins) return;
  const on = boxesOn(state.plugins);
  setBoxesPluginOn(on);
  if (state.plugins === null) resetBoxes();
  if (on === boxesOn(previous.plugins)) return;
  if (on && state.api) void loadBoxes(state.api).catch(() => undefined);
});

// Machines: a connection switch (its plugins list goes) forgets the other daemon's machines;
// Settings → Machines loads them again.
useAppStore.subscribe((state, previous) => {
  if (state.plugins === null && previous.plugins !== null) resetMachines();
});

// Devices: wired like the secret files — hosts, leases and settings load when the plugin turns on
// (a connection's first plugins list included; `establish` reloads them on a reconnect with it
// already on) and are forgotten when it turns off or the plugins list goes with a connection switch.
function devicesOn(plugins: readonly PluginInfo[] | null): boolean {
  return isGlobalPluginEnabled(plugins, DEVICES_PLUGIN_ID);
}

useAppStore.subscribe((state, previous) => {
  if (state.plugins === previous.plugins) return;
  const on = devicesOn(state.plugins);
  setDevicesPluginOn(on);
  // The fleet view's entry point goes with the plugin (a list not loaded yet leaves it).
  if (!on && state.plugins !== null && state.devicesFleetOpen) useAppStore.setState({ devicesFleetOpen: false });
  if (state.plugins === null) resetDevices();
  if (on === devicesOn(previous.plugins)) return;
  if (on && state.api) void loadDevices(state.api).catch(() => undefined);
});

// Knowledge Graph: wired like the secret files — status and collections load when
// the plugin turns on and are forgotten when it turns off (or with the plugins list
// on a connection switch). The Knowledge view closes once a loaded plugins list says
// the plugin is off (its entry point is gone with it); a list not loaded yet leaves it.
function knowledgeOn(plugins: readonly PluginInfo[] | null): boolean {
  return isGlobalPluginEnabled(plugins, KNOWLEDGE_GRAPH_PLUGIN_ID);
}

useAppStore.subscribe((state, previous) => {
  if (state.plugins === previous.plugins) return;
  const on = knowledgeOn(state.plugins);
  if (!on && state.plugins !== null && state.knowledgeView.open) {
    useAppStore.setState({ knowledgeView: { open: false, focus: null } });
  }
  if (on === knowledgeOn(previous.plugins)) return;
  if (!on) resetKnowledge();
  else if (state.api) void loadKnowledge(state.api).catch(() => undefined);
});

// A remembered pick the connected daemon does not have (deleted while this
// client was away, or another daemon's id) would make every new chat of that agent fail. Each
// time its profile list loads cleanly, the picks it does not know are forgotten (an unreadable
// profile still counts: it exists). The session-profiles store is per connection: it resets on
// a switch, before this connection's list arrives.
sessionProfilesStore.subscribe((state, previous) => {
  const { list } = state;
  if (list === previous.list || list.status !== "ready" || list.stale || list.error !== null || list.profiles === null) return;
  const known = new Set([...list.profiles.map((profile) => profile.id), ...list.errors.map((entry) => entry.profileId)]);
  useAppStore.setState((app) => {
    const preferredProfileByAgent = keepKnownPreferredProfiles(app.preferredProfileByAgent, known);
    if (preferredProfileByAgent === app.preferredProfileByAgent) return {};
    savePreferredProfiles(app.activeConnectionId, preferredProfileByAgent);
    return { preferredProfileByAgent };
  });
});

/**
 * The provider snapshot's two ambient facts reach this store here.
 *
 * `auth.status` and `account.rate-limits.updated` are not thread facts:
 * they ride the snapshot and surface in the usage overview and in a toast. The
 * snapshot cache registers sinks rather than importing this store, because the
 * store imports the cache. The auth toast is keyed by a synthetic
 * `provider:<adapterId>` id — a provider error belongs to every session of that
 * provider, not to one of them.
 */
setProviderSideEffects({
  onRateLimits: (agentRefId, update) =>
    useAppStore.getState().applyProviderRateLimits(agentRefId, update),
  onAuthError: ({ adapterId, agentName, message, tone, providerStatus, authStatus }) =>
    useAppStore.getState().reportAgentAuthError({
      sessionId: `provider:${adapterId}`,
      agentName,
      message,
      tone,
      providerStatus,
      authStatus
    })
});

/**
 * First remaining tab id for a context (session, then browser, then desktop,
 * then file, then git, then to-do, then workflow, then whiteboard —
 * `useProjectTabs`' order).
 */
function firstTabId(state: AppState, path: string): string | null {
  return (
    state.sessions.find((s) => s.projectPath === path)?.id ??
    state.browsers.find((b) => b.projectPath === path)?.id ??
    state.desktops.find((d) => d.projectPath === path)?.id ??
    state.fileTabsByProject[path]?.[0]?.id ??
    state.gitTabsByProject[path]?.[0]?.id ??
    state.todoTabsByContext[path]?.[0]?.id ??
    state.workflowTabsByProject[path]?.[0]?.id ??
    state.whiteboardTabsByProject[path]?.[0]?.id ??
    null
  );
}

/** The active tabs with `removedId` replaced by the first tab left; `state` already lacks the removed tab. */
function reassignActive(state: AppState, removedId: string): Record<string, string | null> {
  const next = { ...state.activeTabByProject };
  for (const [path, activeId] of Object.entries(next)) {
    if (activeId === removedId) {
      next[path] = firstTabId(state, path);
    }
  }
  return next;
}

function removeSession(state: AppState, id: string): Partial<AppState> {
  const sessions = state.sessions.filter((s) => s.id !== id);
  return {
    sessions,
    activityById: dropActivity(state.activityById, id),
    activeTabByProject: reassignActive({ ...state, sessions }, id)
  };
}

/** Drop a server-side browser tab by id, reassigning the active tab if it was active. */
function removeBrowser(state: AppState, id: string): Partial<AppState> {
  const browsers = state.browsers.filter((b) => b.id !== id);
  return {
    browsers,
    activeTabByProject: reassignActive({ ...state, browsers }, id)
  };
}

/**
 * Drop a desktop by id, reassigning the active tab if it was active and
 * dismissing a close confirm that was waiting on it.
 */
function removeDesktopState(state: AppState, id: string): Partial<AppState> {
  const desktops = state.desktops.filter((d) => d.id !== id);
  return {
    desktops,
    pendingCloseTabId: state.pendingCloseTabId === id ? null : state.pendingCloseTabId,
    launchDialog: state.launchDialog?.targetDesktopId === id ? { ...state.launchDialog, targetDesktopId: null } : state.launchDialog,
    activeTabByProject: reassignActive({ ...state, desktops }, id)
  };
}

/** Drop a client-local (non-session) tab — file browser, git, to-do, workflow OR whiteboard — by id. */
function removeLocalTab(state: AppState, id: string): Partial<AppState> {
  const tabs = {
    fileTabsByProject: withoutTab(state.fileTabsByProject, id),
    gitTabsByProject: withoutTab(state.gitTabsByProject, id),
    todoTabsByContext: withoutTab(state.todoTabsByContext, id),
    workflowTabsByProject: withoutTab(state.workflowTabsByProject, id),
    whiteboardTabsByProject: withoutTab(state.whiteboardTabsByProject, id)
  };
  return { ...tabs, activeTabByProject: reassignActive({ ...state, ...tabs }, id) };
}

function withoutTab<T extends { id: string }>(map: Record<string, T[]>, id: string): Record<string, T[]> {
  return Object.fromEntries(Object.entries(map).map(([key, tabs]) => [key, tabs.filter((t) => t.id !== id)]));
}

/**
 * Drop the previous daemon's workflow editor, whiteboard and to-do tabs on a
 * connection switch, and any active-tab pointer at one. The Knowledge view
 * closes and forgets its focus too: it named the previous daemon's entries.
 */
function withoutDaemonTabs(
  state: Pick<AppState, "workflowTabsByProject" | "whiteboardTabsByProject" | "todoTabsByContext" | "activeTabByProject">
): Pick<
  AppState,
  | "workflowTabsByProject"
  | "whiteboardTabsByProject"
  | "todoTabsByContext"
  | "activeTabByProject"
  | "knowledgeView"
  | "devicesFleetOpen"
  | "usageViewOpen"
> {
  const tabs = [state.workflowTabsByProject, state.whiteboardTabsByProject, state.todoTabsByContext].flatMap((map) => Object.values(map).flat());
  const ids = new Set(tabs.map((tab) => tab.id));
  const activeTabByProject: Record<string, string | null> = {};
  for (const [path, id] of Object.entries(state.activeTabByProject)) activeTabByProject[path] = id !== null && ids.has(id) ? null : id;
  return {
    workflowTabsByProject: {},
    whiteboardTabsByProject: {},
    todoTabsByContext: {},
    activeTabByProject,
    knowledgeView: { open: false, focus: null },
    devicesFleetOpen: false,
    // Its figures were the previous daemon's.
    usageViewOpen: false
  };
}

let knowledgeFocusNonce = 0;

/** Show the Knowledge view with `focus` selected when given, else what it showed last. */
function showKnowledge(state: AppState, focus: Omit<KnowledgeFocus, "nonce"> | null): Partial<AppState> {
  return {
    knowledgeView: { open: true, focus: focus ? { ...focus, nonce: ++knowledgeFocusNonce } : state.knowledgeView.focus },
    // One server-level view at a time: Knowledge takes the open one's place.
    devicesFleetOpen: false,
    usageViewOpen: false,
    // On a phone it opens from the drawer, which would otherwise stay over it.
    sidebarDrawerOpen: false
  };
}

/**
 * Leave the server-level views (Knowledge keeps its focus for the next visit).
 * Merged into every action that goes to a project, a tab or a session, so what
 * the user went to is what shows; the state is kept as is when none shows.
 */
function leaveServerViews(
  state: Pick<AppState, "knowledgeView" | "devicesFleetOpen" | "usageViewOpen">
): Pick<AppState, "knowledgeView" | "devicesFleetOpen" | "usageViewOpen"> {
  return {
    knowledgeView: state.knowledgeView.open ? { ...state.knowledgeView, open: false } : state.knowledgeView,
    devicesFleetOpen: false,
    usageViewOpen: false
  };
}

/**
 * Close the server-level view and show the project under it. Revealing the
 * active chat tab is the visit that clears its unread mark, as in activateTab.
 */
function revealProject(state: AppState): Partial<AppState> {
  const key = state.currentProject?.path ?? state.currentWorkspace ?? null;
  const id = key === null ? undefined : state.activeTabByProject[key];
  const session = id === undefined ? undefined : state.sessions.find((s) => s.id === id);
  const threadVisits =
    session && session.kind === "agent-chat" ? visitChatThread(state.threadVisits, session) : state.threadVisits;
  if (threadVisits !== state.threadVisits) {
    saveThreadVisits(threadVisits);
  }
  return { ...leaveServerViews(state), threadVisits };
}

/** Close every editor tab of a deleted workflow, reassigning the active tab where it was one. */
function closeWorkflowTabs(state: AppState, workflowId: string): Partial<AppState> {
  let next: AppState = state;
  for (const tabs of Object.values(state.workflowTabsByProject)) {
    for (const tab of tabs) {
      if (tab.workflowId === workflowId) next = { ...next, ...removeLocalTab(next, tab.id) };
    }
  }
  return next === state
    ? {}
    : { workflowTabsByProject: next.workflowTabsByProject, activeTabByProject: next.activeTabByProject };
}

/**
 * Upsert a to-do record into the cache and keep any open tab's title in sync
 * (a `todo.created`/`todo.updated` event — possibly a rename on another client —
 * or a save's answer). A record older than the cached one changes nothing: an event
 * can come after the answer to a later save.
 */
function applyTodoUpsert(state: AppState, rec: TodoListRecord): Partial<AppState> {
  const cached = state.todos.find((t) => t.id === rec.id);
  if (cached && rec.updatedAt < cached.updatedAt) {
    return {};
  }
  return {
    todos: upsertTodo(state.todos, rec),
    todoTabsByContext: retitleTabs(state.todoTabsByContext, (t) => t.todoId === rec.id, rec.name)
  };
}

/**
 * Drop a to-do record from the cache and close any open tab bound to it (a
 * `todo.deleted` event, or a local delete/cascade). Non-destructive close path:
 * removeLocalTab also reassigns the active tab.
 */
function removeTodoEverywhere(state: AppState, todoId: string): Partial<AppState> {
  const todos = state.todos.filter((t) => t.id !== todoId);
  // Find any open tab bound to this record and remove it (reassigning active).
  let tabId: string | null = null;
  for (const tabs of Object.values(state.todoTabsByContext)) {
    const hit = tabs.find((t) => t.todoId === todoId);
    if (hit) {
      tabId = hit.id;
      break;
    }
  }
  if (tabId === null) {
    return { todos };
  }
  return { ...removeLocalTab({ ...state, todos }, tabId), todos };
}

function omitMatching<T>(map: Record<string, T>, match: (key: string) => boolean): Record<string, T> {
  return Object.fromEntries(Object.entries(map).filter(([key]) => !match(key)));
}

/**
 * Purge the client-local, path-keyed tab maps for project paths matching
 * `match` (used after a workspace/project is deleted — the daemon's
 * session.closed events drop sessions, but these maps are client-only).
 */
function clearProjectLocalState(
  state: AppState,
  match: (path: string) => boolean
): Partial<AppState> {
  const fileTabsByProject = omitMatching(state.fileTabsByProject, match);
  const gitTabsByProject = omitMatching(state.gitTabsByProject, match);
  const activeTabByProject = omitMatching(state.activeTabByProject, match);
  const viewModeByProject = omitMatching(state.viewModeByProject, match);
  const paneSizesByProject = omitMatching(state.paneSizesByProject, match);
  const gridTracksByProject = omitMatching(state.gridTracksByProject, match);
  const workflowTabsByProject = omitMatching(state.workflowTabsByProject, match);
  const whiteboardTabsByProject = omitMatching(state.whiteboardTabsByProject, match);
  // To-do tabs are keyed by context key (project path here); drop matching keys.
  const todoTabsByContext = omitMatching(state.todoTabsByContext, match);
  // Drop cached records belonging to the removed scope(s) (project refKey = path).
  const todos = state.todos.filter((t) => !match(t.refKey));
  saveViewModes(viewModeByProject);
  savePaneSizes(paneSizesByProject);
  saveGridTracks(gridTracksByProject);
  return {
    fileTabsByProject,
    gitTabsByProject,
    activeTabByProject,
    viewModeByProject,
    paneSizesByProject,
    gridTracksByProject,
    todoTabsByContext,
    workflowTabsByProject,
    whiteboardTabsByProject,
    todos
  };
}

/**
 * The active {@link TabContext}, referentially stable across renders.
 *
 * Must NOT be written as `useAppStore(currentContext)`: zustand v5 reads the
 * selector through a bare `useSyncExternalStore` with no memoization, and
 * `currentContext` builds a fresh object on every call, so React sees the
 * snapshot change on each render and bails with "Maximum update depth exceeded"
 * (#185) the moment a project/workspace is selected. Selecting the two stable
 * slices and deriving via `useMemo` keeps the result stable until navigation
 * actually changes — same single-slice + `useMemo` pattern as {@link useProjectTabs}.
 */
export function useCurrentContext(): TabContext | null {
  const currentProject = useAppStore((s) => s.currentProject);
  const currentWorkspace = useAppStore((s) => s.currentWorkspace);
  return useMemo(
    () => currentContext({ currentProject, currentWorkspace }),
    [currentProject, currentWorkspace]
  );
}

/**
 * Combined tabs of the current project, or to-do tabs for the current workspace.
 * Select stable slices and memoize the derived list for zustand v5.
 */
export function useProjectTabs(): ProjectTab[] {
  const sessions = useAppStore((s) => s.sessions);
  const browsers = useAppStore((s) => s.browsers);
  const desktops = useAppStore((s) => s.desktops);
  const fileTabsByProject = useAppStore((s) => s.fileTabsByProject);
  const gitTabsByProject = useAppStore((s) => s.gitTabsByProject);
  const todoTabsByContext = useAppStore((s) => s.todoTabsByContext);
  const workflowTabsByProject = useAppStore((s) => s.workflowTabsByProject);
  const whiteboardTabsByProject = useAppStore((s) => s.whiteboardTabsByProject);
  const project = useAppStore((s) => s.currentProject);
  const workspace = useAppStore((s) => s.currentWorkspace);
  return useMemo(() => {
    const key = project?.path ?? workspace ?? null; // context key
    if (!key) {
      return [];
    }
    const todoTabs = (todoTabsByContext[key] ?? []).map<ProjectTab>((t) => ({
      id: t.id,
      type: "todo",
      todoId: t.todoId,
      title: t.title
    }));
    if (!project) {
      return todoTabs; // workspace context: to-do only
    }
    // One sorted list, two arms: a chat tab keeps its place among the terminals
    // (same daemon-assigned `order`/`createdAt` key), only its renderer differs.
    const sessionTabs = sessions
      .filter((s) => s.projectPath === key)
      .sort((a, b) => a.order - b.order || a.createdAt.localeCompare(b.createdAt))
      .map<ProjectTab>((session) =>
        session.kind === "agent-chat"
          ? { id: session.id, type: "agent-chat", sessionId: session.id, session }
          : { id: session.id, type: "session", session }
      );
    const fileTabs = (fileTabsByProject[key] ?? []).map<ProjectTab>((t) => ({
      id: t.id,
      type: "files",
      title: t.title,
      reveal: t.reveal
    }));
    const gitTabs = (gitTabsByProject[key] ?? []).map<ProjectTab>((t) => ({
      id: t.id,
      type: "git",
      title: t.title
    }));
    const browserTabs = browsers
      .filter((b) => b.projectPath === key)
      .sort((a, b) => a.order - b.order || a.createdAt.localeCompare(b.createdAt))
      .map<ProjectTab>((browser) => ({ id: browser.id, type: "browser", browser }));
    const desktopTabs = desktops
      .filter((d) => d.projectPath === key)
      .sort((a, b) => a.order - b.order || a.createdAt.localeCompare(b.createdAt))
      .map<ProjectTab>((desktop) => ({ id: desktop.id, type: "desktop", desktop }));
    const workflowTabs = (workflowTabsByProject[key] ?? []).map<ProjectTab>((t) => ({
      id: t.id,
      type: "workflow",
      workflowId: t.workflowId,
      title: t.title,
      runId: t.runId ?? null
    }));
    const whiteboardTabs = (whiteboardTabsByProject[key] ?? []).map<ProjectTab>((t) => ({
      id: t.id,
      type: "whiteboard",
      path: t.path,
      title: t.title
    }));
    return [...sessionTabs, ...browserTabs, ...desktopTabs, ...fileTabs, ...gitTabs, ...todoTabs, ...workflowTabs, ...whiteboardTabs];
  }, [
    sessions,
    browsers,
    desktops,
    fileTabsByProject,
    gitTabsByProject,
    todoTabsByContext,
    workflowTabsByProject,
    whiteboardTabsByProject,
    project,
    workspace
  ]);
}

export function useActiveTabId(): string | null {
  return useAppStore((s) => {
    const key = s.currentProject?.path ?? s.currentWorkspace ?? null;
    return key ? (s.activeTabByProject[key] ?? null) : null;
  });
}

export function useViewMode(): ViewMode {
  return useAppStore((s) =>
    s.currentProject ? (s.viewModeByProject[s.currentProject.path] ?? "tabs") : "tabs"
  );
}

export function useTerminalFontSize(): number {
  return useAppStore((s) => s.terminalFontSize);
}

/** The global sidebar width (px). */
export function useSidebarWidth(): number {
  return useAppStore((s) => s.sidebarWidth);
}

/**
 * The active project's pane-split widths (a stable frozen empty object when the
 * project has none stored, or no project is open — safe to select directly).
 */
export function usePaneSizes(): PaneSizes {
  return useAppStore((s) =>
    s.currentProject ? (s.paneSizesByProject[s.currentProject.path] ?? EMPTY_PANE_SIZES) : EMPTY_PANE_SIZES
  );
}

/** What a `ResizeHandle` needs to size a project's `key` pane, `row` being the flex row the pane is in. */
export function paneSeam(projectPath: string, key: PaneSizeKey, row: { readonly current: HTMLElement | null }) {
  const store = useAppStore.getState;
  return {
    getCurrent: () => store().paneSizesByProject[projectPath]?.[key] ?? PANE_DEFAULTS[key],
    clamp: (px: number) => clampPaneWidth(px, row.current),
    onResize: (px: number) => store().setPaneSize(projectPath, key, px, false),
    onCommit: (px: number) => store().setPaneSize(projectPath, key, px),
    onReset: () => store().resetPaneSize(projectPath, key)
  };
}

/** The active project's grid tracks, or `null` when absent/no project open. */
export function useGridTracks(): GridTracks | null {
  return useAppStore((s) =>
    s.currentProject ? (s.gridTracksByProject[s.currentProject.path] ?? null) : null
  );
}

const subscribeConsents = (listener: () => void) => mcpAppConsents.subscribe(listener);

/**
 * Subscribe to a single session's activity slice. Only the dot for the session
 * that transitioned re-renders (other entries keep their object identity across
 * an `activityById` update), so this stays cheap on a chatty output stream.
 * An MCP App consent waiting in the session reads as needing input
 * (`consentActivity`), as a question does.
 */
export function useSessionActivity(id: string): SessionActivity | undefined {
  const activity = useAppStore((s) => s.activityById[id]);
  const askedAt = useSyncExternalStore(subscribeConsents, () => mcpAppConsents.waiting().get(id));
  return useMemo(() => consentActivity(activity, askedAt), [activity, askedAt]);
}

/**
 * Whether a chat tab has a completion this client has not looked at.
 *
 * A boolean selector on purpose: it compares two stamps in the store and hands
 * back `true`/`false`, so a tab re-renders only when its unread state actually
 * flips, not on every visit map write.
 */
export function useThreadUnread(id: string): boolean {
  return useAppStore((s) => {
    const session = s.sessions.find((entry) => entry.id === id);
    if (!session || session.kind !== "agent-chat") {
      return false;
    }
    return hasUnseenCompletion(session.latestTurn?.completedAt, s.threadVisits[id]);
  });
}
