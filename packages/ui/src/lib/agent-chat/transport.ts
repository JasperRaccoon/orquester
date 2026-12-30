/**
 * Agent chat — the client's transport for a thread's stream, commands and reads.
 *
 * The chat stream is a long-lived chunked NDJSON `GET`, so it needs nothing
 * the transporter layer does not already have: every runtime already exposes
 * `openStream(path, handlers)` (web streams `fetch`, desktop bridges chunked
 * NDJSON over IPC — the same path `/events` and terminal output ride). That is
 * why {@link createAgentChatTransport} is built from `request` + `openStream`
 * alone and works unchanged on the HTTP transporter *and* on the desktop
 * unix-socket transporter the Electron host injects ("nothing in the
 * chat UI depends on WebSockets").
 */

import {
  isThreadGoneStreamError,
  agentChatCommandPath,
  agentChatRoutes,
  AGENT_ROWS_QUERY_PARAM,
  THREAD_READ_WINDOW_RECENT,
  type AccountCommandBody,
  type ProfileCommandBody,
  type AgentChatCommandBodies,
  type AgentChatCommandName,
  type AgentChatErrorCode,
  type AgentChatStreamFrame,
  type AgentProvidersResponse,
  type AgentRowsMode,
  type AgentRowsRequest,
  type AgentRowsResponse,
  type AttachmentRef,
  type CommandReceiptResponse,
  type RefreshProviderResponse,
  type ThreadHistoryPage,
  type ThreadHistoryQuery,
  type ThreadItemOutputResponse,
  type ThreadItemResponse,
  type ThreadReadResponse,
  type ThreadReadWindow,
  type ThreadSearchQuery,
  type ThreadSearchResponse,
  type TurnDiffResponse
} from "@orquester/api/agent-chat";
import type { SessionUploadResponse } from "@orquester/api";

import { errorStatus } from "../error-text";
import { isRecord } from "../json-record";
import type { BinaryBody, StreamHandle, Transporter } from "../transporter";
import { onWake, scheduleRetry, type PendingRetry } from "../connection/backoff";
import { joinItemOutputWindows } from "./item-output.logic";
import {
  isFastHeartbeatGap,
  NdjsonLineBuffer,
  parseStreamLine,
  reconnectDelayMs,
  resumeCursorFor,
  stallTimeoutFor,
  wakeStaleAfterMs,
  type StreamLiveness
} from "./stream.logic";

// ---------------------------------------------------------------------------
// The seam
// ---------------------------------------------------------------------------

export interface AgentChatStreamHandlers {
  /**
   * Every frame one network chunk decoded to, in wire order. Together, since
   * a resumed conversation's history arrives as hundreds of events at once
   * and the store projects the whole timeline once per call.
   */
  onFrames(frames: AgentChatStreamFrame[]): void;
  /** The underlying HTTP response opened. Fires again on every reconnect. */
  onOpen?(): void;
  /** The transport dropped; a reconnect is scheduled. `delayMs` is when. */
  onReconnect?(info: { attempt: number; delayMs: number; reason: string }): void;
  /**
   * The host holds no such thread (its stream answered `THREAD_NOT_FOUND`):
   * terminal — no reconnect is scheduled until {@link AgentChatStreamHandle.retry}.
   */
  onGone?(info: { message: string }): void;
  onError?(error: unknown): void;
}

export interface AgentChatStreamOptions {
  /** Resume cursor. Omitted (or 0) asks the host for a snapshot. */
  after?: number;
  /**
   * The instance id the caller last synchronized with. When the host answers
   * with a different one, the client re-reads instead of resuming.
   */
  hostInstanceId?: string | null;
  /**
   * `?agentRows=on-demand` on every connection: a snapshot then leaves out the
   * settled agents' on-demand rows (`ThreadSnapshotPayload.omittedAgentIds`),
   * and the `synchronized` frame names the connection (`streamId`) for
   * {@link AgentChatTransport.requestAgentRows}. A host that predates it
   * ignores it.
   */
  agentRows?: AgentRowsMode;
}

