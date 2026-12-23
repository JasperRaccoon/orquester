/**
 * The agent ↔ user handoff in a desktop tab (spec 2026-11-10 §3, R2.2–R2.4):
 *
 * - {@link useDesktopHandoff}: the desktop's control state and recent actions, the handoff calls,
 *   and the **implicit takeover** — the user's first pointer or key input in the view while an
 *   agent controls the desktop takes control once (`PUT control {controller: "user"}`) and raises a
 *   toast with **Give back**. Hardware keys, and mouse or pen presses and wheels over the display,
 *   are seen in the capture phase on the view, whatever renders the stream; touch, the key bar and
 *   the soft keyboard take over through `inputReachedDesktop` once they send something (a pinch or a pan
 *   while zoomed stays local, and so does a key bar's Fn or a modifier latch).
 * - {@link DesktopHandoffControls}: the toolbar's control pill, the Activity popover's button and
 *   the size-lock notice.
 * - {@link DesktopHandoffLayer}: over the stream — the agent overlay and the takeover toast.
 *
 * A desktop nobody automated (control `null`, no actions) renders none of it.
 */

import React from "react";
import { Hand, ListTree, Lock } from "lucide-react";

import type { DesktopActor, DesktopControl, DesktopController, DesktopSize, DesktopSummary } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { parseDesktopSummary } from "../../../lib/desktop-state";
import { desktopActionsStore, loadDesktopActionLog } from "../../../lib/desktops/actions-store";
import {
  desktopControlPill,
  desktopHasHandoff,
  EMPTY_DESKTOP_RING,
  implicitTakeover,
  liveDesktopActions,
  sizeLockNotice,
  takeoverToastText,
  unseenBadge,
  viewInputReachesDesktop,
  type DesktopActionRing
} from "../../../lib/desktops/handoff.logic";
import { useAppStore } from "../../../store/app";
import { Button } from "../../ui/button";
import { Dropdown } from "../../ui/dropdown";
import { ControlPill } from "../ControlPill";
import { ToolbarTrigger } from "../DesktopToolbar";
import { DesktopActionLogPanel } from "./DesktopActionLog";
import { DesktopAgentOverlay } from "./DesktopAgentOverlay";
import { canvasShowsWholeDisplay, clientToBox, mapDisplayPoint, unionRect, type Rect, type ViewPoint } from "./overlay.logic";

/** Elements whose input is not desktop input (the toolbar, this UI's own controls, local-only controls). */
const NOT_DESKTOP_INPUT = "[data-desktop-toolbar], [data-desktop-handoff]";
const TOAST_MS = 6000;

function errorText(err: unknown): string {
  const server = (err as { serverMessage?: unknown } | null)?.serverMessage;
  if (typeof server === "string" && server) return server;
  return err instanceof Error && err.message ? err.message : "The request failed.";
}

/** A desktop's recent actions (oldest first) and unseen count, as the store has them. */
export function useDesktopActionRing(desktopId: string): DesktopActionRing {
  return React.useSyncExternalStore(
    desktopActionsStore.subscribe,
    () => desktopActionsStore.getState().rings[desktopId] ?? EMPTY_DESKTOP_RING,
    () => EMPTY_DESKTOP_RING
  );
}

export interface DesktopToast {
  text: string;
  tone: "info" | "danger";
  /** Offer Give back (after a takeover). */
  giveBack: boolean;
}

export interface DesktopHandoff {
  desktop: DesktopSummary;
  control: DesktopControl | null;
  ring: DesktopActionRing;
  /** A handoff call is in flight. */
  busy: boolean;
  changeControl: (controller: DesktopController) => void;
  toast: DesktopToast | null;
  dismissToast: () => void;
  /** The view shows the stream (marks draw only then). */
  live: boolean;
  /** Input went to the desktop through the view's sink (touch, key bar, soft keyboard): the implicit takeover. */
  inputReachedDesktop: () => void;
}

