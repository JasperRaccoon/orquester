import React, { useEffect, useRef, useState } from "react";
import { ArrowDownToLine, ClipboardPaste, Copy, Search, TextSelect } from "lucide-react";
import { Terminal, type ILink, type ITheme } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { TERMINAL_SCROLLBACK_LINES } from "@orquester/api";
import { useApi } from "../../context/orquester-context";
import { useIsDesktop, useMediaQuery } from "../../hooks";
import { cn } from "../../lib/cn";
import { useAppStore, useTerminalFontSize } from "../../store/app";
import { uploadFilesToSession, type UploadStatus } from "../../lib/session-upload";
// This view only ever renders the `"session"` tab arm, so its "is this an
// agent?" branches are asking about a LEGACY agent terminal (§5.2) — the TUI
// quirks below (bracketed paste, Shift+Enter → ESC+CR) are its quirks, and a
// chat tab has no PTY to apply them to.
import { isLegacyAgentTerminal } from "../../lib/session-kind";
import { UploadProgressBar } from "../ui/upload-progress";
import { ActivityPulse, Button, ContextMenu, type ContextMenuItem } from "../ui";
import { isAppleLike } from "../agent-chat/primitives/shortcut";
import { bracketPaste } from "../../lib/paste";
import { applyLatchedModifiers } from "../../lib/terminal-keys";
import { copyText } from "../../lib/clipboard";
import { resetAfterQueuedWrites } from "../../lib/terminal-reset";
import {
  isTerminalLinkActivation,
  isTerminalUrl,
  resolveTerminalPathLink,
  terminalLinksForRow,
  type TerminalLinkKind
} from "../../lib/terminal-links";
import type { SessionSummary } from "../../types";
import { isFindShortcut, TerminalFind, useTerminalFindRequests } from "./TerminalFind";
import { isColourReport, isTerminalReport } from "./terminal-report";
import { answersForTerminals } from "./window-in-use";
import type { ViewMode } from "../../lib/view-mode";

const FONT_STACK =
  '"JetBrains Mono", "Cascadia Code", "Fira Code", "SF Mono", ui-monospace, SFMono-Regular, Menlo, Consolas, "DejaVu Sans Mono", monospace';

/** The app's own mono, the same letters on every device; {@link FONT_STACK} stands in until it has loaded. */
const APP_FONT = '"Geist Mono Variable"';
const FONT_WITH_APP = `${APP_FONT}, ${FONT_STACK}`;

/**
 * True once the app's mono can be measured. xterm sizes its grid from the font
 * at that instant, so naming a font still on its way would fit the wrong grid.
 */
const appFontReady = (): boolean => document.fonts?.check(`13px ${APP_FONT}`) ?? false;

/** Both weights the terminal draws with. Rejects when they cannot be had. */
async function loadAppFont(): Promise<void> {
  if (!document.fonts) throw new Error("no font loading API");
  const faces = await Promise.all([document.fonts.load(`400 13px ${APP_FONT}`), document.fonts.load(`600 13px ${APP_FONT}`)]);
  if (faces.some((face) => face.length === 0)) throw new Error("the terminal font is not available");
}

// Delay (ms) between the two halves of the post-replay "repaint nudge" (see the
// terminal effect). Long enough that a running agent processes the first SIGWINCH
// (and caches the off-by-one size) before the restore, so the two size changes
// can't coalesce into a single no-op — short enough to stay barely perceptible.
const REPAINT_NUDGE_MS = 50;

// Pixels a touch must travel before we claim it as a scroll gesture. Below this,
// touches pass through to xterm so tap-to-focus, mouse-report clicks, and
// long-press selection still work.
const SCROLL_SLOP_PX = 6;

// Standard 16-colour ANSI palette tuned for a dark, neutral background so
// CLIs/TUIs render with the colours they expect (not washed-out grays).
const THEME: ITheme = {
  background: "#0a0a0a",
  foreground: "#e4e4e7",
  cursor: "#e4e4e7",
  cursorAccent: "#0a0a0a",
  selectionBackground: "#3f3f46",
  black: "#1c1c1c",
  red: "#f87171",
  green: "#4ade80",
  yellow: "#fbbf24",
  blue: "#60a5fa",
  magenta: "#c084fc",
  cyan: "#22d3ee",
  white: "#d4d4d8",
  brightBlack: "#52525b",
  brightRed: "#fca5a5",
  brightGreen: "#86efac",
  brightYellow: "#fde68a",
  brightBlue: "#93c5fd",
  brightMagenta: "#d8b4fe",
  brightCyan: "#67e8f9",
  brightWhite: "#fafafa"
};

async function writeClipboard(text: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    /* clipboard API unavailable (insecure context or permission denied) */
  }
}

/**
 * True when the element currently has a layout box — i.e. it and all its
 * ancestors are rendered, not `display:none`. A hidden element reports
 * `offsetWidth`/`offsetHeight` of 0.
 *
 * Every fit/resize is gated on this. An inactive tab is kept mounted but
 * `display:none` (see MainView), and xterm's FitAddon sizes from
 * `getComputedStyle(container).height/width`. For a hidden element those resolve
 * to the *computed* value — the literal "100%" from Tailwind's `h-full`/`w-full`
 * (`parseInt("100%")` → 100px) — so FitAddon proposes a tiny ~11×6 grid and we'd
 * shrink the daemon PTY to it. That stray SIGWINCH reflows a running agent into a
 * "tiny square" and emits redraw output that churns its working/idle light. So we
 * fit only when shown; the ResizeObserver fires again on reveal (the box goes
 * 0→real) and fits to the correct size then.
 */
function hasLayoutBox(el: HTMLElement): boolean {
  return el.offsetWidth > 0 && el.offsetHeight > 0;
}

/** The terminal's right-click menu, as captured when it opened. */
interface TerminalMenu {
  x: number;
  y: number;
  selection: string;
  atBottom: boolean;
}

