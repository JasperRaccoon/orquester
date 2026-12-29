import {
  BROWSER_FRAME_TYPE_JPEG,
  type BrowserClientMessage,
  type BrowserPickPayload,
  type BrowserServerJsonMessage,
  type BrowserStateMessage
} from "@orquester/api";
import { ReconnectingWsChannel } from "./reconnecting-ws-channel";

export interface BrowserStreamHandlers {
  onFrame(jpeg: ArrayBuffer): void;
  onState(state: BrowserStateMessage): void;
  onPicked(payload: BrowserPickPayload): void;
  /** Remote focus moved onto/off a text-editable element (mobile keyboard hint). */
  onFocus?(editable: boolean): void;
  onEnd(): void;
}

/**
 * Multiplexes every browser tab's screencast + control for one daemon over a
 * single WebSocket (sibling of WsSessionChannel; kept separate so terminals'
 * text-only path is untouched). Binary frames carry pixels:
 * [u8 type=1][36-byte tab id ascii][JPEG]. There is no replay semantic — on
 * reconnect the daemon re-primes with a fresh screenshot frame.
 */
export class WsBrowserChannel extends ReconnectingWsChannel<BrowserStreamHandlers, BrowserClientMessage, BrowserServerJsonMessage> {
  protected override deliver(handlers: BrowserStreamHandlers, msg: BrowserServerJsonMessage): void {
    if (msg.t === "state") handlers.onState(msg);
    else if (msg.t === "picked") handlers.onPicked(msg.payload);
    else if (msg.t === "focus") handlers.onFocus?.(msg.editable);
    else if (msg.t === "end") handlers.onEnd();
  }

  protected override deliverBinary(data: ArrayBuffer): void {
    const bytes = new Uint8Array(data);
    if (bytes.length < 37 || bytes[0] !== BROWSER_FRAME_TYPE_JPEG) return;
    const id = new TextDecoder().decode(bytes.subarray(1, 37));
    this.subs.get(id)?.onFrame(data.slice(37));
  }
}

/** One shared channel per daemon origin, reused across ApiClient rebuilds. */
const channels = new Map<string, WsBrowserChannel>();

/** Wake every live channel (see {@link WsBrowserChannel.wake}) — called on
 *  visibility/focus/online regain by the store's wakeConnections. */
export function wakeBrowserChannels(): void {
  for (const channel of channels.values()) channel.wake();
}

export function getBrowserChannel(httpBaseUrl: string, credential?: string): WsBrowserChannel {
  const wsUrl = `${httpBaseUrl.replace(/^http/, "ws").replace(/\/$/, "")}/ws-browser`;
  const existing = channels.get(wsUrl);
  if (existing) {
    existing.setCredential(credential);
    return existing;
  }
  const channel = new WsBrowserChannel(wsUrl, credential);
  channels.set(wsUrl, channel);
  return channel;
}