/** The view's elements the implicit takeover listens on. */
export interface DesktopHandoffTargets {
  /** The view's root: hardware keys anywhere in it. */
  root: React.RefObject<HTMLElement | null>;
  /** The view's (untransformed) box and the stage inside it: what counts as "over the display". */
  viewport: React.RefObject<HTMLElement | null>;
  stage: React.RefObject<HTMLElement | null>;
}

/**
 * The handoff state and calls for one desktop view, and the implicit takeover on `targets`.
 * `live`: the stream is connected, so input reaches the desktop.
 */
export function useDesktopHandoff(targets: DesktopHandoffTargets, desktop: DesktopSummary, live: boolean): DesktopHandoff {
  const api = useAppStore((s) => s.api);
  const upsertDesktop = useAppStore((s) => s.upsertDesktop);
  const control = desktop.control ?? null;
  const ring = useDesktopActionRing(desktop.id);
  const [busy, setBusy] = React.useState(false);
  const [toast, setToast] = React.useState<DesktopToast | null>(null);
  const busyRef = React.useRef(false);

  // The daemon's log, once per desktop and event stream, so a desktop agents used shows its Activity.
  const epoch = React.useSyncExternalStore(desktopActionsStore.subscribe, () => desktopActionsStore.getState().epoch, () => 0);
  React.useEffect(() => {
    if (!api || !live) return;
    loadDesktopActionLog(api, desktop.id).catch(() => undefined);
  }, [api, desktop.id, live, epoch]);

  /** Settles `true` once the daemon applied the change, `false` when it failed or did not run (busy). */
  const apply = React.useCallback(
    (controller: DesktopController, why: "button" | "input", from: DesktopActor | undefined): Promise<boolean> => {
      if (!api || busyRef.current) return Promise.resolve(false);
      busyRef.current = true;
      setBusy(true);
      return api
        .setDesktopControl(desktop.id, controller)
        .then((summary) => {
          const parsed = parseDesktopSummary(summary);
          if (parsed) upsertDesktop(parsed);
          setToast(why === "input" ? { text: takeoverToastText(from), tone: "info", giveBack: true } : null);
          return true;
        })
        .catch((err: unknown) => {
          setToast({ text: errorText(err), tone: "danger", giveBack: false });
          return false;
        })
        .finally(() => {
          busyRef.current = false;
          setBusy(false);
        });
    },
    [api, desktop.id, upsertDesktop]
  );

  const changeControl = React.useCallback(
    (controller: DesktopController) => void apply(controller, "button", desktop.control?.actor),
    [apply, desktop.control?.actor]
  );

  // --- Implicit takeover ---------------------------------------------------------------------
  const latest = React.useRef({ control, live, apply });
  latest.current = { control, live, apply };
  const [takeover] = React.useState(() => implicitTakeover((now) => latest.current.apply("user", "input", now.actor)));
  const inputReachedDesktop = React.useCallback(() => {
    if (latest.current.live) takeover(latest.current.control);
  }, [takeover]);
  const { root: rootRef, viewport: viewportRef, stage: stageRef } = targets;
  React.useEffect(() => {
    const root = rootRef.current;
    if (!root) return;
    const onInput = (event: Event) => {
      const target = event.target instanceof Element ? event.target : null;
      const viewport = viewportRef.current;
      const reaches = viewInputReachesDesktop({
        kind: event.type === "keydown" || event.type === "wheel" ? event.type : "pointerdown",
        pointerType: (event as Partial<PointerEvent>).pointerType,
        repeat: (event as Partial<KeyboardEvent>).repeat,
        onDisplay: target !== null && (target === viewport || stageRef.current?.contains(target) === true),
        local: target?.closest(NOT_DESKTOP_INPUT) != null
      });
      if (reaches) inputReachedDesktop();
    };
    root.addEventListener("pointerdown", onInput, true);
    root.addEventListener("wheel", onInput, { capture: true, passive: true });
    root.addEventListener("keydown", onInput, true);
    return () => {
      root.removeEventListener("pointerdown", onInput, true);
      root.removeEventListener("wheel", onInput, true);
      root.removeEventListener("keydown", onInput, true);
    };
  }, [rootRef, viewportRef, stageRef, inputReachedDesktop]);

  // The toast lasts a while, and never past the user's control.
  React.useEffect(() => {
    if (!toast) return;
    const timer = setTimeout(() => setToast(null), TOAST_MS);
    return () => clearTimeout(timer);
  }, [toast]);
  React.useEffect(() => {
    if (control?.controller !== "user") setToast((current) => (current?.giveBack ? null : current));
  }, [control?.controller]);

  const dismissToast = React.useCallback(() => setToast(null), []);
  return { desktop, control, ring, busy, changeControl, toast, dismissToast, live, inputReachedDesktop };
}

