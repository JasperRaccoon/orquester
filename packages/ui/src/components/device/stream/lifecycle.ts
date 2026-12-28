/**
 * The state machine every video session shares: one connection attempt at a
 * time, `live` on painted frames, `stalled` after silence (the canvas keeps its
 * last frame), a reconnect after long silence or a failure with jittered
 * backoff (the shared daemon reconnect policy, woken early when the page comes
 * back), and fatal errors that stop retrying.
 */

import {
  backoffDelayMs,
  RECONNECT_BACKOFF,
  scheduleRetry,
  type PendingRetry
} from "../../../lib/connection/backoff.ts";
import {
  DeviceStreamError,
  type DeviceStreamCallbacks,
  type DeviceStreamState
} from "./types.ts";

const DEFAULT_STALL_MS = 2_000;
const DEFAULT_RECONNECT_AFTER_MS = 15_000;
/** Consecutive attempts without a frame before the state reads `error` (retries continue). */
const ERROR_AFTER_FAILURES = 3;

/** One connection attempt. Its signal aborts when it is superseded or the session closes. */
export interface StreamAttempt {
  readonly signal: AbortSignal;
  /** Still the session's attempt and the session is open. */
  current(): boolean;
}

export interface StreamLifecycleOptions {
  readonly callbacks: DeviceStreamCallbacks;
  readonly connect: (attempt: StreamAttempt) => void;
  /** `null` disables stall detection (input-only sockets, slow screenshot polls use their own). */
  readonly stallMs?: number | null;
  readonly reconnectAfterMs?: number;
  /** The stream went quiet: a chance to ask for a keyframe. */
  readonly onStall?: () => void;
  /**
   * Long silence ends the attempt with this error; `hadFrame` says whether
   * this session ever painted. Default: a retryable `no-video`.
   */
  readonly silenceError?: (hadFrame: boolean) => DeviceStreamError;
}

export class StreamLifecycle {
  private stateValue: DeviceStreamState = "connecting";
  private errorValue: DeviceStreamError | null = null;
  private attemptId = 0;
  private controller: AbortController | null = null;
  private retry: PendingRetry | null = null;
  private watchdog: ReturnType<typeof setTimeout> | null = null;
  private backoffAttempt = 0;
  private failures = 0;
  private started = false;
  private everPainted = false;
  private width = 0;
  private height = 0;
  private readonly stallMs: number | null;
  private readonly reconnectAfterMs: number;

  constructor(private readonly options: StreamLifecycleOptions) {
    this.stallMs = options.stallMs === undefined ? DEFAULT_STALL_MS : options.stallMs;
    this.reconnectAfterMs = options.reconnectAfterMs ?? DEFAULT_RECONNECT_AFTER_MS;
  }

  get state(): DeviceStreamState {
    return this.stateValue;
  }

  get error(): DeviceStreamError | null {
    return this.errorValue;
  }

  get closed(): boolean {
    return this.stateValue === "closed";
  }

  start(): void {
    if (this.started || this.closed) return;
    this.started = true;
    this.connectNext();
  }

  /** A frame was painted; `width`×`height` is its size. */
  frame(width: number, height: number): void {
    if (this.closed) return;
    this.failures = 0;
    this.backoffAttempt = 0;
    this.everPainted = true;
    if (width !== this.width || height !== this.height) {
      this.width = width;
      this.height = height;
      this.options.callbacks.onVideoSize?.(width, height);
    }
    if (this.stateValue !== "live") this.setState("live", null);
    this.armWatchdog(true);
    this.options.callbacks.onFrame?.();
  }

  /** Mark the attempt usable without frames (input-only sockets). */
  ready(): void {
    if (this.closed) return;
    this.clearWatchdog();
    this.failures = 0;
    this.backoffAttempt = 0;
    if (this.stateValue !== "live") this.setState("live", null);
  }

