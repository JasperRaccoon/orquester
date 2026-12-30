import {
  decodeStreamData,
  STREAM_SOCKET,
  type StreamSocketClientFrame,
  type StreamSocketServerFrame
} from "@orquester/api";
import type { StreamHandle, StreamHandlers } from "../transporter";
import { SocketLiveness } from "./socket-liveness";

/** A dial that has not reached `ready` by then goes over HTTP instead. */
const READY_TIMEOUT_MS = 8_000;
/** How long streams go straight to HTTP after a failed dial: doubling, up to the maximum. */
const RETRY_BASE_MS = 2_000;
const RETRY_MAX_MS = 5 * 60_000;
/** A socket nobody reads (the app moved to another server) is closed. */
const UNUSED_MS = 60_000;

interface OpenStream {
  path: string;
  handlers: StreamHandlers;
  /** Reads the same path over HTTP. */
  overHttp: () => StreamHandle;
  /** Set once the stream moved to HTTP. */
  http: StreamHandle | null;
}

/**
 * The page's long-lived event streams over one WebSocket (`/ws-streams`,
 * packages/api `stream-socket.ts`), which outlives the network changes that end
 * every streaming `fetch` of a page and compresses them together.
 *
 * It never resumes a stream by itself: when the socket is lost each stream just
 * ends, exactly as a `fetch` would, and its reader opens it again from its own
 * cursor. Where the socket cannot be had — an older daemon, a proxy that blocks
 * WebSockets — streams are read over HTTP.
 */
export class WsStreamChannel {
  private ws: WebSocket | null = null;
  private ready = false;
  /** This daemon has served the socket before: a failed dial is an outage, not a missing route. */
  private served = false;
  private readyTimer: ReturnType<typeof setTimeout> | null = null;
  private liveness: SocketLiveness | null = null;
  private unusedTimer: ReturnType<typeof setTimeout> | null = null;
  private readonly streams = new Map<string, OpenStream>();
  private nextId = 1;
  private failures = 0;
  private httpUntil = 0;

  constructor(
    private readonly wsUrl: string,
    private credential?: string
  ) {}

  /** A new sign-in: the socket of the old one is of no use. */
  setCredential(credential?: string): void {
    if (credential === this.credential) return;
    this.credential = credential;
    this.lose();
    this.failures = 0;
    this.httpUntil = 0;
  }

  /** Connect ahead of the first stream, so opening it costs one trip. */
  warm(): void {
    if (this.ws || Date.now() < this.httpUntil) return;
    this.dial();
  }

  open(path: string, handlers: StreamHandlers, overHttp: () => StreamHandle): StreamHandle {
    this.warm();
    if (!this.ws) return overHttp();
    const id = String(this.nextId++);
    const stream: OpenStream = { path, handlers, overHttp, http: null };
    this.streams.set(id, stream);
    this.clearUnusedTimer();
    if (this.ready) this.send({ t: "open", id, path });
    return {
      close: () => {
        stream.http?.close();
        if (!this.streams.delete(id)) return;
        if (this.ready) this.send({ t: "close", id });
        if (this.streams.size === 0) this.closeWhenUnused();
      }
    };
  }

  wake(): void {
    this.httpUntil = 0;
    this.liveness?.wake();
  }

  private send(frame: StreamSocketClientFrame): void {
    if (this.ws?.readyState === WebSocket.OPEN) this.ws.send(JSON.stringify(frame));
  }

  private dial(): void {
    let ws: WebSocket;
    try {
      ws = new WebSocket(this.credential ? `${this.wsUrl}?token=${encodeURIComponent(this.credential)}` : this.wsUrl);
    } catch {
      this.unavailable();
      return;
    }
    this.ws = ws;
    this.closeWhenUnused();
    this.readyTimer = setTimeout(() => this.lose(), READY_TIMEOUT_MS);
    ws.onmessage = (event: MessageEvent) => {
      if (this.ws !== ws || typeof event.data !== "string") return;
      this.liveness?.heard();
      this.receive(event.data);
    };
    ws.onclose = () => {
      if (this.ws === ws) this.lose();
    };
  }

  private receive(text: string): void {
    const data = decodeStreamData(text);
    if (data) {
      this.streams.get(data.id)?.handlers.onData(data.chunk);
      return;
    }
    let frame: StreamSocketServerFrame;
    try {
      frame = JSON.parse(text) as StreamSocketServerFrame;
    } catch {
      return;
    }
    if (frame.t === "ready" && !this.ready) {
      this.ready = true;
      this.served = true;
      this.failures = 0;
      this.clearReadyTimer();
      this.liveness = new SocketLiveness(
        () => this.send({ t: "ping" }),
        () => this.lose()
      );
      for (const [id, stream] of this.streams) this.send({ t: "open", id, path: stream.path });
    } else if (frame.t === "end") {
      const stream = this.streams.get(frame.id);
      this.streams.delete(frame.id);
      if (stream && frame.status !== undefined) {
        const error = new Error(`The stream failed with status ${frame.status}.`);
        stream.handlers.onError?.(Object.assign(error, { status: frame.status }));
      }
      stream?.handlers.onEnd();
    }
  }

  /** The socket is gone: its streams end, or move to HTTP when it never served one. */
  private lose(): void {
    const { ws, ready } = this;
    if (!ws) return;
    this.ws = null;
    this.ready = false;
    this.clearReadyTimer();
    this.clearUnusedTimer();
    this.liveness?.stop();
    this.liveness = null;
    try {
      ws.close();
    } catch {
      /* already closed */
    }
    if (!ready) {
      this.unavailable();
      return;
    }
    const ended = [...this.streams.values()];
    this.streams.clear();
    for (const stream of ended) stream.handlers.onEnd();
  }

  private unavailable(): void {
    if (!this.served) this.httpUntil = Date.now() + Math.min(RETRY_MAX_MS, RETRY_BASE_MS * 2 ** this.failures);
    this.failures += 1;
    const waiting = [...this.streams.values()];
    this.streams.clear();
    for (const stream of waiting) stream.http = stream.overHttp();
  }

  private closeWhenUnused(): void {
    this.clearUnusedTimer();
    this.unusedTimer = setTimeout(() => this.lose(), UNUSED_MS);
  }

  private clearUnusedTimer(): void {
    if (this.unusedTimer) clearTimeout(this.unusedTimer);
    this.unusedTimer = null;
  }

  private clearReadyTimer(): void {
    if (this.readyTimer) clearTimeout(this.readyTimer);
    this.readyTimer = null;
  }
}

/** One shared channel per daemon origin, reused across ApiClient rebuilds. */
const channels = new Map<string, WsStreamChannel>();

export function getStreamChannel(httpBaseUrl: string, credential?: string): WsStreamChannel {
  const wsUrl = `${httpBaseUrl.replace(/^http/, "ws").replace(/\/$/, "")}${STREAM_SOCKET}`;
  let channel = channels.get(wsUrl);
  if (channel) {
    channel.setCredential(credential);
  } else {
    channel = new WsStreamChannel(wsUrl, credential);
    channels.set(wsUrl, channel);
  }
  return channel;
}

/** The page regained visibility, focus or network: check every channel now. */
export function wakeStreamChannels(): void {
  for (const channel of channels.values()) channel.wake();
}
