/**
 * One ready device, live: its stream in the 3D or flat frame, touch and keyboard
 * input, the controller pill and handoff, the agent overlay, the toolbar, and the action log.
 *
 * - Connects while mounted (the panel is on screen) and the page is not hidden.
 * - The root is `data-device-view` (the app's shortcuts stand down inside it) and focusable: keys
 *   go to the device while it has focus, paste types the clipboard's text, and a 1×1 input raises a
 *   phone's keyboard.
 * - The first touch or key on a device the agent drives takes control (`setDeviceController`) with
 *   a quiet toast; the pill's Give back returns it.
 */

import React from "react";
import { Hand, RefreshCw, VideoOff } from "lucide-react";

import { DEVICE_PROFILES, DEVICE_STREAM_TICKET_PARAM, type DeviceActionEntry, type DeviceController, type DeviceLeaseSummary } from "@orquester/api";

import { useDocumentVisible } from "../../hooks/use-document-visible";
import { useMediaQuery } from "../../hooks/use-media-query";
import { attachmentRefFromUpload } from "../../lib/agent-chat/transport";
import type { ApiClient } from "../../lib/api-client";
import { errorText } from "../../lib/error-text";
import { copyText } from "../../lib/clipboard";
import { cn } from "../../lib/cn";
import { deliverToComposerDraft } from "../../lib/composer-inbox";
import { deviceViewKey, effectiveDeviceViewMode, readDeviceViewPrefs, writeDeviceViewPrefs, type DeviceViewPrefs } from "../../lib/devices/device-view-prefs";
import { useDeviceHosts } from "../../lib/devices/hooks";
import { isComposingKey } from "../../lib/ime";
import { logLocalDeviceAction } from "../../lib/devices/local-actions";
import { runDeviceUserAction, setDeviceController } from "../../lib/devices/store";
import { ControlPill } from "../desktop/ControlPill";
import { ActivityPulse } from "../ui/activity-pulse";
import { Button } from "../ui/button";
import { DeviceAgentOverlay } from "./DeviceAgentOverlay";
import { DeviceActionLog } from "./DeviceActionLog";
import { DevicePortForwards } from "./DevicePortForwards";
import type { ActionLogRow } from "./action-log.logic";
import { gestureSummary } from "./action-log.logic";
import {
  controllerPill,
  deviceFoldRequest,
  deviceKeyOf,
  deviceStreamUrls,
  deviceToolbarLayout,
  hostStreamCaps,
  inputTakesOver,
  nextRotation,
  railToolbarHeight,
  rotateControl,
  takeOverToast
} from "./device-panel.logic";
import { DeviceToolbar, type ToolbarFold, type ToolbarLayout } from "./DeviceToolbar";
import { androidFoldPose, requestAndroidFold, type AndroidFoldState } from "./fold";
import { uprightCanvas } from "./screenshot";
import { flatMediaRotation } from "./three/flat";
import { useDeviceStream, type DeviceButton, type DeviceOrientation } from "./stream";
import { directStreamUrls, routeLabel } from "./stream/routes";
import { displayedPoint } from "./stream/serveSimInput";
import type { DuoPose } from "./stream/types";
import { useStreamRoute } from "./stream/useStreamRoute";
import { androidFoldAngle } from "./three/DeviceAndroidFoldControls";
import { DeviceViewport, type DeviceViewportHandle, type DeviceViewUnavailable } from "./three/DeviceViewport";
import { resolveDeviceModelId } from "./three/model";
import { useDuoFold } from "./useDuoFold";

const BUTTON_WORDS: Record<DeviceButton, string> = { home: "Pressed Home", back: "Pressed Back", recents: "Opened the app switcher", power: "Pressed Power" };
const FOLD_WORDS: Record<DuoPose, string> = {
  closed: "Folded the device",
  book: "Folded the device half open",
  open: "Unfolded the device",
  laptop: "Stood the device like a laptop",
  tent: "Stood the device like a tent"
};
const NOT_READY = "Waiting for the device's input to connect";
/** A direct route that shows no video this long is left for the next route. */
const DIRECT_CONNECT_TIMEOUT_MS = 15_000;