  warn(message: string): void {
    if (!this.closed) this.options.callbacks.onWarning?.(message);
  }

  /** End the current attempt: fatal errors stop the session, others reconnect with backoff. */
  fail(error: DeviceStreamError): void {
    // After a fatal error nothing is pending; a late failure from the old attempt is ignored.
    if (this.closed || (this.stateValue === "error" && this.retry === null && this.controller === null)) return;
    this.endAttempt();
    if (error.fatal) {
      this.setState("error", error);
      return;
    }
    this.failures++;
    this.setState(this.failures >= ERROR_AFTER_FAILURES ? "error" : "connecting", error);
    const delay = backoffDelayMs(this.backoffAttempt++, RECONNECT_BACKOFF, Math.random);
    this.retry = scheduleRetry(delay, (woken) => {
      this.retry = null;
      if (woken) this.backoffAttempt = 0;
      this.connectNext();
    });
  }

  /** Replace the running attempt with a fresh one; the last frame stays, and a live stream stays live. */
  reopen(): void {
    // Between attempts, or ended by a fatal error: nothing is running.
    if (this.closed || !this.controller) return;
    this.endAttempt();
    this.beginAttempt();
    this.armWatchdog(this.stateValue === "live");
  }

  close(): void {
    if (this.closed) return;
    this.endAttempt();
    this.setState("closed", null);
  }

  private connectNext(): void {
    if (this.closed) return;
    if (this.stateValue !== "connecting" && this.stateValue !== "error") this.setState("connecting", this.errorValue);
    this.armWatchdog(false);
    this.beginAttempt();
  }

  private beginAttempt(): void {
    const id = ++this.attemptId;
    const controller = new AbortController();
    this.controller = controller;
    const attempt: StreamAttempt = {
      signal: controller.signal,
      current: () => !this.closed && this.attemptId === id && this.controller === controller
    };
    this.options.connect(attempt);
  }

  private endAttempt(): void {
    this.retry?.cancel();
    this.retry = null;
    this.clearWatchdog();
    const controller = this.controller;
    this.controller = null;
    this.attemptId++;
    controller?.abort();
  }

  private armWatchdog(afterFrame: boolean): void {
    this.clearWatchdog();
    const silence = () => {
      this.watchdog = null;
      const error = this.options.silenceError?.(this.everPainted) ??
        new DeviceStreamError("no-video", "The device stopped sending video. Reconnecting…");
      this.fail(error);
    };
    if (afterFrame && this.stallMs !== null && this.stallMs < this.reconnectAfterMs) {
      this.watchdog = setTimeout(() => {
        this.watchdog = setTimeout(silence, this.reconnectAfterMs - this.stallMs!);
        if (this.stateValue === "live") this.setState("stalled", null);
        this.options.onStall?.();
      }, this.stallMs);
      return;
    }
    if (this.stallMs === null && afterFrame) return;
    this.watchdog = setTimeout(silence, this.reconnectAfterMs);
  }

  private clearWatchdog(): void {
    if (this.watchdog !== null) clearTimeout(this.watchdog);
    this.watchdog = null;
  }

  private setState(state: DeviceStreamState, error: DeviceStreamError | null): void {
    if (this.stateValue === state && this.errorValue === error) return;
    this.stateValue = state;
    this.errorValue = error;
    this.options.callbacks.onState?.(state, error);
  }
}

/** Map an HTTP status to a stream error: 401/403 are fatal, the rest retry. */
export function httpError(status: number): DeviceStreamError {
  if (status === 401 || status === 403) {
    return new DeviceStreamError("unauthorized", "The device stream refused this session's credentials.", true);
  }
  return new DeviceStreamError("http", `The device stream answered HTTP ${status}.`);
}

export function networkError(cause: unknown): DeviceStreamError {
  const message = cause instanceof Error ? cause.message : String(cause);
  return new DeviceStreamError("network", `Device stream connection failed: ${message}`);
}
