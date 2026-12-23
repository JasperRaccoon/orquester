import React, { useRef, useState } from "react";
import {
  AppWindow, Check, Clipboard, Copy, Expand, Info, Keyboard, LayoutGrid, Maximize2, Monitor, MoreHorizontal,
  Plus, Power, RotateCw, Shrink, Volume2, VolumeX, X
} from "lucide-react";
import type { DesktopSummary, DesktopVideoBackend, DesktopWindow, DesktopWindowAction } from "@orquester/api";
import type { DesktopAudioState } from "../../lib/desktop-audio";
import { DESKTOP_FIXED_SIZES, type DesktopPrefs, type DesktopTextSize } from "../../lib/desktop-prefs";
import { cn } from "../../lib/cn";
import { PANE_BAR, PANE_BAR_LINE } from "../files/pane-bar";
import { AdaptiveMenu } from "../ui/adaptive-menu";
import { BottomSheet } from "../ui/sheet";
import { ContextMenu } from "../ui/context-menu";
import { Button } from "../ui/button";
import { Dropdown, DropdownItem, DropdownLabel, DropdownSeparator } from "../ui/dropdown";
import { Glide } from "../ui/glide";
import { IconButton } from "../ui/icon-button";
import { Textarea } from "../ui/input";
import { Segmented } from "../ui/segmented";
import { Tooltip } from "../ui/tooltip";

/** A menu's trigger button gets the toolbar's focus ring (the span inside carries the look). */
const MENU_TRIGGER_BUTTON = "shrink-0 rounded-md focus:outline-none focus-visible:ring-2 focus-visible:ring-accent";

/** The icon inside a menu's own trigger button, in `IconButton`'s look, with its tooltip. */
export const ToolbarTrigger: React.FC<{ label: string; children: React.ReactNode; className?: string }> = ({ label, children, className }) => (
  <Tooltip label={label}>
    <span
      role="img"
      aria-label={label}
      className={cn(
        "relative inline-flex h-7 w-7 items-center justify-center rounded-md text-neutral-400 transition-colors can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 coarse:h-10 coarse:w-10",
        className
      )}
    >
      {children}
    </span>
  </Tooltip>
);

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

/** A window's letter, standing in for the icon the display does not send. */
const WindowTile: React.FC<{ win: DesktopWindow; active: boolean; large?: boolean }> = ({ win, active, large = false }) => (
  <span
    aria-hidden
    className={cn(
      "flex shrink-0 items-center justify-center rounded font-medium transition-colors",
      large ? "h-7 w-7 text-xs" : "h-4 w-4 text-micro",
      active ? "bg-accent-solid/20 text-accent" : "bg-neutral-800 text-neutral-400"
    )}
  >
    {windowInitial(win)}
  </span>
);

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
        "relative flex h-7 min-w-0 max-w-[12rem] shrink-0 items-center gap-1.5 rounded-md pl-1.5 pr-2.5 text-xs font-medium transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent coarse:h-10",
        active ? "text-neutral-50" : "text-neutral-400 can-hover:hover:bg-neutral-800/50 can-hover:hover:text-neutral-200"
      )}
      data-glide={active ? "" : undefined}
    >
      <WindowTile win={win} active={active} />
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
          className="flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-xs font-medium text-neutral-300 transition-colors can-hover:hover:bg-neutral-800 active:bg-neutral-800 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent disabled:opacity-50 coarse:h-10 coarse:px-2.5 coarse:text-ui"
        >
          <LayoutGrid size={15} className="text-neutral-400" />
          {/* The word goes first when the bar is at its tightest (a 320px phone). */}
          <span className="hidden min-[360px]:inline">Windows</span>
          <span className="tabular-nums text-neutral-500">{windows.length}</span>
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
                  "flex min-h-11 min-w-0 flex-1 items-center gap-2.5 rounded-md px-2 text-left text-sm font-medium transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
                  win.id === desktop.activeWindowId
                    ? "bg-neutral-800 text-neutral-50"
                    : "text-neutral-300 can-hover:hover:bg-neutral-800/50 active:bg-neutral-800"
                )}
              >
                <WindowTile win={win} active={win.id === desktop.activeWindowId} large />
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
    <div className="relative flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto [scrollbar-width:none]" role="toolbar" aria-label="Windows">
      <Glide active={desktop.activeWindowId ?? null} className="bg-neutral-800" />
      {windows.length === 0 && <span className="truncate px-1.5 text-xs text-neutral-500">No windows open</span>}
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
      <Tooltip label={reason}>
        <span className="inline-flex shrink-0">
          <IconButton label={reason} title="" disabled className="pointer-events-none">
            <VolumeX size={15} />
          </IconButton>
        </span>
      </Tooltip>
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
        className="flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-xs font-medium text-neutral-300 transition-colors can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-10 coarse:min-w-10 coarse:justify-center"
      >
        <VolumeX size={15} className="text-neutral-400" />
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
        className={cn(audio.error && "text-warn")}
      >
        {prefs.muted || prefs.volume === 0 ? <VolumeX size={15} /> : <Volume2 size={15} />}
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
          className={cn("h-1 w-20 cursor-pointer accent-neutral-300 transition-opacity max-lg:w-14", prefs.muted && "opacity-40")}
        />
      )}
    </div>
  );
};

