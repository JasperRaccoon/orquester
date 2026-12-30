/**
 * Agent chat — the provider-snapshot cache.
 *
 * `GET /api/agent/providers` answers one snapshot per adapter plus the host's
 * instance id. Changes broadcast the **coarse** `agent.providers.changed` bus
 * event and the client re-reads — there is no provider stream (differs
 * from T3, which pushes provider changes on a config stream). A re-read is
 * conditional: it names the revision held, and what did not change is not sent
 * again.
 *
 * The cache is process-wide rather than per thread: every chat tab in the
 * window reads the same catalog, and the composer must not re-fetch it on each
 * tab switch.
 *
 * No React import.
 */

import { createStore, type StoreApi } from "zustand/vanilla";

import {
  parseGoalSupport,
  PROVIDERS_CWDS_QUERY_PARAM,
  PROVIDERS_REVISION_QUERY_PARAM
} from "@orquester/api/agent-chat";
import type {
  AdapterCapabilities,
  AgentAdapterId,
  AgentProvidersResponse,
  AgentProvidersUnchanged,
  ProviderAuth,
  ProviderSnapshot,
  ProviderUsageLimitsUpdate
} from "@orquester/api/agent-chat";

import type { AgentChatTransport } from "./transport";
import { isRecord } from "../json-record";

export interface ProvidersState {
  providers: ProviderSnapshot[];
  /** Null until the daemon being shown has answered: the next caller reads again. */
  loadedAt: string | null;
}

const INITIAL: ProvidersState = {
  providers: [],
  loadedAt: null
};

export type ProvidersStore = StoreApi<ProvidersState>;

// ---------------------------------------------------------------------------
// Wire validation
// ---------------------------------------------------------------------------

/**
 * What a provider row degrades to when the host omits `capabilities`.
 *
 * Every value here withholds an affordance rather than offering one that would
 * fail: no plan chip, no context meter, no in-session model switch, and
 * `supportsConversationRollback: false` so "rewind to here" is not offered at
 * all — which prefers to offering it and failing at step 2.
 */
const FALLBACK_CAPABILITIES: AdapterCapabilities = {
  sessionModelSwitch: "unsupported",
  supportsConversationRollback: false,
  showPlanModeToggle: false,
  reportsContextWindow: false,
  compaction: { type: "native" }
};

const asArray = <T>(value: unknown): T[] => (Array.isArray(value) ? (value as T[]) : []);

const isAuthStatus = (value: unknown): value is ProviderAuth["status"] =>
  value === "authenticated" || value === "unauthenticated" || value === "unknown";

/**
 * Repair one provider row from the wire, or drop it.
 *
 * **A snapshot is not trusted input just because it came from our own host.**
 * A surviving host runs *old code* after a deploy, so the
 * client can be handed a snapshot shape it predates. Consumers read
 * `provider?.capabilities.showPlanModeToggle` — the `?.` guards the provider,
 * not the block — so one older row crashes the composer for every thread. This
 * is the same "validate with a fallback, never let raw JSON reach typed code"
 * rule AGENTS.md states for persisted state; a forward-compatible wire earns it
 * for the same reason.
 *
 * Field-wise rather than zod, matching `panel-sizes.ts`: zod lives in
 * `@orquester/config` and a provider row is a wire shape, not on-disk state.
 */
