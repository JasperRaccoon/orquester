/**
 * Agent chat — the pending `request_secret` cards this client knows, per
 * chat session.
 *
 * The daemon holds the requests (memory only); this copy converges on it two
 * ways: a **load** (`GET …/secret-requests`) when a chat view mounts or the
 * connection comes back, and the `agentChat.secretRequest` bus event every
 * open and close publishes, routed here by the app store's `applyEvent`. A
 * closed request id is never brought back by a load that crossed its close.
 *
 * Only requests live here — name, prompt, purpose. The value the user types
 * stays in the card's own state and the answer's request body, never here.
 * No React import (the hook is `use-secret-requests.ts`).
 */

import {
  parseSecretRequestSummary,
  SECRET_REQUEST_EVENT_TYPE,
  type SecretRequestListResponse,
  type SecretRequestSummary
} from "@orquester/api/agent-chat";

import { createPendingCards } from "../pending-cards";

/** Oldest first. */
const requests = createPendingCards<SecretRequestSummary>({
  idOf: (request) => request.requestId,
  sessionOf: (request) => request.sessionId,
  compare: (a, b) => a.createdAt.localeCompare(b.createdAt),
  parse: parseSecretRequestSummary
});

export const secretRequestsStore = requests.store;
export const secretRequestsFor = requests.cardsFor;

/** The answer was taken (or the request had already ended): drop the card now rather than on the bus event. */
export const markSecretRequestClosed = requests.remove;

/** Apply one `/events` message; anything that is not a well-formed secret-request event is ignored. */
export function applySecretRequestEvent(event: { type: string; payload: unknown }): void {
  if (event.type !== SECRET_REQUEST_EVENT_TYPE) return;
  const payload = event.payload as { request?: unknown; open?: unknown } | null;
  if (payload === null || typeof payload !== "object" || typeof payload.open !== "boolean") return;
  const request = parseSecretRequestSummary(payload.request);
  if (request === null) return;
  if (payload.open) {
    requests.upsert(request);
  } else {
    markSecretRequestClosed(request.sessionId, request.requestId);
  }
}

/** The route the load calls — `ApiClient` satisfies it; tests pass a fake. */
export interface SecretRequestsApi {
  listSecretRequests(sessionId: string, signal?: AbortSignal): Promise<SecretRequestListResponse>;
}

/** Replace one session's requests with the daemon's list. A failure leaves the copy as it was (the events still apply). */
export function loadSecretRequests(api: SecretRequestsApi, sessionId: string, signal?: AbortSignal): Promise<void> {
  return requests.load(sessionId, async () => (await api.listSecretRequests(sessionId, signal))?.requests, signal);
}

/** A connection switch or sign-out: everything here belonged to the old daemon. */
export const resetSecretRequests = requests.reset;
