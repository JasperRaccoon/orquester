import type { AttachmentRef } from "@orquester/api";

import { attachmentPathOf } from "./agent-chat/composer.logic";

/**
 * Deliveries into a chat tab's composer **draft**: text plus structured
 * attachments; the user still decides when to send.
 *
 * The sender and the composer sit in different subtrees and the composer may
 * not be mounted yet, so deliveries queue per session until taken. In memory
 * only: a delivery does not outlive a reload.
 */

export interface ComposerDelivery {
  /** Text to insert at the caret (a trailing space is the sender's business). */
  text: string;
  /** Uploaded files, already referenced by their daemon-side path. */
  attachments: AttachmentRef[];
}

type Listener = (delivery: ComposerDelivery) => void;

const pending = new Map<string, ComposerDelivery[]>();
const listeners = new Map<string, Set<Listener>>();

/**
 * Queue a delivery for a chat tab's composer. When a composer is already
 * listening it receives it immediately and nothing is queued; otherwise it
 * waits for the next {@link takeComposerDeliveries}.
 */
export function deliverToComposerDraft(sessionId: string, delivery: ComposerDelivery): void {
  const subscribers = listeners.get(sessionId);
  if (subscribers && subscribers.size > 0) {
    for (const listener of subscribers) {
      listener(delivery);
    }
    return;
  }
  const queue = pending.get(sessionId);
  if (queue) {
    queue.push(delivery);
  } else {
    pending.set(sessionId, [delivery]);
  }
}

/**
 * Subscribe a mounted composer. Returns an unsubscribe function. The caller
 * should drain {@link takeComposerDeliveries} once on mount — a delivery made
 * while the tab was still opening is waiting there.
 */
export function subscribeComposerInbox(sessionId: string, listener: Listener): () => void {
  const subscribers = listeners.get(sessionId) ?? new Set<Listener>();
  subscribers.add(listener);
  listeners.set(sessionId, subscribers);
  return () => {
    const current = listeners.get(sessionId);
    if (!current) {
      return;
    }
    current.delete(listener);
    if (current.size === 0) {
      listeners.delete(sessionId);
    }
  };
}

/** Take and clear everything queued for a session. */
export function takeComposerDeliveries(sessionId: string): ComposerDelivery[] {
  const queue = pending.get(sessionId);
  if (!queue) {
    return [];
  }
  pending.delete(sessionId);
  return queue;
}

/** Drop anything still queued for a closed tab, so nothing leaks per session. */
export function clearComposerInbox(sessionId: string): void {
  pending.delete(sessionId);
  listeners.delete(sessionId);
}

/**
 * A delivery as composer text.
 *
 * Attachments the composer could not stage are appended one per line as their
 * **absolute host path** when the upload answered one (`AttachmentRef.path`,
 * the same contract the terminal path had, minus the bracketed-paste
 * escape a textarea has no use for), else as their id. An older host's reply
 * carried only the id, which is all the fallback can write then; a current
 * host's carries the path the adapters read.
 */
export function composerTextForDelivery(delivery: ComposerDelivery): string {
  const paths = delivery.attachments
    .map((attachment) => attachmentPathOf(attachment) ?? attachment.id)
    .filter((entry) => entry.length > 0);
  const parts: string[] = [];
  if (delivery.text.length > 0) {
    parts.push(delivery.text);
  }
  if (paths.length > 0) {
    parts.push(paths.join("\n"));
  }
  return parts.join("\n\n");
}