function sanitizeProviderSnapshot(value: unknown): ProviderSnapshot | null {
  if (!isRecord(value) || typeof value.id !== "string" || value.id.length === 0) {
    return null;
  }
  const capabilities = isRecord(value.capabilities)
    ? (() => {
        // `goals` is taken out of the spread and put back only once it has
        // been read field-wise: a guessed `command` would send `/goal …` to a
        // provider that reads it as chat text.
        const { goals: rawGoals, ...rest } = value.capabilities;
        const goals = parseGoalSupport(rawGoals);
        return {
          ...FALLBACK_CAPABILITIES,
          ...(rest as Partial<AdapterCapabilities>),
          // A present block still has to carry the two the UI branches on.
          showPlanModeToggle: value.capabilities.showPlanModeToggle === true,
          reportsContextWindow: value.capabilities.reportsContextWindow === true,
          ...(goals !== null ? { goals } : {})
        };
      })()
    : FALLBACK_CAPABILITIES;
  // An unreadable auth block is `unknown`, never a sign-in verdict: guessing
  // `unauthenticated` here would toast "sign in again" at a provider that is
  // signed in perfectly well.
  const auth: ProviderAuth = isRecord(value.auth) && isAuthStatus(value.auth.status)
    ? { ...(value.auth as unknown as ProviderAuth), status: value.auth.status }
    : { status: "unknown" };
  const refIds = asArray<unknown>(value.refIds).filter(
    (refId): refId is string => typeof refId === "string"
  );
  return {
    ...(value as unknown as ProviderSnapshot),
    // `refIds` keys the rate-limit fan-out and the composer's provider lookup;
    // an empty one would silently orphan the row, so fall back to the id.
    refIds: refIds.length > 0 ? refIds : [value.id],
    auth,
    models: asArray(value.models),
    slashCommands: asArray(value.slashCommands),
    skills: asArray(value.skills),
    capabilities
  } as ProviderSnapshot;
}

/** Repair a whole catalog, dropping only the rows that cannot be repaired. */
function sanitizeProviderSnapshots(value: unknown): ProviderSnapshot[] {
  return asArray<unknown>(value)
    .map(sanitizeProviderSnapshot)
    .filter((provider): provider is ProviderSnapshot => provider !== null);
}

export const providersStore: ProvidersStore = createStore<ProvidersState>()(() => INITIAL);

interface CatalogRead {
  /** The directories it asked for; null until it goes out, a microtask after it was called for. */
  cwds: readonly string[] | null;
  done: Promise<void>;
  /** The one read that follows it, for whatever was asked after it went out. */
  next: Promise<void> | null;
}

let boundTransport: AgentChatTransport | null = null;
/** The bound transport's only read out. One it replaced is another daemon's: its answer is dropped. */
let current: CatalogRead | null = null;
/** The content hash of the catalog held; null when unknown (an older daemon) or edited here since. */
let heldRevision: string | null = null;
/** The directories whose overlays the catalog held covers; null for all of them (an older daemon). */
let heldCwds: readonly string[] | null = [];
/** The directories chats were opened in, latest last. */
const wantedCwds = new Set<string>();
/** Bounds the request's URL. One dropped is asked for again by the next chat opened there. */
const MAX_WANTED_CWDS = 32;

/**
 * Where a snapshot's ambient facts go.
 *
 * `auth.status` and `account.rate-limits.updated` are **not thread facts**:
 * they update the provider snapshot and surface outside the chat — the
 * Settings usage overview merges rate-limit windows by id, and an auth error
 * becomes a toast pointing at Settings → Accounts. The app store owns both
 * surfaces, and this module is imported by it, so the sinks are registered
 * rather than imported: a direct import would be a cycle between the store and
 * the cache the store feeds.
 */
export interface ProviderSideEffects {
  onRateLimits?(agentRefId: string, update: ProviderUsageLimitsUpdate): void;
  onAuthError?(error: {
    agentName: string;
    message: string;
    adapterId: AgentAdapterId;
    tone: ProviderNoticeTone;
    providerStatus: ProviderSnapshot["status"];
    authStatus: ProviderAuth["status"];
  }): void;
}

/**
 * Which copy the ambient notice gets.
 *
 * `"sign-in"` is T3's alarming title — "<provider> is unauthenticated" — and
 * it is reserved for a snapshot that can PROVE the credential is the problem.
 * `"status"` is T3's neutral title, "<provider> provider status", for a
 * snapshot that merely failed.
 *
 * *T3: `ProviderStatusBanner.tsx:78-81`.*
 */
export type ProviderNoticeTone = "sign-in" | "status";

interface ProviderAuthNotice {
  message: string;
  tone: ProviderNoticeTone;
  /** Part of the dismissal key, so the same verdict never re-toasts. */
  providerStatus: ProviderSnapshot["status"];
  authStatus: ProviderAuth["status"];
}

