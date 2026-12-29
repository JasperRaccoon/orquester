/**
 * Shared shapes of the browser-side device stream: the session state machine and its errors.
 */

export type { DevicePlatform } from "@orquester/api";

/** `connecting` until the first painted frame; `stalled` keeps the last frame after silence. */
export type DeviceStreamState = "connecting" | "live" | "stalled" | "error" | "closed";

/**
 * - `serve-sim-h264`: iOS `stream.avcc` envelopes into WebCodecs.
 * - `serve-sim-mjpeg`: iOS `stream.mjpeg` multipart JPEGs (Blacksmith VMs have no working H.264 encoder).
 * - `serve-emu`: Android SEMU-framed Annex-B H.264 over the WebSocket that also carries input.
 * - `screenshots`: Android without WebCodecs; a periodic screenshot poll.
 */
export type DeviceTransport = "serve-sim-h264" | "serve-sim-mjpeg" | "serve-emu" | "screenshots";

export type TouchPhase = "begin" | "move" | "end";

/** Hardware buttons in one vocabulary; each input channel maps them to its own names. */
export type DeviceButton = "home" | "back" | "recents" | "power";

export type DeviceOrientation = "portrait" | "portrait_upside_down" | "landscape_left" | "landscape_right";

/** The iPhone Duo's named hinge poses. */
export type DuoPose = "closed" | "book" | "open" | "laptop" | "tent";

/** The device's screen as its host reports it (serve-sim `0x82`, or the decoded Android frame). */
export interface DeviceScreenConfig {
  readonly width: number;
  readonly height: number;
  readonly orientation: DeviceOrientation;
  /** serve-sim: another client holds the simulator's input. */
  readonly inputUnavailable?: boolean;
  /** A research iPhone's bridge: text can be sent as text frames instead of keystrokes. */
  readonly acceptsText?: boolean;
  /** iPhone Duo: the display the device shows now, 1 (cover) or 3 (inner). */
  readonly screenId?: number;
  /** iPhone Duo: the simulator reports its hinge and takes hinge commands. Absent until serve-sim knows. */
  readonly supportsHingeAngle?: boolean;
  /** iPhone Duo: `physical` commands hand over between the displays of a half-open phone. */
  readonly supportsPhysicalOrientation?: boolean;
  /** iPhone Duo: 0 (closed) to 180 (open). */
  readonly hingeAngle?: number;
  readonly hingePose?: DuoPose | null;
}

/** What became of a text sent to the device. */
export interface SentText {
  /** Characters the device was sent; 0 when it takes no input now. */
  readonly sent: number;
  /** Why the rest was not sent. */
  readonly problem: string | null;
}

export type DeviceStreamErrorCode =
  /** 401/403 or a policy close: the URL's token is no longer accepted. */
  | "unauthorized"
  /** The browser cannot decode this stream's codec. */
  | "unsupported"
  /** The H.264 feed never produced a decodable frame (e.g. no encoder on the host). */
  | "no-video"
  | "http"
  | "network"
  | "decode"
  | "protocol";

export class DeviceStreamError extends Error {
  readonly code: DeviceStreamErrorCode;
  /** Fatal errors end the session; others are retried with backoff. */
  readonly fatal: boolean;

  constructor(code: DeviceStreamErrorCode, message: string, fatal = false) {
    super(message);
    this.name = "DeviceStreamError";
    this.code = code;
    this.fatal = fatal;
  }
}

export interface DeviceStreamCallbacks {
  /** A frame was painted into the canvas. Called synchronously after the paint. */
  readonly onFrame?: () => void;
  readonly onState?: (state: DeviceStreamState, error: DeviceStreamError | null) => void;
  /** Painted frame size changed. */
  readonly onVideoSize?: (width: number, height: number) => void;
  /** Recoverable oddities: unknown server messages, rejected input, decoder resets. */
  readonly onWarning?: (message: string) => void;
}

export interface DeviceVideoSession {
  readonly state: DeviceStreamState;
  readonly error: DeviceStreamError | null;
  /** Abort every request, socket, timer and decoder. Idempotent. */
  close(): void;
}

/**
 * A session's URL, or how to make it at each (re)connect: a direct route's URL carries the stream
 * ticket current at that moment, so renewing the ticket never reconnects a live stream.
 */
export type StreamUrl = string | (() => string);

/** The URL to (re)connect to now. */
export function resolveStreamUrl(url: StreamUrl): string {
  return typeof url === "function" ? url() : url;
}

/** Options every video session takes. */
export interface VideoSessionOptions extends DeviceStreamCallbacks {
  /** Full URL, without credentials (`ApiClient.deviceHttpRequest`), or its maker ({@link StreamUrl}). */
  readonly url: StreamUrl;
  /** Sent with every request: the transport's auth headers (`ApiClient.deviceHttpRequest`). */
  readonly headers?: Readonly<Record<string, string>>;
  readonly canvas: HTMLCanvasElement;
}