/** Open a URL as a chat link opens: a new tab on the web, the system browser on the desktop. */
function openTerminalUrl(url: string): void {
  if (isTerminalUrl(url)) {
    window.open(url, "_blank", "noopener,noreferrer");
  }
}

/**
 * xterm.js view bound to a daemon session. Keystrokes (including control codes
 * like Ctrl-C `\x03`) are forwarded as input; the session's output stream is
 * replayed (current buffer) then streamed live. The PTY lives in the daemon,
 * so unmounting this view does not kill the session.
 */
export const TerminalView: React.FC<{
  session: SessionSummary;
  active?: boolean;
  viewMode?: ViewMode;
}> = ({ session, active, viewMode }) => {
  const api = useApi();
  const containerRef = useRef<HTMLDivElement>(null);
  const termRef = useRef<Terminal | null>(null);
  const fontSize = useTerminalFontSize();
  // Initial size is read through a ref so the terminal-creation effect (keyed on
  // [api, session.id]) does NOT re-run when the size changes — that would tear
  // down the session stream. Live changes are handled by a separate effect below.
  const fontSizeRef = useRef(fontSize);
  fontSizeRef.current = fontSize;
  // Same ref trick (avoid re-running the terminal effect): on mobile a bare Enter
  // from the soft keyboard inserts a newline instead of submitting — see onData.
  // "Soft keyboard" means the touch key bar is up (MobileKeyBar: the phone
  // layout, or any coarse-pointer device such as a phone in landscape), since
  // its ↵ key is how such a user submits.
  const isDesktop = useIsDesktop();
  const coarse = useMediaQuery("(pointer: coarse)");
  const softKeys = !isDesktop || coarse;
  const softKeysRef = useRef(softKeys);
  softKeysRef.current = softKeys;
  const fitRef = useRef<FitAddon | null>(null);
  // Drag-over highlight + a short-lived inline status line (uploading / errors).
  const [dragging, setDragging] = useState(false);
  const [status, setStatus] = useState<UploadStatus | null>(null);
  const [menu, setMenu] = useState<TerminalMenu | null>(null);
  // Scrolled up into the history: a "jump to latest" pill offers the way back
  // (a touch user has no right-click menu or End key to do it).
  const [scrolledBack, setScrolledBack] = useState(false);
  const [finding, setFinding] = useState(false);
  const findInputRef = useRef<HTMLInputElement>(null);
  // Already open: back to its field, ready for another word.
  const openFind = () => {
    setFinding(true);
    findInputRef.current?.focus();
    findInputRef.current?.select();
  };
  const online = useAppStore((s) => s.connectionStatus === "connected");
  const exited = session.status === "exited";
  // The effect below outlives a session's end: a PTY that is gone takes no resize.
  const exitedRef = useRef(exited);
  exitedRef.current = exited;

  // Upload dropped/pasted files, then inject all returned paths in one input.
  // Stored in a ref so the (effect-mounted) DOM listeners always see the latest
  // closure without re-running the terminal effect. The upload + path injection
  // lives in a shared helper so the mobile attach button runs the exact same flow.
  const handleFilesRef = useRef<(files: File[]) => Promise<void>>(async () => {});
  handleFilesRef.current = (files: File[]) =>
    uploadFilesToSession(api, session.id, files, { onStatus: setStatus });

  useEffect(() => {
    const container = containerRef.current;
    if (!container) {
      return;
    }

    const term = new Terminal({
      cursorBlink: true,
      cursorStyle: "block",
      fontFamily: appFontReady() ? FONT_WITH_APP : FONT_STACK,
      fontSize: fontSizeRef.current,
      fontWeight: 400,
      fontWeightBold: 600,
      lineHeight: 1.2,
      letterSpacing: 0,
      // The same number of lines the daemon keeps for a replay (tmux history-limit).
      scrollback: TERMINAL_SCROLLBACK_LINES,
      allowProposedApi: true,
      drawBoldTextInBrightColors: true,
      macOptionIsMeta: true,
      // When an app (e.g. an agent TUI) enables mouse reporting, a normal drag is
      // sent to the app instead of selecting text. Allowing Option/Alt+drag to
      // force a local selection on macOS gives a way to select+copy regardless
      // (Windows/Linux already allow Shift+drag). Without this, macOS users have
      // NO way to select inside a mouse-reporting agent.
      macOptionClickForcesSelection: true,
      // Default is true on macOS, where right-clicking reselects the word under
      // the cursor and wipes an existing selection before we can copy it.
      rightClickSelectsWord: false,
      theme: THEME
    });
    termRef.current = term;
    const fit = new FitAddon();
    term.loadAddon(fit);
    fitRef.current = fit;
    term.open(container);

    // Disable IME autocorrect on the input. Android Gboard garbles terminal
    // input: when autocorrect rewrites a word it edits its own composition
    // buffer, but the implied backspaces never reach the PTY, so the shell/agent
    // receives the original AND the correction interleaved. xterm already sets
    // autocorrect/autocapitalize/spellcheck off on its textarea at creation, but
    // some Android keyboards only honour those on the NEXT focus (a long-standing
    // Chromium quirk) or override them — so re-assert them (attribute AND property
    // form, plus `autocomplete` which xterm omits) now and again on every focus.
    const inputEl = term.textarea;
    const hardenInput = () => {
      const ta = term.textarea;
      if (!ta) {
        return;
      }
      ta.setAttribute("autocomplete", "off");
      ta.setAttribute("autocorrect", "off");
      ta.setAttribute("autocapitalize", "off");
      ta.setAttribute("spellcheck", "false");
      ta.autocapitalize = "off";
      ta.spellcheck = false;
    };
    hardenInput();
    inputEl?.addEventListener("focus", hardenInput);

    // Normalize the "force a local selection over an app's mouse reporting"
    // modifier. xterm hardcodes Shift on Windows/Linux but Option/Alt on macOS
    // (shouldForceSelection: isMac ? altKey : shiftKey) with no public option,
    // so on macOS there's no Shift way to select inside a mouse-reporting agent.
    // Override the internal predicate so Shift (or Alt) works on every platform.
    // Guarded: if a future xterm changes this internal, it falls back to the
    // native modifier (Alt on macOS via macOptionClickForcesSelection, Shift
    // elsewhere).
    const selectionService = (
      term as unknown as {
        _core?: { _selectionService?: { shouldForceSelection?: (e: MouseEvent) => boolean } };
      }
    )._core?._selectionService;
    if (selectionService && typeof selectionService.shouldForceSelection === "function") {
      selectionService.shouldForceSelection = (e: MouseEvent) => e.shiftKey || e.altKey;
    }

    // Force xterm to measure its character cell NOW. It normally defers this to the
    // first render, but the daemon's scrollback replay — an alt-screen agent's grid
    // captured at the pane's REAL width — can arrive before that first render. Writing
    // that wide content into the still-80-col default terminal wraps it (and the alt
    // screen doesn't reflow on the later resize), so it lands garbled and only a
    // redraw heals it — unreliably for an idle agent. Measuring now lets applyFit()
    // below size to the real width immediately, so our resize reaches the daemon
    // BEFORE it captures + replays and the grid arrives un-wrapped. Same `_core`
    // internal as the selection override above; a no-op (lazy fallback) if it moves.
    try {
      (
        term as unknown as { _core?: { _charSizeService?: { measure?: () => void } } }
      )._core?._charSizeService?.measure?.();
    } catch {
      /* internal moved — fall back to lazy render-time measurement */
    }

    // NB: we intentionally use xterm's default DOM renderer rather than the
    // WebGL addon. The WebGL renderer leaves terminals blank/garbled after a
    // resize (e.g. toggling the grid/tab layout) or when revealed from a hidden
    // tab; the DOM renderer repaints reliably across those transitions.

    // Last geometry actually pushed to the daemon. The keyboard animation and
    // the visual-viewport resize fire applyFit repeatedly while the cell grid
    // often doesn't change at all, and every call was a POST + a PTY SIGWINCH
    // (which makes a full-screen agent redraw). Only send real changes.
    let sentCols = 0;
    let sentRows = 0;

    const applyFit = () => {
      // Skip while hidden (display:none) — see hasLayoutBox. The PTY keeps its
      // real size until the tab is shown again, when the ResizeObserver re-fires
      // with a measurable box and we fit for real.
      if (!hasLayoutBox(container)) {
        return;
      }
      // Bail until xterm has measured its character cell — it does so lazily on
      // the first render, and fitting before then leaves xterm at its default
      // 80×24, which we'd push to the PTY as a ≈half-size SIGWINCH (the "half size
      // on a fresh mount / project switch" bug). proposeDimensions() returns
      // undefined while the cell width is still 0; the first-render handler and the
      // ResizeObserver both re-fit once it's measured.
      const dims = fit.proposeDimensions();
      if (!dims || Number.isNaN(dims.cols) || Number.isNaN(dims.rows)) {
        return;
      }
      try {
        fit.fit();
      } catch {
        /* container not measurable yet */
      }
      if (exitedRef.current || (term.cols === sentCols && term.rows === sentRows)) {
        return;
      }
      sentCols = term.cols;
      sentRows = term.rows;
      void api.resizeSession(session.id, term.cols, term.rows);
    };
    applyFit();
    // xterm measures its character cell lazily on its first render, so the fit()
    // above can bail (0-width cell → FitAddon proposes nothing) and leave the
    // terminal at xterm's default 80×24. On a full-size container that's ≈ half
    // the real cols/rows, so a freshly-mounted terminal — e.g. after a project
    // switch, which remounts every tab — shows up at ~half size until something
    // resizes it. Re-fit on the first render, by which point the cell IS measured,
    // so the correct size lands within a frame instead of on a later stray resize.
    const firstRenderFit = term.onRender(() => {
      firstRenderFit.dispose();
      applyFit();
    });
    term.focus();

    // The app's mono, once it is in: xterm measures its cell again when the
    // option changes, then the grid is fitted to it. A device that cannot load
    // it keeps the stand-in.
    let disposed = false;
    if (term.options.fontFamily === FONT_STACK) {
      loadAppFont().then(
        () => {
          if (disposed) return;
          term.options.fontFamily = FONT_WITH_APP;
          applyFit();
        },
        () => undefined
      );
    }

    // Clipboard: xterm forwards Ctrl-C to the PTY as SIGINT and has no built-in
    // copy, so selecting text then pressing Ctrl-C / right-clicking would just
    // clear the selection instead of copying. Wire copy from xterm's own
    // selection model (works regardless of the app-wide `select-none`).
    term.attachCustomKeyEventHandler((event) => {
      if (event.type !== "keydown") {
        return true;
      }
      if (isFindShortcut(event)) {
        event.preventDefault();
        event.stopPropagation();
        openFind();
        return false;
      }
      const mod = event.ctrlKey || event.metaKey;
      // Copy on Ctrl/Cmd+Shift+C, or Ctrl/Cmd+C when text is selected. With no
      // selection, Ctrl+C falls through to the PTY so it still interrupts.
      if (mod && event.code === "KeyC" && (event.shiftKey || term.hasSelection())) {
        const selection = term.getSelection();
        if (selection) {
          event.preventDefault();
          void writeClipboard(selection);
          return false;
        }
      }
      // Shift+Enter inserts a newline in an agent's prompt instead of submitting.
      // xterm has no distinct encoding for Shift+Enter — it sends a bare CR,
      // identical to Enter — so the agent can't tell them apart and submits.
      // Send the sequence agents recognize as "insert newline": ESC + CR
      // (`\x1b\r`, i.e. Meta+Enter) — exactly what Claude Code's `/terminal-setup`
      // binds Shift+Enter to. Scoped to agents so a shell's Shift+Enter still
      // behaves as a normal Enter. (Plain Shift only — Ctrl/Cmd/Alt fall through.)
      if (
        isLegacyAgentTerminal(session) &&
        event.key === "Enter" &&
        event.shiftKey &&
        !event.ctrlKey &&
        !event.metaKey &&
        !event.altKey
      ) {
        event.preventDefault();
        void api.sendSessionInput(session.id, "\x1b\r");
        return false;
      }
      return true;
    });

    // Right-click opens the terminal menu (Copy, Paste, Select all, Jump to
    // latest). Both handlers are CAPTURE-phase + stopPropagation so they run
    // before xterm sees the event. The mousedown handler matters when there is
    // a selection: with an app's mouse reporting on, xterm would otherwise
    // consume the right-press (clearing the selection or forwarding it to the
    // app) before the menu's Copy could read it. The menu captures the
    // selection as it opens.
    const onRightMouseDown = (event: MouseEvent) => {
      if (event.button === 2 && term.hasSelection()) {
        event.preventDefault();
        event.stopPropagation();
      }
    };
    const onContextMenu = (event: MouseEvent) => {
      event.preventDefault();
      event.stopPropagation();
      const buffer = term.buffer.active;
      setMenu({
        x: event.clientX,
        y: event.clientY,
        selection: term.getSelection(),
        atBottom: buffer.viewportY >= buffer.baseY
      });
    };
    container.addEventListener("mousedown", onRightMouseDown, true);
    container.addEventListener("contextmenu", onContextMenu, true);

    // --- Links: URLs and file paths in the output ---------------------------
    // Cmd-click (Apple) or Ctrl-click opens one, as in T3 Code; a plain click
    // stays the program's. On touch a tap opens it, unless the program reads
    // the mouse (the tap is then its). URLs open in a new tab (the system
    // browser on the desktop); a path opens in the file browser, resolved
    // against the session's directory and only when it is inside the project.
    let lastPointerType = "mouse";
    const notePointer = (event: PointerEvent) => {
      lastPointerType = event.pointerType;
    };
    container.addEventListener("pointerdown", notePointer, true);
    const shouldOpenLink = (event: MouseEvent) =>
      lastPointerType === "touch"
        ? term.modes.mouseTrackingMode === "none"
        : isTerminalLinkActivation(event, isAppleLike());
    const resolvePath = (text: string) => resolveTerminalPathLink(text, session.cwd, session.projectPath);
    const openLink = (kind: TerminalLinkKind, text: string) => {
      if (kind === "url") {
        openTerminalUrl(text);
        return;
      }
      const target = resolvePath(text);
      if (target) {
        useAppStore.getState().revealInFileBrowser(target.path, target);
      }
    };
    const linkHint = isAppleLike() ? "⌘-click to open" : "Ctrl-click to open";
    const linkProvider = term.registerLinkProvider({
      provideLinks: (bufferLineNumber, callback) => {
        const buffer = term.buffer.active;
        const links = terminalLinksForRow(bufferLineNumber, (index) => buffer.getLine(index))
          .filter((link) => link.kind === "url" || resolvePath(link.text) !== null)
          .map<ILink>((link) => ({
            range: link.range,
            text: link.text,
            activate: (event) => {
              if (shouldOpenLink(event)) {
                openLink(link.kind, link.text);
              }
            },
            hover: () => {
              if (lastPointerType !== "touch") {
                container.title = linkHint;
              }
            },
            leave: () => {
              container.title = "";
            }
          }));
        callback(links.length > 0 ? links : undefined);
      }
    });
    // OSC 8 hyperlinks a program prints follow the same rule (xterm's default
    // asks with a confirm() on every click).
    term.options.linkHandler = {
      activate: (event, text) => {
        if (shouldOpenLink(event)) {
          openTerminalUrl(text);
        }
      },
      allowNonHttpProtocols: false
    };

    // --- Touch drag-to-scroll (mobile) -------------------------------------
    // xterm's touch→mouse shim turns a one-finger drag into a selection /
    // mouse-report event, so a drag never scrolls natively — and with nothing
    // consuming the gesture the mobile browser runs its OWN pull-to-refresh /
    // overscroll and reloads the page. Translate a one-finger vertical drag into
    // scrolling ourselves and preventDefault so the browser can't. Direction is
    // content-follows-finger (finger down → older history).
    //
    // Agents (claude/codex) run in the ALTERNATE screen, which has no xterm
    // scrollback, so term.scrollLines() can't move it — instead forward the drag
    // to the app as wheel events (it has mouse reporting on and scrolls its own
    // transcript, exactly as a desktop mouse wheel does). The normal buffer
    // (shells) scrolls xterm's own scrollback. Below the slop threshold the touch
    // still passes through, so tap-to-focus, TUI button taps, mouse-report clicks
    // and long-press selection keep working. Touch events only fire on touch
    // input, so desktop mouse/trackpad (xterm's own wheel handler) is unaffected.
    let touchY: number | null = null; // last clientY of the active 1-finger drag
    let touchAccum = 0; // unconsumed vertical px delta
    let touchRowHeight = 0; // px per row, measured at touchstart
    let touchDragging = false; // crossed the slop threshold → we own the gesture
    // A drag must not ALSO open the soft keyboard (the "scroll opens the
    // keyboard" jank). xterm focuses its textarea from a `mousedown`, and on
    // touch that mousedown is a browser *compatibility* event synthesized from
    // the gesture. Our slop threshold can't cancel the FIRST touchmove (that
    // would swallow jittery taps), so the browser still emits that mousedown
    // after a slow drag → xterm focuses → keyboard. While/just-after a drag we
    // open a short window during which those compat mouse events are swallowed
    // (see swallowSyntheticMouse). A plain tap never opens the window, so it
    // still focuses natively and brings up the keyboard.
    let swallowMouseUntil = 0;
    // Forward `lines` wheel notches to the app (alt-screen). Dispatching a real
    // wheel event on xterm's screen element lets xterm encode it in whatever
    // mouse protocol the app negotiated (SGR/normal), or fall back to its own
    // alternate-scroll arrow keys — far more robust than emitting escapes here.
    const forwardWheel = (lines: number) => {
      const screen = container.querySelector<HTMLElement>(".xterm-screen") ?? container;
      const step = lines > 0 ? 1 : -1; // deltaY sign: +down (newer) / −up (older)
      for (let i = 0; i < Math.abs(lines); i += 1) {
        screen.dispatchEvent(
          new WheelEvent("wheel", {
            deltaY: step,
            deltaMode: 1, // DOM_DELTA_LINE → deltaY is in lines, not pixels
            bubbles: true,
            cancelable: true
          })
        );
      }
    };
    const onTouchStart = (event: TouchEvent) => {
      // Ignore multi-touch (pinch/zoom) — leave those to the browser/xterm.
      if (event.touches.length !== 1) {
        touchY = null;
        return;
      }
      const screen = container.querySelector<HTMLElement>(".xterm-screen");
      touchRowHeight =
        screen && term.rows > 0
          ? screen.clientHeight / term.rows
          : (term.options.fontSize ?? 13) * 1.2;
      touchY = event.touches[0].clientY;
      touchAccum = 0;
      touchDragging = false;
    };
    const onTouchMove = (event: TouchEvent) => {
      if (touchY === null || event.touches.length !== 1) {
        return;
      }
      const y = event.touches[0].clientY;
      touchAccum += touchY - y; // finger up → positive → scroll toward newer
      touchY = y;
      if (!touchDragging && Math.abs(touchAccum) < SCROLL_SLOP_PX) {
        return; // small move: let xterm have tap / long-press
      }
      touchDragging = true;
      swallowMouseUntil = performance.now() + 350; // suppress this drag's compat mouse burst
      event.preventDefault(); // stop native pull-to-refresh + xterm's touch→mouse select
      event.stopPropagation(); // stop the document-level shim (bubble phase)
      if (touchRowHeight > 0 && Math.abs(touchAccum) >= touchRowHeight) {
        const lines = Math.trunc(touchAccum / touchRowHeight);
        if (term.buffer.active.type === "alternate") {
          forwardWheel(lines);
        } else {
          term.scrollLines(lines);
        }
        touchAccum -= lines * touchRowHeight;
      }
    };
    const onTouchEnd = (event: TouchEvent) => {
      if (touchDragging) {
        event.preventDefault(); // swallow the synthetic tap/click after a drag
        event.stopPropagation();
        swallowMouseUntil = performance.now() + 350; // …and the trailing compat mouse burst
      }
      touchY = null;
      touchDragging = false;
    };
    // Swallow the compatibility mouse events a drag leaves behind, in the CAPTURE
    // phase so they never reach xterm's mousedown→focus() handler (on `.xterm`, a
    // descendant of this container). Only active in the brief post-drag window; a
    // tap leaves it 0, so the tap stays fully native — it focuses and opens the
    // keyboard. Desktop never arms the window (no touch drag), so real clicks pass.
    const swallowSyntheticMouse = (event: MouseEvent) => {
      if (performance.now() < swallowMouseUntil) {
        event.preventDefault();
        event.stopPropagation();
      }
    };
    // passive:false so preventDefault() works inside the move handler.
    container.addEventListener("touchstart", onTouchStart, { passive: false });
    container.addEventListener("touchmove", onTouchMove, { passive: false });
    container.addEventListener("touchend", onTouchEnd);
    container.addEventListener("touchcancel", onTouchEnd);
    container.addEventListener("mousedown", swallowSyntheticMouse, true);
    container.addEventListener("mouseup", swallowSyntheticMouse, true);
    container.addEventListener("click", swallowSyntheticMouse, true);

    // --- File drop & paste → upload + path injection -----------------------
    // dragenter/dragover must preventDefault so the browser allows a drop here;
    // we also track a `dragging` state for the highlight. A dragleave that
    // crosses into a child still bubbles, so only clear when actually leaving
    // the container (relatedTarget outside it).
    const onDragEnter = (event: DragEvent) => {
      event.preventDefault();
      setDragging(true);
    };
    const onDragOver = (event: DragEvent) => {
      event.preventDefault();
    };
    const onDragLeave = (event: DragEvent) => {
      const next = event.relatedTarget as Node | null;
      if (!next || !container.contains(next)) {
        setDragging(false);
      }
    };
    const onDrop = (event: DragEvent) => {
      event.preventDefault();
      setDragging(false);
      const files = event.dataTransfer ? Array.from(event.dataTransfer.files) : [];
      if (files.length > 0) {
        void handleFilesRef.current(files);
      }
    };
    // Paste handling, registered in the CAPTURE phase so it runs before xterm's
    // own textarea paste handler (a descendant) and can take over cleanly:
    //   • files/images  → upload + inject paths, and stop the event so xterm
    //                      doesn't also paste.
    //   • agent text     → bracket it ourselves (see bracketPaste) and stop the
    //                      event; xterm's bracketed-paste mode is unreliable
    //                      after a capture-pane replay, so a multi-line paste
    //                      would otherwise submit at the first line.
    //   • other text     → fall through untouched so xterm pastes natively.
    // Raw clipboard images arrive as `items` of kind "file" with no filename →
    // synthesize pasted-<id>.<ext> from the MIME subtype.
    const onPaste = (event: ClipboardEvent) => {
      const clip = event.clipboardData;
      if (!clip) {
        return;
      }
      const files: File[] = Array.from(clip.files);
      // The same file can appear in both `clip.files` and `clip.items` as
      // distinct File instances, so dedup by identity (name+size+type+mtime)
      // rather than reference — otherwise it would upload twice.
      const fileKey = (file: File) => `${file.name}\0${file.size}\0${file.type}\0${file.lastModified}`;
      const seen = new Set(files.map(fileKey));
      for (const item of Array.from(clip.items)) {
        if (item.kind !== "file") {
          continue;
        }
        const file = item.getAsFile();
        if (!file) {
          continue;
        }
        if (seen.has(fileKey(file))) {
          continue;
        }
        seen.add(fileKey(file));
        // Clipboard images often have no usable name (e.g. "image.png" or "").
        if (file.name) {
          files.push(file);
        } else {
          // Strip any MIME parameters (e.g. "text/plain; charset=utf-8") before
          // taking the subtype, mirroring the daemon's split(";") handling.
          const subtype = (item.type.split(";")[0] || "").split("/")[1] || "bin";
          const ext = subtype.replace(/[^a-z0-9]/gi, "") || "bin";
          // Crypto-based id (mirrors the daemon's randomUUID().slice(0, 8)) so
          // the synthesized name isn't predictable. This is only a hint — the
          // daemon re-sanitizes and re-prefixes the final on-disk name.
          const id = crypto.randomUUID().slice(0, 8);
          files.push(new File([file], `pasted-${id}.${ext}`, { type: item.type }));
        }
      }
      if (files.length > 0) {
        // Capture phase: stop here so xterm's own paste handler doesn't fire too.
        event.preventDefault();
        event.stopImmediatePropagation();
        void handleFilesRef.current(files);
        return;
      }
      // Plain text. Agents get an explicitly-bracketed paste (robust against the
      // mode desync above); every other session kind falls through to xterm.
      if (isLegacyAgentTerminal(session)) {
        const text = clip.getData("text/plain");
        if (!text) {
          return;
        }
        event.preventDefault();
        event.stopImmediatePropagation();
        void api.sendSessionInput(session.id, bracketPaste(text));
      }
    };
    container.addEventListener("dragenter", onDragEnter);
    container.addEventListener("dragover", onDragOver);
    container.addEventListener("dragleave", onDragLeave);
    container.addEventListener("drop", onDrop);
    // Capture phase (true): see onPaste — must run before xterm's textarea handler.
    container.addEventListener("paste", onPaste, true);

    // xterm answers terminal queries (device attributes, cursor position,
    // colours) through onData, the same path as keystrokes. A replayed snapshot
    // can hold queries a program asked long ago; answering them now would type
    // the replies into the live shell as junk at the prompt. So onData is
    // detached while a replay is being parsed (the daemon also strips queries
    // from what it replays). Keystrokes in that instant are dropped with it.
    // Adapted from T3 Code (MIT): apps/web/src/terminal/ghostty/core.ts
    let replayWrites = 0;
    const writeReplay = (chunk: string) => {
      replayWrites += 1;
      term.write(chunk, () => {
        replayWrites -= 1;
      });
    };

    const inputSub = term.onData((data) => {
      if (replayWrites > 0) {
        return;
      }
      if (isTerminalReport(data)) {
        // Every window showing this session is asked for its colours, and a
        // program reads one answer: a second one, late, is typed at the prompt
        // as "]10;rgb:…". The window in use answers, or the last one used.
        if (!isColourReport(data) || answersForTerminals()) {
          void api.sendSessionInput(session.id, data);
        }
        return;
      }
      // The user is responding → clear any bell-driven attention pulse.
      useAppStore.getState().clearSessionAttention(session.id);
      // A Ctrl/Alt latched on the mobile key bar applies to this key. Only a
      // single key is modified: IME commits, pastes and xterm's own reports
      // come back null and go out untouched below.
      const modified = applyLatchedModifiers(session.id, data);
      if (modified !== null) {
        void api.sendSessionInput(session.id, modified);
        return;
      }
      // On mobile there's no Shift modifier to distinguish "newline" from
      // "submit", so a bare Enter from the soft keyboard would submit an agent's
      // prompt mid-compose. Treat the soft-keyboard Enter as "insert newline"
      // (ESC+CR, the same sequence as Shift+Enter above); to submit, the user
      // taps the on-screen ↵ button in MobileKeyBar — that calls
      // sendSessionInput directly, bypassing this handler, so it sends a real CR.
      // Shells keep Enter = run, and desktop is unaffected.
      if (
        softKeysRef.current &&
        isLegacyAgentTerminal(session) &&
        (data === "\r" || data === "\n")
      ) {
        void api.sendSessionInput(session.id, "\x1b\r");
        return;
      }
      void api.sendSessionInput(session.id, data);
    });

    // Track whether the viewport sits above the newest output. Checked on
    // scroll and after each parsed write (output arriving while scrolled up
    // moves the bottom away without a scroll event); the setter bails on an
    // unchanged boolean, so this re-renders only at the transitions.
    const noteScrollPosition = () => {
      const buffer = term.buffer.active;
      setScrolledBack(buffer.viewportY < buffer.baseY);
    };
    const scrollSub = term.onScroll(noteScrollPosition);
    const writeSub = term.onWriteParsed(noteScrollPosition);

    const resizeObserver = new ResizeObserver(() => applyFit());
    resizeObserver.observe(container);

    // After the daemon replays a session's scrollback, force a running agent TUI
    // (claude/codex) to repaint itself. The replay is a `tmux capture-pane`
    // snapshot — a static, imperfect reproduction of a live full-screen TUI. On a
    // fresh mount (e.g. switching projects in the sidebar) the new terminal re-fits
    // to the size the daemon pane ALREADY has, so the follow-up resize is a no-op:
    // no SIGWINCH reaches the agent, it never redraws over the snapshot, and the
    // terminal looks mangled until the next genuine resize (which is why toggling
    // grid/tab view "fixes" it). The replay's arrival (first output chunk — the
    // daemon installs the live subscriber immediately after sending it) is our cue
    // to nudge the pane size by one row and back: two real size changes →
    // SIGWINCHes → a clean self-repaint. Only the daemon pane is resized, never
    // xterm, so xterm's own grid never reflows. Re-armed on every replay (onReset)
    // so a socket reconnect heals the same way.
    let repaintArmed = true;
    let nudgeTimer: ReturnType<typeof setTimeout> | undefined;
    let repaintRaf: number | undefined;
    const forceAgentRepaint = (tries = 0) => {
      if (!repaintArmed) {
        return;
      }
      // The nudge MUST use the real on-screen size. Our trigger is the scrollback
      // replay, and on a fresh mount (a project switch remounts every tab) that
      // replay can arrive BEFORE xterm has measured its character cell, so
      // term.{cols,rows} is still xterm's 80×24 default — nudging it would resize
      // the PTY down to 80×24 (the "shrinks on project switch" bug). applyFit()
      // fits to the real size once measurable.
      applyFit();
      if (!hasLayoutBox(container) || !fit.proposeDimensions()) {
        // Not a real on-screen size yet. If we're VISIBLE but the cell just isn't
        // measured (the replay paints on the next frame), retry on a frame instead
        // of waiting for the next output chunk — an idle agent paused at a prompt
        // sends nothing else, so the mangled capture-pane snapshot would stay
        // garbled until the user types. If hidden, stay armed; the next chunk (or
        // showing the tab) re-triggers us.
        if (hasLayoutBox(container) && tries < 120) {
          cancelAnimationFrame(repaintRaf ?? 0);
          repaintRaf = requestAnimationFrame(() => forceAgentRepaint(tries + 1));
        }
        return;
      }
      repaintArmed = false;
      if (term.rows <= 1) {
        return;
      }
      // Shrink the daemon pane by a row (a genuine change → SIGWINCH)…
      void api.resizeSession(session.id, term.cols, term.rows - 1);
      // …then restore to xterm's CURRENT size (re-read, in case a real resize
      // landed meanwhile) so the agent ends matched to xterm. The gap keeps the
      // two changes from coalescing into one no-op SIGWINCH.
      nudgeTimer = setTimeout(() => {
        void api.resizeSession(session.id, term.cols, term.rows);
      }, REPAINT_NUDGE_MS);
    };

    const stream = api.openSessionOutput(session.id, {
      onData: (chunk) => {
        term.write(chunk);
        forceAgentRepaint();
      },
      onReplay: (chunk) => {
        writeReplay(chunk);
        forceAgentRepaint();
      },
      // The bar below says so in words; here the cursor just stops asking for input.
      onEnd: () => term.write("\x1b[?25l"),
      // Multiplexed socket reconnected, or the daemon is resyncing this
      // terminal → clear before the buffer replay so the existing content
      // isn't duplicated.
      onReset: () => {
        // In order with the writes: output still queued in xterm must not
        // land on the cleared screen ahead of the replay.
        resetAfterQueuedWrites(term);
        repaintArmed = true;
      }
    });

    return () => {
      disposed = true;
      container.removeEventListener("mousedown", onRightMouseDown, true);
      container.removeEventListener("contextmenu", onContextMenu, true);
      container.removeEventListener("pointerdown", notePointer, true);
      linkProvider.dispose();
      container.removeEventListener("touchstart", onTouchStart);
      container.removeEventListener("touchmove", onTouchMove);
      container.removeEventListener("touchend", onTouchEnd);
      container.removeEventListener("touchcancel", onTouchEnd);
      container.removeEventListener("mousedown", swallowSyntheticMouse, true);
      container.removeEventListener("mouseup", swallowSyntheticMouse, true);
      container.removeEventListener("click", swallowSyntheticMouse, true);
      container.removeEventListener("dragenter", onDragEnter);
      container.removeEventListener("dragover", onDragOver);
      container.removeEventListener("dragleave", onDragLeave);
      container.removeEventListener("drop", onDrop);
      container.removeEventListener("paste", onPaste, true);
      inputEl?.removeEventListener("focus", hardenInput);
      stream.close();
      if (nudgeTimer) {
        clearTimeout(nudgeTimer);
      }
      if (repaintRaf) {
        cancelAnimationFrame(repaintRaf);
      }
      inputSub.dispose();
      scrollSub.dispose();
      writeSub.dispose();
      firstRenderFit.dispose();
      resizeObserver.disconnect();
      term.dispose();
      termRef.current = null;
    };
  }, [api, session.id]);

  // Apply a live font-size change (from the mobile A−/A+ buttons) without
  // recreating the terminal: mutate the option, refit (recomputes cols/rows),
  // and push the new size to the daemon PTY — the same path applyFit() uses.
  useEffect(() => {
    const term = termRef.current;
    if (!term) {
      return;
    }
    term.options.fontSize = fontSize;
    // Skip the fit+resize while hidden (same trap as applyFit); setting the
    // option is enough — the reveal-time ResizeObserver fits to the new metrics.
    const container = containerRef.current;
    if (!container || !hasLayoutBox(container)) {
      return;
    }
    try {
      fitRef.current?.fit();
    } catch {
      /* container not measurable yet */
    }
    void api.resizeSession(session.id, term.cols, term.rows);
  }, [fontSize, api, session.id]);

  // The right-click menu's actions. Paste goes where a native paste goes:
  // agents get an explicit bracketed paste (see onPaste), the rest xterm's.
  const pasteFromClipboard = async () => {
    const term = termRef.current;
    if (!term) {
      return;
    }
    let text: string;
    try {
      text = await navigator.clipboard.readText();
    } catch {
      setStatus({ kind: "error", text: "Clipboard unavailable. Allow paste access and try again." });
      return;
    }
    if (!text) {
      return;
    }
    if (isLegacyAgentTerminal(session)) {
      void api.sendSessionInput(session.id, bracketPaste(text));
    } else {
      term.paste(text);
    }
  };
  const menuItems = (open: TerminalMenu): ContextMenuItem[] => {
    // Every action hands the keyboard back to the terminal.
    const then = (action: () => void) => () => {
      action();
      termRef.current?.focus();
    };
    return [
      {
        label: "Copy",
        icon: <Copy size={14} />,
        disabled: !open.selection,
        onClick: then(() => void copyText(open.selection))
      },
      { label: "Paste", icon: <ClipboardPaste size={14} />, onClick: then(() => void pasteFromClipboard()) },
      { label: "Find", icon: <Search size={14} />, onClick: openFind },
      { label: "Select all", icon: <TextSelect size={14} />, onClick: then(() => termRef.current?.selectAll()) },
      {
        label: "Jump to latest",
        icon: <ArrowDownToLine size={14} />,
        disabled: open.atBottom,
        onClick: then(() => termRef.current?.scrollToBottom())
      }
    ];
  };

  // Auto-clear a transient status line so it doesn't linger. An in-flight
  // upload is never timed out: its bar is superseded by the success (null) or
  // error the helper reports when it finishes.
  useEffect(() => {
    if (!status || status.kind === "uploading") {
      return;
    }
    const timer = window.setTimeout(() => setStatus(null), 4000);
    return () => window.clearTimeout(timer);
  }, [status]);

  // Focus the active terminal when it becomes active OR when the view mode
  // toggles (clicking the tab/grid toggle moves focus to that button; switching
  // tabs blurs the previous terminal). Mount-time focus only runs once, so
  // without this typing silently goes nowhere after those interactions.
  useEffect(() => {
    if (active) {
      termRef.current?.focus();
      // Looking at the session acknowledges any bell-driven attention pulse.
      useAppStore.getState().clearSessionAttention(session.id);
    }
  }, [active, viewMode, session.id]);

  useTerminalFindRequests(session.id, openFind);
  const closeFind = () => {
    setFinding(false);
    termRef.current?.focus();
  };

  // The host's box is the positioning context for the overlays; the inner div
  // is the dedicated xterm host the ResizeObserver watches, so the overlays
  // never perturb xterm's fit/layout. From `md` up the pane has rounded
  // corners and its own colour, so the terminal sits inside it as its own
  // surface; a phone gives it every pixel.
  return (
    <div className="flex h-full w-full flex-col md:p-1.5">
      <div className="relative min-h-0 flex-1 overflow-hidden bg-[#0a0a0a] md:rounded-lg">
        <div
          ref={containerRef}
          className={cn(
            // The padding is on xterm's own element: the only one its fit takes off
            // the grid. On this box the last row would sit on the bottom edge.
            "h-full w-full overflow-hidden transition-opacity duration-200 motion-reduce:transition-none [&_.xterm]:h-full [&_.xterm]:p-2 md:[&_.xterm]:px-3 md:[&_.xterm]:py-2.5 [&_.xterm-viewport]:!bg-transparent",
            (!online || exited) && "opacity-60"
          )}
        />
        {finding && <TerminalFind getTerminal={() => termRef.current} onClose={closeFind} inputRef={findInputRef} />}
        {dragging && (
          <div className="pointer-events-none absolute inset-0 flex items-center justify-center bg-black/60 ring-2 ring-inset ring-accent md:rounded-lg">
            <span className="rounded-md bg-neutral-900 px-3 py-1.5 text-ui text-neutral-100 shadow-lg">Drop to attach to this session</span>
          </div>
        )}
        {/* Always mounted so it can fade/slide in and out (150–200ms). */}
        <button
          type="button"
          aria-label="Jump to latest output"
          title="Jump to latest output"
          aria-hidden={!scrolledBack}
          tabIndex={scrolledBack ? 0 : -1}
          // Keep the soft keyboard (and xterm's focus) where it is.
          onPointerDown={(e) => e.preventDefault()}
          onClick={() => {
            termRef.current?.scrollToBottom();
            termRef.current?.focus();
          }}
          className={cn(
            "absolute bottom-3 right-4 z-10 inline-flex h-8 items-center gap-1.5 rounded-lg border border-neutral-700 bg-neutral-900 px-3 text-xs font-medium text-neutral-200 shadow-lg",
            "transition-[opacity,transform,background-color] duration-200 ease-out-expo can-hover:hover:bg-neutral-800 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent motion-reduce:transition-none coarse:h-10 coarse:px-4",
            scrolledBack && !dragging ? "opacity-100" : "pointer-events-none translate-y-2 opacity-0"
          )}
        >
          <ArrowDownToLine size={14} aria-hidden />
          Latest
        </button>
        {status && status.kind === "uploading" ? (
          <div className={cn(NOTE, "w-80")}>
            <UploadProgressBar progress={status.progress} label="Attaching" />
          </div>
        ) : status ? (
          <p role="status" className={cn(NOTE, status.kind === "error" ? "text-danger" : "text-neutral-300")}>
            {status.text}
          </p>
        ) : !online && !exited ? (
          <p role="status" className={cn(NOTE, "flex items-center gap-2 text-neutral-300")}>
            <ActivityPulse size={10} className="text-warn" />
            Reconnecting. What you type now may be lost.
          </p>
        ) : null}
      </div>
      {exited && <TerminalEnded session={session} />}
      {menu && <ContextMenu x={menu.x} y={menu.y} items={menuItems(menu)} onClose={() => setMenu(null)} />}
    </div>
  );
};