// ---------------------------------------------------------------------------
// Toolbar
// ---------------------------------------------------------------------------

function HandoffPill({ handoff, fill = false }: { handoff: DesktopHandoff; fill?: boolean }) {
  const pill = desktopControlPill(handoff.control);
  if (!pill) return null;
  return (
    <ControlPill
      tone={pill.tone}
      text={pill.text}
      action={pill.action}
      busy={handoff.busy}
      fill={fill}
      onAction={() => handoff.changeControl(pill.action.controller)}
    />
  );
}

function ActivityButton({ handoff }: { handoff: DesktopHandoff }) {
  const badge = unseenBadge(handoff.ring.unseen);
  const label = badge ? `Agent activity, ${handoff.ring.unseen} new` : "Agent activity";
  return (
    <Dropdown
      role="dialog"
      ariaLabel="Agent activity on this desktop"
      align="right"
      width="w-[22rem]"
      focusOnOpen
      triggerClassName="shrink-0 rounded-md focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
      trigger={
        <ToolbarTrigger label={label}>
          <ListTree size={15} />
          {badge ? (
            <span className="absolute right-0 top-0 flex h-3.5 min-w-3.5 items-center justify-center rounded-full bg-neutral-200 px-[3px] text-micro font-medium leading-none text-neutral-950 tabular-nums">
              {badge}
            </span>
          ) : null}
        </ToolbarTrigger>
      }
    >
      <DesktopActionLogPanel desktopId={handoff.desktop.id} entries={handoff.ring.entries} loaded={handoff.ring.loaded} />
    </Dropdown>
  );
}

/** The agent set the display's size and keeps it: a lock beside the View menu, its reason a click (or a hover) away. */
function SizeLock({ handoff }: { handoff: DesktopHandoff }) {
  const notice = sizeLockNotice(handoff.control);
  if (!notice) return null;
  return (
    <Dropdown
      role="dialog"
      ariaLabel="Display size locked"
      align="right"
      width="w-64"
      triggerClassName="shrink-0 rounded-md focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
      trigger={
        <ToolbarTrigger label={notice} className="text-neutral-500">
          <Lock size={14} aria-hidden />
        </ToolbarTrigger>
      }
    >
      <div className="p-2 text-xs">
        <p className="font-medium text-neutral-200">{notice}</p>
        <p className="mt-1 text-neutral-400">The display keeps the size the agent works in. Take over to fit it to this tab again.</p>
      </div>
    </Dropdown>
  );
}

/** The toolbar's handoff controls, shown only once someone controls the desktop or agents acted on it. */
export function DesktopHandoffControls({ handoff, narrow }: { handoff: DesktopHandoff; narrow: boolean }): React.ReactElement | null {
  if (!desktopHasHandoff(handoff.control, handoff.ring)) return null;
  if (narrow) {
    // A phone's bar is full: who controls the desktop gets a row of its own under it.
    return (
      <div
        className={cn(
          "flex shrink-0 items-center gap-0.5 border-b border-neutral-800/70 px-1.5 py-1",
          !handoff.control && "justify-end"
        )}
        data-desktop-toolbar=""
        data-desktop-handoff=""
      >
        <HandoffPill handoff={handoff} fill />
        <SizeLock handoff={handoff} />
        <ActivityButton handoff={handoff} />
      </div>
    );
  }
  return (
    <div className="mx-0.5 flex min-w-0 shrink items-center gap-0.5" data-desktop-handoff="">
      <HandoffPill handoff={handoff} />
      <ActivityButton handoff={handoff} />
      <SizeLock handoff={handoff} />
    </div>
  );
}

