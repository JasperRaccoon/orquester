/**
 * The editor tab's toolbar. On the left what this is:
 * the workflow's name (renamed in place) and whether it is saved. On the right
 * what to do with it, from the canvas outwards: undo/redo and Tidy up, the
 * Editor | Runs switch, Settings, the enabled switch (refused while it has
 * errors) and Run now, the one primary action. Zoom belongs to the canvas,
 * which has its own controls.
 *
 * It lays itself out by its OWN width (a grid cell, a tablet beside the
 * sidebar): narrower, labels fold into their icons, then the canvas tools into
 * one menu; nothing runs off the edge.
 */

import React, { useEffect, useRef, useState } from "react";
import {
  AlertCircle,
  Check,
  CloudOff,
  LayoutGrid,
  Loader2,
  Maximize,
  Minus,
  MoreHorizontal,
  Play,
  Plus,
  Redo2,
  Settings2,
  Undo2
} from "lucide-react";

import { WORKFLOW_LIMITS } from "@orquester/api";

import { useElementWidth } from "../../hooks/use-element-width";
import { cn } from "../../lib/cn";
import { isComposingKey } from "../../lib/ime";
import type { EditorSaveState } from "../../lib/workflows/editor-store";
import { ActivityPulse } from "../ui/activity-pulse";
import { Button } from "../ui/button";
import { IconButton } from "../ui/icon-button";
import { Kbd } from "../ui/kbd";
import { Popover } from "./ui/Popover";
import { FOCUS_RING, Segmented } from "./ui/controls";

export type EditorMode = "editor" | "runs";

export interface EditorToolbarProps {
  name: string;
  onRename: (name: string) => void;
  enabled: boolean;
  onToggleEnabled: (enabled: boolean) => void;
  /** Why enabling is refused (errors), else null. */
  enableRefusal: string | null;
  saveState: EditorSaveState;
  saveError: string | null;
  onRetrySave: () => void;
  canUndo: boolean;
  canRedo: boolean;
  onUndo: () => void;
  onRedo: () => void;
  onTidy: () => void;
  onZoomIn: () => void;
  onZoomOut: () => void;
  onFit: () => void;
  mode: EditorMode;
  onMode: (mode: EditorMode) => void;
  /** Live runs of this workflow (the activity pulse on Runs). */
  liveRuns: number;
  runButtonRef: React.Ref<HTMLButtonElement>;
  onRunNow: () => void;
  onSettings: () => void;
  readOnly: boolean;
}

/**
 * How much room the toolbar has: everything, labels folded, the essentials, or — a narrow window
 * beside the workflows sidebar, a grid cell — the canvas tools folded into one "More" menu.
 */
type Density = "full" | "compact" | "tight" | "minimal";
function densityOf(width: number): Density {
  return width >= 1000 ? "full" : width >= 760 ? "compact" : width >= 560 ? "tight" : "minimal";
}

/** One row of the folded canvas tools. */
const MenuRow: React.FC<{
  icon: React.ReactNode;
  label: string;
  hint?: string;
  disabled?: boolean;
  onClick: () => void;
}> = ({ icon, label, hint, disabled, onClick }) => (
  <button
    type="button"
    disabled={disabled}
    onClick={onClick}
    className={cn(
      "flex h-8 w-full items-center gap-2.5 rounded-md px-2 text-left text-ui text-neutral-200 transition-colors coarse:h-11 coarse:text-sm",
      "hover:bg-neutral-800 active:bg-neutral-700/70 disabled:pointer-events-none disabled:opacity-35",
      FOCUS_RING
    )}
  >
    <span aria-hidden className="flex w-4 shrink-0 justify-center text-neutral-400">
      {icon}
    </span>
    <span className="min-w-0 flex-1 truncate">{label}</span>
    {hint ? <Kbd>{hint}</Kbd> : null}
  </button>
);

