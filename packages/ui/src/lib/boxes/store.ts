/**
 * Ephemeral AI VMs ("boxes") — this client's copy of the plugin's daemon state:
 * the boxes and their totals, the providers, the box kinds the New project
 * dialog offers, the config changes waiting for approval, and (loaded by the
 * plugin settings only) the connection and Blacksmith setup.
 *
 * One module-level store read by the plugin settings, the New project dialog's
 * Runs on row, the sidebar badges and the chat cards. It converges on the
 * daemon three ways, which race freely:
 *
 * - a **load** per connection (connect, reconnect and the plugin turning on —
 *   the app store), and the settings' own loads;
 * - the answer of each **mutation**, applied at once;
 * - `BOXES_CHANNEL` **events** (full snapshots of a list), routed here by the
 *   app store's `applyEvent`.
 *
 * Every write is validated first (`validate.ts`): a malformed payload is
 * ignored, never applied half-way. An answer never undoes a change that landed
 * while it was in flight: each slot carries a revision every event and
 * mutation bumps, and a load or mutation whose slot moved meanwhile drops its
 * answer (a mutation then re-reads the slot instead).
 *
 * While the plugin is off (`setBoxesPluginOn(false)`, the app store) boxes may
 * still be running — and billing — at their providers: the store then holds
 * the boxes list only, as long as one of them is not destroyed, so the plugin
 * settings can still show and destroy them and project rows keep their
 * badges. Every other slot stays empty, and the list is forgotten once nothing
 * in it is left running.
 *
 * Per connection: `resetBoxes()` runs on a connection switch (the app store),
 * and a call through a client of another connection resets first.
 */

import { useMemo, useSyncExternalStore } from "react";
import { createStore } from "zustand/vanilla";

import {
  type AddByoMachineRequest,
  type ByoPairingResponse,
  type RemoveByoMachineResponse,
  type UpdateByoMachineRequest,
  BOXES_CHANGED_EVENT,
  BOX_CONFIG_CHANGES_EVENT,
  BOX_PROVIDERS_CHANGED_EVENT,
  type BlacksmithSetupResponse,
  type BoxConfigChangeResponse,
  type BoxConfigChangeSet,
  type BoxConfigChangesResponse,
  type BoxConnectionSettings,
  type BoxesResponse,
  type BoxesTotals,
  type BoxKind,
  type BoxKindAvailability,
  type BoxKindsResponse,
  type BoxLentAccount,
  type BoxOffersResponse,
  type BoxProviderId,
  type BoxProviderInfo,
  type BoxProvidersResponse,
  type BoxResponse,
  type BoxSummary,
  type DecideBoxConfigChangeRequest,
  type EventMessage,
  type SetBlacksmithSetupRequest,
  type SetBoxConnectionRequest,
  type SetBoxProviderCredentialsRequest
} from "@orquester/api";

import {
  configChangeOmitted,
  sanitizeBlacksmithSetup,
  sanitizeBoxConfigChangeSet,
  sanitizeBoxConfigChangesResponse,
  sanitizeBoxConnectionSettings,
  sanitizeBoxesResponse,
  sanitizeBoxKindsResponse,
  sanitizeBoxOffersResponse,
  sanitizeBoxProviderInfo,
  sanitizeBoxProvidersResponse,
  sanitizeBoxResponse,
  sanitizeByoPairingResponse
} from "./validate";
import { isRecord } from "../json-record";

