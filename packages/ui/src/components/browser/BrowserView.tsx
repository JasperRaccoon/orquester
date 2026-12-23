import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowLeft, ArrowRight, Braces, Crosshair, Globe, Keyboard, Monitor, RotateCw, Server, ShieldAlert, Smartphone, TriangleAlert, X
} from "lucide-react";
import type { BrowserPickPayload, BrowserStateMessage, BrowserSummary } from "@orquester/api";
import { useAppStore } from "../../store/app";
import { useIsDesktop, useMediaQuery } from "../../hooks";
import { cn } from "../../lib/cn";
import { PANE_BAR_LINE } from "../files/pane-bar";
import { ScreenState } from "../desktop/ScreenState";
import { ActivityPulse, Button, IconButton, Input } from "../ui";
import { ResizeHandle } from "../ui/resize-handle";
import {
  DEVTOOLS_SPLIT_DEFAULT, DEVTOOLS_SPLIT_MAX, DEVTOOLS_SPLIT_MIN,
  clampDevtoolsSplit, loadDevtoolsSplit, persistDevtoolsSplit
} from "../../lib/panel-sizes";
import { PickComposeSheet } from "./PickComposeSheet";
import { unsandboxedTitle, vmDevtoolsNote, vmStartingText } from "./browser-tab.logic";

const VIEWPORT = { desktop: { w: 1280, h: 800 }, mobile: { w: 390, h: 844 } } as const;

/** A toolbar mode that is on now. */
const ON_CLASS = "bg-accent-solid/15 text-accent can-hover:enabled:hover:bg-accent-solid/25 can-hover:enabled:hover:text-accent";

/** CDP Input modifier bits: 1=Alt, 2=Ctrl, 4=Meta, 8=Shift. */
function modifiersOf(e: { altKey: boolean; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean }): number {
  return (e.altKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.metaKey ? 4 : 0) | (e.shiftKey ? 8 : 0);
}

