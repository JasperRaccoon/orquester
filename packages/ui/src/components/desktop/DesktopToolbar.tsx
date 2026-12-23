import React, { useRef, useState } from "react";
import {
  AppWindow, Check, Clipboard, Copy, Expand, Info, Keyboard, LayoutGrid, Maximize2, Monitor, MoreHorizontal,
  Plus, Power, RotateCw, Shrink, Volume2, VolumeX, X
} from "lucide-react";
import type { DesktopSummary, DesktopVideoBackend, DesktopWindow, DesktopWindowAction } from "@orquester/api";
import type { DesktopAudioState } from "../../lib/desktop-audio";
import { DESKTOP_FIXED_SIZES, type DesktopPrefs, type DesktopTextSize } from "../../lib/desktop-prefs";
import { cn } from "../../lib/cn";
import { AdaptiveMenu } from "../ui/adaptive-menu";
import { BottomSheet } from "../ui/sheet";
import { ContextMenu } from "../ui/context-menu";
import { Dropdown, DropdownItem, DropdownLabel, DropdownSeparator } from "../ui/dropdown";
import { IconButton } from "../ui/icon-button";

/** Toolbar icon look for triggers that are wrapped in a menu's own <button>. */
const TRIGGER_CLASS =
  "inline-flex h-7 w-7 items-center justify-center rounded-md text-neutral-400 transition-colors hover:bg-neutral-800 hover:text-neutral-100 coarse:h-10 coarse:w-10";

/** IconButton's touch size: a 40px target on a coarse pointer. */
const TOUCH_ICON = "shrink-0 coarse:h-10 coarse:w-10";

/** A menu's trigger button gets the toolbar's focus ring (the span inside carries the look). */
const MENU_TRIGGER_BUTTON = "shrink-0 rounded-md focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500";

function windowInitial(win: DesktopWindow): string {
  const source = win.wmClass?.trim() || win.title.trim();
  return (source.charAt(0) || "?").toUpperCase();
}