/** A stream that reconnects itself; `close()` retires it for good. */
export interface AgentChatStreamHandle extends StreamHandle {
  /** The highest sequence handed to `onFrames`. */
  readonly lastSeq: number;
  /** The last `synchronized` instance id, or null before the first one. */
  readonly hostInstanceId: string | null;
  /**
   * Connect again after {@link AgentChatStreamHandlers.onGone} — the user's
   * "Try again", or the tab's record changing (a fork the daemon confirmed).
   * A no-op on a stream that is not gone.
   */
  retry(): void;
}

export interface AgentChatUploadMeta {
  name: string;
  type?: string;
}

/**
 * What `ApiClient.agentChat` exposes: the stream, the commands and every read,
 * kept here rather than on `ApiClient` so the whole chat surface has one seam.
 */
export interface AgentChatTransport {
  stream(
    sessionId: string,
    options: AgentChatStreamOptions,
    handlers: AgentChatStreamHandlers
  ): AgentChatStreamHandle;
  command<TName extends AgentChatCommandName>(
    sessionId: string,
    name: TName,
    body: AgentChatCommandBodies[TName],
    signal?: AbortSignal
  ): Promise<CommandReceiptResponse>;
  /**
   * The account switch. A separate seam from {@link command} because the
   * route is daemon-owned rather than proxied — it is not in
   * `AGENT_CHAT_COMMAND_NAMES` — but it answers the same receipt and the same
   * error envelope, so the store retries it on the same rules.
   */
  switchAccount(
    sessionId: string,
    body: AccountCommandBody,
    signal?: AbortSignal
  ): Promise<CommandReceiptResponse>;
  /** The Agent Profile switch (`agentChatRoutes.profile`): daemon-owned like {@link switchAccount}. */
  switchProfile(
    sessionId: string,
    body: ProfileCommandBody,
    signal?: AbortSignal
  ): Promise<CommandReceiptResponse>;
  read(
    sessionId: string,
    options?: { after?: number; window?: ThreadReadWindow; agentRows?: AgentRowsMode; signal?: AbortSignal }
  ): Promise<ThreadReadResponse>;
  /**
   * `POST …/agent-rows`: have the host write the agents' on-demand rows into
   * the stream `body.streamId` names, as one `agent-rows` frame in order with
   * its events. Answers only that it did; rejects with the error — 404
   * `STREAM_NOT_FOUND` for a stream that is gone (ask on the next one), the
   * generic 404 `THREAD_NOT_FOUND` route miss of a host that predates it.
   *
   * Optional: without it the store never asks for on-demand rows.
   */
  requestAgentRows?(sessionId: string, body: AgentRowsRequest, signal?: AbortSignal): Promise<AgentRowsResponse>;
  /** One activity item's full, unslimmed payload. */
  readItem(sessionId: string, itemId: string, signal?: AbortSignal): Promise<ThreadItemResponse>;
  /**
   * `GET …/items/:itemId/output`, whole — the streamed output of the tool
   * call the item belongs to: its `tool.output` chunks, which no item's
   * payload holds and the retained window may hold only part of, joined by
   * the host from the log. Read ONE window at a time (`?offset=&maxBytes=`,
   * each {@link THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES} wide: the reader wants
   * all of it, so the fewest round trips) from 0 to the end, and answered in
   * the whole join's own shape, flags from the last window — `complete`
   * false while the call runs, `truncated` once the join passed the host's
   * 8 MiB cap. A host from before windows ignores the query and answers that
   * whole join itself, which is taken as it comes.
   *
   * `null` on a 404 — the host's own `ITEM_NOT_FOUND` (no such item, or one
   * naming no call), or a host from before the route answering its route
   * miss — so the caller reads the item instead; never an error. A body of
   * neither shape, or windows that do not meet end to end, reject: a
   * stitched text would hold what the call never printed.
   *
   * Optional: without it a caller reads the item.
   */
  readItemOutput?(
    sessionId: string,
    itemId: string,
    signal?: AbortSignal
  ): Promise<ThreadItemOutputResponse | null>;
  /**
   * `GET …/history` — a page of turns OLDER than what the client holds,
   * folded from the log by the host. No `before` asks for the turns just
   * below the retained window. Answers 503 `INDEX_UNAVAILABLE` while the
   * host has no usable index.
   */
  readHistory(
    sessionId: string,
    query: ThreadHistoryQuery,
    signal?: AbortSignal
  ): Promise<ThreadHistoryPage>;
  /**
   * `GET /api/agent/search` — full-text search over every indexed thread on
   * the host. Host-level, not per session.
   */
  search(query: ThreadSearchQuery, signal?: AbortSignal): Promise<ThreadSearchResponse>;
  /** A turn's unified diff: every change, unless `ignoreWhitespace` hides the whitespace-only ones. */
  turnDiff(
    sessionId: string,
    turnCount: number,
    options?: { ignoreWhitespace?: boolean; signal?: AbortSignal }
  ): Promise<TurnDiffResponse>;
  providers(signal?: AbortSignal, query?: Record<string, string>): Promise<AgentProvidersResponse>;
  refreshProvider(adapterId: string): Promise<RefreshProviderResponse>;
  /** The existing raw-binary upload route; returns the attachment reference. */
  upload(
    sessionId: string,
    data: BinaryBody,
    meta: AgentChatUploadMeta,
    onProgress?: (sent: number, total: number) => void
  ): Promise<AttachmentRef>;
  /** read-back: the attachment's bytes, for a chip's thumbnail/preview. */
  fetchAttachment(sessionId: string, attachmentId: string, signal?: AbortSignal): Promise<ArrayBuffer>;
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/**
 * A failed command. Carries the daemon's code so a caller can retry
 * `HOST_UNAVAILABLE` with the **same** `commandId` (the receipt makes that
 * free) and surface everything else.
 */
export class AgentChatCommandError extends Error {
  readonly status: number;
  readonly code: AgentChatErrorCode | "UNKNOWN";
  readonly detail: unknown;