export const BrowserView: React.FC<{ browser: BrowserSummary; active: boolean }> = ({ browser, active }) => {
  const api = useAppStore((s) => s.api);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const wrapRef = useRef<HTMLDivElement>(null);
  const hiddenInputRef = useRef<HTMLInputElement>(null);
  const [state, setState] = useState<BrowserStateMessage | null>(null);
  const [urlDraft, setUrlDraft] = useState(browser.url === "about:blank" ? "" : browser.url);
  // Read focus in the stream callback without resubscribing on focus changes.
  const urlFocusedRef = useRef(false);
  // Monotonic frame counters for latest-frame-wins: async JPEG decodes can
  // finish out of order, so an older frame must never paint over a newer one.
  const frameSeq = useRef(0);
  const lastDrawnSeq = useRef(0);
  const [suggestions, setSuggestions] = useState<string[]>([]);
  const [picking, setPicking] = useState(false);
  // Picks accumulate into one batch ("Pick another" re-arms) and send together.
  const [picks, setPicks] = useState<BrowserPickPayload[]>([]);
  const [zoom, setZoom] = useState({ scale: 1, tx: 0, ty: 0 });
  const gesture = useRef<{ dist: number; scale: number; tx: number; ty: number; cx: number; cy: number } | null>(null);
  const devtoolsUrl = useMemo(() => api?.buildDevtoolsUrl(browser.id) ?? null, [api, browser.id]);
  const [devtoolsOpen, setDevtoolsOpen] = useState(false);
  const [devtoolsSplit, setDevtoolsSplit] = useState<number>(loadDevtoolsSplit);
  const rowRef = useRef<HTMLDivElement>(null);

  // Default the embedded DevTools' remote screencast OFF: we already render the
  // page in the left pane, so DevTools' own screencast is a redundant second
  // view. The frontend reads its `screencastEnabled` setting from localStorage
  // (shared with the app — the iframe is same-origin, not sandboxed) on load;
  // seed it before the user opens DevTools. Set-if-unset so anyone who turns it
  // back on keeps their choice (DevTools then persists `true`).
  useEffect(() => {
    if (!devtoolsUrl) return;
    try {
      if (localStorage.getItem("screencastEnabled") === null) {
        localStorage.setItem("screencastEnabled", "false");
      }
    } catch {
      /* storage unavailable — DevTools just starts with its own default */
    }
  }, [devtoolsUrl]);

  const channel = useMemo(() => api?.browserChannel(), [api]);
  const isDesktop = useIsDesktop();
  // A soft keyboard is how text gets in: the phone layout, and any touch-first
  // device on the wide layout (a phone in landscape, a tablet).
  const coarse = useMediaQuery("(pointer: coarse)");
  const softKeyboard = !isDesktop || coarse;
  // Ref mirror so the subscribe effect's handlers see the current value
  // without resubscribing the stream on viewport-width changes.
  const softKeyboardRef = useRef(softKeyboard);
  softKeyboardRef.current = softKeyboard;
  // Mobile: DevTools takes the whole tab (a side split is hopeless on a phone
  // and DevTools' UI is dense). The screencast pauses while swapped — no
  // frames for a hidden canvas; re-subscribing re-primes on switch-back.
  const devtoolsFullscreen = !isDesktop && devtoolsOpen;
  const viewportMode = state?.viewportMode ?? browser.viewportMode;
  const vp = VIEWPORT[viewportMode];
  const failed = state?.status === "crashed" || state?.status === "error";
  /** A host tab still launching (a VM tab has its own, more detailed line). */
  const hostStarting = browser.status === "starting" && vmStartingText(browser) === null && !failed;
  /** Running on about:blank with nothing loading: the empty state's hint. */
  const blankPage =
    !hostStarting && !failed && browser.status !== "starting" && !state?.loading &&
    ["", "about:blank"].includes(state?.url ?? browser.url);
  // The toolbar's tapped-open explanation (the VM badge, the no-sandbox shield).
  const [notice, setNotice] = useState<"vm" | "sandbox" | null>(null);

  // Subscribe while active; the canvas keeps its last frame when hidden (grid
  // view shows it frozen). No replay semantic: resubscribe re-primes.
  useEffect(() => {
    if (!channel || !active || devtoolsFullscreen) return;
    const handle = channel.open(browser.id, {
      onFrame: (jpeg) => {
        const seq = ++frameSeq.current;
        void createImageBitmap(new Blob([jpeg], { type: "image/jpeg" })).then((bmp) => {
          // Drop a frame whose decode lost the race to a newer one, and read the
          // canvas fresh — it remounts as a new node after a crash → Relaunch.
          if (seq < lastDrawnSeq.current) { bmp.close(); return; }
          const canvas = canvasRef.current;
          const ctx = canvas?.getContext("2d");
          if (!canvas || !ctx) { bmp.close(); return; }
          if (canvas.width !== bmp.width || canvas.height !== bmp.height) {
            canvas.width = bmp.width;
            canvas.height = bmp.height;
          }
          ctx.drawImage(bmp, 0, 0);
          lastDrawnSeq.current = seq;
          bmp.close();
        });
      },
      onState: (s) => {
        setState(s);
        if (!urlFocusedRef.current) setUrlDraft(s.url === "about:blank" ? "" : s.url);
      },
      onPicked: (payload) => { setPicking(false); setPicks((prev) => [...prev, payload]); },
      // Auto keyboard on mobile, terminal-style: the remote page reports when
      // focus lands on a text-editable element (~1 RTT after the tap, inside
      // Android's transient-activation window) → raise the soft keyboard;
      // dismiss it when remote focus leaves. A mouse-driven desktop keeps its own focus flow
      // (blurring there would kill arrow-key scrolling on the canvas).
      onFocus: (editable) => {
        if (!softKeyboardRef.current) return;
        if (editable) hiddenInputRef.current?.focus({ preventScroll: true });
        else hiddenInputRef.current?.blur();
      },
      onEnd: () => {}
    });
    return () => handle.close();
  }, [channel, browser.id, active, devtoolsFullscreen]);

  // Client coords → server-viewport CSS pixels through letterbox scale + zoom.
  const toPage = useCallback((clientX: number, clientY: number) => {
    const canvas = canvasRef.current;
    if (!canvas) return null;
    const rect = canvas.getBoundingClientRect(); // includes the zoom transform
    // The canvas element box can be a different aspect than the raster: `h-full`
    // makes height definite while `max-w-full` clamps width, so `object-contain`
    // letterboxes the drawn image inside the box (common in mobile-portrait with
    // the wide desktop viewport). Map against the actual contained image rect, not
    // the full element box, or taps land on the wrong element. The zoom transform
    // scales box + letterbox uniformly, so ratios computed from the transformed
    // rect stay exact.
    const boxAspect = rect.width / rect.height;
    const imgAspect = vp.w / vp.h;
    let imgW = rect.width;
    let imgH = rect.height;
    let padX = 0;
    let padY = 0;
    if (boxAspect > imgAspect) {
      imgW = rect.height * imgAspect; // height-limited: pillarbox left/right
      padX = (rect.width - imgW) / 2;
    } else {
      imgH = rect.width / imgAspect; // width-limited: letterbox top/bottom
      padY = (rect.height - imgH) / 2;
    }
    const x = ((clientX - rect.left - padX) / imgW) * vp.w;
    const y = ((clientY - rect.top - padY) / imgH) * vp.h;
    if (x < 0 || y < 0 || x > vp.w || y > vp.h) return null;
    return { x: Math.round(x), y: Math.round(y) };
  }, [vp.w, vp.h]);

  const send = channel?.send.bind(channel);

  const onPointer = (kind: "move" | "down" | "up") => (e: React.PointerEvent) => {
    if (e.pointerType === "touch") return; // touch goes through onTouch* below
    const p = toPage(e.clientX, e.clientY);
    if (!p || !send) return;
    if (kind === "down") { canvasRef.current?.focus(); hiddenInputRef.current?.focus({ preventScroll: true }); }
    const button = e.button === 2 ? "right" : e.button === 1 ? "middle" : kind === "move" && e.buttons === 0 ? "none" : "left";
    send({ t: "pointer", id: browser.id, kind, x: p.x, y: p.y, button, modifiers: modifiersOf(e), clickCount: 1 });
  };

  const onWheel = (e: React.WheelEvent) => {
    const p = toPage(e.clientX, e.clientY);
    if (p && send) send({ t: "wheel", id: browser.id, x: p.x, y: p.y, dx: e.deltaX, dy: e.deltaY });
  };

  /** A touch on something drawn over the page (the pick sheet, a hint) is not the page's. */
  const overChrome = (e: React.TouchEvent) => (e.target as Element).closest("[data-browser-chrome]") !== null;

  // Touch: 1 finger → forwarded taps/drags; 2 fingers → client-side pinch/pan.
  const onTouchStart = (e: React.TouchEvent) => {
    if (overChrome(e)) return;
    if (e.touches.length === 2) {
      const [a, b] = [e.touches[0], e.touches[1]];
      gesture.current = {
        dist: Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY),
        scale: zoom.scale, tx: zoom.tx, ty: zoom.ty,
        cx: (a.clientX + b.clientX) / 2, cy: (a.clientY + b.clientY) / 2
      };
      return;
    }
    const t = e.touches[0];
    const p = t && toPage(t.clientX, t.clientY);
    if (p && send) send({ t: "touch", id: browser.id, kind: "start", points: [p] });
  };
  const onTouchMove = (e: React.TouchEvent) => {
    if (overChrome(e)) return;
    if (e.touches.length === 2 && gesture.current) {
      e.preventDefault();
      const [a, b] = [e.touches[0], e.touches[1]];
      const g = gesture.current;
      const scale = Math.min(4, Math.max(1, g.scale * (Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY) / g.dist)));
      const cx = (a.clientX + b.clientX) / 2, cy = (a.clientY + b.clientY) / 2;
      setZoom({ scale, tx: g.tx + cx - g.cx, ty: g.ty + cy - g.cy });
      return;
    }
    const t = e.touches[0];
    const p = t && toPage(t.clientX, t.clientY);
    if (p && send) send({ t: "touch", id: browser.id, kind: "move", points: [p] });
  };
  const onTouchEnd = (e: React.TouchEvent) => {
    if (overChrome(e)) return;
    if (gesture.current) {
      if (e.touches.length < 2) gesture.current = null;
      if (zoom.scale <= 1.02) setZoom({ scale: 1, tx: 0, ty: 0 });
      return;
    }
    send?.({ t: "touch", id: browser.id, kind: "end", points: [] });
    hiddenInputRef.current?.focus({ preventScroll: true });
  };

  // Native listeners, NOT React synthetic handlers: React's onBeforeInput is
  // a polyfill without InputEvent.inputType, which silently dropped Android
  // IME text (soft-keyboard letters produce no real keydowns — only
  // input/composition events carry them). This mirrors xterm.js's helper
  // textarea — the one input path proven on Android by this app's own
  // terminals: read the field's VALUE on 'input', track composition
  // natively, forward as insertText, and clear after every forward so
  // Backspace always hits the empty-field real-keydown path.
  useEffect(() => {
    const el = hiddenInputRef.current;
    if (!el || !channel) return;
    let composing = false;
    const key = (kind: "down" | "up") => (e: KeyboardEvent) => {
      if (e.key === "Unidentified" || e.keyCode === 229) return; // IME noise
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "v") return; // paste chord
      if (e.key.length === 1 && !e.ctrlKey && !e.metaKey) return; // text → 'input' event
      e.preventDefault();
      channel.send({
        t: "key", id: browser.id, kind, key: e.key, code: e.code,
        keyCode: e.keyCode || undefined,
        text: kind === "down" && e.key === "Enter" ? "\r" : undefined,
        modifiers: modifiersOf(e)
      });
    };
    const down = key("down");
    const up = key("up");
    const input = (e: Event) => {
      if (composing || (e as InputEvent).isComposing) return;
      if (el.value) {
        channel.send({ t: "insertText", id: browser.id, text: el.value });
        el.value = "";
      }
    };
    const compStart = () => { composing = true; };
    const compEnd = (e: CompositionEvent) => {
      composing = false;
      const text = e.data || el.value;
      if (text) channel.send({ t: "insertText", id: browser.id, text });
      el.value = "";
    };
    const blur = () => { el.value = ""; composing = false; };
    el.addEventListener("keydown", down);
    el.addEventListener("keyup", up);
    el.addEventListener("input", input);
    el.addEventListener("compositionstart", compStart);
    el.addEventListener("compositionend", compEnd);
    el.addEventListener("blur", blur);
    return () => {
      el.removeEventListener("keydown", down);
      el.removeEventListener("keyup", up);
      el.removeEventListener("input", input);
      el.removeEventListener("compositionstart", compStart);
      el.removeEventListener("compositionend", compEnd);
      el.removeEventListener("blur", blur);
    };
  }, [channel, browser.id]);

  const onPaste = (e: React.ClipboardEvent) => {
    // The remote Chromium can't see this device's clipboard: forward the text
    // and inject it via Input.insertText at the remote focus.
    e.preventDefault();
    const text = e.clipboardData.getData("text/plain");
    if (text && send) send({ t: "insertText", id: browser.id, text });
  };

  const onKey = (kind: "down" | "up") => (e: React.KeyboardEvent) => {
    if (!send) return;
    // Don't forward (or preventDefault) the paste chord: preventDefault here
    // would suppress the client's paste event, and forwarding Ctrl+V would
    // make the remote Chromium paste ITS OWN (stale) clipboard on top of the
    // insertText from onPaste.
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "v") return;
    e.preventDefault();
    send({
      t: "key", id: browser.id, kind, key: e.key, code: e.code,
      // keyCode → CDP windowsVirtualKeyCode: without it Backspace/Delete/
      // arrows/Enter are inert in the remote page. Enter also needs text "\r"
      // to produce a submit/newline (no char event fires for it below).
      keyCode: e.keyCode || undefined,
      text: kind === "down" && e.key === "Enter" ? "\r" : undefined,
      modifiers: modifiersOf(e)
    });
    if (kind === "down" && e.key.length === 1 && !e.ctrlKey && !e.metaKey) {
      send({ t: "key", id: browser.id, kind: "char", key: e.key, code: e.code, text: e.key, modifiers: modifiersOf(e) });
    }
  };

  const navigate = (action: "goto" | "back" | "forward" | "reload", url?: string) =>
    send?.({ t: "nav", id: browser.id, action, url });

  const togglePick = () => {
    const on = !picking;
    setPicking(on);
    send?.({ t: "pick", id: browser.id, on });
  };

  const loadSuggestions = () => {
    void api?.browserSuggestions(browser.projectPath).then((r) => setSuggestions(r.urls)).catch(() => undefined);
  };

  // An empty tab offers the addresses it knows before the field is even touched.
  useEffect(() => {
    if (active && channel && blankPage) loadSuggestions();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, channel, blankPage, browser.projectPath]);

  // Keyed on the EVENT-DRIVEN browser.status prop (not the frame-subscription
  // `state`, which freezes when the mobile swap pauses the stream) so a
  // relaunched/crashed tab remounts or shows the placeholder. The DevTools
  // frontend does not auto-reconnect its CDP socket, hence the remount.
  const devtoolsRunning = browser.status === "running" || browser.status === "starting";
  // boxes: never an iframe for a VM tab (the daemon refuses it too).
  const inBox = browser.runsIn === "box";
  const unsandboxed = state !== null && !state.sandboxed;
  const devtoolsNote = vmDevtoolsNote(browser);
  const devtoolsFrame = devtoolsNote !== null ? (
      <ScreenState icon={<Braces size={22} strokeWidth={1.6} />} title="No DevTools for this browser" description={devtoolsNote} />
    ) : !devtoolsRunning ? (
      <ScreenState
        icon={<Braces size={22} strokeWidth={1.6} />}
        title="DevTools unavailable"
        description="The browser is not running. DevTools open here once it is."
      />
    ) : (
      <iframe
        key={`${browser.id}:${browser.status}`}
        src={devtoolsUrl ?? undefined}
        title="DevTools"
        // NOT sandboxed: verified at deploy that Chrome's real DevTools frontend
        // requires same-origin (sessionStorage + same-origin subresource loads);
        // an opaque-origin sandbox breaks it ("SecurityError: sessionStorage" +
        // "origin 'null' blocked by CORS"). Containment is therefore the
        // @devtools CSP alone — connect-src/form-action 'self' — so the frontend
        // can read the same-origin credential but can't exfiltrate it off-origin
        // (review #2, containment layer 2). Pop-outs use noopener,noreferrer.
        className="h-full w-full border-0 bg-neutral-950"
      />
    );

  return (
    // `data-browser-view` marks this subtree as owning its own keystrokes: the
    // app's global shortcuts (see `SHORTCUT_BAIL_SELECTOR`) stand down inside
    // it so keys reach the remote page instead.
    <div data-browser-view className="flex h-full w-full flex-col bg-neutral-950 [container-type:inline-size]">
      {/* A narrow view (a phone, or a small grid cell on a wide screen — so
          keyed on the view's own width, not the viewport's): the URL takes its
          own full-width row on top and the controls wrap under it, so neither
          the field nor a touch-sized button gets squeezed. */}
      <div className={cn(PANE_BAR_LINE, "flex min-h-10 shrink-0 flex-wrap items-center gap-x-0.5 gap-y-1 px-1.5 py-1 [@container(min-width:32rem)]:flex-nowrap")}>
        <IconButton label="Back" disabled={!state?.canGoBack} onClick={() => navigate("back")}>
          <ArrowLeft size={16} />
        </IconButton>
        <IconButton label="Forward" disabled={!state?.canGoForward} onClick={() => navigate("forward")}>
          <ArrowRight size={16} />
        </IconButton>
        <IconButton label={state?.loading ? "Loading — reload" : "Reload"} title="Reload" onClick={() => navigate("reload")}>
          <RotateCw size={15} />
        </IconButton>
        {/* The address, and what the page runs in: the field says both, as a browser's does. */}
        <form
          className="relative order-first min-w-0 basis-full [@container(min-width:32rem)]:order-none [@container(min-width:32rem)]:mx-1 [@container(min-width:32rem)]:flex-1 [@container(min-width:32rem)]:basis-auto"
          onSubmit={(e) => {
            e.preventDefault();
            if (urlDraft.trim()) navigate("goto", urlDraft.trim());
            // Hand the page the keys again (and drop a phone's keyboard for the URL field).
            (e.currentTarget.querySelector("input") as HTMLInputElement | null)?.blur();
          }}
        >
          <span className="pointer-events-none absolute inset-y-0 left-0 flex w-8 items-center justify-center text-neutral-500">
            {state?.loading ? <ActivityPulse size={11} /> : <Globe size={13} aria-hidden />}
          </span>
          <Input
            value={urlDraft}
            onChange={(e) => setUrlDraft(e.target.value)}
            onFocus={(e) => { urlFocusedRef.current = true; loadSuggestions(); e.currentTarget.select(); }}
            onBlur={() => { urlFocusedRef.current = false; }}
            list={`browser-suggestions-${browser.id}`}
            aria-label="Address"
            type="text"
            inputMode="url"
            enterKeyHint="go"
            placeholder="Enter URL (e.g. localhost:5173)"
            title={urlDraft || undefined}
            spellCheck={false} autoCapitalize="off" autoCorrect="off"
            className={cn("border-transparent bg-neutral-800/50 pl-8 fine:h-7", inBox && unsandboxed ? "pr-24" : inBox ? "pr-14" : unsandboxed ? "pr-10" : "")}
          />
          <span className="absolute inset-y-0 right-0 flex items-center pr-0.5">
            {inBox && (
              // boxes: the page's localhost is the VM's, not this host's. A
              // button, so a touch user can read what a hover would show.
              <button type="button" title="Chromium runs in the VM" aria-label="Chromium runs in the VM" data-browser-runs-in="box"
                aria-expanded={notice === "vm"}
                onClick={() => setNotice((n) => (n === "vm" ? null : "vm"))}
                className="inline-flex h-6 shrink-0 items-center gap-1 rounded px-1.5 text-xs font-medium text-neutral-400 transition-colors can-hover:hover:bg-neutral-700 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-9 coarse:px-2.5">
                <Server size={12} />
                VM
              </button>
            )}
            {unsandboxed && (
              <IconButton type="button" label={unsandboxedTitle(browser.runsIn)}
                aria-expanded={notice === "sandbox"}
                onClick={() => setNotice((n) => (n === "sandbox" ? null : "sandbox"))}
                className="text-warn fine:h-6 fine:w-6 coarse:h-9 can-hover:enabled:hover:text-warn">
                <ShieldAlert size={14} />
              </IconButton>
            )}
          </span>
          <datalist id={`browser-suggestions-${browser.id}`}>
            {suggestions.map((url) => <option key={url} value={url} />)}
          </datalist>
        </form>
        {/* Pushes the remaining controls to the right on the phones' second row. */}
        <div className="flex-1 [@container(min-width:32rem)]:hidden" />
        <IconButton
          label={viewportMode === "desktop" ? "Desktop viewport — switch to mobile" : "Mobile viewport — switch to desktop"}
          title={viewportMode === "desktop" ? "Desktop size. Switch to mobile" : "Mobile size. Switch to desktop"}
          onClick={() => send?.({ t: "viewport", id: browser.id, mode: viewportMode === "desktop" ? "mobile" : "desktop" })}>
          {viewportMode === "desktop" ? <Monitor size={15} /> : <Smartphone size={15} />}
        </IconButton>
        <IconButton label="Pick element" title="Pick an element to send to an agent" aria-pressed={picking} onClick={togglePick}
          className={cn(picking && ON_CLASS)}>
          <Crosshair size={15} />
        </IconButton>
        {devtoolsUrl && (
          <IconButton label="Toggle DevTools" title="DevTools" aria-pressed={devtoolsOpen} onClick={() => setDevtoolsOpen((v) => !v)}
            className={cn(devtoolsOpen && ON_CLASS)}>
            <Braces size={15} />
          </IconButton>
        )}
        {softKeyboard && (
          /* Focusing inside a button CLICK is the trusted-gesture path iOS
             reliably raises the soft keyboard for — touchend focus is flaky. */
          <IconButton label="Show keyboard" onClick={() => hiddenInputRef.current?.focus({ preventScroll: true })}>
            <Keyboard size={16} />
          </IconButton>
        )}
      </div>
      {notice && (
        <div role="status" className="flex shrink-0 items-start gap-2 bg-neutral-900 py-1 pl-3 pr-1 text-xs text-neutral-300 animate-fade-in motion-reduce:animate-none">
          {notice === "sandbox" ? <ShieldAlert size={14} className="mt-1.5 shrink-0 text-warn coarse:mt-3" /> : <Server size={14} className="mt-1.5 shrink-0 text-neutral-500 coarse:mt-3" />}
          <span className="min-w-0 flex-1 py-1 [overflow-wrap:anywhere] coarse:py-2.5">
            {notice === "sandbox" ? unsandboxedTitle(browser.runsIn) : "Chromium runs in the VM: localhost here is the VM's, not this host's."}
          </span>
          <IconButton label="Dismiss" onClick={() => setNotice(null)} className="fine:h-6 fine:w-6">
            <X size={14} />
          </IconButton>
        </div>
      )}

      <div ref={rowRef} className="flex min-h-0 flex-1">
        <div ref={wrapRef}
          className={cn("relative min-h-0 min-w-0 flex-1 touch-none overflow-hidden", devtoolsFullscreen && "hidden")}
          onTouchStart={onTouchStart} onTouchMove={onTouchMove} onTouchEnd={onTouchEnd}>
        {!channel ? (
          // No screencast transport (e.g. the desktop unix socket): the browser
          // record exists on the daemon but no frames can stream, so explain
          // instead of showing a silent blank canvas.
          <ScreenState
            icon={<Globe size={24} strokeWidth={1.6} />}
            title="This connection can't show pages"
            description="Browser tabs require a remote (HTTP) connection. Open this server by its web address to see them."
          />
        ) : (state?.status === "crashed" || state?.status === "error") && vmStartingText(browser) === null ? (
          <ScreenState
            icon={<TriangleAlert size={24} strokeWidth={1.6} className="text-danger" />}
            title={state.status === "crashed" ? "Browser crashed" : "Browser failed to start"}
            description={state.status === "crashed" ? "Relaunching opens the same page again." : undefined}
            detail={state.status === "crashed" ? null : browser.errorMessage}
            action={
              <Button size="sm" onClick={() => navigate("reload")}>
                <RotateCw size={14} aria-hidden /> Relaunch
              </Button>
            }
          />
        ) : (
          <canvas
            ref={canvasRef}
            tabIndex={0}
            onPointerMove={onPointer("move")} onPointerDown={onPointer("down")} onPointerUp={onPointer("up")}
            onWheel={onWheel} onKeyDown={onKey("down")} onKeyUp={onKey("up")} onPaste={onPaste}
            onContextMenu={(e) => e.preventDefault()}
            className={cn(
              "mx-auto block max-w-full object-contain outline-none",
              // A phone-sized page on a wide view stands in a frame instead of filling the height edge to edge.
              viewportMode === "mobile" && isDesktop ? "my-4 h-[calc(100%-2rem)] rounded-xl ring-1 ring-neutral-800" : "h-full"
            )}
            style={{
              aspectRatio: `${vp.w} / ${vp.h}`,
              transform: zoom.scale !== 1 ? `translate(${zoom.tx}px, ${zoom.ty}px) scale(${zoom.scale})` : undefined,
              transformOrigin: "0 0"
            }}
          />
        )}
        {channel && hostStarting && (
          <div className="pointer-events-none absolute inset-0">
            <ScreenState working title="Starting the browser" />
          </div>
        )}
        {channel && blankPage && (
          // A fresh tab shows about:blank — a black canvas that says nothing.
          // Offer the servers running here, and point at the address field above.
          // Backed by the pane's colour: a page's first frame (about:blank) may be white.
          <div className="absolute inset-0 bg-neutral-950" data-browser-chrome="">
            <ScreenState
              icon={<Globe size={24} strokeWidth={1.6} />}
              title="Nothing open yet"
              description={
                suggestions.length > 0
                  ? "Open a page you are working on, or type an address above. You can click, type into and inspect it."
                  : "Type an address above, such as localhost:5173. You can click, type into and inspect the page."
              }
              action={
                suggestions.length > 0
                  ? suggestions.slice(0, 4).map((url) => (
                      <Button key={url} size="sm" variant="secondary" onClick={() => navigate("goto", url)} className="max-w-full" title={url}>
                        <span className="truncate">{url.replace(/^https?:\/\//, "")}</span>
                      </Button>
                    ))
                  : undefined
              }
            />
          </div>
        )}
        {channel && vmStartingText(browser) !== null && (
          // boxes: a VM tab's first start may install Chromium in the VM first.
          <div className="pointer-events-none absolute inset-0">
            <ScreenState working title="Starting the browser in the VM" description={vmStartingText(browser)} />
          </div>
        )}
        {picking && channel && (
          <div data-browser-chrome="" className="absolute left-1/2 top-3 z-10 flex w-max max-w-[calc(100%-1.5rem)] -translate-x-1/2 items-center gap-2 rounded-lg border border-neutral-800 bg-neutral-900 py-1 pl-3 pr-1 text-xs text-neutral-200 shadow-lg animate-rise motion-reduce:animate-none">
            <Crosshair size={14} aria-hidden className="shrink-0 text-accent" />
            <span className="min-w-0">{coarse ? "Tap" : "Click"} the element to send to an agent</span>
            <Button size="sm" variant="ghost" onClick={togglePick}>
              Cancel
            </Button>
          </div>
        )}
        {/* Invisible ON-SCREEN input (iOS refuses/blurs keyboard for far-offscreen
            fields): 1×1 px, opacity 0, 16px font so iOS doesn't zoom on focus.
            Keystrokes forward as CDP keys. */}
        <input
          ref={hiddenInputRef}
          aria-label="Remote browser keyboard input"
          className="absolute bottom-0 left-0 h-px w-px opacity-0"
          style={{ fontSize: 16 }}
          autoCapitalize="off" autoCorrect="off" autoComplete="off" spellCheck={false}
          onPaste={onPaste}
        />
        {picks.length > 0 && (
          <PickComposeSheet
            payloads={picks}
            projectPath={browser.projectPath}
            onRemove={(index) => setPicks((prev) => prev.filter((_, i) => i !== index))}
            onPickAnother={() => {
              setPicking(true);
              send?.({ t: "pick", id: browser.id, on: true });
            }}
            onClose={() => setPicks([])}
          />
        )}
        </div>
        {devtoolsOpen && isDesktop && devtoolsUrl && (
          <>
            <ResizeHandle
              orientation="vertical"
              aria-label="Resize DevTools"
              getCurrent={() => {
                const w = rowRef.current?.getBoundingClientRect().width ?? 0;
                return w * (1 - devtoolsSplit); // the divider drags the viewport (left) width
              }}
              clamp={(next) => {
                const w = rowRef.current?.getBoundingClientRect().width ?? 0;
                if (!w) return next;
                return Math.min(Math.max(next, w * (1 - DEVTOOLS_SPLIT_MAX)), w * (1 - DEVTOOLS_SPLIT_MIN));
              }}
              onResize={(next) => {
                const w = rowRef.current?.getBoundingClientRect().width ?? 0;
                if (w) setDevtoolsSplit(clampDevtoolsSplit(1 - next / w));
              }}
              onCommit={(next) => {
                const w = rowRef.current?.getBoundingClientRect().width ?? 0;
                if (!w) return;
                const fraction = clampDevtoolsSplit(1 - next / w);
                setDevtoolsSplit(fraction);
                persistDevtoolsSplit(fraction);
              }}
              onReset={() => {
                setDevtoolsSplit(DEVTOOLS_SPLIT_DEFAULT);
                persistDevtoolsSplit(DEVTOOLS_SPLIT_DEFAULT);
              }}
            />
            <div className="min-h-0 shrink-0" style={{ width: `${devtoolsSplit * 100}%` }}>
              {devtoolsFrame}
            </div>
          </>
        )}
        {devtoolsFullscreen && <div className="min-h-0 min-w-0 flex-1">{devtoolsFrame}</div>}
      </div>
    </div>
  );
};