function windowLabel(win: DesktopWindow): string {
  return win.title.trim() || win.wmClass || "Untitled window";
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

const LONG_PRESS_MS = 500;

const WindowPill: React.FC<{
  win: DesktopWindow;
  active: boolean;
  onAction: (action: DesktopWindowAction) => void;
  onMenu: (x: number, y: number) => void;
}> = ({ win, active, onAction, onMenu }) => {
  const press = useRef<{ timer: ReturnType<typeof setTimeout>; x: number; y: number } | null>(null);
  const suppressClick = useRef(false);
  const cancelPress = () => {
    if (press.current) clearTimeout(press.current.timer);
    press.current = null;
  };
  return (
    <button
      type="button"
      title={`${windowLabel(win)} — right-click or long-press for more`}
      aria-pressed={active}
      onClick={() => {
        if (suppressClick.current) {
          suppressClick.current = false;
          return;
        }
        onAction("activate");
      }}
      onContextMenu={(e) => {
        e.preventDefault();
        cancelPress();
        onMenu(e.clientX, e.clientY);
      }}
      onPointerDown={(e) => {
        if (e.pointerType !== "touch") return;
        const { clientX: x, clientY: y } = e;
        cancelPress();
        press.current = {
          x,
          y,
          timer: setTimeout(() => {
            press.current = null;
            suppressClick.current = true;
            onMenu(x, y);
          }, LONG_PRESS_MS)
        };
      }}
      onPointerMove={(e) => {
        const p = press.current;
        if (p && Math.hypot(e.clientX - p.x, e.clientY - p.y) > 10) cancelPress();
      }}
      onPointerUp={cancelPress}
      onPointerCancel={cancelPress}
      className={cn(
        "flex h-7 min-w-0 max-w-[12rem] shrink-0 items-center gap-1.5 rounded-md border px-2 text-xs transition-colors focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:h-9",
        active
          ? "border-neutral-600 bg-neutral-800 text-neutral-100"
          : "border-transparent text-neutral-400 hover:bg-neutral-800 hover:text-neutral-200"
      )}
    >
      <span className="flex h-4 w-4 shrink-0 items-center justify-center rounded bg-neutral-700 text-[10px] font-semibold text-neutral-200">
        {windowInitial(win)}
      </span>
      <span className="truncate">{windowLabel(win)}</span>
    </button>
  );
};

const DesktopWindows: React.FC<{
  desktop: DesktopSummary;
  narrow: boolean;
  onAction: (win: DesktopWindow, action: DesktopWindowAction) => void;
}> = ({ desktop, narrow, onAction }) => {
  const [menu, setMenu] = useState<{ x: number; y: number; win: DesktopWindow } | null>(null);
  const [sheetOpen, setSheetOpen] = useState(false);
  const windows = desktop.windows;

  if (narrow) {
    return (
      <>
        <button
          type="button"
          onClick={() => setSheetOpen(true)}
          disabled={windows.length === 0}
          aria-label={`Windows (${windows.length})`}
          title="Windows"
          className="flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-xs text-neutral-300 transition-colors hover:bg-neutral-800 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 disabled:opacity-50 coarse:h-10 coarse:px-3"
        >
          <LayoutGrid size={14} />
          {/* The word goes first when the bar is at its tightest (a 320px phone). */}
          <span className="hidden min-[360px]:inline">Windows</span>
          <span className="tabular-nums">{windows.length}</span>
        </button>
        <BottomSheet open={sheetOpen} onClose={() => setSheetOpen(false)} title={`Windows (${windows.length})`}>
          {windows.map((win) => (
            <div key={win.id} className="flex items-center gap-1 py-0.5">
              <button
                type="button"
                onClick={() => {
                  onAction(win, "activate");
                  setSheetOpen(false);
                }}
                className={cn(
                  "flex min-w-0 flex-1 items-center gap-2 rounded-md px-2 py-2.5 text-left transition-colors focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500",
                  win.id === desktop.activeWindowId ? "bg-neutral-800 text-neutral-100" : "text-neutral-300 hover:bg-neutral-800"
                )}
              >
                <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded bg-neutral-700 text-xs font-semibold">
                  {windowInitial(win)}
                </span>
                <span className="truncate" title={windowLabel(win)}>{windowLabel(win)}</span>
              </button>
              <IconButton label="Maximize" className="h-10 w-10" onClick={() => onAction(win, "maximize")}>
                <Maximize2 size={16} />
              </IconButton>
              <IconButton label="Close window" className="h-10 w-10" onClick={() => onAction(win, "close")}>
                <X size={16} />
              </IconButton>
            </div>
          ))}
          {windows.length === 0 && (
            <p className="px-2 py-3 text-sm text-neutral-500">No windows open. Use + in the toolbar to launch an app.</p>
          )}
        </BottomSheet>
      </>
    );
  }

  return (
    <div className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto" role="toolbar" aria-label="Windows">
      {windows.length === 0 && <span className="truncate px-1 text-xs text-neutral-600">No windows</span>}
      {windows.map((win) => (
        <WindowPill
          key={win.id}
          win={win}
          active={win.id === desktop.activeWindowId}
          onAction={(action) => onAction(win, action)}
          onMenu={(x, y) => setMenu({ x, y, win })}
        />
      ))}
      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          onClose={() => setMenu(null)}
          items={[
            { label: "Activate", icon: <AppWindow size={14} />, onClick: () => onAction(menu.win, "activate") },
            { label: "Maximize", icon: <Maximize2 size={14} />, onClick: () => onAction(menu.win, "maximize") },
            { label: "Close", icon: <X size={14} />, danger: true, onClick: () => onAction(menu.win, "close") }
          ]}
        />
      )}
    </div>
  );
};

// ---------------------------------------------------------------------------
// Sound
// ---------------------------------------------------------------------------

function audioUnavailableReason(desktop: DesktopSummary, audio: DesktopAudioState): string | null {
  if (desktop.audio === "unavailable") return "Sound is unavailable for this desktop (no PulseAudio or ffmpeg on the host)";
  if (audio.decoder === "none") return "This browser can't decode the desktop's Opus audio";
  if (audio.serverState?.audio === "unavailable") return audio.serverState.reason ?? "The desktop's audio stream is unavailable";
  return null;
}