  constructor(status: number, code: AgentChatErrorCode | "UNKNOWN", message: string, detail?: unknown) {
    super(message);
    this.name = "AgentChatCommandError";
    this.status = status;
    this.code = code;
    this.detail = detail;
  }

  /**
   * The host is restarting, or the response never arrived. Either way the same
   * `commandId` may be re-posted: the receipt makes a retry free, and a
   * reconnect must never replay a *different* mutation.
   *
   * `status: 0` is our marker for "the transport threw before a response" —
   * a dropped socket mid-post, which is exactly the case to retry.
   */
  get retryable(): boolean {
    return this.code === "HOST_UNAVAILABLE" || this.status === 0;
  }
}

/** Wrap a transport-level throw so a lost response is retryable by command id. */
function transportError(error: unknown, path: string): AgentChatCommandError {
  const message = error instanceof Error ? error.message : `${path} failed`;
  return new AgentChatCommandError(0, "HOST_UNAVAILABLE", message, error);
}

function commandErrorFrom(status: number, data: unknown, fallback: string): AgentChatCommandError {
  // The daemon's own refusals (an upload it did not take, a bearer it did not accept) are flat `{code, message}`.
  const envelope = !isRecord(data) ? null : isRecord(data.error) ? data.error : data;
  const code =
    envelope && typeof envelope.code === "string"
      ? (envelope.code as AgentChatErrorCode)
      : "UNKNOWN";
  const message =
    envelope && typeof envelope.message === "string" && envelope.message.length > 0
      ? envelope.message
      : fallback;
  return new AgentChatCommandError(status, code, message, envelope?.detail);
}

// ---------------------------------------------------------------------------
// Factory
// ---------------------------------------------------------------------------

/**
 * Build the chat transport over any {@link Transporter}.
 *
 * Reconnect is owned here rather than by the store: the store applies frames
 * and does not know that a dropped socket is different from a quiet thread.
 * A reconnect re-asks with the highest sequence we actually applied, so the
 * host decides snapshot-vs-replay and neither loses nor duplicates.
 */
export function createAgentChatTransport(transporter: Transporter): AgentChatTransport {
  const send = async <T>(
    method: "GET" | "POST",
    path: string,
    init?: {
      body?: unknown;
      query?: Record<string, string | number | boolean | undefined>;
      signal?: AbortSignal;
    }
  ): Promise<T> => {
    let response: { ok: boolean; status: number; data: T };
    try {
      response = await transporter.request<T>({
        method,
        path,
        ...(init?.body === undefined ? {} : { body: init.body }),
        ...(init?.query === undefined ? {} : { query: init.query }),
        ...(init?.signal === undefined ? {} : { signal: init.signal })
      });
    } catch (error) {
      // The response never arrived. The client retries the SAME
      // `commandId`, which the receipt makes free — so this is retryable, not
      // a failure to surface.
      throw transportError(error, path);
    }
    if (!response.ok) {
      throw commandErrorFrom(response.status, response.data, `${method} ${path} failed`);
    }
    return response.data;
  };

  return {
    stream(sessionId, options, handlers) {
      return openAgentChatStream(transporter, sessionId, options, handlers);
    },

    command(sessionId, name, body, signal) {
      return send<CommandReceiptResponse>("POST", agentChatCommandPath(sessionId, name), { body, signal });
    },

    switchAccount(sessionId, body, signal) {
      return send<CommandReceiptResponse>("POST", agentChatRoutes.account(sessionId), { body, signal });
    },

    switchProfile(sessionId, body, signal) {
      return send<CommandReceiptResponse>("POST", agentChatRoutes.profile(sessionId), { body, signal });
    },

    read(sessionId, options) {
      const query = definedQuery({
        after: options?.after,
        window: options?.window,
        [AGENT_ROWS_QUERY_PARAM]: options?.agentRows
      });
      return send<ThreadReadResponse>("GET", agentChatRoutes.thread(sessionId), {
        query: Object.keys(query).length === 0 ? undefined : query,
        signal: options?.signal
      });
    },

    requestAgentRows(sessionId, body, signal) {
      return send<AgentRowsResponse>("POST", agentChatRoutes.agentRows(sessionId), { body, signal });
    },

    readItem(sessionId, itemId, signal) {
      return send<ThreadItemResponse>("GET", agentChatRoutes.item(sessionId, itemId), { signal });
    },

    readItemOutput(sessionId, itemId, signal) {
      const path = agentChatRoutes.itemOutput(sessionId, itemId);
      return joinItemOutputWindows(async (offset, maxBytes) => {
        try {
          return await send<unknown>("GET", path, {
            query: { offset, maxBytes },
            signal
          });
        } catch (error) {
          if (error instanceof AgentChatCommandError && error.status === 404) {
            return null;
          }
          throw error;
        }
      });
    },

    readHistory(sessionId, query, signal) {
      return send<ThreadHistoryPage>("GET", agentChatRoutes.history(sessionId), {
        query: definedQuery({ before: query.before, turns: query.turns, windowCut: query.windowCut }),
        signal
      });
    },

    search(query, signal) {
      return send<ThreadSearchResponse>("GET", agentChatRoutes.search, {
        query: definedQuery({ q: query.q, limit: query.limit, projectPath: query.projectPath }),
        signal
      });
    },

    turnDiff(sessionId, turnCount, options) {
      return send<TurnDiffResponse>("GET", agentChatRoutes.turnDiff(sessionId, turnCount), {
        // Every change shows by default; only an explicit `true` hides
        // whitespace-only ones. Always sent, so a host of either default
        // answers the same.
        query: { ignoreWhitespace: options?.ignoreWhitespace === true ? 1 : 0 },
        signal: options?.signal
      });
    },

    providers(signal, query) {
      return send<AgentProvidersResponse>("GET", agentChatRoutes.providers, { signal, query });
    },

    refreshProvider(adapterId) {
      return send<RefreshProviderResponse>("POST", agentChatRoutes.providerRefresh(adapterId), { body: {} });
    },

    async upload(sessionId, data, meta, onProgress) {
      const response = await transporter.request<SessionUploadResponse>({
        method: "POST",
        path: `/api/sessions/${encodeURIComponent(sessionId)}/upload`,
        query: { name: meta.name, type: meta.type },
        binaryBody: data,
        ...(onProgress === undefined ? {} : { onUploadProgress: onProgress })
      });
      if (!response.ok) {
        throw commandErrorFrom(response.status, response.data, "Attachment upload failed");
      }
      return attachmentRefFromUpload(response.data, meta);
    },

    // Rides the bearer-authed binary channel, never a `?token=` URL: the
    // transports that cannot carry binary have no `requestBytes` at all
    // (`api-client.ts` `readFileBytes` guards it the same way).
    async fetchAttachment(sessionId, attachmentId, signal) {
      if (!transporter.requestBytes) {
        throw new Error("Attachment preview is not supported on this connection.");
      }
      const response = await transporter.requestBytes({
        method: "GET",
        path: agentChatRoutes.attachment(sessionId, attachmentId),
        ...(signal === undefined ? {} : { signal })
      });
      if (!response.ok) {
        throw commandErrorFrom(response.status, undefined, "Attachment fetch failed");
      }
      return response.data;
    }
  };
}

/**
 * A query object with its `undefined` keys dropped, so an absent option never
 * travels as an empty parameter the host would have to tell apart from a real
 * one (`?before=` is not "no cursor").
 */
function definedQuery(
  query: Record<string, string | number | undefined>
): Record<string, string | number> {
  const defined: Record<string, string | number> = {};
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined) {
      defined[key] = value;
    }
  }
  return defined;
}

