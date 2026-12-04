/**
 * A Transporter is a thin wrapper that maps logical HTTP-style requests
 * (method + path + body) onto a concrete network transport. Each runtime
 * supplies its own implementation:
 *
 *  - desktop (local):  a unix-domain-socket transporter (over the Electron IPC bridge)
 *  - desktop (remote): a custom HTTP-client transporter
 *  - web:              an HTTP transporter wrapping `fetch`
 *
 * The API client and UI do not need to know how bytes reach the daemon.
 */

export type TransportMethod = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

/**
 * Raw bytes for an upload request. A `File`/`Blob` is preferred: the browser
 * streams it from disk, so a 500 MB upload never sits in renderer memory.
 */
export type BinaryBody = Blob | ArrayBuffer | Uint8Array<ArrayBuffer>;

export interface TransportRequest {
  method: TransportMethod;
  path: string;
  query?: Record<string, string | number | boolean | undefined>;
  /** JSON payload — serialized and sent as `application/json`. */
  body?: unknown;
  /**
   * Raw payload — sent as `application/octet-stream`, never JSON-encoded (the
   * upload routes; see MAX_UPLOAD_BYTES). Mutually exclusive with `body`.
   */
  binaryBody?: BinaryBody;
  /**
   * Upload progress for a `binaryBody` request, (bytesSent, bytesTotal). Web
   * transports report it byte by byte (XMLHttpRequest); transports without
   * upload feedback never call it, and callers must not depend on it firing.
   */
  onUploadProgress?: (sent: number, total: number) => void;
  /**
   * Download progress for a `requestBytes` call, (bytesReceived, bytesTotal or null when the
   * server sent no length). Web transports report it chunk by chunk; transports without download
   * feedback never call it, and callers must not depend on it firing.
   */
  onDownloadProgress?: (received: number, total: number | null) => void;
  headers?: Record<string, string>;
  signal?: AbortSignal;
}

export interface TransportResponse<T = unknown> {
  status: number;
  ok: boolean;
  data: T;
  headers?: Record<string, string>;
}

export interface StreamHandlers {
  /** A decoded text chunk arrived. */
  onData: (chunk: string) => void;
  /**
   * A snapshot of the session (its scrollback) arrived, as opposed to live
   * output; falls back to `onData` when absent. Only the multiplexed channel
   * can tell the two apart. A terminal should not answer queries in it.
   */
  onReplay?: (chunk: string) => void;
  /** The stream ended (server closed it). */
  onEnd: () => void;
  onError?: (error: unknown) => void;
  /**
   * The session's buffer is about to be replayed into a terminal that already
   * has content — the multiplexed socket reconnected, or the daemon is
   * resyncing it — so clear the terminal first so the replay doesn't duplicate.
   */
  onReset?: () => void;
}

export interface StreamHandle {
  close(): void;
}

/**
 * Multiplexed session I/O over a single connection (a WebSocket on the web).
 * Used instead of one streaming HTTP connection per terminal so the web app
 * doesn't exhaust the browser's per-origin connection cap (~6) once several
 * terminals are open.
 */
export interface SessionChannel {
  /** Subscribe to a session's output (buffer replay, then live). */
  openOutput(id: string, handlers: StreamHandlers): StreamHandle;
  /** Forward keystrokes/data to the session's PTY. */
  sendInput(id: string, data: string): void;
  /** Resize the session's PTY. */
  resize(id: string, cols: number, rows: number): void;
}

export interface Transporter {
  /** Short identifier for diagnostics, e.g. "unix" | "http". */
  readonly kind: string;
  /** Perform a single request/response round trip. */
  request<T = unknown>(req: TransportRequest): Promise<TransportResponse<T>>;
  /**
   * Optional binary GET (file preview: image/pdf/audio/video bytes). Returns the
   * raw bytes; absent on transports that cannot carry binary.
   */
  requestBytes?(req: TransportRequest): Promise<TransportResponse<ArrayBuffer>>;
  /**
   * Optional: the headers that authenticate a request the caller sends itself
   * (a streaming `fetch` whose body it reads frame by frame, such as a device
   * video stream). Present on HTTP transports; `{}` without a credential.
   */
  authHeaders?(): Record<string, string>;
  /**
   * Open a long-lived chunked GET stream (session output, event bus). Runtime
   * specific: web uses streaming fetch, desktop bridges over IPC.
   */
  openStream(path: string, handlers: StreamHandlers): StreamHandle;
  /**
   * Optional multiplexed channel for session output/input/resize. When present
   * (web/HTTP), the ApiClient routes terminal I/O through it instead of opening
   * a stream plus POSTs per session. Transports with no connection limit (the
   * desktop unix socket) omit it and fall back to {@link openStream}/request.
   */
  sessionChannel?(): SessionChannel;
  /**
   * Optional multiplexed browser-tab channel (screencast + control). Present on
   * HTTP transports only; the desktop unix socket omits it (v1 — browser tabs
   * are HTTP-transport-only, which includes desktop-remote).
   */
  browserChannel?(): import("./transporters/ws-browser-channel").WsBrowserChannel;
  /**
   * Optional agent-chat surface (spec §7.1): `{stream, command, read, …}` for
   * the §6.2 commands and the §6.3 chunked-NDJSON thread stream.
   *
   * Almost always absent: the default implementation
   * (`lib/agent-chat/transport.ts` → `resolveAgentChatTransport`) is built
   * from `request` + `openStream`, which every transport already has, so it
   * works on the HTTP transporter **and** on the desktop unix-socket
   * transporter with no per-runtime code. Implement this only to override
   * that (§6.5: nothing in the chat UI depends on WebSockets).
   */
  agentChat?(): import("./agent-chat/transport").AgentChatTransport;
}

/** Build a querystring (with leading `?`) from a query object, or "" if empty. */
export function buildQueryString(query?: TransportRequest["query"]): string {
  if (!query) {
    return "";
  }

  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined) {
      params.set(key, String(value));
    }
  }

  const serialized = params.toString();
  return serialized ? `?${serialized}` : "";
}