const DesktopSound: React.FC<{
  desktop: DesktopSummary;
  audio: DesktopAudioState;
  prefs: DesktopPrefs;
  onPrefs: (patch: Partial<DesktopPrefs>) => void;
  compact: boolean;
}> = ({ desktop, audio, prefs, onPrefs, compact }) => {
  const reason = audioUnavailableReason(desktop, audio);
  if (reason) {
    return (
      <span title={reason} className="inline-flex shrink-0">
        <IconButton label={reason} disabled className={cn(TOUCH_ICON, "pointer-events-none opacity-40")}>
          <VolumeX size={14} />
        </IconButton>
      </span>
    );
  }
  if (!audio.unlocked) {
    return (
      <button
        type="button"
        title="Enable sound"
        // unlock() must run inside the click: browsers only let a user gesture
        // start an AudioContext.
        onClick={() => void audio.unlock()}
        aria-label="Enable sound"
        className="flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-xs text-neutral-300 transition-colors hover:bg-neutral-800 hover:text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:h-10 coarse:min-w-10 coarse:justify-center"
      >
        <Volume2 size={14} />
        {!compact && <span>Enable sound</span>}
      </button>
    );
  }
  return (
    <div className="flex shrink-0 items-center gap-1" title={audio.error ?? undefined}>
      <IconButton
        label={prefs.muted ? "Unmute" : "Mute"}
        aria-pressed={prefs.muted}
        onClick={() => onPrefs({ muted: !prefs.muted })}
        className={cn(TOUCH_ICON, audio.error && "text-warn-500")}
      >
        {prefs.muted || prefs.volume === 0 ? <VolumeX size={14} /> : <Volume2 size={14} />}
      </IconButton>
      {!compact && (
        <input
          type="range"
          min={0}
          max={1}
          step={0.05}
          value={prefs.volume}
          aria-label="Volume"
          onChange={(e) => onPrefs({ volume: Number(e.target.value), muted: false })}
          className="h-1 w-20 cursor-pointer accent-neutral-300 max-lg:w-14"
        />
      )}
    </div>
  );
};

// ---------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------

const TEXT_SIZES: { id: DesktopTextSize; label: string }[] = [
  { id: "fit", label: "Fit" },
  { id: "large", label: "Large" },
  { id: "medium", label: "Medium" },
  { id: "more", label: "More space" }
];

/** The View menu's Video choice (spec 2026-11-10 R4.1); null while the daemon does not know voxl. */
export interface DesktopVideoChoice {
  current: DesktopVideoBackend;
  /** A switch is in flight. */
  busy: boolean;
  /** Why Fast cannot be used here (the host's voxl, this browser), or null when it can. */
  fastUnavailable: string | null;
  onChange: (video: DesktopVideoBackend) => void;
}