/**
 * The reference a command carries for an uploaded file: metadata only, never bytes.
 *
 * A chat upload answers the host's finished `AttachmentRef`, carried verbatim
 * (its absolute `path` too: the host strips that from every command body). A
 * terminal upload answers `{path, name, size}`, whose path is the reference.
 */
export function attachmentRefFromUpload(
  response: SessionUploadResponse | AttachmentRef,
  meta: AgentChatUploadMeta
): AttachmentRef {
  if (isAttachmentRef(response)) {
    return response;
  }
  const mimeType = meta.type?.toLowerCase();
  const name = response.name || meta.name;
  if (mimeType && mimeType.startsWith("image/")) {
    return { type: "image", id: response.path, name, mimeType, sizeBytes: response.size };
  }
  return {
    type: "file",
    id: response.path,
    name,
    ...(mimeType ? { mimeType } : {}),
    sizeBytes: response.size
  };
}

function isAttachmentRef(value: unknown): value is AttachmentRef {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  return (
    typeof record.id === "string" &&
    record.id.length > 0 &&
    (record.type === "image" || record.type === "file") &&
    typeof record.name === "string"
  );
}

// ---------------------------------------------------------------------------
// The reconnecting reader
// ---------------------------------------------------------------------------

/** A connection live for this long before it dropped is worth replacing without a wait. */
const SETTLED_CONNECTION_MS = 5_000;