// ---------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------

const TEXT_SIZES: { value: DesktopTextSize; label: string }[] = [
  { value: "fit", label: "Fit" },
  { value: "large", label: "Large" },
  { value: "medium", label: "Medium" },
  { value: "more", label: "Small" }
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
        <ToolbarTrigger label="View">
          <Monitor size={15} />
        </ToolbarTrigger>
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
          <span className="tabular-nums">
            {size.width} × {size.height}
          </span>
        </DropdownItem>
      ))}
      {prefs.view === "fixed" && !preset && panAvailable && (
        // Only a fixed size can be larger than the tab: how it is shown there.
        <div className="px-1 pb-1.5 pt-1">
          <Segmented
            size="sm"
            fill
            label="Show the fixed display"
            value={pan ? "pan" : "scale"}
            onChange={(fixedMode) => onPrefs({ fixedMode })}
            options={[
              { value: "scale", label: "Scale to fit" },
              { value: "pan", label: "Actual size" }
            ]}
          />
          {pan && <p className="px-1 pt-1.5 text-xs text-neutral-500">Drag the desktop to move around it.</p>}
        </div>
      )}
      {touch && (
        <>
          <DropdownSeparator />
          <DropdownLabel>Text size</DropdownLabel>
          <div className="px-1 pb-1">
            <Segmented
              size="sm"
              fill
              label="Text size"
              value={textSize}
              onChange={(next) => onPrefs({ textSize: next })}
              options={TEXT_SIZES}
            />
          </div>
          <DropdownLabel>Touch input</DropdownLabel>
          <div className="px-1 pb-1.5">
            <Segmented
              size="sm"
              fill
              label="Touch input"
              value={inputMode}
              onChange={(next) => onPrefs({ inputMode: next })}
              options={[
                { value: "trackpad", label: "Trackpad" },
                { value: "touch", label: "Direct touch" }
              ]}
            />
            <p className="px-1 pt-1.5 text-xs text-neutral-500">
              {inputMode === "trackpad" ? "Your finger moves the pointer, as on a laptop." : "The desktop is touched where your finger is."}
            </p>
          </div>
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
              {video.fastUnavailable && <span className="whitespace-normal text-xs text-neutral-500">{video.fastUnavailable}</span>}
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
    <div className="flex flex-col gap-3 p-2 text-xs coarse:p-0">
      <div className="flex flex-col gap-1">
        <div className="flex h-7 items-center justify-between coarse:h-10">
          <span className="font-medium text-neutral-400">From the desktop</span>
          {remoteText && (
            <Button
              size="sm"
              variant="ghost"
              className="-mr-2"
              onClick={() => {
                void navigator.clipboard?.writeText(remoteText).then(
                  () => setCopied(true),
                  () => setCopied(false)
                );
              }}
            >
              {copied ? <Check size={13} className="text-ok" /> : <Copy size={13} />}
              {copied ? "Copied" : "Copy"}
            </Button>
          )}
        </div>
        {remoteText ? (
          <pre className="max-h-32 select-text overflow-auto whitespace-pre-wrap rounded-md bg-neutral-950 px-2.5 py-2 font-mono text-xs text-neutral-300 [overflow-wrap:anywhere]">
            {remoteText}
          </pre>
        ) : (
          <p className="text-neutral-500">What you copy on the desktop shows here.</p>
        )}
      </div>
      <div className="flex flex-col gap-2">
        <span className="font-medium text-neutral-400">To the desktop</span>
        <Textarea
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          rows={3}
          aria-label="Text to send to the desktop's clipboard"
          placeholder="Type or paste text"
          className="resize-y font-mono fine:text-xs"
        />
        <div className="flex items-center justify-between gap-3">
          <span className="min-w-0 text-neutral-500">
            {connected ? "Then paste in the app with Ctrl+V." : "You can send once the desktop is connected."}
          </span>
          <Button
            size="sm"
            disabled={!draft || !connected}
            onClick={() => {
              onSend(draft);
              setCopied(false);
            }}
          >
            Send
          </Button>
        </div>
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
      <ToolbarTrigger label="Clipboard">
        <Clipboard size={15} />
      </ToolbarTrigger>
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
    <>
    <div
      data-desktop-toolbar=""
      className={cn(
        PANE_BAR,
        PANE_BAR_LINE,
        "gap-0.5 px-1.5",
        // Safety net for the tightest phones: scroll the bar rather than clip a control.
        narrow && "overflow-x-auto overscroll-x-contain [scrollbar-width:none]"
      )}
    >
      <DesktopWindows desktop={desktop} narrow={narrow} onAction={props.onWindowAction} />
      {narrow && <div className="flex-1" />}
      <IconButton label="Launch app in this desktop" onClick={props.onLaunchApp}>
        <Plus size={16} />
      </IconButton>
      <DesktopSound desktop={desktop} audio={audio} prefs={prefs} onPrefs={onPrefs} compact={narrow} />
      {!narrow && props.handoff}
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
          className={cn(props.keyboardOpen && "bg-accent-solid/15 text-accent")}
        >
          <Keyboard size={16} />
        </IconButton>
      )}
      {!narrow && (
        <DesktopClipboard remoteText={props.remoteClipboard} connected={props.connected} onSend={props.onSendClipboard} />
      )}
      {!narrow &&
        props.onToggleFullscreen &&
        (props.fullscreen ? (
          // The way out is in words: with Keyboard Lock, Esc alone goes to the desktop.
          <Button size="sm" variant="secondary" title={fullscreenLabel} aria-pressed onClick={props.onToggleFullscreen} className="mx-1">
            <Shrink size={14} /> Exit fullscreen
          </Button>
        ) : (
          <IconButton label={fullscreenLabel} aria-pressed={false} onClick={props.onToggleFullscreen}>
            <Expand size={15} />
          </IconButton>
        ))}
      <AdaptiveMenu
        title={desktop.title}
        align="right"
        width="w-56"
        triggerClassName={MENU_TRIGGER_BUTTON}
        trigger={
          <ToolbarTrigger label="More">
            <MoreHorizontal size={16} />
          </ToolbarTrigger>
        }
      >
        {narrow && (
          <>
            <DropdownItem icon={<Clipboard size={14} />} onClick={() => setClipboardSheet(true)}>
              Clipboard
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
          Apps
          {runningApps > 0 && <span className="text-neutral-500"> · {runningApps} running</span>}
        </DropdownItem>
        <DropdownItem icon={<Info size={14} />} onClick={props.onOpenInfo}>
          Details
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
          <div className="px-2 pb-1">
            <ClipboardPanel remoteText={props.remoteClipboard} connected={props.connected} onSend={props.onSendClipboard} />
          </div>
        </BottomSheet>
      )}
    </div>
    {narrow && props.handoff}
    </>
  );
};