const DesktopViewMenu: React.FC<{
  video: DesktopVideoChoice | null;
  prefs: DesktopPrefs;
  onPrefs: (patch: Partial<DesktopPrefs>) => void;
  /** Touch devices: the input mode and text-size presets. */
  touch: boolean;
  /** Actual size (drag to pan) is offered: not while touch drives the view (pinch zoom does that). */
  panAvailable: boolean;
}> = ({ video, prefs, onPrefs, touch, panAvailable }) => {
  // A text-size preset sizes the display itself; picking a display size ends it.
  const preset = touch && prefs.textSize !== undefined && prefs.textSize !== "fit";
  const endPreset: Partial<DesktopPrefs> = preset ? { textSize: "fit" } : {};
  const fixed = prefs.view === "fixed" && !preset ? prefs.fixedSize : undefined;
  const mode = prefs.fixedMode ?? "scale";
  const pan = panAvailable && mode === "pan";
  const mark = (on: boolean) => (on ? <Check size={14} /> : <span />);
  const inputMode = prefs.inputMode ?? "trackpad";
  const textSize = prefs.textSize ?? "fit";
  return (
    <AdaptiveMenu
      title="View"
      align="right"
      width="w-60"
      triggerClassName={MENU_TRIGGER_BUTTON}
      trigger={
        <span className={TRIGGER_CLASS} title="View" aria-label="View">
          <Monitor size={14} />
        </span>
      }
    >
      <DropdownLabel>Display size</DropdownLabel>
      <DropdownItem icon={mark(prefs.view === "fit" && !preset)} onClick={() => onPrefs({ view: "fit", ...endPreset })}>
        Fit to tab
      </DropdownItem>
      {DESKTOP_FIXED_SIZES.map((size) => (
        <DropdownItem
          key={`${size.width}x${size.height}`}
          icon={mark(fixed?.width === size.width && fixed.height === size.height)}
          onClick={() => onPrefs({ view: "fixed", fixedSize: { ...size }, fixedMode: mode, ...endPreset })}
        >
          Fixed {size.width} × {size.height}
        </DropdownItem>
      ))}
      <DropdownSeparator />
      <DropdownLabel>Fixed display</DropdownLabel>
      <DropdownItem
        icon={mark(prefs.view === "fixed" && !preset && !pan)}
        disabled={prefs.view !== "fixed" || preset}
        onClick={() => onPrefs({ fixedMode: "scale" })}
      >
        Scale to fit
      </DropdownItem>
      <DropdownItem
        icon={mark(prefs.view === "fixed" && !preset && pan)}
        disabled={prefs.view !== "fixed" || preset || !panAvailable}
        onClick={() => onPrefs({ fixedMode: "pan" })}
      >
        Actual size (drag to pan)
      </DropdownItem>
      {touch && (
        <>
          <DropdownSeparator />
          <DropdownLabel>Text size</DropdownLabel>
          {TEXT_SIZES.map((size) => (
            <DropdownItem key={size.id} icon={mark(textSize === size.id)} onClick={() => onPrefs({ textSize: size.id })}>
              {size.label}
            </DropdownItem>
          ))}
          <DropdownSeparator />
          <DropdownLabel>Touch input</DropdownLabel>
          <DropdownItem icon={mark(inputMode === "trackpad")} onClick={() => onPrefs({ inputMode: "trackpad" })}>
            Trackpad
          </DropdownItem>
          <DropdownItem icon={mark(inputMode === "touch")} onClick={() => onPrefs({ inputMode: "touch" })}>
            Touch
          </DropdownItem>
        </>
      )}
      {video && (
        <>
          <DropdownSeparator />
          <DropdownLabel>Video</DropdownLabel>
          <DropdownItem
            icon={mark(video.current === "voxl")}
            disabled={video.busy || (video.fastUnavailable !== null && video.current !== "voxl")}
            onClick={() => video.onChange("voxl")}
          >
            <span className="flex min-w-0 flex-col">
              <span>Fast (H.264)</span>
              {video.fastUnavailable && <span className="truncate text-[11px] text-neutral-500">{video.fastUnavailable}</span>}
            </span>
          </DropdownItem>
          <DropdownItem icon={mark(video.current === "rfb")} disabled={video.busy} onClick={() => video.onChange("rfb")}>
            Compatible (VNC)
          </DropdownItem>
        </>
      )}
    </AdaptiveMenu>
  );
};

// ---------------------------------------------------------------------------
// Clipboard
// ---------------------------------------------------------------------------

/** The clipboard panel's contents: the desktop's last copy, and text to send it. */
const ClipboardPanel: React.FC<{
  remoteText: string | null;
  connected: boolean;
  onSend: (text: string) => void;
}> = ({ remoteText, connected, onSend }) => {
  const [draft, setDraft] = useState("");
  const [copied, setCopied] = useState(false);
  return (
    <div className="flex flex-col gap-2 p-1 text-xs">
      <div className="flex items-center justify-between">
        <span className="font-medium uppercase tracking-wider text-neutral-500">From desktop</span>
        <button
          type="button"
          disabled={!remoteText}
          onClick={() => {
            if (!remoteText) return;
            void navigator.clipboard?.writeText(remoteText).then(
              () => setCopied(true),
              () => setCopied(false)
            );
          }}
          className="flex items-center gap-1 rounded px-1.5 py-0.5 text-neutral-300 transition-colors hover:bg-neutral-800 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 disabled:opacity-40 coarse:min-h-9 coarse:px-2.5"
        >
          {copied ? <Check size={12} /> : <Copy size={12} />}
          {copied ? "Copied" : "Copy"}
        </button>
      </div>
      <pre className="max-h-32 min-h-[2.5rem] overflow-auto whitespace-pre-wrap break-words rounded border border-neutral-800 bg-neutral-950 p-2 font-mono text-[11px] text-neutral-300 [overflow-wrap:anywhere]">
        {remoteText || <span className="italic text-neutral-600">Nothing copied on the desktop yet.</span>}
      </pre>
      <span className="font-medium uppercase tracking-wider text-neutral-500">Send to desktop</span>
      <textarea
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        rows={3}
        aria-label="Text to send to the desktop's clipboard"
        placeholder="Text for the desktop's clipboard"
        // 16px on phones: a smaller field makes iOS zoom the page on focus.
        className="w-full resize-y rounded border border-neutral-700 bg-neutral-900 p-2 font-mono text-base text-neutral-200 outline-none transition-colors focus:border-neutral-500 sm:text-[11px]"
      />
      <div className="flex items-center justify-between gap-2">
        <span className="min-w-0 text-neutral-500">
          {connected ? "Then paste in the app with Ctrl+V." : "Not connected to the desktop yet — Send turns on once it is."}
        </span>
        <button
          type="button"
          disabled={!draft || !connected}
          onClick={() => {
            onSend(draft);
            setCopied(false);
          }}
          className="shrink-0 rounded-md bg-neutral-200 px-2.5 py-1 font-medium text-neutral-900 transition-colors hover:bg-neutral-50 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 disabled:opacity-40 coarse:min-h-9 coarse:px-4"
        >
          Send
        </button>
      </div>
    </div>
  );
};