// ---------------------------------------------------------------------------
// Over the stream
// ---------------------------------------------------------------------------

function rectOf(element: Element): Rect {
  const { left, top, width, height } = element.getBoundingClientRect();
  return { left, top, width, height };
}

/**
 * A display point in `container`'s pixels, from the stream's on-screen surface inside `streamRoot`:
 * an element marked `data-desktop-surface`, else the canvases and videos there (a striped video is
 * their union). Null while it cannot be placed — no surface, or noVNC clipping the display.
 */
export function mapStreamPoint(streamRoot: Element | null, container: Element | null, display: DesktopSize, point: ViewPoint): ViewPoint | null {
  if (!streamRoot || !container) return null;
  const marked = streamRoot.querySelector("[data-desktop-surface]");
  let surface: Rect | null;
  if (marked) {
    surface = rectOf(marked);
  } else {
    const media = [...streamRoot.querySelectorAll("canvas, video")];
    const only = media.length === 1 ? media[0] : null;
    if (only instanceof HTMLCanvasElement && !canvasShowsWholeDisplay({ width: only.width, height: only.height }, display)) return null;
    surface = unionRect(media.map(rectOf));
  }
  return surface ? mapDisplayPoint(point, display, surface, rectOf(container)) : null;
}

function TakeoverToast({ handoff }: { handoff: DesktopHandoff }) {
  const { toast } = handoff;
  if (!toast) return null;
  return (
    <div
      className="pointer-events-auto absolute bottom-3 left-1/2 z-20 flex w-max max-w-[calc(100%-1.5rem)] -translate-x-1/2 items-center gap-2 rounded-lg border border-neutral-800 bg-neutral-900 py-1 pl-3 pr-1 text-xs text-neutral-200 shadow-lg animate-fade-in motion-reduce:animate-none"
      role="status"
      data-desktop-handoff=""
    >
      <Hand size={14} aria-hidden className={cn("shrink-0", toast.tone === "danger" ? "text-danger" : "text-neutral-400")} />
      <span className={cn("min-w-0 [overflow-wrap:anywhere]", toast.tone === "danger" && "text-danger")}>{toast.text}</span>
      {toast.giveBack ? (
        <Button size="sm" variant="secondary" disabled={handoff.busy} onClick={() => handoff.changeControl("agent")}>
          Give back
        </Button>
      ) : (
        <Button size="sm" variant="ghost" onClick={handoff.dismissToast}>
          Dismiss
        </Button>
      )}
    </div>
  );
}

/**
 * Over the stream (a sibling of its element, covering the same box): the agent's marks and the
 * takeover toast. Marks are placed with `displayToClient` (the stream client's, which knows its
 * pan and includes the local zoom); while it cannot place a point, from the surface rendered in
 * `streamRoot`. `display` is the display's size as the stream reports it.
 */
export function DesktopHandoffLayer({
  handoff,
  streamRoot,
  display,
  displayToClient
}: {
  handoff: DesktopHandoff;
  streamRoot: React.RefObject<HTMLElement | null>;
  display: DesktopSize;
  displayToClient: (x: number, y: number) => ViewPoint | null;
}): React.ReactElement {
  const box = React.useRef<HTMLDivElement | null>(null);
  const latest = React.useRef({ display, displayToClient });
  latest.current = { display, displayToClient };
  const mapPoint = React.useCallback(
    (x: number, y: number) => {
      const container = box.current;
      if (!container) return null;
      const onScreen = latest.current.displayToClient(x, y);
      if (onScreen) return clientToBox(onScreen, rectOf(container));
      return mapStreamPoint(streamRoot.current, container, latest.current.display, { x, y });
    },
    [streamRoot]
  );
  // History the log load brings never animates: only what arrived as events.
  const live = React.useMemo(() => liveDesktopActions(handoff.ring), [handoff.ring]);
  return (
    <div ref={box} className="pointer-events-none absolute inset-0 z-10">
      <DesktopAgentOverlay entries={live} mapPoint={mapPoint} active={handoff.live} />
      <TakeoverToast handoff={handoff} />
    </div>
  );
}