/** A short word from the terminal itself, over its bottom left corner. */
const NOTE =
  "pointer-events-none absolute bottom-3 left-3 z-10 max-w-[calc(100%-1.5rem)] animate-rise rounded-lg border border-neutral-700/80 bg-neutral-900 px-3 py-2 text-xs shadow-lg motion-reduce:animate-none [overflow-wrap:anywhere]";

/** The program has ended: how, and the two ways on. What it printed stays above to read and copy. */
const TerminalEnded: React.FC<{ session: SessionSummary }> = ({ session }) => {
  const openTab = useAppStore((s) => s.openTab);
  const closeTab = useAppStore((s) => s.closeTab);
  return (
    <div role="status" className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-2 px-3 pb-2 pt-2.5 md:pb-1">
      <p className="min-w-0 flex-1 basis-24 text-ui text-neutral-300">
        Session ended
        {/* tmux reports its own 0 for whatever the shell left with, so only a failure is worth saying. */}
        {!!session.exitCode && <span className="tabular-nums text-danger"> with exit code {session.exitCode}</span>}
      </p>
      <Button size="sm" variant="ghost" onClick={() => void closeTab(session.id)}>
        Close tab
      </Button>
      {session.kind === "shell" && (
        <Button
          size="sm"
          variant="secondary"
          onClick={() => void openTab({ kind: "shell", refId: session.refId, ...(session.boxId ? { boxId: session.boxId } : {}) })}
        >
          New terminal
        </Button>
      )}
    </div>
  );
};