const SaveState: React.FC<{ state: EditorSaveState; error: string | null; onRetry: () => void; iconOnly: boolean }> = ({
  state,
  error,
  onRetry,
  iconOnly
}) => {
  // Folded to its icon, the words stay for a screen reader and as the tooltip.
  const words = (text: string): React.ReactNode => <span className={cn(iconOnly && "sr-only")}>{text}</span>;
  if (state === "error") {
    return (
      <button
        type="button"
        onClick={onRetry}
        title={error ? `Couldn't save: ${error} — click to retry` : "Couldn't save — click to retry"}
        className={cn(
          "inline-flex h-7 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-md px-2 text-xs text-danger transition-colors hover:bg-danger-soft/30 coarse:h-10",
          FOCUS_RING
        )}
      >
        <CloudOff size={13} aria-hidden />
        {words("Not saved · Retry")}
      </button>
    );
  }
  if (state === "conflict") {
    return (
      <span title="Changed elsewhere" className="inline-flex h-7 shrink-0 items-center gap-1.5 whitespace-nowrap px-1 text-xs text-warn">
        <AlertCircle size={13} aria-hidden />
        {words("Changed elsewhere")}
      </span>
    );
  }
  const saving = state === "saving" || state === "pending";
  return (
    <span
      title={saving ? "Saving…" : "Saved"}
      className="inline-flex h-7 shrink-0 items-center gap-1.5 whitespace-nowrap px-1 text-xs text-neutral-400"
      aria-live="polite"
    >
      {saving ? <Loader2 size={12} aria-hidden className="motion-safe:animate-spin" /> : <Check size={12} aria-hidden className="text-neutral-500" />}
      {words(saving ? "Saving…" : "Saved")}
    </span>
  );
};

/** The draft of a workflow's name: follows `name` while it is not being edited, renames on Enter or blur. */
export function useWorkflowNameField(name: string, onRename: (name: string) => void) {
  const [text, setText] = useState(name);
  const focused = useRef(false);
  useEffect(() => {
    if (!focused.current) setText(name);
  }, [name]);
  const inputProps = {
    value: text,
    maxLength: WORKFLOW_LIMITS.maxNameLength,
    onFocus: () => {
      focused.current = true;
    },
    onChange: (event: React.ChangeEvent<HTMLInputElement>) => setText(event.target.value),
    onBlur: () => {
      focused.current = false;
      const next = text.trim();
      if (next.length === 0) setText(name);
      else if (next !== name) onRename(next.slice(0, WORKFLOW_LIMITS.maxNameLength));
    },
    onKeyDown: (event: React.KeyboardEvent<HTMLInputElement>) => {
      if (event.key !== "Enter" || isComposingKey(event)) return;
      event.preventDefault();
      event.currentTarget.blur();
    }
  };
  return { text, setText, inputProps };
}

const NameInput: React.FC<{ name: string; onRename: (name: string) => void; readOnly: boolean }> = ({ name, onRename, readOnly }) => {
  const { text, setText, inputProps } = useWorkflowNameField(name, onRename);
  return (
    // One track that never outgrows the box (`minmax(0,1fr)`): a long name scrolls inside the field
    // instead of spilling over the switch beside it.
    <span className="relative inline-grid min-w-[80px] max-w-[min(360px,32vw)] shrink grid-cols-[minmax(0,1fr)] items-center" title={name}>
      {/* The invisible twin sizes the field to its text. */}
      <span
        aria-hidden
        className="invisible col-start-1 row-start-1 overflow-hidden whitespace-pre pl-2 pr-3 text-sm font-semibold coarse:text-base"
      >
        {text || " "}
      </span>
      <input
        {...inputProps}
        readOnly={readOnly}
        aria-label="Workflow name"
        // Its own width is the twin's, not the browser's twenty characters.
        size={1}
        onKeyDown={(event) => {
          inputProps.onKeyDown(event);
          if (event.key === "Escape" && !isComposingKey(event)) {
            const input = event.currentTarget;
            event.preventDefault();
            event.stopPropagation();
            setText(name);
            requestAnimationFrame(() => input.blur());
          }
        }}
        className={cn(
          "col-start-1 row-start-1 h-8 w-full min-w-0 truncate rounded-md border border-transparent bg-transparent px-2 text-sm font-semibold text-neutral-50 transition-[background-color,border-color,box-shadow] duration-150 coarse:h-10 coarse:text-base",
          "can-hover:hover:bg-neutral-800/60 focus:border-accent focus:bg-neutral-900/60 focus:text-clip focus:outline-none focus:ring-[3px] focus:ring-accent-solid/25"
        )}
      />
    </span>
  );
};