function openAgentChatStream(
  transporter: Transporter,
  sessionId: string,
  options: AgentChatStreamOptions,
  handlers: AgentChatStreamHandlers
): AgentChatStreamHandle {
  let closed = false;
  /** The host said the thread does not exist: no reconnect until `retry()`. */
  let gone = false;
  /**
   * The daemon refused the bearer (401): the session was revoked or lapsed. Retrying with the same
   * token can only fail again — and each failure counts against the daemon's per-IP throttle — so
   * this reader stops. A sign-in rebuilds the transport, and the thread store reopens the stream
   * on it (`rebind`, from `ensureThreadStore`).
   */
  let unauthorized = false;
  let attempt = 0;
  let lastSeq = options.after ?? 0;
  let hostInstanceId: string | null = options.hostInstanceId ?? null;
  /** The instance id this reader last connected under; a reconnect compares it with the one it observes. */
  let knownHostInstanceId: string | null = options.hostInstanceId ?? null;
  let inner: StreamHandle | null = null;
  /** Names the current connection: what a replaced one still delivers is ignored. */
  let connection = 0;
  /** When the current connection went live; null before its `synchronized`. */
  let liveSince: number | null = null;
  let retryTimer: PendingRetry | null = null;
  let stallTimer: ReturnType<typeof setTimeout> | null = null;
  const lines = new NdjsonLineBuffer();
  /** What the current connection has shown about itself; reset on every connect. */
  let liveness: StreamLiveness = { fastHeartbeat: false, synchronized: false };
  let lastHeartbeatAt: number | null = null;
  let lastByteAt = Date.now();

  const clearStall = (): void => {
    if (stallTimer !== null) {
      clearTimeout(stallTimer);
      stallTimer = null;
    }
  };

  const armStall = (): void => {
    clearStall();
    stallTimer = setTimeout(() => {
      // No byte for three heartbeats: the proxy or the socket is wedged.
      // Drop it ourselves and resume by cursor rather than wait forever.
      inner?.close();
      inner = null;
      scheduleReconnect("stalled");
    }, stallTimeoutFor(liveness));
  };

  // A page coming back (visible, online) checks the connection at once: the
  // stall timer of a frozen tab fires late, and a mobile OS drops a background
  // socket without a word. A connection still delivering is left alone.
  const offWake = onWake(() => {
    if (closed || gone || unauthorized || retryTimer !== null || inner === null) {
      return;
    }
    if (Date.now() - lastByteAt <= wakeStaleAfterMs(liveness)) {
      return;
    }
    inner.close();
    inner = null;
    attempt = 0;
    scheduleReconnect("stalled");
  });

  const scheduleReconnect = (reason: string): void => {
    if (closed || gone || unauthorized || retryTimer !== null) {
      return;
    }
    clearStall();
    connection += 1;
    // A connection that worked and dropped (a network change) is replaced at once; one that keeps
    // dropping backs off.
    const worked = liveSince !== null && Date.now() - liveSince >= SETTLED_CONNECTION_MS;
    liveSince = null;
    const delayMs = attempt === 0 && worked ? 0 : reconnectDelayMs(attempt);
    attempt = Math.min(attempt + 1, 32);
    handlers.onReconnect?.({ attempt, delayMs, reason });
    // A wake (back online, page visible again) retries at once and starts over.
    retryTimer = scheduleRetry(delayMs, (woken) => {
      retryTimer = null;
      if (woken) attempt = 0;
      connect();
    });
  };

  const connect = (): void => {
    if (closed) {
      return;
    }
    lines.reset();
    // A changed host instance id means resync, not resume.
    const after = resumeCursorFor({
      lastSeq,
      knownHostInstanceId,
      observedHostInstanceId: hostInstanceId
    });
    knownHostInstanceId = hostInstanceId;
    // This client handles a bounded snapshot (`ThreadReadWindow`): its history bounds name the
    // turns it leaves out, which "load older" pages back in. And, when the caller asks, on-demand
    // agent rows beside it.
    const params = new URLSearchParams();
    if (after !== undefined) params.set("after", String(after));
    params.set("window", THREAD_READ_WINDOW_RECENT);
    if (options.agentRows !== undefined) params.set(AGENT_ROWS_QUERY_PARAM, options.agentRows);
    const query = `?${params.toString()}`;
    let opened = false;
    const current = ++connection;
    liveSince = null;
    liveness = { fastHeartbeat: false, synchronized: false };
    lastHeartbeatAt = null;
    lastByteAt = Date.now();

    inner = transporter.openStream(`${agentChatRoutes.events(sessionId)}${query}`, {
      onData: (chunk) => {
        if (closed || connection !== current) {
          return;
        }
        if (!opened) {
          opened = true;
          handlers.onOpen?.();
        }
        const now = Date.now();
        lastByteAt = now;
        const frames: AgentChatStreamFrame[] = [];
        for (const line of lines.push(chunk)) {
          const parsed = parseStreamLine(line);
          if (parsed.kind === "heartbeat") {
            if (lastHeartbeatAt !== null && isFastHeartbeatGap(now - lastHeartbeatAt)) {
              liveness.fastHeartbeat = true;
            }
            lastHeartbeatAt = now;
            continue;
          }
          if (parsed.kind === "error" && isThreadGoneStreamError(parsed.error)) {
            // The host holds no such thread — a fork whose create never landed, a thread
            // deleted there. Reconnecting would read the same miss forever: stop, and say so.
            gone = true;
            clearStall();
            const dropped = inner;
            inner = null;
            dropped?.close();
            if (frames.length > 0) handlers.onFrames(frames);
            handlers.onGone?.({ message: parsed.error.message });
            return;
          }
          if (parsed.kind === "error" && !liveness.synchronized && after === lastSeq) {
            // The host couldn't replay this cursor. Retrying it can fail forever
            // on older hosts with large logs. The next connection asks for a
            // snapshot, keeping the displayed thread until it arrives.
            lastSeq = 0;
          }
          if (parsed.kind !== "frame") {
            // A heartbeat, a blank line, or a line an older bundle cannot
            // decode. None of them may abort the stream — a malformed frame
            // is a gap the next snapshot fixes, not a dead tab.
            continue;
          }
          const frame = parsed.frame;
          if (frame.kind === "event") {
            if (frame.seq <= lastSeq) {
              continue;
            }
            lastSeq = frame.seq;
          } else if (frame.kind === "snapshot") {
            lastSeq = frame.thread.seq;
          } else if (frame.kind === "synchronized") {
            hostInstanceId = frame.hostInstanceId;
            // A live stream is proof of health: reset the backoff only here,
            // so a host that accepts and immediately drops us still backs off.
            attempt = 0;
            liveSince ??= now;
            liveness.synchronized = true;
          }
          frames.push(frame);
        }
        // Re-armed for what this chunk showed: a stream that just went live
        // on a fast heartbeat gets the short window from here on.
        armStall();
        if (frames.length > 0) handlers.onFrames(frames);
      },
      onEnd: () => {
        if (closed || gone || connection !== current) {
          return;
        }
        inner = null;
        scheduleReconnect("ended");
      },
      onError: (error) => {
        if (closed || gone || connection !== current) {
          return;
        }
        if (errorStatus(error) === 401) {
          unauthorized = true;
          clearStall();
        }
        handlers.onError?.(error);
      }
    });
    armStall();
  };

  connect();

  return {
    get lastSeq() {
      return lastSeq;
    },
    get hostInstanceId() {
      return hostInstanceId;
    },
    retry() {
      if (closed || !gone) {
        return;
      }
      gone = false;
      attempt = 0;
      connect();
    },
    close() {
      if (closed) {
        return;
      }
      closed = true;
      clearStall();
      offWake();
      if (retryTimer !== null) {
        retryTimer.cancel();
        retryTimer = null;
      }
      inner?.close();
      inner = null;
    }
  };
}

/**
 * Resolve the chat transport for a transporter, memoised per transporter so a
 * re-render never rebuilds it (and never re-opens a stream).
 */
const transportCache = new WeakMap<Transporter, AgentChatTransport>();

export function resolveAgentChatTransport(transporter: Transporter): AgentChatTransport {
  const cached = transportCache.get(transporter);
  if (cached) {
    return cached;
  }
  const built = createAgentChatTransport(transporter);
  transportCache.set(transporter, built);
  return built;
}
