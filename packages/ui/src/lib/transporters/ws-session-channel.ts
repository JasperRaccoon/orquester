import type { TerminalStreamClientFrame, TerminalStreamServerFrame } from "@orquester/api";
import type { SessionChannel, StreamHandle, StreamHandlers } from "../transporter";
import { noteWsClosed, noteWsOpened } from "../connection/connection-log";
import { ReconnectingWsChannel } from "./reconnecting-ws-channel";

/**
 * Multiplexes every terminal's output/input/resize for one daemon over a single
 * WebSocket. The web app would otherwise open one streaming HTTP connection per
 * terminal and hit the browser's ~6-connections-per-origin cap; one socket lifts
 * that limit. It auto-reconnects with backoff and re-subscribes; on reconnect it
 * asks each terminal to reset before the daemon replays its buffer, so nothing
 * is duplicated.
 *
 * Wire protocol: JSON text frames, `TerminalStreamClientFrame` and
 * `TerminalStreamServerFrame` in packages/api. A server `reset` clears the
 * terminal before the daemon resyncs it; an `out` with `replay` is a snapshot.
 */
export class WsSessionChannel
  extends ReconnectingWsChannel<StreamHandlers, TerminalStreamClientFrame, TerminalStreamServerFrame>
  implements SessionChannel
{
  openOutput(id: string, handlers: StreamHandlers): StreamHandle {
    return this.open(id, handlers);
  }

  sendInput(id: string, data: string): void {
    this.send({ t: "input", id, data });
  }

  /** Lost while offline; TerminalView sends its size again after the replay. */
  resize(id: string, cols: number, rows: number): void {
    this.send({ t: "resize", id, cols, rows });
  }

  protected override opened(): void {
    noteWsOpened(this.wsUrl);
    // A terminal subscribed before this already has content: reset it before the
    // daemon replays its buffer.
    for (const handlers of this.subs.values()) handlers.onReset?.();
  }

  protected override lost(code: number | null): void {
    // For the connection diagnosis: closes that keep coming while HTTP works
    // mean something between here and the daemon blocks WebSockets.
    noteWsClosed(this.wsUrl, code);
  }

  protected override deliver(handlers: StreamHandlers, msg: TerminalStreamServerFrame): void {
    if (msg.t === "out" && typeof msg.data === "string") {
      if (msg.replay === true && handlers.onReplay) {
        handlers.onReplay(msg.data);
      } else {
        handlers.onData(msg.data);
      }
    } else if (msg.t === "reset") {
      handlers.onReset?.();
    } else if (msg.t === "end") {
      handlers.onEnd();
    }
  }
}

/** One shared channel per daemon origin, reused across ApiClient rebuilds. */
const channels = new Map<string, WsSessionChannel>();

/** Wake every live channel (see {@link WsSessionChannel.wake}) — called on
 *  visibility/focus/online regain by the store's wakeConnections. */
export function wakeSessionChannels(): void {
  for (const channel of channels.values()) {
    channel.wake();
  }
}

/** The terminal WebSocket URL for a daemon's HTTP base URL. */
export function sessionChannelUrl(httpBaseUrl: string): string {
  return `${httpBaseUrl.replace(/^http/, "ws").replace(/\/$/, "")}/ws`;
}

export function getSessionChannel(httpBaseUrl: string, credential?: string): WsSessionChannel {
  const wsUrl = sessionChannelUrl(httpBaseUrl);
  const existing = channels.get(wsUrl);
  if (existing) {
    existing.setCredential(credential);
    return existing;
  }
  const channel = new WsSessionChannel(wsUrl, credential);
  channels.set(wsUrl, channel);
  return channel;
}