let sideEffects: ProviderSideEffects = {};

export function setProviderSideEffects(next: ProviderSideEffects): void {
  sideEffects = next;
}

/**
 * The auth message for a snapshot, or null when the provider is fine.
 *
 * "`auth.status` with an error surfaces a toast pointing at Settings →
 * Accounts."
 *
 * **This is one half of a value contract with the host.**
 *
 * **`unknown` is NOT `unauthenticated`** (T3 `providerStatus.ts:44-79`
 * and `ProviderStatusBanner.tsx:9-32,78-81`). Only a snapshot that can *prove*
 * the credential is the problem — `auth.status: "unauthenticated"`, which
 * Codex reads off `account/read` and Grok off an explicit "not logged in", and
 * which the Claude probe deliberately no longer manufactures from a silent
 * init result — earns the "needs signing in again" copy. Everything else is an
 * ambiguity, and telling a user to re-authenticate an account that is signed
 * in perfectly well is worse than saying nothing.
 *
 * A snapshot that merely FAILED still gets an ambient notice, but with T3's
 * neutral copy and only while the CLI is actually installed: an uninstalled
 * provider is a Settings → Agents problem, not a credential one, and
 * `status: "degraded"` is not here at all (the Codex and OpenCode probes set it
 * for version advisories that have nothing to do with credentials).
 */
function authErrorNotice(provider: ProviderSnapshot): ProviderAuthNotice | null {
  const label = provider.refIds[0] ?? provider.id;
  const key = { providerStatus: provider.status, authStatus: provider.auth.status } as const;
  if (provider.auth.status === "unauthenticated") {
    return {
      ...key,
      tone: "sign-in",
      message:
        provider.auth.label ?? `${label} is not signed in. Open Settings → Accounts.`
    };
  }
  if (
    provider.status === "error" &&
    provider.auth.status !== "authenticated" &&
    provider.installed
  ) {
    return {
      ...key,
      tone: "status",
      message: provider.message ?? `${label} is unavailable.`
    };
  }
  return null;
}

/** Fan a fresh snapshot out to the ambient surfaces. Never throws. */
function publishAmbientFacts(providers: readonly ProviderSnapshot[]): void {
  for (const provider of providers) {
    try {
      if (provider.usageLimits && provider.usageLimits.windows.length > 0) {
        // Merged by window id, so a sparse turn-driven update and a full probe
        // land on the same row.
        for (const refId of provider.refIds) {
          sideEffects.onRateLimits?.(refId, { windows: provider.usageLimits.windows });
        }
      }
      const notice = authErrorNotice(provider);
      if (notice === null) {
        continue;
      }
      // Raised on every read; the app store remembers dismissals per
      // `(adapterId, status, auth.status, message)` — T3's own banner key
      // (`ProviderStatusBanner.tsx:20-23`) — and drops a repeat, so this stays
      // a plain publish with one memory
      // rather than two that can disagree.
      sideEffects.onAuthError?.({
        adapterId: provider.id,
        agentName: provider.refIds[0] ?? provider.id,
        ...notice
      });
    } catch {
      // An ambient surface must never be able to blank the provider catalog.
    }
  }
}

/**
 * Read the catalog, coalescing concurrent callers. Safe to call from every
 * mounted composer: the second caller joins the first request. `force` reads
 * again; however many ask while a read is out, one more follows it.
 *
 * `cwd` is the directory of the chat that asks: only the overlays of the
 * directories asked for are sent, so one not covered yet is read.
 */
