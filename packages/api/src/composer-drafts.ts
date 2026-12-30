/**
 * Composer drafts: what a user has written in a chat's composer and not sent, kept by the daemon so
 * every device shows the same one.
 *
 * Each draft has a revision, which only grows. A device writes with the revision it last saw
 * (`base`); when another device wrote in between the daemon refuses with 409 and the draft as it is,
 * and the device merges and writes again, so no device overwrites words it never showed. A cleared
 * draft (sent, or emptied) stays as an empty record: its revision is how the other devices learn it.
 */

import type { AttachmentRef } from "./agent-chat/adapter-types.ts";

export const COMPOSER_DRAFTS_CHANNEL = "composer-drafts";
/** Payload: the {@link ComposerDraftRecord} as it is now, the writer's own changes included. */
export const COMPOSER_DRAFT_CHANGED = "composerDraft.changed";
/** The 409's code; the body carries the draft as `current`. */
export const COMPOSER_DRAFT_CONFLICT = "COMPOSER_DRAFT_CONFLICT";

/** A longer draft (UTF-16 units) stays on the device that wrote it. */
export const COMPOSER_DRAFT_TEXT_MAX = 400_000;
export const COMPOSER_DRAFT_ITEMS_MAX = 200;

export const composerDraftRoutes = {
  list: "/api/composer-drafts",
  draft: (sessionId: string): string => `/api/composer-drafts/${encodeURIComponent(sessionId)}`
};

export interface ComposerDraftContent {
  text: string;
  /** Files whose bytes are already on the daemon. */
  attachments: AttachmentRef[];
  /** Passages quoted from the agent's replies. */
  quotes: { id: string; text: string }[];
}

export interface ComposerDraftRecord extends ComposerDraftContent {
  sessionId: string;
  /** 0: the daemon holds no draft of this chat. */
  revision: number;
  updatedAt: string;
  /** The page that wrote it, so a client knows its own echo. */
  clientId: string;
}

/** `PUT /api/composer-drafts/:sessionId`. Answers the {@link ComposerDraftRecord}, or 409 {@link ComposerDraftConflict}. */
export interface PutComposerDraftRequest extends ComposerDraftContent {
  /** The revision this draft was written over; 0 when the client knows none. */
  base: number;
  clientId: string;
}

export interface ComposerDraftConflict {
  code: typeof COMPOSER_DRAFT_CONFLICT;
  message: string;
  current: ComposerDraftRecord;
}

/** `GET /api/composer-drafts`: every draft the daemon holds, the cleared ones included. */
export interface ComposerDraftsResponse {
  drafts: ComposerDraftRecord[];
}