/** The routes this store calls — `ApiClient` satisfies it; tests pass a fake. */
export interface BoxesApi {
  /** The connection the client talks to; a different id resets the store. */
  readonly connection?: { readonly id: string };
  listBoxes(signal?: AbortSignal): Promise<BoxesResponse>;
  destroyBox(id: string): Promise<BoxResponse | undefined>;
  endAccountLend(boxId: string, lendId: string): Promise<unknown>;
  endAccountLends(boxId: string): Promise<unknown>;
  listBoxKinds(signal?: AbortSignal): Promise<BoxKindsResponse>;
  listBoxProviders(signal?: AbortSignal): Promise<BoxProvidersResponse>;
  setBoxProviderCredentials(id: BoxProviderId, req: SetBoxProviderCredentialsRequest): Promise<BoxProviderInfo>;
  removeBoxProviderCredentials(id: BoxProviderId): Promise<BoxProviderInfo | undefined>;
  getBoxOffers(id: BoxProviderId, kind: BoxKind, signal?: AbortSignal): Promise<BoxOffersResponse>;
  prepareBoxWindowsImage(id: BoxProviderId): Promise<unknown>;
  getBoxConnection(signal?: AbortSignal): Promise<BoxConnectionSettings>;
  setBoxConnection(req: SetBoxConnectionRequest): Promise<BoxConnectionSettings>;
  testBoxConnection(): Promise<BoxConnectionSettings>;
  setupBoxTailscaleServe(): Promise<BoxConnectionSettings>;
  getBlacksmithSetup(signal?: AbortSignal): Promise<BlacksmithSetupResponse>;
  setBlacksmithSetup(req: SetBlacksmithSetupRequest): Promise<BlacksmithSetupResponse>;
  startBlacksmithTest(): Promise<unknown>;
  listBoxConfigChanges(signal?: AbortSignal): Promise<BoxConfigChangesResponse>;
  getBoxConfigChange(id: string, signal?: AbortSignal): Promise<BoxConfigChangeResponse>;
  decideBoxConfigChange(id: string, req: DecideBoxConfigChangeRequest): Promise<BoxConfigChangeResponse>;
  addByoMachine(req: AddByoMachineRequest): Promise<ByoPairingResponse>;
  updateByoMachine(id: string, req: UpdateByoMachineRequest): Promise<BoxResponse>;
  removeByoMachine(id: string): Promise<RemoveByoMachineResponse>;
  newByoPairing(id: string): Promise<ByoPairingResponse>;
}

/** Each slot is `null` until it first loads on this connection. */
export interface BoxesState {
  boxes: readonly BoxSummary[] | null;
  totals: BoxesTotals | null;
  providers: readonly BoxProviderInfo[] | null;
  kinds: readonly BoxKindAvailability[] | null;
  /** Pending first, as the daemon sends them; a set's diffs only once read ({@link loadBoxConfigChange}). */
  configChanges: readonly BoxConfigChangeSet[] | null;
  connection: BoxConnectionSettings | null;
  blacksmith: BlacksmithSetupResponse | null;
}

type Slot = "boxes" | "providers" | "kinds" | "configChanges" | "connection" | "blacksmith";

const INITIAL: BoxesState = {
  boxes: null,
  totals: null,
  providers: null,
  kinds: null,
  configChanges: null,
  connection: null,
  blacksmith: null
};

export const boxesStore = createStore<BoxesState>(() => INITIAL);

// ---------------------------------------------------------------------------
// Module state (per connection; cleared by `resetBoxes`)
// ---------------------------------------------------------------------------

/** Bumped by a reset: an answer from before it is dropped, never applied. */
let generation = 0;
/** The plugin is off: only a boxes list with something still running is held (see the module comment). */
let pluginOff = false;
let boundConnectionId: string | null = null;
/** The client of the latest call — what follow-up reloads (kinds after a provider change) go through. */
let boundApi: BoxesApi | null = null;
/** Bumped by every event or mutation that wrote a slot: a load that started before is stale. */
const revisions: Record<Slot, number> = {
  boxes: 0,
  providers: 0,
  kinds: 0,
  configChanges: 0,
  connection: 0,
  blacksmith: 0
};

/** Offers per provider and kind, kept a few minutes (prices move slowly); in-flight reads are shared. */
const OFFERS_MAX_AGE_MS = 5 * 60_000;
const offersCache = new Map<string, { offers: BoxOffersResponse; at: number }>();
const offersInFlight = new Map<string, Promise<BoxOffersResponse>>();
const offersKey = (provider: BoxProviderId, kind: BoxKind): string => `${provider}\u0000${kind}`;

/** A client of another connection means another daemon's boxes: start over. */
function bind(api: BoxesApi): void {
  const id = api.connection?.id;
  if (id !== undefined) {
    if (boundConnectionId !== null && boundConnectionId !== id) resetBoxes();
    boundConnectionId = id;
  }
  boundApi = api;
}