/** The shared `Switch`'s pill, drawn inside a control that carries the role and the word itself. */
export const SwitchTrack: React.FC<{ on: boolean; className?: string }> = ({ on, className }) => (
  <span
    aria-hidden
    className={cn(
      "relative inline-flex h-5 w-9 shrink-0 rounded-full transition-colors duration-150 ease-out",
      on ? "bg-accent-solid" : "bg-neutral-700 [[data-mode=light]_&]:bg-neutral-500",
      className
    )}
  >
    <span
      className={cn(
        "absolute top-[3px] h-3.5 rounded-full bg-white shadow-sm transition-[left,right] duration-200 ease-out-expo motion-reduce:transition-none",
        on ? "left-[19px] right-[3px]" : "left-[3px] right-[19px]"
      )}
    />
  </span>
);

export const EditorToolbar: React.FC<EditorToolbarProps> = (props) => {
  const { readOnly, mode } = props;
  const editing = mode === "editor";
  const enableBlocked = !props.enabled && props.enableRefusal !== null;
  const [measure, measured] = useElementWidth<HTMLDivElement, Density>(densityOf);
  const density = measured ?? "full";
  const minimal = density === "minimal";
  const narrow = density === "tight" || minimal;
  const moreRef = useRef<HTMLButtonElement | null>(null);
  const [moreOpen, setMoreOpen] = useState(false);
  useEffect(() => {
    if (!minimal || !editing) setMoreOpen(false);
  }, [minimal, editing]);
  const fromMenu = (action: () => void) => () => {
    setMoreOpen(false);
    action();
  };
  return (
    <div
      ref={measure}
      className="flex h-12 min-w-0 shrink-0 items-center gap-1 overflow-hidden border-b border-neutral-800 bg-neutral-950 pl-2 pr-2.5 coarse:h-14 short:h-11"
    >
      <NameInput name={props.name} onRename={props.onRename} readOnly={readOnly} />
      <SaveState state={props.saveState} error={props.saveError} onRetry={props.onRetrySave} iconOnly={density !== "full"} />

      <div className="ml-auto flex shrink-0 items-center gap-0.5">
        {editing && minimal ? (
          <>
            <IconButton
              ref={moreRef}
              type="button"
              label="More editor actions"
              aria-haspopup="dialog"
              aria-expanded={moreOpen}
              onClick={() => setMoreOpen((open) => !open)}
              className={cn(moreOpen && "bg-neutral-800 text-neutral-100")}
            >
              <MoreHorizontal size={16} />
            </IconButton>
            <Popover
              open={moreOpen}
              anchor={{ element: moreRef.current }}
              onClose={() => setMoreOpen(false)}
              ignoreOutside={(target) => moreRef.current?.contains(target) ?? false}
              align="end"
              ariaLabel="Editor actions"
              className="w-[220px] max-w-[calc(100vw-16px)]"
            >
              <div className="min-h-0 space-y-0.5 overflow-y-auto p-1.5">
                <MenuRow
                  icon={<Undo2 size={15} />}
                  label="Undo"
                  hint="⌘/Ctrl Z"
                  disabled={readOnly || !props.canUndo}
                  onClick={fromMenu(props.onUndo)}
                />
                <MenuRow
                  icon={<Redo2 size={15} />}
                  label="Redo"
                  hint="⌘/Ctrl ⇧ Z"
                  disabled={readOnly || !props.canRedo}
                  onClick={fromMenu(props.onRedo)}
                />
                <MenuRow icon={<LayoutGrid size={14} />} label="Tidy up" disabled={readOnly} onClick={fromMenu(props.onTidy)} />
                <div aria-hidden className="mx-1 my-1 h-px bg-neutral-800" />
                <MenuRow icon={<Maximize size={14} />} label="Fit to view" hint="⇧ 1" onClick={fromMenu(props.onFit)} />
                <MenuRow icon={<Plus size={15} />} label="Zoom in" onClick={fromMenu(props.onZoomIn)} />
                <MenuRow icon={<Minus size={15} />} label="Zoom out" onClick={fromMenu(props.onZoomOut)} />
              </div>
            </Popover>
          </>
        ) : editing ? (
          <>
            <IconButton type="button" label="Undo" shortcut="⌘/Ctrl Z" disabled={readOnly || !props.canUndo} onClick={props.onUndo}>
              <Undo2 size={16} />
            </IconButton>
            <IconButton type="button" label="Redo" shortcut="⌘/Ctrl ⇧ Z" disabled={readOnly || !props.canRedo} onClick={props.onRedo}>
              <Redo2 size={16} />
            </IconButton>
            <IconButton type="button" label="Tidy up" title="Tidy up: lay the blocks out left to right" disabled={readOnly} onClick={props.onTidy}>
              <LayoutGrid size={15} />
            </IconButton>
          </>
        ) : null}
        <Segmented<EditorMode>
          label="Editor or runs"
          value={mode}
          onChange={props.onMode}
          className={cn(minimal ? "mx-1 w-[128px]" : density === "tight" ? "mx-2 w-[136px]" : "mx-2.5 w-[156px]")}
          options={[
            { id: "editor", label: "Editor" },
            {
              id: "runs",
              label: (
                <>
                  {props.liveRuns > 0 ? <ActivityPulse size={9} label={`${props.liveRuns} running`} /> : null}
                  Runs
                </>
              )
            }
          ]}
        />
        <IconButton type="button" label="Workflow settings" onClick={props.onSettings}>
          <Settings2 size={16} />
        </IconButton>
        <button
          type="button"
          role="switch"
          aria-checked={props.enabled}
          aria-label={props.enabled ? "Enabled — its triggers fire" : "Disabled — no triggers; runs on Run now, or when another workflow calls it"}
          title={
            enableBlocked
              ? props.enableRefusal!
              : props.enabled
                ? "Enabled — its triggers fire. Click to disable."
                : "Disabled — no triggers of its own: it runs on Run now, or when another workflow calls it as a sub-workflow (a workflow meant only to be called stays disabled). Click to enable."
          }
          disabled={readOnly || enableBlocked}
          onClick={() => props.onToggleEnabled(!props.enabled)}
          className={cn(
            "group inline-flex h-8 shrink-0 items-center gap-2 rounded-md px-2 text-ui font-medium transition-colors coarse:h-10",
            "can-hover:enabled:hover:bg-neutral-800 disabled:cursor-not-allowed",
            FOCUS_RING
          )}
        >
          <SwitchTrack on={props.enabled} className={cn(enableBlocked && "opacity-40")} />
          {/* The wider word holds the room, so nothing beside it moves on a toggle. */}
          <span className={cn("w-5 text-left", props.enabled ? "text-neutral-100" : "text-neutral-400", narrow && "sr-only")}>{props.enabled ? "On" : "Off"}</span>
        </button>
        <Button
          ref={props.runButtonRef}
          type="button"
          // Looking at runs, the accent is that run's own next step (retry, approve).
          variant={props.mode === "runs" ? "secondary" : "default"}
          onClick={props.onRunNow}
          aria-label="Run now"
          title="Run now"
          className={cn("ml-1.5 shrink-0 whitespace-nowrap", minimal && "w-8 px-0 coarse:w-10 coarse:px-0")}
        >
          <Play size={13} aria-hidden className="fill-current" />
          {minimal ? null : density === "tight" ? "Run" : "Run now"}
        </Button>
      </div>
    </div>
  );
};
