/**
 * Keeps each chat's unsent draft the same on every device, through the daemon
 * (`packages/api/src/composer-drafts.ts`).
 *
 * The device's own copy (`localStorage`, `composer.logic.ts`) stays the one the composer reads and
 * writes, so writing never waits for the network. Beside it this module remembers, per chat, the
 * daemon's draft this device last agreed with (`base`, at `revision`) and whether the own copy
 * changed since (`dirty`). A changed copy is written over that revision; a newer draft of the daemon
 * replaces an unchanged copy, and is merged into a changed one (`mergeDrafts`).
 *
 * A daemon without the routes, or no connection: drafts stay on the device, as they were.
 */

import { COMPOSER_DRAFT_CONFLICT, type ComposerDraftRecord, type ComposerDraftsResponse, type PutComposerDraftRequest } from "@orquester/api";
import { composerHandle } from "../../components/agent-chat/composer/composer-bridge";
import { persistedDraftsEqual } from "../../components/agent-chat/composer/composer-draft";
import { errorStatus } from "../error-text";
import { isRecord } from "../json-record";
import { randomId } from "../random-id";
import {
  draftIsEmpty,
  draftWrites,
  EMPTY_DRAFT,
  parsePersistedAttachmentRefs,
  parsePersistedQuotes,
  readPersistedDrafts,
  type ComposerDraft
} from "./composer.logic";
import { mergeDrafts } from "./draft-merge.logic";
import { peekThreadStore, updateThreadDraft } from "./store";

/** `ApiClient` satisfies it. */
export interface DraftSyncApi {
  listComposerDrafts(): Promise<ComposerDraftsResponse>;
  putComposerDraft(sessionId: string, request: PutComposerDraftRequest): Promise<ComposerDraftRecord>;
}

interface Agreed {
  revision: number;
  base: ComposerDraft;
  dirty: boolean;
}

const SYNC_KEY = "orquester:agent-chat-draft-sync";
const MAX_REMEMBERED = 50;
/** While the user types, the others are at most this far behind. */
const PUSH_DELAY_MS = 700;
const COMPOSING_RETRY_MS = 400;
/** A write that got no answer: its connection died, which the event stream may outlive. */
const UNANSWERED_RETRY_MS = 2_000;

/** This page: an event that carries it is the echo of its own write. */
const clientId = randomId();
let api: DraftSyncApi | null = null;
const agreed = new Map<string, Agreed>();
const timers = new Map<string, ReturnType<typeof setTimeout>>();
const writing = new Set<string>();
/** A draft of the daemon is being put in place: what that writes is no change of the user's. */
let applying = false;

function parseDraft(value: Record<string, unknown>): ComposerDraft {
  const quotes = parsePersistedQuotes(value.quotes);
  return {
    text: typeof value.text === "string" ? value.text : "",
    attachments: parsePersistedAttachmentRefs(value.attachments),
    ...(quotes.length > 0 ? { quotes } : {})
  };
}

function parseRecord(value: unknown): { sessionId: string; revision: number; clientId: unknown; draft: ComposerDraft } | null {
  if (!isRecord(value) || typeof value.sessionId !== "string" || typeof value.revision !== "number" || typeof value.text !== "string") return null;
  return { sessionId: value.sessionId, revision: value.revision, clientId: value.clientId, draft: parseDraft(value) };
}

function readStored(): Record<string, unknown> {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(SYNC_KEY) ?? "null");
    return isRecord(stored) ? stored : {};
  } catch {
    return {};
  }
}

function localDraft(sessionId: string): ComposerDraft {
  return peekThreadStore(sessionId)?.getState().draft ?? readPersistedDrafts()[sessionId] ?? EMPTY_DRAFT;
}

function agreedOn(sessionId: string): Agreed {
  const known = agreed.get(sessionId);
  if (known) return known;
  const stored = readStored()[sessionId];
  const read: Agreed =
    isRecord(stored) && typeof stored.revision === "number" && isRecord(stored.base)
      ? { revision: stored.revision, base: parseDraft(stored.base), dirty: stored.dirty === true }
      : { revision: 0, base: EMPTY_DRAFT, dirty: !draftIsEmpty(localDraft(sessionId)) };
  agreed.set(sessionId, read);
  return read;
}

function agree(sessionId: string, next: Agreed): void {
  agreed.set(sessionId, next);
  try {
    const { [sessionId]: _old, ...others } = readStored();
    const entries = [...Object.entries(others), [sessionId, next]].slice(-MAX_REMEMBERED);
    localStorage.setItem(SYNC_KEY, JSON.stringify(Object.fromEntries(entries)));
  } catch {
    /* no storage: this page still remembers */
  }
}

function schedule(sessionId: string, delay = PUSH_DELAY_MS): void {
  if (delay === 0) {
    clearTimeout(timers.get(sessionId));
    timers.delete(sessionId);
    void push(sessionId);
  } else if (!timers.has(sessionId)) {
    timers.set(sessionId, setTimeout(() => {
      timers.delete(sessionId);
      void push(sessionId);
    }, delay));
  }
}