export function loadProviders(
  transport: AgentChatTransport,
  options?: { force?: boolean; cwd?: string | null }
): Promise<void> {
  const cwd = options?.cwd || null;
  if (cwd !== null) {
    wantedCwds.delete(cwd);
    wantedCwds.add(cwd);
    if (wantedCwds.size > MAX_WANTED_CWDS) {
      wantedCwds.delete(wantedCwds.values().next().value!);
    }
  }
  if (boundTransport !== transport) {
    // What is held is another connection's: shown until this one answers, never taken for its answer.
    boundTransport = transport;
    providersStore.setState({ loadedAt: null });
    return startRead(transport);
  }
  const covered = (cwds: readonly string[] | null) => cwd === null || cwds === null || cwds.includes(cwd);
  if (current !== null) {
    const read = current;
    if (read.cwds === null || (!options?.force && covered(read.cwds))) {
      return read.done;
    }
    read.next ??= read.done.then(() =>
      boundTransport === transport ? loadProviders(transport, { force: true }) : undefined
    );
    return read.next;
  }
  if (!options?.force && providersStore.getState().loadedAt !== null && covered(heldCwds)) {
    return Promise.resolve();
  }
  return startRead(transport);
}

function startRead(transport: AgentChatTransport): Promise<void> {
  const read: CatalogRead = { cwds: null, done: Promise.resolve(), next: null };
  current = read;
  // A microtask later, so the chats mounted in one commit name their directories in one read.
  read.done = Promise.resolve()
    .then(async () => {
      if (current !== read) {
        return;
      }
      read.cwds = [...wantedCwds];
      const answer = await transport.providers(undefined, {
        [PROVIDERS_REVISION_QUERY_PARAM]: heldRevision ?? "",
        [PROVIDERS_CWDS_QUERY_PARAM]: JSON.stringify(read.cwds)
      });
      if (current === read) {
        land(answer, read.cwds);
      }
    })
    .catch(() => {
      // A failed read keeps the last good catalog: it must not blank the composer's chips.
    })
    .finally(() => {
      if (current === read) {
        current = null;
      }
    });
  return read.done;
}

function land(answer: AgentProvidersResponse | AgentProvidersUnchanged, cwds: readonly string[]): void {
  const loadedAt = new Date().toISOString();
  if ("unchanged" in answer) {
    // The rows held stay the same objects, so nothing renders again.
    heldCwds = cwds;
    providersStore.setState({ loadedAt });
  } else {
    heldRevision = typeof answer.revision === "string" ? answer.revision : null;
    heldCwds = heldRevision === null ? null : cwds;
    // Every row is repaired before it reaches typed state.
    providersStore.setState({ providers: sanitizeProviderSnapshots(answer.providers), loadedAt });
  }
  publishAmbientFacts(providersStore.getState().providers);
}

/**
 * The bus hook: call this from the app store's `agent.providers.changed`
 * handler. The event is coarse by design — it carries at most the adapter id,
 * and the client re-reads.
 */
export function notifyProvidersChanged(): void {
  if (!boundTransport) {
    return;
  }
  void loadProviders(boundTransport, { force: true });
}

/**
 * `POST /api/agent/providers/:id/refresh` — an explicit user action, and the
 * only refresh allowed to re-read model catalogs.
 */
export async function refreshProvider(
  transport: AgentChatTransport,
  adapterId: AgentAdapterId
): Promise<void> {
  const readFor = boundTransport;
  const response = await transport.refreshProvider(adapterId);
  // The window moved to another daemon meanwhile: its catalog is not this row's.
  if (boundTransport !== readFor) {
    return;
  }
  const refreshed = sanitizeProviderSnapshot(response.provider);
  if (!refreshed) {
    return;
  }
  // The catalog held is no longer the one its revision names.
  heldRevision = null;
  providersStore.setState((state) => ({
    // Append when the id is absent: an adapter that becomes available only
    // after the first load — the user installs an agent and hits Refresh —
    // was otherwise discarded silently.
    providers: state.providers.some((provider) => provider.id === refreshed.id)
      ? state.providers.map((provider) => (provider.id === refreshed.id ? refreshed : provider))
      : [...state.providers, refreshed]
  }));
  publishAmbientFacts([refreshed]);
}

/** Resolve the adapter serving a registry id. */
export function providerForRefId(
  providers: readonly ProviderSnapshot[],
  refId: string
): ProviderSnapshot | null {
  return providers.find((provider) => provider.refIds.includes(refId)) ?? null;
}