const DesktopClipboard: React.FC<{
  remoteText: string | null;
  connected: boolean;
  onSend: (text: string) => void;
}> = (props) => (
  <Dropdown
    role="dialog"
    ariaLabel="Clipboard"
    align="right"
    width="w-80"
    triggerClassName={MENU_TRIGGER_BUTTON}
    trigger={
      <span className={TRIGGER_CLASS} title="Clipboard" aria-label="Clipboard">
        <Clipboard size={14} />
      </span>
    }
  >
    <ClipboardPanel {...props} />
  </Dropdown>
);

// ---------------------------------------------------------------------------
// Toolbar
// ---------------------------------------------------------------------------

export interface DesktopToolbarProps {
  desktop: DesktopSummary;
  narrow: boolean;
  /** A touch device (a coarse pointer, or a touch seen): the keyboard button and touch options show. */
  touch: boolean;
  /** Actual size (drag to pan) is offered (not while touch drives the view). */
  panAvailable: boolean;
  prefs: DesktopPrefs;
  onPrefs: (patch: Partial<DesktopPrefs>) => void;
  /** The Video choice in the View menu, or null to hide it. */
  video: DesktopVideoChoice | null;
  audio: DesktopAudioState;
  connected: boolean;
  remoteClipboard: string | null;
  keyboardOpen: boolean;
  onToggleKeyboard: () => void;
  fullscreen: boolean;
  /** Null when the browser cannot go fullscreen (iPhone Safari). */
  onToggleFullscreen: (() => void) | null;
  /** Keyboard Lock exists (Chromium): fullscreen sends Ctrl+W, Esc and the like to the desktop. */
  fullscreenLocksKeys: boolean;
  onSendClipboard: (text: string) => void;
  onWindowAction: (win: DesktopWindow, action: DesktopWindowAction) => void;
  onLaunchApp: () => void;
  onOpenApps: () => void;
  onOpenInfo: () => void;
  onRestart: () => void;
  onStop: () => void;
  onCloseTab: () => void;
  /** The agent handoff's controls (`handoff/DesktopHandoff.tsx`), beside the View menu. */
  handoff?: React.ReactNode;
}

