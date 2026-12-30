/**
 * The multiplexed event streams (`/ws-streams`): one WebSocket carries the
 * long-lived NDJSON streams a page reads — the daemon's `/events` and each open
 * chat's — instead of one streaming `fetch` each.
 *
 * Browsers drop every HTTP/2 connection of a page when the device's network
 * configuration changes (an interface, VPN or address coming or going) even if
 * the route in use still works; an open WebSocket is left alone. Its frames are
 * also compressed with one shared context, which a repetitive event stream
 * gains much more from than a compressor per response.
 *
 * Control frames are JSON objects ({@link StreamSocketClientFrame},
 * {@link StreamSocketServerFrame}). Stream content travels as a text frame of its
 * own, `<id>\n<chunk>` ({@link encodeStreamData}), so it is not escaped a second
 * time; an id never starts with `{`. A frame of an unknown type is ignored.
 */

export const STREAM_SOCKET = "/ws-streams";

export type StreamSocketClientFrame =
  /** Read `path` (a path {@link isStreamSocketPath} accepts) as stream `id`. */
  | { t: "open"; id: string; path: string }
  | { t: "close"; id: string }
  | { t: "ping" };

export type StreamSocketServerFrame =
  /**
   * The socket serves streams. A client waits for it: a daemon without this
   * route accepts the upgrade and closes, or answers with the web app.
   */
  | { t: "ready" }
  /** The stream ended; `status` when it was refused with an HTTP error instead of opened. */
  | { t: "end"; id: string; status?: number }
  | { t: "pong" };

const STREAM_PATHS = [/^\/events(?:\?|$)/, /^\/api\/sessions\/[A-Za-z0-9_-]+\/events(?:\?|$)/];

/** Whether `/ws-streams` carries this path: the event bus and a chat's stream, nothing else. */
export function isStreamSocketPath(path: string): boolean {
  return STREAM_PATHS.some((pattern) => pattern.test(path));
}

const STREAM_ID = /^[A-Za-z0-9_-]{1,32}$/;

export function isStreamId(value: unknown): value is string {
  return typeof value === "string" && STREAM_ID.test(value);
}

export function encodeStreamData(id: string, chunk: string): string {
  return `${id}\n${chunk}`;
}

/** The content frame's parts, or null for a control frame. */
export function decodeStreamData(frame: string): { id: string; chunk: string } | null {
  if (frame.startsWith("{")) return null;
  const at = frame.indexOf("\n");
  return at === -1 ? null : { id: frame.slice(0, at), chunk: frame.slice(at + 1) };
}

/**
 * The first line of an `/events` stream opened with `?after=<seq>&epoch=<epoch>`
 * (`after=0` and no epoch on a first connect). The daemon numbers its events
 * within one `epoch` (its process) and keeps the recent ones: `resumed` says
 * every event after the cursor follows, so the client missed nothing; without it
 * the client reloads its state. A daemon that predates it sends no such line.
 */
export const EVENTS_HELLO_EVENT = "events.hello";

export interface EventsHelloPayload {
  epoch: string;
  /** The last event published before this stream opened. */
  seq: number;
  resumed: boolean;
}
