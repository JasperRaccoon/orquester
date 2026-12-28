/**
 * `useDeviceStream` owns one device's live stream while `enabled` (the panel is
 * visible): it creates the canvas the decoder paints (hand it to
 * `<DeviceViewport source={canvas}>` and forward `onFrame` to its
 * `notifyFrame()`), picks the transport, opens the video session and input
 * channel, and tears everything down when disabled or unmounted.
 */

import { useCallback, useEffect, useRef, useState } from "react";
import { capabilities, chooseTransport, type BrowserStreamCaps, type HostStreamCaps } from "./capabilities.ts";
import { mapKeyboardEvent, type KeyboardEventLike, type KeyPhase } from "./keymap.ts";
import { createPointerThrottle, type PointerThrottle } from "./pointer.ts";
import { ScreenshotPollSession } from "./screenshots.ts";
import { ServeEmuSession } from "./serveEmu.ts";
import { IDLE_DUO_CONTROL, type DuoCommand, type DuoControlState } from "./duoControl.ts";
import { ServeSimH264Session } from "./serveSimH264.ts";
import { ServeSimInputSocket, type ServeSimButton } from "./serveSimInput.ts";
import { ServeSimMjpegSession } from "./serveSimMjpeg.ts";
import {
  DeviceStreamError,
  type StreamUrl,
  type DeviceButton,
  type DeviceOrientation,
  type DevicePlatform,
  type DeviceScreenConfig,
  type DeviceStreamState,
  type DeviceTransport,
  type DeviceVideoSession,
  type SentText,
  type TouchPhase
} from "./types.ts";

export interface DeviceStreamUrls {
  /**
   * The video URL, auth already added: the serve-emu WebSocket (Android), or
   * serve-sim `stream.avcc` / `stream.mjpeg` (iOS; the other is derived by
   * swapping the file name).
   */
  readonly video: string;
  /** iOS: the serve-sim helper input WebSocket. Android input rides the video socket. */
  readonly input?: string;
  /** Android: screenshot URL for browsers that can't decode H.264. */
  readonly screenshot?: string;
  /**
   * Sent with every fetched URL (iOS video, Android screenshots): the transport's auth headers.
   * The WebSocket URLs carry their own token.
   */
  readonly headers?: Readonly<Record<string, string>>;
  /**
   * Query parameters added to every URL at each (re)connect, read when connecting: a direct
   * route's current stream ticket. Renewing it never reconnects a live stream.
   */
  readonly query?: () => Readonly<Record<string, string>>;
}

export interface UseDeviceStreamOptions {
  readonly platform: DevicePlatform;
  readonly urls: DeviceStreamUrls;
  /** Connect only while true (the panel is visible). */
  readonly enabled: boolean;
  readonly hostCaps?: HostStreamCaps;
  /** A frame was painted into `canvas` (call the viewport's `notifyFrame()`). Not a render trigger. */
  readonly onFrame?: () => void;
  readonly onWarning?: (message: string) => void;
}

export interface DeviceStreamHandle {
  /** The canvas the stream paints; null only without a DOM. Stable for the hook's lifetime. */
  readonly canvas: HTMLCanvasElement | null;
  readonly state: DeviceStreamState;
  readonly error: DeviceStreamError | null;
  /** The transport in use, or null while capabilities are probed. */
  readonly transport: DeviceTransport | null;
  /** iOS: serve-sim's screen config; Android: the decoded frame size. */
  readonly screenConfig: DeviceScreenConfig | null;
  /** Input is accepted (iOS admitted, Android socket open). */
  readonly inputReady: boolean;
  /** Normalized 0..1 in the screen as displayed; moves are coalesced to one per animation frame. */
  sendTouch(phase: TouchPhase, x: number, y: number): void;
  /** False when the platform has no such button (Back on iOS) or input is not ready. */
  sendButton(name: DeviceButton): boolean;
  /** Map a browser key event to the device; false when unmapped or not sent. */
  sendKey(event: KeyboardEventLike, phase: KeyPhase): boolean;
  /** Let go of every key held on the device (the view lost the keyboard, so their keyups never come). */
  releaseKeys(): void;
  /** Android: chunked text; iOS: US-layout keystrokes (printable ASCII only). */
  sendText(text: string): SentText;
  /** iOS: turn the simulator (serve-sim's orientation message); false on Android or before input is ready. */
  sendOrientation(orientation: DeviceOrientation): boolean;
  /** iOS: a touch in the raw framebuffer (0..1), for a view that maps the panel itself. */
  sendRawTouch(phase: TouchPhase, x: number, y: number): void;
  /** iPhone Duo: queue a hinge command; {@link duoControl} tells what became of it. */
  controlDuo(command: DuoCommand): void;
  readonly duoControl: DuoControlState;
}