/** Above the device: who drives it, and the handoff button. */
export function ControllerPill(props: { lease: DeviceLeaseSummary; agentName: string; busy: boolean; onChange: (controller: DeviceController) => void }) {
  const pill = controllerPill(props.lease, props.agentName);
  if (!pill) return null;
  return (
    <ControlPill
      tone={pill.tone}
      text={pill.text}
      action={{ label: pill.action.label }}
      busy={props.busy}
      controller={props.lease.controller ?? undefined}
      onAction={() => props.onChange(pill.action.controller)}
    />
  );
}

/** A short line over the device's screen. */
const OVER_SCREEN = "z-20 rounded-lg border border-neutral-800 bg-neutral-900 text-xs text-neutral-200 shadow-lg";

/** A viewport short and wide enough to put the controls beside the device (not a phone upright with its keyboard up). */
const BESIDE = "(max-height: 500px) and (min-width: 560px)";

export interface DeviceLiveViewProps {
  api: ApiClient | null;
  lease: DeviceLeaseSummary;
  name: string;
  agentName: string;
  /** The visible chat (screenshots land in its composer). */
  sessionId: string;
  layout: ToolbarLayout;
  actions: readonly DeviceActionEntry[];
  logRows: readonly ActionLogRow[];
  logOpen: boolean;
  onToggleLog: () => void;
  logLoading: boolean;
  logError: string | null;
  onRelease: (shutdown: boolean) => void;
  releasing: boolean;
  /** A short-lived notice in the panel ("Copied", errors). */
  onNotice: (text: string, tone?: "info" | "danger") => void;
}