export const DesktopToolbar: React.FC<DesktopToolbarProps> = (props) => {
  const { desktop, narrow, prefs, onPrefs, audio } = props;
  const runningApps = desktop.apps.filter((a) => a.status !== "exited").length;
  // A phone's bar has no room for every control at a touch size: Clipboard and
  // Fullscreen move into the More menu (the clipboard then opens as a sheet).
  const [clipboardSheet, setClipboardSheet] = useState(false);
  const fullscreenLabel = props.fullscreenLocksKeys
    ? props.fullscreen ? "Exit fullscreen (hold Esc)" : "Fullscreen: shortcuts like Ctrl+W go to the desktop"
    : props.fullscreen ? "Exit fullscreen (Esc)" : "Fullscreen";
  return (
    <div
      data-desktop-toolbar=""
      className={cn(
        "flex h-9 shrink-0 items-center gap-1 border-b border-neutral-800 bg-neutral-900/40 px-2 coarse:h-12",
        // Safety net for the tightest phones: scroll the bar rather than clip a control.
        narrow && "overflow-x-auto overscroll-x-contain [scrollbar-width:none]"
      )}
    >
      <DesktopWindows desktop={desktop} narrow={narrow} onAction={props.onWindowAction} />
      {narrow && <div className="flex-1" />}
      <IconButton label="Launch app in this desktop" onClick={props.onLaunchApp} className={TOUCH_ICON}>
        <Plus size={14} />
      </IconButton>
      <DesktopSound desktop={desktop} audio={audio} prefs={prefs} onPrefs={onPrefs} compact={narrow} />
      {props.handoff}
      <DesktopViewMenu video={props.video} prefs={prefs} onPrefs={onPrefs} touch={props.touch} panAvailable={props.panAvailable} />
      {props.touch && (
        // Focusing inside a button CLICK is the trusted-gesture path iOS
        // reliably raises the soft keyboard for.
        <IconButton
          label={props.keyboardOpen ? "Hide keyboard" : "Show keyboard"}
          aria-pressed={props.keyboardOpen}
          // Don't take focus from the hidden input: the toggle reads it.
          onPointerDown={(e) => e.preventDefault()}
          onClick={props.onToggleKeyboard}
          className={cn(TOUCH_ICON, props.keyboardOpen && "bg-neutral-800 text-neutral-100")}
        >
          <Keyboard size={14} />
        </IconButton>
      )}
      {!narrow && (
        <DesktopClipboard remoteText={props.remoteClipboard} connected={props.connected} onSend={props.onSendClipboard} />
      )}
      {!narrow && props.onToggleFullscreen && (
        <IconButton
          label={fullscreenLabel}
          aria-pressed={props.fullscreen}
          onClick={props.onToggleFullscreen}
          className={cn(TOUCH_ICON, props.fullscreen && "bg-neutral-800 text-neutral-100")}
        >
          {props.fullscreen ? <Shrink size={14} /> : <Expand size={14} />}
        </IconButton>
      )}
      <AdaptiveMenu
        title={desktop.title}
        align="right"
        width="w-56"
        triggerClassName={MENU_TRIGGER_BUTTON}
        trigger={
          <span className={TRIGGER_CLASS} title="More" aria-label="More">
            <MoreHorizontal size={14} />
          </span>
        }
      >
        {narrow && (
          <>
            <DropdownItem icon={<Clipboard size={14} />} onClick={() => setClipboardSheet(true)}>
              Clipboard…
            </DropdownItem>
            {props.onToggleFullscreen && (
              <DropdownItem
                icon={props.fullscreen ? <Shrink size={14} /> : <Expand size={14} />}
                onClick={props.onToggleFullscreen}
              >
                {props.fullscreen ? "Exit fullscreen" : "Fullscreen"}
              </DropdownItem>
            )}
            <DropdownSeparator />
          </>
        )}
        <DropdownItem icon={<AppWindow size={14} />} onClick={props.onOpenApps}>
          Apps ({runningApps} running)…
        </DropdownItem>
        <DropdownItem icon={<Info size={14} />} onClick={props.onOpenInfo}>
          Info…
        </DropdownItem>
        <DropdownSeparator />
        <DropdownItem icon={<RotateCw size={14} />} onClick={props.onRestart} disabled={desktop.status === "starting"}>
          Restart desktop
        </DropdownItem>
        <DropdownItem icon={<Power size={14} />} onClick={props.onStop} disabled={desktop.status === "stopped"}>
          Stop desktop
        </DropdownItem>
        <DropdownSeparator />
        <DropdownItem icon={<X size={14} />} onClick={props.onCloseTab}>
          Close tab
        </DropdownItem>
      </AdaptiveMenu>
      {narrow && (
        <BottomSheet open={clipboardSheet} onClose={() => setClipboardSheet(false)} title="Clipboard">
          <div className="px-2">
            <ClipboardPanel remoteText={props.remoteClipboard} connected={props.connected} onSend={props.onSendClipboard} />
          </div>
        </BottomSheet>
      )}
    </div>
  );
};