const OTHER_SLOTS_EMPTY: Partial<BoxesState> = {
  providers: null,
  kinds: null,
  configChanges: null,
  connection: null,
  blacksmith: null
};

function write(slot: Slot, patch: Partial<BoxesState>): void {
  // Plugin off: everything but the boxes list stays empty.
  if (pluginOff && slot !== "boxes") return;
  revisions[slot] += 1;
  boxesStore.setState(patch);
  if (pluginOff) forgetUnlessRunning();
}

/** Whether any box in a list is not destroyed yet (it may still bill at its provider). */
export function hasActiveBoxes(boxes: readonly BoxSummary[] | null): boolean {
  return boxes?.some(isRunningBox) ?? false;
}

/** Not destroyed, and not one of the owner's own machines sitting idle (those run for nobody and bill nothing). */
function isRunningBox(box: BoxSummary): boolean {
  return box.state !== "destroyed" && box.purpose !== "machine";
}

/** Plugin off: a boxes list with nothing left running is forgotten (one not read yet is waited for). */
function forgetUnlessRunning(): void {
  const { boxes } = boxesStore.getState();
  if (boxes !== null && !hasActiveBoxes(boxes)) resetBoxes();
}

/**
 * The plugin turned on or off (the app store calls this on every plugins list).
 * Off, every slot but the boxes list is emptied (loads of them still in flight
 * are dropped), and the list itself only once nothing in it runs any more.
 * On again, the app store loads everything.
 */
export function setBoxesPluginOn(on: boolean): void {
  if (pluginOff === !on) return;
  pluginOff = !on;
  if (on) return;
  for (const slot of Object.keys(revisions) as Slot[]) if (slot !== "boxes") revisions[slot] += 1;
  offersCache.clear();
  offersInFlight.clear();
  boxesStore.setState(OTHER_SLOTS_EMPTY);
  forgetUnlessRunning();
}

/** A connection switch, or nothing left running while the plugin is off: forget everything; answers still in flight are dropped. */
export function resetBoxes(): void {
  generation += 1;
  boundConnectionId = null;
  boundApi = null;
  for (const slot of Object.keys(revisions) as Slot[]) revisions[slot] = 0;
  offersCache.clear();
  offersInFlight.clear();
  boxesStore.setState(INITIAL, true);
}

// ---------------------------------------------------------------------------
// Applying validated data
// ---------------------------------------------------------------------------

function applyBoxesList(response: BoxesResponse): void {
  write("boxes", { boxes: response.boxes, totals: response.totals });
}

/** One box a read or a destroy answered: replaces its entry, or joins the list. */
function upsertBox(box: BoxSummary): void {
  const list = boxesStore.getState().boxes ?? [];
  const at = list.findIndex((entry) => entry.id === box.id);
  const next = at === -1 ? [...list, box] : list.map((entry, index) => (index === at ? box : entry));
  write("boxes", { boxes: next });
}

function applyProviders(response: BoxProvidersResponse): void {
  write("providers", { providers: response.providers });
}

function upsertProvider(provider: BoxProviderInfo): void {
  const list = boxesStore.getState().providers ?? [];
  const at = list.findIndex((entry) => entry.id === provider.id);
  const next = at === -1 ? [...list, provider] : list.map((entry, index) => (index === at ? provider : entry));
  write("providers", { providers: next });
}

/** A set the daemon sent, with the files and diffs this client already read: a set's files never change, only its state. */
function withHeldFiles(change: BoxConfigChangeSet): BoxConfigChangeSet {
  if (!configChangeOmitted(change)) return change;
  const held = boxesStore.getState().configChanges?.find((entry) => entry.id === change.id);
  if (!held || (configChangeOmitted(held) && !change.filesOmitted)) return change;
  const { filesOmitted: _omitted, ...row } = change;
  return { ...row, files: held.files, ...(held.filesOmitted ? { filesOmitted: true as const } : {}) };
}

function applyConfigChanges(response: BoxConfigChangesResponse): void {
  write("configChanges", { configChanges: response.changes.map(withHeldFiles) });
}