export function DeviceLiveView(props: DeviceLiveViewProps): React.ReactElement {
  const { lease, api } = props;
  const docVisible = useDocumentVisible();
  const daemonUrls = React.useMemo(() => (api ? deviceStreamUrls(api, lease) : null), [api, lease.hostId, lease.stream?.kind, lease.stream?.deviceParam]);
  // Straight from the owner's machine when this client reaches it, else through the daemon.
  const streamRoute = useStreamRoute({ api, hostId: lease.hostId, deviceParam: lease.stream?.deviceParam ?? null, enabled: docVisible && daemonUrls !== null });
  const route = streamRoute.route;
  const urls = React.useMemo(() => {
    if (!route || !lease.stream) return null;
    if (route.kind === "daemon") return daemonUrls;
    const direct = directStreamUrls(route, lease.stream);
    return direct ? { ...direct, headers: {} } : daemonUrls;
  }, [route, daemonUrls, lease.stream?.kind, lease.stream?.deviceParam]);
  const direct = route !== null && route.kind !== "daemon" && urls !== daemonUrls;
  // Retry: one render with the stream off, then on again (a fresh connection).
  const [restarting, setRestarting] = React.useState(false);
  React.useEffect(() => {
    if (restarting) setRestarting(false);
  }, [restarting]);
  const viewport = React.useRef<DeviceViewportHandle>(null);
  const streamUrls = React.useMemo(
    () => ({
      video: urls?.video ?? "",
      ...(urls?.input ? { input: urls.input } : {}),
      ...(urls?.screenshot ? { screenshot: urls.screenshot } : {}),
      headers: urls?.headers ?? {},
      // A direct route's ticket, read at each connect (renewals never reconnect).
      ...(direct ? { query: () => ({ [DEVICE_STREAM_TICKET_PARAM]: streamRoute.ticket() }) } : {})
    }),
    [urls, direct, streamRoute.ticket]
  );
  // iOS: H.264 (and with it the 3D view) only where the host says its encoder works (physical Macs).
  const h264 = hostStreamCaps(useDeviceHosts(), lease.hostId).h264;
  const hostCaps = React.useMemo(() => ({ h264 }), [h264]);
  const stream = useDeviceStream({
    platform: lease.platform,
    urls: streamUrls,
    hostCaps,
    enabled: docVisible && urls !== null && !restarting,
    onFrame: () => viewport.current?.notifyFrame()
  });
  // A direct route whose stream fails (or never connects) is left for the next one; the daemon's retries itself.
  const reportRouteFailure = streamRoute.reportFailure;
  const streamFailure = stream.state === "error" && (stream.error?.code === "network" || stream.error?.code === "http" || stream.error?.code === "unauthorized");
  React.useEffect(() => {
    if (!direct) return;
    if (streamFailure) {
      reportRouteFailure();
      return;
    }
    if (stream.state !== "connecting") return;
    const timer = setTimeout(reportRouteFailure, DIRECT_CONNECT_TIMEOUT_MS);
    return () => clearTimeout(timer);
  }, [direct, route?.url, stream.state, streamFailure, reportRouteFailure]);

  // --- View mode (per device model, persisted) ---------------------------------------------
  const viewKey = deviceViewKey(lease);
  const [prefs, setPrefs] = React.useState<DeviceViewPrefs>(() => readDeviceViewPrefs(viewKey));
  React.useEffect(() => setPrefs(readDeviceViewPrefs(viewKey)), [viewKey]);
  const mode = effectiveDeviceViewMode(prefs, stream.transport);
  const [unavailable, setUnavailable] = React.useState<DeviceViewUnavailable | null>(null);
  const setMode = (next: "3d" | "flat") => {
    const value = { mode: next };
    setPrefs(value);
    writeDeviceViewPrefs(viewKey, value);
    if (next === "3d") setUnavailable(null);
  };

  // --- Control handoff ---------------------------------------------------------------------
  const [controllerBusy, setControllerBusy] = React.useState(false);
  const [toast, setToast] = React.useState<string | null>(null);
  const tookOver = React.useRef(false);
  React.useEffect(() => {
    if (lease.controller === "agent") tookOver.current = false;
  }, [lease.controller]);
  React.useEffect(() => {
    if (!toast) return;
    const timer = setTimeout(() => setToast(null), 4500);
    return () => clearTimeout(timer);
  }, [toast]);
  const changeController = React.useCallback(
    (controller: DeviceController, why: "button" | "input") => {
      if (!api || controllerBusy) return;
      setControllerBusy(true);
      void setDeviceController(api, lease.id, controller)
        .then(() => {
          logLocalDeviceAction(lease.id, controller === "user" ? "Took control" : `Gave control back to ${props.agentName}`);
          if (why === "input") setToast(takeOverToast(props.agentName));
          else setToast(null);
        })
        .catch((err) => props.onNotice(errorText(err), "danger"))
        .finally(() => setControllerBusy(false));
    },
    [api, controllerBusy, lease.id, props.agentName, props.onNotice]
  );
  /** Any input: the first one on an agent-driven device takes over. */
  const noteInput = React.useCallback(() => {
    if (!inputTakesOver(lease) || tookOver.current) return;
    tookOver.current = true;
    changeController("user", "input");
  }, [lease, changeController]);

  // --- Touch -------------------------------------------------------------------------------
  const gesture = React.useRef<{ x: number; y: number; at: number } | null>(null);
  const noteTouch = React.useCallback(
    (phase: "begin" | "move" | "end", x: number, y: number) => {
      if (phase === "begin") {
        noteInput();
        gesture.current = { x, y, at: Date.now() };
      } else if (phase === "end" && gesture.current) {
        const start = gesture.current;
        gesture.current = null;
        logLocalDeviceAction(lease.id, gestureSummary(start, { x, y }, Date.now() - start.at));
      }
    },
    [noteInput, lease.id]
  );
  const onTouch = React.useCallback(
    (phase: "begin" | "move" | "end", x: number, y: number) => {
      stream.sendTouch(phase, x, y);
      noteTouch(phase, x, y);
    },
    [stream.sendTouch, noteTouch]
  );

  // --- Keyboard ----------------------------------------------------------------------------
  const rootRef = React.useRef<HTMLDivElement | null>(null);
  const hiddenInput = React.useRef<HTMLInputElement | null>(null);
  const [focused, setFocused] = React.useState(false);
  const typedRun = React.useRef<{ count: number; timer: ReturnType<typeof setTimeout> | null }>({ count: 0, timer: null });
  const noteTyping = (chars: number) => {
    const run = typedRun.current;
    run.count += chars;
    if (run.timer) clearTimeout(run.timer);
    run.timer = setTimeout(() => {
      logLocalDeviceAction(lease.id, `Typed ${run.count} character${run.count === 1 ? "" : "s"}`);
      run.count = 0;
      run.timer = null;
    }, 1200);
  };
  React.useEffect(
    () => () => {
      if (typedRun.current.timer) clearTimeout(typedRun.current.timer);
    },
    []
  );
  const onKey = (event: React.KeyboardEvent, phase: "down" | "up") => {
    if (isComposingKey(event)) return;
    // Keys typed into the menus or buttons stay theirs.
    const target = event.target as HTMLElement;
    if (target !== rootRef.current && target !== hiddenInput.current) return;
    // The phone keyboard's text arrives as `beforeinput`; only its non-text keys come here.
    if (target === hiddenInput.current && (event.key.length === 1 || event.key === "Backspace" || event.key === "Unidentified")) return;
    // Paste is the browser's: it fires `paste`.
    if (phase === "down" && (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "v") return;
    if (!stream.inputReady) return;
    if (phase === "down") noteInput();
    if (stream.sendKey(event, phase)) {
      event.preventDefault();
      event.stopPropagation();
      if (phase === "down" && event.key.length === 1) noteTyping(1);
    }
  };
  React.useEffect(() => {
    const input = hiddenInput.current;
    if (!input) return;
    const type = (text: string | null) => {
      if (!text) return;
      noteInput();
      stream.sendText(text);
      noteTyping(text.length);
    };
    const onBeforeInput = (event: InputEvent) => {
      // While a keyboard composes, each event carries the whole word so far: `compositionend` has the text.
      if (event.isComposing) return;
      if (event.inputType === "insertText" || event.inputType === "insertReplacementText") {
        type(event.data);
        event.preventDefault();
      } else if (event.inputType === "deleteContentBackward") {
        stream.sendKey({ key: "Backspace", code: "Backspace" }, "down");
        stream.sendKey({ key: "Backspace", code: "Backspace" }, "up");
        event.preventDefault();
      } else if (event.inputType === "insertLineBreak" || event.inputType === "insertParagraph") {
        stream.sendKey({ key: "Enter", code: "Enter" }, "down");
        stream.sendKey({ key: "Enter", code: "Enter" }, "up");
        event.preventDefault();
      }
    };
    const onCompositionEnd = (event: CompositionEvent) => {
      type(event.data);
      input.value = "";
    };
    input.addEventListener("beforeinput", onBeforeInput);
    input.addEventListener("compositionend", onCompositionEnd);
    return () => {
      input.removeEventListener("beforeinput", onBeforeInput);
      input.removeEventListener("compositionend", onCompositionEnd);
    };
  });
  const onPaste = (event: React.ClipboardEvent) => {
    const target = event.target as HTMLElement;
    if (target !== rootRef.current && target !== hiddenInput.current) return;
    const text = event.clipboardData.getData("text/plain");
    if (!text) return;
    event.preventDefault();
    noteInput();
    const { sent, problem } = stream.sendText(text);
    if (sent > 0) logLocalDeviceAction(lease.id, `Pasted ${sent} character${sent === 1 ? "" : "s"}`);
    if (problem) props.onNotice(problem, "danger");
    else if (sent === 0) props.onNotice("The device isn't taking input yet.", "danger");
  };
  const toggleKeyboard = () => {
    const touch = typeof matchMedia === "function" && matchMedia("(pointer: coarse)").matches;
    if (focused) {
      (document.activeElement as HTMLElement | null)?.blur();
      return;
    }
    (touch ? hiddenInput.current : rootRef.current)?.focus();
  };

  // --- Buttons, rotation, screenshot ----------------------------------------------------------
  const pressButton = (button: DeviceButton) => {
    noteInput();
    if (stream.sendButton(button)) logLocalDeviceAction(lease.id, BUTTON_WORDS[button]);
    else props.onNotice("The device isn't taking input yet.", "danger");
  };
  const orientation: DeviceOrientation = stream.screenConfig?.orientation ?? "portrait";
  // The daemon's user actions (not hub input): it hands control to the user and logs them as theirs.
  const [pending, setPending] = React.useState<"rotate" | "restart_app" | null>(null);
  const userAction = (kind: "rotate" | "restart_app") => {
    if (!api || pending) return;
    if (inputTakesOver(lease) && !tookOver.current) {
      tookOver.current = true;
      setToast(takeOverToast(props.agentName));
    }
    setPending(kind);
    runDeviceUserAction(api, lease.id, kind === "rotate" ? { kind, orientation: nextRotation(orientation) } : { kind })
      .then(({ entry }) => {
        if (kind === "restart_app") props.onNotice(entry.summary);
      })
      .catch((err) => props.onNotice(errorText(err), "danger"))
      .finally(() => setPending(null));
  };
  /** Where the last turn left the device: an app that keeps its orientation reports no change. */
  const turned = React.useRef(orientation);
  React.useEffect(() => {
    turned.current = orientation;
  }, [orientation]);
  const rotate = () => {
    // Android emulators turn through their accelerometer (the daemon), so the captured video turns too.
    if (lease.platform === "android") {
      userAction("rotate");
      return;
    }
    noteInput();
    const next: DeviceOrientation = nextRotation(turned.current) === "landscape" ? "landscape_left" : "portrait";
    if (stream.sendOrientation(next)) {
      turned.current = next;
      logLocalDeviceAction(lease.id, next === "portrait" ? "Rotated to portrait" : "Rotated to landscape");
    }
  };
  const [shooting, setShooting] = React.useState(false);
  const screenshot = async (download: boolean) => {
    const canvas = stream.canvas;
    if (!canvas || canvas.width === 0) return;
    setShooting(true);
    try {
      // serve-sim's frames stay portrait while iOS is in landscape: turn the capture upright.
      const frame = uprightCanvas(canvas, flatMediaRotation(lease.platform, { width: canvas.width, height: canvas.height }, orientation));
      const blob = await new Promise<Blob | null>((resolve) => frame.toBlob(resolve, "image/png"));
      if (!blob) throw new Error("The frame could not be captured.");
      const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
      const name = `${(props.name || "device").replace(/[^\w.-]+/g, "-")}-${stamp}.png`;
      if (download || !api) {
        const url = URL.createObjectURL(blob);
        const link = document.createElement("a");
        link.href = url;
        link.download = name;
        link.click();
        setTimeout(() => URL.revokeObjectURL(url), 10_000);
        logLocalDeviceAction(lease.id, "Downloaded a screenshot");
        return;
      }
      const uploaded = await api.uploadSessionFile(props.sessionId, { name, type: "image/png" }, blob, () => {});
      deliverToComposerDraft(props.sessionId, { text: "", attachments: [attachmentRefFromUpload(uploaded, { name, type: "image/png" })] });
      logLocalDeviceAction(lease.id, "Added a screenshot to the message");
      props.onNotice("Screenshot added to your message");
    } catch (err) {
      logLocalDeviceAction(lease.id, "Screenshot", { ok: false, error: errorText(err) });
      props.onNotice(errorText(err), "danger");
    } finally {
      setShooting(false);
    }
  };

  // --- Fold ----------------------------------------------------------------------------------
  const profile = DEVICE_PROFILES.find((entry) => entry.id === lease.profile);
  const foldable = lease.platform === "android" && profile?.formFactor === "foldable";
  const foldTarget = React.useMemo(
    () => (api && foldable ? deviceFoldRequest(api, lease) : null),
    [api, foldable, lease.hostId, lease.stream?.kind, lease.stream?.deviceParam]
  );
  const [fold, setFold] = React.useState<AndroidFoldState | null>(null);
  const [foldPending, setFoldPending] = React.useState(false);
  const [foldError, setFoldError] = React.useState<string | null>(null);
  React.useEffect(() => {
    if (!foldTarget) return;
    const abort = new AbortController();
    requestAndroidFold(foldTarget, undefined, abort.signal).then(setFold, (err) => {
      if (!abort.signal.aborted) setFoldError(errorText(err));
    });
    return () => abort.abort();
  }, [foldTarget]);
  const changeFold = (pose: DuoPose) => {
    if (!foldTarget) return;
    const posture = pose === "closed" ? "closed" : "opened";
    noteInput();
    setFoldPending(true);
    setFoldError(null);
    requestAndroidFold(foldTarget, posture)
      .then((state) => {
        setFold(state);
        logLocalDeviceAction(lease.id, FOLD_WORDS[pose]);
      })
      .catch((err) => setFoldError(errorText(err)))
      .finally(() => setFoldPending(false));
  };
  const viewMode = unavailable ? "flat" : mode;
  const isDuo = resolveDeviceModelId(lease.platform, lease.name, lease.profile) === "iphone-duo";
  const duo = useDuoFold({
    stream,
    in3d: viewMode === "3d",
    onInput: noteInput,
    onTouch: (phase, x, y) => {
      stream.sendRawTouch(phase, x, y);
      const seen = displayedPoint(stream.screenConfig, x, y);
      noteTouch(phase, seen.x, seen.y);
    },
    onFolded: (pose) => logLocalDeviceAction(lease.id, FOLD_WORDS[pose]),
    notReady: NOT_READY
  });
  // The agent's points are on the display that is lit now; the lease keeps the size it booted with.
  const litScale = lease.screen?.scale ?? 3;
  const overlayScreen =
    isDuo && stream.screenConfig ? { width: stream.screenConfig.width / litScale, height: stream.screenConfig.height / litScale } : lease.screen;
  const toolbarFold: ToolbarFold | null = isDuo
    ? duo.toolbar
    : foldable
      ? {
          poses: ["closed", "open"],
          pose: androidFoldPose(fold?.posture ?? null),
          enabled: Boolean(foldTarget) && (fold?.supported ?? true) && !foldPending,
          reason: foldPending ? "Folding…" : foldError,
          error: foldError,
          onChange: changeFold
        }
      : null;

  // --- Derived ------------------------------------------------------------------------------
  const live = stream.state === "live" || stream.state === "stalled";
  const inputControl = { enabled: stream.inputReady, reason: stream.inputReady ? null : NOT_READY };
  const inputBlocked = stream.screenConfig?.inputUnavailable === true;

  // The room for the device and its toolbar (above the activity drawer): a rail taller than it becomes the bar.
  const areaRef = React.useRef<HTMLDivElement | null>(null);
  const [areaHeight, setAreaHeight] = React.useState<number | null>(null);
  React.useLayoutEffect(() => {
    const node = areaRef.current;
    if (!node) return;
    setAreaHeight(node.clientHeight);
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => setAreaHeight(node.clientHeight));
    observer.observe(node);
    return () => observer.disconnect();
  }, []);
  // On a landscape phone everything stacked would leave the device a stamp: it takes the height, the rest sits beside it.
  const beside = useMediaQuery(BESIDE);
  const layout = beside ? "bar" : deviceToolbarLayout(props.layout, areaHeight, railToolbarHeight({ platform: lease.platform, foldButtons: toolbarFold?.poses.length ?? 0, foldError: Boolean(toolbarFold?.error) }));

  const toolbar = (
    <DeviceToolbar
      layout={layout}
      platform={lease.platform}
      input={inputControl}
      onButton={pressButton}
      rotate={{ ...rotateControl(lease.platform, { inputReady: stream.inputReady, live, pending: pending === "rotate" }), onRotate: rotate }}
      screenshot={{ enabled: live && !shooting, reason: shooting ? "Taking a screenshot…" : "Waiting for video", pending: shooting, onShot: (download) => void screenshot(download) }}
      keyboard={{ enabled: stream.inputReady, reason: NOT_READY, active: focused, onToggle: toggleKeyboard }}
      view={{
        mode: viewMode,
        unavailable: unavailable?.message ?? null,
        onMode: setMode,
        onReset: () => viewport.current?.resetView()
      }}
      {...(toolbarFold ? { fold: toolbarFold } : {})}
      more={{
        releasing: props.releasing,
        restarting: pending === "restart_app",
        onRestartApp: () => userAction("restart_app"),
        onRelease: () => props.onRelease(false),
        onPowerOff: () => props.onRelease(true),
        onCopyKey: () => {
          void copyText(deviceKeyOf(lease)).then((ok) => props.onNotice(ok ? "Device key copied" : "Couldn't copy the device key", ok ? "info" : "danger"));
        }
      }}
    />
  );

  const header = (
    <div className="flex min-h-9 shrink-0 items-center justify-between gap-3 px-2 pt-2">
      <ControllerPill lease={lease} agentName={props.agentName} busy={controllerBusy} onChange={(controller) => changeController(controller, "button")} />
      {live && route ? (
        <span
          className="shrink-0 pr-1 text-micro text-neutral-500"
          data-stream-route={route.kind}
          title={direct ? "The video comes straight from the machine." : "The video comes through the Orquester server."}
        >
          {routeLabel(direct ? route : { kind: "daemon", url: "" })}
        </span>
      ) : null}
    </div>
  );
  const drawers = (
    <>
      <DevicePortForwards api={props.api} lease={lease} onNotice={props.onNotice} />
      <DeviceActionLog
        rows={props.logRows}
        open={props.logOpen}
        onToggle={props.onToggleLog}
        loading={props.logLoading}
        error={props.logError}
        {...(props.layout === "bar" ? { maxHeight: 220 } : {})}
      />
    </>
  );

  return (
    <div
      ref={rootRef}
      data-device-view=""
      tabIndex={0}
      aria-label={`${props.name}. Keys and paste go to the device while it has focus.`}
      className={cn("group/device relative flex min-h-0 flex-1 outline-none", beside ? "flex-row" : "flex-col")}
      onKeyDown={(event) => onKey(event, "down")}
      onKeyUp={(event) => onKey(event, "up")}
      onPaste={onPaste}
      onFocus={() => setFocused(rootRef.current?.contains(document.activeElement) === true && (document.activeElement === rootRef.current || document.activeElement === hiddenInput.current))}
      onBlur={(event) => {
        const next = event.relatedTarget as Node | null;
        if (next !== rootRef.current && next !== hiddenInput.current) {
          setFocused(false);
          viewport.current?.cancelInput();
          stream.releaseKeys();
        }
      }}
    >
      {beside ? null : header}
      <div ref={areaRef} className="flex min-h-0 min-w-0 flex-1 flex-col">
        <div className="relative flex min-h-0 flex-1">
          <div
            className={cn(
              "relative m-2 min-h-0 min-w-0 flex-1 rounded-2xl transition-shadow motion-reduce:transition-none",
              focused && "ring-1 ring-accent/60"
            )}
          >
            <DeviceViewport
              ref={viewport}
              source={stream.canvas}
              platform={lease.platform}
              deviceName={lease.name}
              profileName={lease.profile}
              screen={stream.screenConfig}
              orientation={orientation}
              mode={mode}
              onTouch={onTouch}
              onModeUnavailable={setUnavailable}
              foldAngle={foldable ? androidFoldAngle(fold?.posture ?? null, fold?.hingeAngle ?? null) : null}
              {...(isDuo ? { duo: duo.binding } : {})}
            />
            <DeviceAgentOverlay
              entries={props.actions}
              screen={overlayScreen}
              orientation={orientation}
              project={(x, y) => viewport.current?.projectPoint(x, y) ?? null}
              active={live}
            />
            {!live ? (
              <div className="absolute inset-0 z-20 flex flex-col items-center justify-center text-center" aria-live="polite">
                {stream.state === "error" ? (
                  <div className={cn(OVER_SCREEN, "mx-6 flex max-w-xs flex-col items-center gap-3 px-5 py-4 animate-fade-in motion-reduce:animate-none")}>
                    <VideoOff size={20} strokeWidth={1.6} aria-hidden className="text-danger" />
                    <div>
                      <p className="text-ui font-medium text-neutral-100">No video from the device</p>
                      <p className="mt-0.5 text-neutral-400 [overflow-wrap:anywhere]">{stream.error?.message ?? "The video stopped."}</p>
                    </div>
                    <Button size="sm" variant="secondary" onClick={() => setRestarting(true)}>
                      <RefreshCw size={14} aria-hidden />
                      Retry
                    </Button>
                  </div>
                ) : (
                  <div className={cn(OVER_SCREEN, "inline-flex items-center gap-2 px-3 py-2")}>
                    {docVisible ? <ActivityPulse size={11} /> : null}
                    {docVisible ? "Connecting the video" : "Paused while the page is hidden"}
                  </div>
                )}
              </div>
            ) : null}
            {stream.state === "stalled" ? (
              <div className={cn(OVER_SCREEN, "absolute left-1/2 top-2 flex w-max max-w-[90%] -translate-x-1/2 items-center gap-2 px-3 py-1.5")}>
                <ActivityPulse size={11} />
                Waiting for the device's video
              </div>
            ) : null}
            {inputBlocked ? (
              <div
                className={cn(OVER_SCREEN, "absolute left-1/2 top-2 w-max max-w-[90%] -translate-x-1/2 px-3 py-1.5 text-warn")}
                title="Another viewer holds this simulator's input"
              >
                Another viewer holds this simulator's input
              </div>
            ) : null}
            {toast ? (
              <div
                className={cn(OVER_SCREEN, "absolute bottom-3 left-1/2 flex w-max max-w-[90%] -translate-x-1/2 items-center gap-2 py-1 pl-3 pr-1 animate-fade-in motion-reduce:animate-none")}
                role="status"
              >
                <Hand size={14} aria-hidden className="shrink-0 text-neutral-400" />
                <span className="min-w-0 [overflow-wrap:anywhere]">{toast}</span>
                <Button size="sm" variant="secondary" onClick={() => changeController("agent", "button")} onPointerDown={(event) => event.preventDefault()}>
                  Give back
                </Button>
              </div>
            ) : focused && live ? (
              <div className={cn(OVER_SCREEN, "pointer-events-none absolute bottom-3 left-1/2 w-max max-w-[90%] -translate-x-1/2 truncate px-3 py-1.5 text-neutral-300")}>
                Typing goes to {props.name}
              </div>
            ) : null}
          </div>
          {layout === "rail" ? <div className="flex shrink-0 flex-col justify-center py-2 pr-2">{toolbar}</div> : null}
        </div>
        {layout === "bar" && !beside ? <div className="shrink-0 px-2 pb-2">{toolbar}</div> : null}
      </div>
      {beside ? (
        <div className="flex w-[clamp(13rem,44%,22.5rem)] shrink-0 flex-col overflow-y-auto overscroll-contain">
          {header}
          <div className="shrink-0 px-2 py-2">{toolbar}</div>
          <div className="min-h-0 flex-1" />
          {drawers}
        </div>
      ) : (
        drawers
      )}
      {/* An on-screen 1×1 input for phone keyboards (iOS raises none for an off-screen field); 16px so iOS doesn't zoom. */}
      <input
        ref={hiddenInput}
        aria-label={`Type on ${props.name}`}
        className="pointer-events-none absolute bottom-0 left-0 h-px w-px opacity-0"
        style={{ fontSize: 16 }}
        autoCapitalize="off"
        autoCorrect="off"
        autoComplete="off"
        spellCheck={false}
        onFocus={() => setFocused(true)}
      />
    </div>
  );
}