const IOS_BUTTONS: Record<DeviceButton, ServeSimButton | null> = {
  home: "home",
  recents: "app_switcher",
  power: "lock",
  back: null
};

/** Swap serve-sim's stream file name, keeping the path prefix and query (auth). */
function serveSimStreamUrl(url: string, file: "stream.avcc" | "stream.mjpeg"): string {
  return url.replace(/stream\.(?:avcc|mjpeg)(?=$|[?#])/, file);
}

/** Set or delete query parameters on an absolute or relative URL. */
function withQueryParams(url: string, params: Record<string, string | null>): string {
  const base = "http://relative.invalid";
  const parsed = new URL(url, base);
  for (const [key, value] of Object.entries(params)) {
    if (value === null) parsed.searchParams.delete(key);
    else parsed.searchParams.set(key, value);
  }
  const out = parsed.toString();
  return out.startsWith(base) ? out.slice(base.length) : out;
}

interface Channels {
  video: DeviceVideoSession | null;
  emu: ServeEmuSession | null;
  sim: ServeSimInputSocket | null;
  throttle: PointerThrottle | null;
  rawThrottle: PointerThrottle | null;
}

const NO_CHANNELS: Channels = { video: null, emu: null, sim: null, throttle: null, rawThrottle: null };

/** A key held on the device, by its physical key: how to let go of it, and how to press it again. */
interface HeldKey {
  readonly up: () => boolean;
  readonly down: () => boolean;
}

export function useDeviceStream(options: UseDeviceStreamOptions): DeviceStreamHandle {
  const { platform, urls, enabled, hostCaps } = options;
  const [canvas] = useState<HTMLCanvasElement | null>(() =>
    typeof document === "undefined" ? null : document.createElement("canvas")
  );
  const [probedCaps, setProbedCaps] = useState<BrowserStreamCaps | null>(null);
  const [fallback, setFallback] = useState<{ video: string; transport: DeviceTransport } | null>(null);
  const [state, setState] = useState<DeviceStreamState>("closed");
  const [error, setError] = useState<DeviceStreamError | null>(null);
  const [screenConfig, setScreenConfig] = useState<DeviceScreenConfig | null>(null);
  const [inputReady, setInputReady] = useState(false);
  const [duoControl, setDuoControl] = useState<DuoControlState>(IDLE_DUO_CONTROL);
  const channels = useRef<Channels>(NO_CHANNELS);
  const heldKeys = useRef(new Map<string, HeldKey>());
  const latest = useRef(options);
  latest.current = options;

  const browserCaps = probedCaps;
  const needsCaps = enabled && probedCaps === null;
  useEffect(() => {
    if (!needsCaps) return;
    let cancelled = false;
    void capabilities().then((caps) => {
      if (!cancelled) setProbedCaps(caps);
    });
    return () => {
      cancelled = true;
    };
  }, [needsCaps]);

  // A new credential is a new connection; an equal one (a re-render's fresh object) is not.
  const authKey = JSON.stringify(urls.headers ?? {});

  const transport: DeviceTransport | null =
    (fallback?.video === urls.video ? fallback.transport : null) ??
    (browserCaps ? chooseTransport({ platform, hostCaps, browserCaps }) : null);

  useEffect(() => {
    if (!enabled || !canvas || !transport) return;
    let open = true;
    const headers = latest.current.urls.headers;
    const auth = headers ? { headers } : {};
    const onWarning = (message: string) => {
      if (open) latest.current.onWarning?.(message);
    };
    const onFrame = () => {
      if (open) latest.current.onFrame?.();
    };
    const onState = (next: DeviceStreamState, err: DeviceStreamError | null) => {
      if (!open) return;
      setState(next);
      setError(err);
      if (
        next === "error" &&
        transport === "serve-sim-h264" &&
        err?.fatal &&
        (err.code === "unsupported" || err.code === "no-video")
      ) {
        onWarning(`${err.message} Switching to MJPEG.`);
        setFallback({ video: urls.video, transport: "serve-sim-mjpeg" });
      }
    };
    const onAndroidSize = (width: number, height: number) => {
      if (open) setScreenConfig({ width, height, orientation: width > height ? "landscape_left" : "portrait" });
    };
    const onInputReady = (ready: boolean) => {
      if (open) setInputReady(ready);
    };
    // A direct route's ticket is read at every connect, so a renewed one needs no reconnect.
    const at = (url: string): StreamUrl => (latest.current.urls.query ? () => withQueryParams(url, { ...(latest.current.urls.query?.() ?? {}) }) : url);
    const common = { canvas, onFrame, onState, onWarning };
    const next: Channels = { ...NO_CHANNELS };
    setState("connecting");
    setError(null);

    if (platform === "android") {
      if (transport === "screenshots") {
        if (urls.screenshot) {
          next.video = new ScreenshotPollSession({ ...common, ...auth, url: at(urls.screenshot), onVideoSize: onAndroidSize });
        } else {
          setState("error");
          setError(new DeviceStreamError("unsupported", "This browser can't decode the device's video stream.", true));
        }
        next.emu = new ServeEmuSession({
          ...common,
          url: at(withQueryParams(urls.video, { video: "0", "frame-meta": null })),
          video: false,
          onFrame: undefined,
          onState: undefined,
          onInputReady
        });
      } else {
        next.emu = new ServeEmuSession({ ...common, url: at(urls.video), onVideoSize: onAndroidSize, onInputReady });
        next.video = next.emu;
      }
    } else {
      let panel: number | undefined;
      const video =
        transport === "serve-sim-h264"
          ? new ServeSimH264Session({ ...common, ...auth, url: at(serveSimStreamUrl(urls.video, "stream.avcc")) })
          : new ServeSimMjpegSession({ ...common, ...auth, url: at(serveSimStreamUrl(urls.video, "stream.mjpeg")) });
      next.video = video;
      if (urls.input) {
        next.sim = new ServeSimInputSocket({
          url: at(urls.input),
          onWarning,
          onReady: onInputReady,
          onScreenConfig: (config) => {
            if (!open) return;
            // serve-sim repeats itself: an equal report must not end a touch under way.
            setScreenConfig((current) => (JSON.stringify(current) === JSON.stringify(config) ? current : config));
            if (panel !== undefined && config.screenId !== undefined && config.screenId !== panel) video.reopen();
            panel = config.screenId ?? panel;
          },
          onDuoControl: (control) => {
            if (open) setDuoControl(control);
          }
        });
      }
    }
    next.throttle = createPointerThrottle((phase, x, y) => {
      if (next.emu) next.emu.sendTouch(phase, x, y);
      else next.sim?.sendTouch(phase, x, y);
    });
    next.rawThrottle = createPointerThrottle((phase, x, y) => next.sim?.sendRawTouch(phase, x, y));
    channels.current = next;

    return () => {
      open = false;
      next.throttle?.dispose();
      next.rawThrottle?.dispose();
      next.video?.close();
      next.emu?.close();
      next.sim?.close();
      if (channels.current === next) channels.current = NO_CHANNELS;
      // The host lets go of the keys of a closed connection.
      heldKeys.current.clear();
      setDuoControl(IDLE_DUO_CONTROL);
      setState("closed");
      setInputReady(false);
    };
  }, [enabled, canvas, transport, platform, urls.video, urls.input, urls.screenshot, authKey]);

  const sendTouch = useCallback((phase: TouchPhase, x: number, y: number) => {
    channels.current.throttle?.push(phase, x, y);
  }, []);

  const sendButton = useCallback(
    (name: DeviceButton): boolean => {
      const { emu, sim } = channels.current;
      if (platform === "android") return emu?.sendButton(name) ?? false;
      const button = IOS_BUTTONS[name];
      return button !== null && (sim?.sendButton(button) ?? false);
    },
    [platform]
  );

  const releaseKeys = useCallback(() => {
    const held = [...heldKeys.current.values()];
    heldKeys.current.clear();
    for (const key of held) key.up();
  }, []);

  /** macOS sends no keyup for the keys of a Cmd chord: they end with Cmd. Other modifiers get theirs. */
  const releaseChord = useCallback(() => {
    for (const [code, key] of heldKeys.current) {
      if (/^(?:Shift|Control|Alt|Meta)/.test(code)) continue;
      heldKeys.current.delete(code);
      key.up();
    }
  }, []);

  const sendKey = useCallback(
    (event: KeyboardEventLike, phase: KeyPhase): boolean => {
      const { emu, sim } = channels.current;
      // A key goes up as it went down, whatever modifiers are left by then.
      const held = heldKeys.current.get(event.code);
      if (phase === "up" && held) {
        heldKeys.current.delete(event.code);
        const sent = held.up();
        if (event.key === "Meta") releaseChord();
        return sent;
      }
      const action = mapKeyboardEvent(platform, event, phase);
      if (!action) return false;
      const press = (down: () => boolean, up: () => boolean): boolean => {
        if (phase === "up") return up();
        const sent = down();
        if (sent) heldKeys.current.set(event.code, { down, up });
        return sent;
      };
      switch (action.kind) {
        case "hid":
          return press(
            () => sim?.sendKey("down", action.usage, action.key) ?? false,
            () => sim?.sendKey("up", action.usage) ?? false
          );
        case "android-key":
          return press(
            () => emu?.sendKey(action.keycode, "down", action.metaState) ?? false,
            () => emu?.sendKey(action.keycode, "up", action.metaState) ?? false
          );
        case "text":
          return (emu?.sendText(action.text).sent ?? 0) > 0;
        case "button":
          return emu?.sendButton(action.button) ?? false;
      }
    },
    [platform, releaseChord]
  );

  const sendText = useCallback(
    (text: string): SentText => {
      const { emu, sim } = channels.current;
      if (platform === "android") return emu?.sendText(text) ?? { sent: 0, problem: null };
      // Typed as keystrokes, the text would turn into shortcuts under a held Ctrl or Cmd (a paste's own).
      const held = [...heldKeys.current.values()];
      for (const key of held) key.up();
      const result = sim?.sendText(text) ?? { sent: 0, problem: null };
      for (const key of held) key.down();
      return result;
    },
    [platform]
  );

  const sendOrientation = useCallback(
    (orientation: DeviceOrientation): boolean => (platform === "ios" ? (channels.current.sim?.sendOrientation(orientation) ?? false) : false),
    [platform]
  );

  const sendRawTouch = useCallback((phase: TouchPhase, x: number, y: number) => {
    channels.current.rawThrottle?.push(phase, x, y);
  }, []);

  const controlDuo = useCallback((command: DuoCommand) => {
    channels.current.sim?.controlDuo(command);
  }, []);

  return {
    canvas,
    // Before the connect effect runs (or while capabilities are probed) an enabled stream is connecting.
    state: enabled ? (transport && state !== "closed" ? state : "connecting") : "closed",
    error: enabled ? error : null,
    transport,
    screenConfig,
    inputReady,
    sendTouch,
    sendButton,
    sendKey,
    releaseKeys,
    sendText,
    sendOrientation,
    sendRawTouch,
    controlDuo,
    duoControl
  };
}