function upsertConfigChange(answer: BoxConfigChangeSet): void {
  const change = withHeldFiles(answer);
  const list = boxesStore.getState().configChanges ?? [];
  const at = list.findIndex((entry) => entry.id === change.id);
  const next = at === -1 ? [change, ...list] : list.map((entry, index) => (index === at ? change : entry));
  write("configChanges", { configChanges: next });
}

/**
 * The kinds the New project dialog offers follow from the providers and the
 * connection: after either changes, re-read them — when they were loaded.
 */
function refreshKindsLater(): void {
  const api = boundApi;
  if (api && boxesStore.getState().kinds !== null) void loadBoxKinds(api).catch(() => undefined);
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/**
 * One `BOXES_CHANNEL` event. A malformed payload or an unknown type is
 * ignored — never applied half-way, never a throw into the event loop.
 */
export function applyBoxesEvent(event: Pick<EventMessage, "type" | "payload">): void {
  if (event.type === BOXES_CHANGED_EVENT) {
    const response = sanitizeBoxesResponse(event.payload);
    if (response) applyBoxesList(response);
    return;
  }
  if (event.type === BOX_PROVIDERS_CHANGED_EVENT) {
    const response = sanitizeBoxProvidersResponse(event.payload);
    if (!response) return;
    applyProviders(response);
    // Offer prices and availability may have moved with the provider.
    offersCache.clear();
    refreshKindsLater();
    return;
  }
  if (event.type === BOX_CONFIG_CHANGES_EVENT) {
    const response = sanitizeBoxConfigChangesResponse(event.payload);
    if (response) applyConfigChanges(response);
  }
}

// ---------------------------------------------------------------------------
// Loads
// ---------------------------------------------------------------------------

/**
 * Read one slot and apply what `parse` makes of the answer — unless a reset,
 * or an event / mutation on the same slot, overtook the read (the answer is
 * then older than what is held, and dropped). Rejects when the read fails or
 * answers in another shape.
 */
async function load<T>(
  api: BoxesApi,
  slot: Slot,
  read: () => Promise<unknown>,
  parse: (raw: unknown) => T | null,
  apply: (value: T) => void,
  what: string
): Promise<void> {
  bind(api);
  const gen = generation;
  const revision = revisions[slot];
  const raw = await read();
  if (gen !== generation) return;
  const value = parse(raw);
  if (value === null) throw new Error(`The daemon answered the ${what} in an unexpected shape.`);
  if (revisions[slot] !== revision) return;
  apply(value);
}

export function loadBoxesList(api: BoxesApi, signal?: AbortSignal): Promise<void> {
  return load(api, "boxes", () => api.listBoxes(signal), sanitizeBoxesResponse, applyBoxesList, "boxes");
}

export function loadBoxProviders(api: BoxesApi, signal?: AbortSignal): Promise<void> {
  return load(api, "providers", () => api.listBoxProviders(signal), sanitizeBoxProvidersResponse, applyProviders, "providers");
}

export function loadBoxKinds(api: BoxesApi, signal?: AbortSignal): Promise<void> {
  return load(
    api,
    "kinds",
    () => api.listBoxKinds(signal),
    sanitizeBoxKindsResponse,
    (response) => write("kinds", { kinds: response.kinds }),
    "box kinds"
  );
}

export function loadBoxConfigChanges(api: BoxesApi, signal?: AbortSignal): Promise<void> {
  return load(
    api,
    "configChanges",
    () => api.listBoxConfigChanges(signal),
    sanitizeBoxConfigChangesResponse,
    applyConfigChanges,
    "config changes"
  );
}

/** Read the files and diffs the list left out of one change set. Rejects when the read fails or lacks them too. */
export async function loadBoxConfigChange(api: BoxesApi, id: string, signal?: AbortSignal): Promise<void> {
  bind(api);
  const gen = generation;
  const raw: unknown = await api.getBoxConfigChange(id, signal);
  if (gen !== generation) return;
  const read = isRecord(raw) ? sanitizeBoxConfigChangeSet(raw.change) : null;
  if (read === null || read.id !== id || configChangeOmitted(read)) {
    throw new Error("The daemon answered the config change in an unexpected shape.");
  }
  // Only what was left out, not the state, which an event may have moved since. So it is no newer
  // list: the slot's revision stays, and a list read in flight still applies (over these files).
  const { configChanges } = boxesStore.getState();
  if (!configChanges) return;
  boxesStore.setState({
    configChanges: configChanges.map((entry) => {
      if (entry.id !== id) return entry;
      const { filesOmitted: _omitted, ...row } = entry;
      return { ...row, files: read.files };
    })
  });
}

export function loadBoxConnection(api: BoxesApi, signal?: AbortSignal): Promise<void> {
  return load(
    api,
    "connection",
    () => api.getBoxConnection(signal),
    sanitizeBoxConnectionSettings,
    (connection) => write("connection", { connection }),
    "connection settings"
  );
}

export function loadBlacksmithSetup(api: BoxesApi, signal?: AbortSignal): Promise<void> {
  return load(
    api,
    "blacksmith",
    () => api.getBlacksmithSetup(signal),
    sanitizeBlacksmithSetup,
    (blacksmith) => write("blacksmith", { blacksmith }),
    "Blacksmith setup"
  );
}

/**
 * What every client holds while the plugin is on: the boxes, providers, kinds
 * and pending config changes. Each loads on its own (one failing leaves the
 * others); rejects with the boxes list's error when that one failed.
 */
export async function loadBoxes(api: BoxesApi, signal?: AbortSignal): Promise<void> {
  const [boxes] = await Promise.allSettled([
    loadBoxesList(api, signal),
    loadBoxProviders(api, signal),
    loadBoxKinds(api, signal),
    loadBoxConfigChanges(api, signal)
  ]);
  if (boxes.status === "rejected") throw boxes.reason;
}

/**
 * A provider's sizes, regions and images for one kind, validated. Served from a
 * short cache, or from the read in flight: `signal` ends only this caller's
 * wait, never the read others may share.
 */
export async function loadBoxOffers(
  api: BoxesApi,
  provider: BoxProviderId,
  kind: BoxKind,
  options: { signal?: AbortSignal } = {}
): Promise<BoxOffersResponse> {
  bind(api);
  const key = offersKey(provider, kind);
  const cached = offersCache.get(key);
  if (cached && Date.now() - cached.at < OFFERS_MAX_AGE_MS) return cached.offers;
  const read = offersInFlight.get(key) ?? readBoxOffers(api, provider, kind);
  const { signal } = options;
  if (!signal) return read;
  return new Promise((resolve, reject) => {
    const abort = () => reject(signal.reason);
    if (signal.aborted) abort();
    signal.addEventListener("abort", abort, { once: true });
    read.then(resolve, reject).finally(() => signal.removeEventListener("abort", abort));
  });
}

/** Read one provider's offers from the daemon; in flight for everyone who asks meanwhile. */
function readBoxOffers(api: BoxesApi, provider: BoxProviderId, kind: BoxKind): Promise<BoxOffersResponse> {
  const key = offersKey(provider, kind);
  const gen = generation;
  const read = (async () => {
    const raw: unknown = await api.getBoxOffers(provider, kind);
    const offers = sanitizeBoxOffersResponse(raw, provider, kind);
    if (offers === null) throw new Error("The daemon answered the offers in an unexpected shape.");
    if (gen === generation) offersCache.set(key, { offers, at: Date.now() });
    return offers;
  })();
  offersInFlight.set(key, read);
  const settle = () => {
    if (offersInFlight.get(key) === read) offersInFlight.delete(key);
  };
  read.then(settle, settle);
  return read;
}

// ---------------------------------------------------------------------------
// Mutations — each applies what the daemon answered
// ---------------------------------------------------------------------------

/**
 * Run `call` for the client's connection. Resolves with its answer and:
 * - `reset`: the store was reset meanwhile (another connection, or nothing
 *   left running with the plugin off) — the answer must not be applied;
 * - `current`: nothing reset it and no event or other mutation wrote `slot`
 *   meanwhile — the answer may be applied. When `slot` moved, the answer may be
 *   older than what is held: the caller drops it and re-reads the slot.
 */
async function mutate<T>(
  api: BoxesApi,
  slot: Slot | null,
  call: () => Promise<T>
): Promise<{ answer: T; reset: boolean; current: boolean }> {
  bind(api);
  const gen = generation;
  const revision = slot === null ? 0 : revisions[slot];
  const answer = await call();
  const reset = gen !== generation;
  return { answer, reset, current: !reset && (slot === null || revisions[slot] === revision) };
}

/** Re-read a slot after an answer this client cannot read; failures are left to the next event. */
function reloadQuietly(run: () => Promise<void>): void {
  void run().catch(() => undefined);
}

/**
 * Save a provider's credentials. The daemon checks them with a read call first
 * and refuses bad ones (an `ApiError`, `BOX_PROVIDER_ERROR`). Resolves with the
 * provider's new state.
 */
export async function saveBoxProviderCredentials(
  api: BoxesApi,
  id: BoxProviderId,
  credentials: Record<string, string>
): Promise<BoxProviderInfo | null> {
  const { answer, reset, current } = await mutate(api, "providers", () => api.setBoxProviderCredentials(id, { credentials }));
  if (reset) return null;
  offersCache.clear();
  const read = sanitizeBoxProviderInfo(answer);
  const provider = read && read.id === id ? read : null;
  if (provider && current) upsertProvider(provider);
  else reloadQuietly(() => loadBoxProviders(api));
  refreshKindsLater();
  return provider;
}

/** Forget a provider's credentials. */
export async function removeBoxProviderCredentials(api: BoxesApi, id: BoxProviderId): Promise<void> {
  const { answer, reset, current } = await mutate(api, "providers", () => api.removeBoxProviderCredentials(id));
  if (reset) return;
  offersCache.clear();
  const provider = sanitizeBoxProviderInfo(answer);
  if (provider && provider.id === id && current) upsertProvider(provider);
  else reloadQuietly(() => loadBoxProviders(api));
  refreshKindsLater();
}

/** Start the provider's Windows image build; it shows as preparing until the daemon reports otherwise. */
export async function prepareBoxWindowsImage(api: BoxesApi, id: BoxProviderId): Promise<void> {
  const { reset, current } = await mutate(api, "providers", () => api.prepareBoxWindowsImage(id));
  if (reset) return;
  // Overtaken by an event: that one already tells (the re-read below confirms either way).
  const provider = current ? boxesStore.getState().providers?.find((entry) => entry.id === id) : undefined;
  if (provider?.windowsImage) {
    upsertProvider({ ...provider, windowsImage: { ...provider.windowsImage, state: "preparing", message: null } });
  }
  reloadQuietly(() => loadBoxProviders(api));
}

/** Destroy a temporary box. Rejects with the daemon's error (409 `BOX_IS_PROJECT` for a project box). */
export async function destroyBox(api: BoxesApi, id: string): Promise<void> {
  const { answer, reset, current } = await mutate(api, "boxes", () => api.destroyBox(id));
  if (reset) return;
  const box = sanitizeBoxResponse(answer);
  if (box && box.id === id && current) upsertBox(box);
  else reloadQuietly(() => loadBoxesList(api));
}

/** After an ended lend: takes it off the box right away (the daemon's event says the same), or re-reads. */
function dropLends(api: BoxesApi, boxId: string, current: boolean, keep: (lend: BoxLentAccount) => boolean): void {
  const box = current ? boxesStore.getState().boxes?.find((entry) => entry.id === boxId) : undefined;
  if (!current) reloadQuietly(() => loadBoxesList(api));
  else if (box?.lentAccounts) upsertBox({ ...box, lentAccounts: box.lentAccounts.filter(keep) });
}

/** End one lend. Rejects with the daemon's error, and the row stays. */
export async function endAccountLend(api: BoxesApi, boxId: string, lendId: string): Promise<void> {
  const { reset, current } = await mutate(api, "boxes", () => api.endAccountLend(boxId, lendId));
  if (!reset) dropLends(api, boxId, current, (lend) => lend.id !== lendId);
}

/** End every lend on a box. Rejects with the daemon's error, and the rows stay. */
export async function endAccountLends(api: BoxesApi, boxId: string): Promise<void> {
  const { reset, current } = await mutate(api, "boxes", () => api.endAccountLends(boxId));
  if (!reset) dropLends(api, boxId, current, () => false);
}

// ---------------------------------------------------------------------------
// Bring-your-own machines
// ---------------------------------------------------------------------------

function applyPairing(
  api: BoxesApi,
  { answer, reset, current }: { answer: unknown; reset: boolean; current: boolean }
): ByoPairingResponse {
  const pairing = sanitizeByoPairingResponse(answer);
  if (pairing === null) throw new Error("The daemon answered the pairing command in an unexpected shape.");
  if (!reset) {
    if (current) upsertBox(pairing.box);
    else reloadQuietly(() => loadBoxesList(api));
  }
  return pairing;
}

/** "Add your machine": resolves with its one-time pairing command (shown once; only its hash is kept). */
export async function addByoMachine(api: BoxesApi, req: AddByoMachineRequest): Promise<ByoPairingResponse> {
  return applyPairing(api, await mutate(api, "boxes", () => api.addByoMachine(req)));
}

/** A new pairing command for a machine still pairing (the previous one stops working). */
export async function newByoPairing(api: BoxesApi, id: string): Promise<ByoPairingResponse> {
  return applyPairing(api, await mutate(api, "boxes", () => api.newByoPairing(id)));
}

/** Rename a machine, or switch "Use for device simulators". */
export async function updateByoMachine(api: BoxesApi, id: string, req: UpdateByoMachineRequest): Promise<void> {
  const { answer, reset, current } = await mutate(api, "boxes", () => api.updateByoMachine(id, req));
  if (reset) return;
  const box = sanitizeBoxResponse(answer);
  if (box && box.id === id && current) upsertBox(box);
  else reloadQuietly(() => loadBoxesList(api));
}

/**
 * Remove a machine (cancels its pairing). Resolves whether it uninstalled its service itself — false
 * when it was not connected (its owner runs `orq-agent uninstall-service` there).
 */
export async function removeByoMachine(api: BoxesApi, id: string): Promise<{ uninstalled: boolean }> {
  const { answer, reset } = await mutate(api, "boxes", () => api.removeByoMachine(id));
  if (!reset) reloadQuietly(() => loadBoxesList(api));
  return { uninstalled: isRecord(answer) && answer.uninstalled === true };
}


function applyConnectionAnswer(
  api: BoxesApi,
  { answer, reset, current }: { answer: unknown; reset: boolean; current: boolean }
): BoxConnectionSettings {
  const connection = sanitizeBoxConnectionSettings(answer);
  if (connection === null) throw new Error("The daemon answered the connection settings in an unexpected shape.");
  if (reset) return connection;
  if (current) write("connection", { connection });
  else reloadQuietly(() => loadBoxConnection(api));
  refreshKindsLater();
  // The daemon re-runs the Blacksmith steps on a connection change: show their new state.
  if (boxesStore.getState().blacksmith !== null) reloadQuietly(() => loadBlacksmithSetup(api));
  return connection;
}

/** Save connection settings (secret fields are write-only). */
export async function saveBoxConnection(api: BoxesApi, req: SetBoxConnectionRequest): Promise<BoxConnectionSettings> {
  return applyConnectionAnswer(api, await mutate(api, "connection", () => api.setBoxConnection(req)));
}

/** Run the reachability check. */
export async function testBoxConnection(api: BoxesApi): Promise<BoxConnectionSettings> {
  return applyConnectionAnswer(api, await mutate(api, "connection", () => api.testBoxConnection()));
}

/** "Set up for me": the daemon serves itself on the tailnet; rejects 409 `BOX_TAILSCALE_NEEDS_PERMISSION` with `commands`. */
export async function setupBoxTailscaleServe(api: BoxesApi): Promise<BoxConnectionSettings> {
  return applyConnectionAnswer(api, await mutate(api, "connection", () => api.setupBoxTailscaleServe()));
}

/** Pick the Blacksmith account or org (an empty request re-runs the automatic steps). */
export async function saveBlacksmithSetup(
  api: BoxesApi,
  req: SetBlacksmithSetupRequest
): Promise<BlacksmithSetupResponse> {
  const { answer, reset, current } = await mutate(api, "blacksmith", () => api.setBlacksmithSetup(req));
  const blacksmith = sanitizeBlacksmithSetup(answer);
  if (blacksmith === null) throw new Error("The daemon answered the Blacksmith setup in an unexpected shape.");
  if (reset) return blacksmith;
  if (current) write("blacksmith", { blacksmith });
  else reloadQuietly(() => loadBlacksmithSetup(api));
  refreshKindsLater();
  return blacksmith;
}

/** Start the macOS test run, then re-read the setup so its step shows as running. */
export async function startBlacksmithTest(api: BoxesApi): Promise<void> {
  const { reset } = await mutate(api, null, () => api.startBlacksmithTest());
  if (!reset) await loadBlacksmithSetup(api);
}

/** Approve or deny a box's config change set. */
export async function decideBoxConfigChange(
  api: BoxesApi,
  id: string,
  decision: DecideBoxConfigChangeRequest["decision"]
): Promise<BoxConfigChangeSet | null> {
  const { answer, reset, current } = await mutate(api, "configChanges", () => api.decideBoxConfigChange(id, { decision }));
  const change = isRecord(answer) ? sanitizeBoxConfigChangeSet(answer.change) : null;
  if (reset) return change;
  if (change && change.id === id && current) upsertConfigChange(change);
  else reloadQuietly(() => loadBoxConfigChanges(api));
  return change;
}

// ---------------------------------------------------------------------------
// Selectors (pure, also used by the hooks)
// ---------------------------------------------------------------------------

/**
 * The box a project runs in: the live one, else the newest destroyed one (a
 * project whose box is gone still shows why).
 */
export function projectBoxIn(boxes: readonly BoxSummary[] | null, projectPath: string | null | undefined): BoxSummary | undefined {
  if (!boxes || !projectPath) return undefined;
  let destroyed: BoxSummary | undefined;
  for (const box of boxes) {
    if (box.purpose !== "project" || box.project?.path !== projectPath) continue;
    if (box.state !== "destroyed") return box;
    if (!destroyed || (box.destroyedAt ?? "") > (destroyed.destroyedAt ?? "")) destroyed = box;
  }
  return destroyed;
}

// ---------------------------------------------------------------------------
// Hooks
// ---------------------------------------------------------------------------

const EMPTY_BOXES: readonly BoxSummary[] = [];
const EMPTY_CHANGES: readonly BoxConfigChangeSet[] = [];

const subscribe = (listener: () => void) => boxesStore.subscribe(listener);

/** A slot of the store; the selector must return a value stable between changes. */
export function useBoxesState<T>(select: (state: BoxesState) => T): T {
  const snapshot = () => select(boxesStore.getState());
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}

/** Every box the daemon lists (destroyed ones included); empty until loaded. */
export function useBoxes(): readonly BoxSummary[] {
  return useBoxesState((state) => state.boxes ?? EMPTY_BOXES);
}

/** The boxes not destroyed yet (they may still bill); empty until loaded. */
export function useActiveBoxes(): readonly BoxSummary[] {
  const boxes = useBoxes();
  return useMemo(() => boxes.filter(isRunningBox), [boxes]);
}

/** Whether the boxes list has loaded on this connection. */
export function useBoxesLoaded(): boolean {
  return useBoxesState((state) => state.boxes !== null);
}

export function useBoxesTotals(): BoxesTotals | null {
  return useBoxesState((state) => state.totals);
}

/** The providers; null until loaded. */
export function useBoxProviders(): readonly BoxProviderInfo[] | null {
  return useBoxesState((state) => state.providers);
}

/** The Runs on row's kinds; null until loaded. */
export function useBoxKinds(): readonly BoxKindAvailability[] | null {
  return useBoxesState((state) => state.kinds);
}

/** Box → host config change sets (pending first); empty until loaded. */
export function useBoxConfigChanges(): readonly BoxConfigChangeSet[] {
  return useBoxesState((state) => state.configChanges ?? EMPTY_CHANGES);
}

export function useBoxConnection(): BoxConnectionSettings | null {
  return useBoxesState((state) => state.connection);
}

export function useBlacksmithSetup(): BlacksmithSetupResponse | null {
  return useBoxesState((state) => state.blacksmith);
}
