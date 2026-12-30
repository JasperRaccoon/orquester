/**
 * One client's multiplexed event streams (`/ws-streams`; the frames are in
 * packages/api `stream-socket.ts`). Each stream is the daemon's own HTTP route,
 * read over loopback with the client's credential: the auth gate, the file
 * sandbox, the resume cursors and the revocation of a session stay where they
 * are, and a stream reads the same whichever way it travels.
 *
 * Output is bounded per socket: past {@link SEND_HIGH_WATER} queued bytes every
 * stream stops being read until the queue drains below {@link SEND_LOW_WATER},
 * and the routes apply their own limits to a reader that stopped.
 */
import { request as httpRequest, type ClientRequest, type IncomingMessage } from "node:http";
import { encodeStreamData, isStreamId, isStreamSocketPath, type StreamSocketClientFrame, type StreamSocketServerFrame } from "@orquester/api";
import type { WebSocket } from "ws";

const SEND_HIGH_WATER = 1024 * 1024;
const SEND_LOW_WATER = 256 * 1024;
/** More than a page shows at once; a client past it is broken. */
const MAX_STREAMS = 64;
/**
 * How often the socket is pinged, and how long a client may leave a ping
 * unanswered. The browser answers by itself, also in a hidden tab, and the
 * traffic keeps the NATs and proxies on the way from dropping an idle socket.
 */
const PING_INTERVAL_MS = 25_000;

export interface StreamSocketTarget {
  /** Where this daemon's HTTP listener answers. */
  host: string;
  port: number;
  /** Sent with every stream's request: the client's credential and address. */
  headers: Record<string, string>;
}

interface Stream {
  request: ClientRequest;
  response: IncomingMessage | null;
}

export function serveStreamSocket(socket: WebSocket, target: StreamSocketTarget): void {
  const streams = new Map<string, Stream>();
  let paused = false;
  let answered = true;

  const control = (frame: StreamSocketServerFrame): void => {
    if (socket.readyState === socket.OPEN) socket.send(JSON.stringify(frame));
  };

  const sent = (): void => {
    if (!paused || socket.bufferedAmount >= SEND_LOW_WATER) return;
    paused = false;
    for (const stream of streams.values()) stream.response?.resume();
  };

  const data = (id: string, chunk: string): void => {
    if (socket.readyState !== socket.OPEN) return;
    socket.send(encodeStreamData(id, chunk), sent);
    if (paused || socket.bufferedAmount < SEND_HIGH_WATER) return;
    paused = true;
    for (const stream of streams.values()) stream.response?.pause();
  };

  const close = (id: string): void => {
    const stream = streams.get(id);
    streams.delete(id);
    stream?.request.destroy();
  };

  const open = (id: string, path: string): void => {
    close(id);
    if (!isStreamSocketPath(path) || streams.size >= MAX_STREAMS) {
      control({ t: "end", id, status: 400 });
      return;
    }
    let request: ClientRequest;
    try {
      request = httpRequest({ host: target.host, port: target.port, path, headers: target.headers, agent: false });
    } catch {
      // A path or credential HTTP cannot carry (a space, a control character).
      control({ t: "end", id, status: 400 });
      return;
    }
    const stream: Stream = { request, response: null };
    streams.set(id, stream);
    /** Once, and only while the client still reads this very stream. */
    const end = (status?: number): void => {
      if (streams.get(id) !== stream) return;
      streams.delete(id);
      control({ t: "end", id, ...(status === undefined ? {} : { status }) });
    };
    request.on("error", () => end());
    request.on("response", (response) => {
      if (response.statusCode !== 200) {
        end(response.statusCode);
        request.destroy();
        return;
      }
      stream.response = response;
      response.setEncoding("utf8");
      response.on("data", (chunk: string) => {
        if (streams.get(id) === stream) data(id, chunk);
      });
      response.on("close", () => end());
      if (paused) response.pause();
    });
    request.end();
  };

  const pings = setInterval(() => {
    if (!answered) {
      socket.terminate();
      return;
    }
    answered = false;
    socket.ping();
  }, PING_INTERVAL_MS);

  socket.on("pong", () => (answered = true));
  socket.on("message", (raw) => {
    answered = true;
    let frame: StreamSocketClientFrame | null;
    try {
      frame = JSON.parse(raw.toString());
    } catch {
      return;
    }
    if (frame?.t === "ping") control({ t: "pong" });
    else if (frame?.t === "open" && isStreamId(frame.id) && typeof frame.path === "string") open(frame.id, frame.path);
    else if (frame?.t === "close" && isStreamId(frame.id)) close(frame.id);
  });
  socket.on("close", () => {
    clearInterval(pings);
    for (const id of [...streams.keys()]) close(id);
  });

  control({ t: "ready" });
}