/** The daemon holds `draft` at `revision`, written from this device's copy. */
function settle(sessionId: string, revision: number, base: ComposerDraft): void {
  if (revision < agreedOn(sessionId).revision) return;
  const dirty = !persistedDraftsEqual(localDraft(sessionId), base);
  agree(sessionId, { revision, base, dirty });
  if (dirty) schedule(sessionId);
}

async function push(sessionId: string): Promise<void> {
  const { revision: base, dirty } = agreedOn(sessionId);
  const target = api;
  // What changes while a write is out goes with the next one (`settle`).
  if (!target || !dirty || writing.has(sessionId)) return;
  const { text, attachments, quotes = [] } = localDraft(sessionId);
  writing.add(sessionId);
  try {
    const saved = parseRecord(await target.putComposerDraft(sessionId, { base, clientId, text, attachments, quotes }));
    writing.delete(sessionId);
    if (saved) settle(sessionId, saved.revision, saved.draft);
  } catch (error) {
    writing.delete(sessionId);
    const body = (error as { body?: unknown } | null)?.body;
    const current = isRecord(body) && body.code === COMPOSER_DRAFT_CONFLICT ? parseRecord(body.current) : null;
    if (target !== api) return;
    if (!current) {
      // A refusal keeps the change on the device: the next one, or the next connection, tries again.
      if (errorStatus(error) === null) schedule(sessionId, UNANSWERED_RETRY_MS);
      return;
    }
    if (current.revision < agreedOn(sessionId).revision) {
      // The daemon lost what this device agreed on (a restored backup).
      agree(sessionId, { revision: current.revision, base: current.draft, dirty: true });
    } else {
      receive((body as { current: unknown }).current);
    }
    if (agreedOn(sessionId).dirty) schedule(sessionId);
  }
}

/** The daemon's draft as another device, or this one, wrote it. */
function receive(value: unknown): void {
  const record = parseRecord(value);
  if (!record) return;
  const { sessionId, revision, draft } = record;
  if (revision <= agreedOn(sessionId).revision) return;
  if (record.clientId === clientId) return settle(sessionId, revision, draft);
  const composer = composerHandle(sessionId)?.sync;
  if (composer?.composing()) {
    // Changing the text would break the word being composed.
    setTimeout(() => receive(value), COMPOSING_RETRY_MS);
    return;
  }
  // The last keystrokes, which the composer writes a moment later.
  composer?.flush();
  const { base, dirty } = agreedOn(sessionId);
  const local = localDraft(sessionId);
  const next = dirty ? mergeDrafts(base, local, draft) : draft;
  const changed = !persistedDraftsEqual(next, draft);
  agree(sessionId, { revision, base: draft, dirty: changed });
  if (!persistedDraftsEqual(next, local)) {
    applying = true;
    try {
      updateThreadDraft(sessionId, () => next);
      composer?.replace(next);
    } finally {
      applying = false;
    }
  }
  if (changed) schedule(sessionId);
}

draftWrites.subscribe((sessionId, draft) => {
  if (applying) return;
  const known = agreedOn(sessionId);
  const dirty = !persistedDraftsEqual(draft, known.base);
  if (dirty !== known.dirty) agree(sessionId, { ...known, dirty });
  // A sent or emptied draft leaves the other screens at once; a page going away may not get another turn.
  const now = draftIsEmpty(draft) || (typeof document !== "undefined" && document.visibilityState === "hidden");
  if (dirty) schedule(sessionId, now ? 0 : PUSH_DELAY_MS);
});

/** An `/events` message of the drafts' channel. */
export function applyComposerDraftEvent(event: { payload?: unknown }): void {
  if (api) receive(event.payload);
}

/**
 * The connection is up: take what changed on other devices meanwhile, and write what changed here.
 * `hasSession`: only a chat of this daemon; the device keeps drafts of others too.
 */
export async function connectDraftSync(next: DraftSyncApi, hasSession: (sessionId: string) => boolean): Promise<void> {
  api = next;
  let drafts: unknown;
  try {
    ({ drafts } = await next.listComposerDrafts());
  } catch (error) {
    // An older daemon.
    if (errorStatus(error) === 404 && api === next) api = null;
    return;
  }
  if (api !== next || !Array.isArray(drafts)) return;
  const held = new Set<string>();
  for (const draft of drafts) {
    const sessionId = parseRecord(draft)?.sessionId;
    if (sessionId === undefined) continue;
    held.add(sessionId);
    receive(draft);
  }
  for (const [sessionId, draft] of Object.entries(readPersistedDrafts())) {
    if (hasSession(sessionId) && !held.has(sessionId) && !draftIsEmpty(draft)) agree(sessionId, { revision: 0, base: EMPTY_DRAFT, dirty: true });
  }
  for (const sessionId of new Set([...agreed.keys(), ...Object.keys(readStored())])) {
    if (hasSession(sessionId) && agreedOn(sessionId).dirty) schedule(sessionId, 0);
  }
}

/** Another daemon, or a sign-out: nothing more is written to this one. */
export function stopDraftSync(): void {
  api = null;
  for (const timer of timers.values()) clearTimeout(timer);
  timers.clear();
}
