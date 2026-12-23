/**
 * The editor tab's toolbar (workflows spec §7.2): the workflow's name (renamed
 * in place), its enabled switch (refused while it has errors), the save state,
 * undo/redo, Tidy up, zoom, the Editor | Runs toggle, Run now and Settings.
 *
 * It lays itself out by its OWN width (a grid cell, a tablet beside the
 * sidebar): narrower, the zoom and fit buttons step back (the canvas keeps its
 * own zoom controls), labels fold into their icons — never off the edge.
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
  Undo2,
  Workflow as WorkflowIcon
} from "lucide-react";

import { WORKFLOW_LIMITS } from "@orquester/api";

import { useElementWidth } from "../../hooks/use-element-width";
import { cn } from "../../lib/cn";
import type { EditorSaveState } from "../../lib/workflows/editor-store";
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
  /** Live runs of this workflow (a dot on Runs). */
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
      "flex h-8 w-full items-center gap-2.5 rounded-md px-2 text-left text-[12.5px] text-neutral-200 transition-colors coarse:h-11 coarse:text-[14px]",
      "hover:bg-neutral-800 active:bg-neutral-700/70 disabled:pointer-events-none disabled:opacity-35",
      FOCUS_RING
    )}
  >
    <span aria-hidden className="flex w-4 shrink-0 justify-center text-neutral-400">
      {icon}
    </span>
    <span className="min-w-0 flex-1 truncate">{label}</span>
    {hint ? <span className="shrink-0 text-[10.5px] text-neutral-500 coarse:hidden">{hint}</span> : null}
  </button>
);

const ToolButton = React.forwardRef<
  HTMLButtonElement,
  React.ButtonHTMLAttributes<HTMLButtonElement> & { label: string; shortcut?: string }
>(({ label, shortcut, className, children, ...props }, ref) => (
  <button
    ref={ref}
    type="button"
    aria-label={label}
    title={shortcut ? `${label} (${shortcut})` : label}
    {...props}
    className={cn(
      "inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-md text-neutral-400 transition-colors coarse:h-10 coarse:w-10",
      "hover:bg-neutral-800 hover:text-neutral-100 active:bg-neutral-700/70 disabled:pointer-events-none disabled:opacity-35",
      FOCUS_RING,
      className
    )}
  >
    {children}
  </button>
));
ToolButton.displayName = "ToolButton";

const Divider: React.FC = () => <span aria-hidden className="mx-1 h-5 w-px shrink-0 bg-neutral-800" />;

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
          "inline-flex h-7 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-md px-2 text-[11.5px] text-danger transition-colors hover:bg-danger-soft/30 coarse:h-10",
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
      <span title="Changed elsewhere" className="inline-flex h-7 shrink-0 items-center gap-1.5 whitespace-nowrap px-1 text-[11.5px] text-warn">
        <AlertCircle size={13} aria-hidden />
        {words("Changed elsewhere")}
      </span>
    );
  }
  const saving = state === "saving" || state === "pending";
  return (
    <span
      title={saving ? "Saving…" : "Saved"}
      className="inline-flex h-7 shrink-0 items-center gap-1.5 whitespace-nowrap px-1 text-[11.5px] text-neutral-500"
      aria-live="polite"
    >
      {saving ? <Loader2 size={12} aria-hidden className="motion-safe:animate-spin" /> : <Check size={12} aria-hidden className="text-neutral-500" />}
      {words(saving ? "Saving…" : "Saved")}
    </span>
  );
};

const NameInput: React.FC<{ name: string; onRename: (name: string) => void; readOnly: boolean }> = ({ name, onRename, readOnly }) => {
  const [text, setText] = useState(name);
  const focused = useRef(false);
  useEffect(() => {
    if (!focused.current) setText(name);
  }, [name]);
  const commit = (): void => {
    const next = text.trim();
    if (next.length === 0) setText(name);
    else if (next !== name) onRename(next.slice(0, WORKFLOW_LIMITS.maxNameLength));
  };
  return (
    // One track that never outgrows the box (`minmax(0,1fr)`): a long name scrolls inside the field
    // instead of spilling over the switch beside it.
    <span className="relative inline-grid min-w-[80px] max-w-[min(360px,32vw)] shrink grid-cols-[minmax(0,1fr)] items-center" title={name}>
      {/* The invisible twin sizes the field to its text. */}
      <span
        aria-hidden
        className="invisible col-start-1 row-start-1 overflow-hidden whitespace-pre px-2 text-[14px] font-semibold coarse:text-[16px]"
      >
        {text || " "}
      </span>
      <input
        value={text}
        readOnly={readOnly}
        aria-label="Workflow name"
        maxLength={WORKFLOW_LIMITS.maxNameLength}
        onFocus={() => {
          focused.current = true;
        }}
        onChange={(event) => setText(event.target.value)}
        onBlur={() => {
          focused.current = false;
          commit();
        }}
        onKeyDown={(event) => {
          if (event.key === "Enter") {
            event.preventDefault();
            (event.target as HTMLInputElement).blur();
          } else if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            setText(name);
            requestAnimationFrame(() => (event.target as HTMLInputElement).blur());
          }
        }}
        className={cn(
          "col-start-1 row-start-1 h-8 w-full min-w-0 truncate rounded-md border border-transparent bg-transparent px-2 text-[14px] font-semibold text-neutral-50 transition-colors coarse:h-10 coarse:text-[16px]",
          "hover:border-neutral-800 focus:border-neutral-600 focus:bg-neutral-900 focus:text-clip focus:outline-none"
        )}
      />
    </span>
  );
};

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
      className="flex h-12 min-w-0 shrink-0 items-center gap-1 overflow-hidden border-b border-neutral-800 bg-neutral-950 px-2 coarse:h-14 short:h-11"
    >
      {minimal ? null : (
        <span className="wf-accent-agent ml-1 mr-0.5 flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-neutral-900 text-neutral-300 ring-1 ring-neutral-800">
          <WorkflowIcon size={14} />
        </span>
      )}
      <NameInput name={props.name} onRename={props.onRename} readOnly={readOnly} />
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
          "group ml-1 inline-flex h-8 shrink-0 items-center gap-2 rounded-md px-2 text-[12px] font-medium transition-colors coarse:h-10",
          "hover:bg-neutral-900 disabled:cursor-not-allowed",
          FOCUS_RING
        )}
      >
        <span
          aria-hidden
          className={cn(
            "relative inline-flex h-[18px] w-8 items-center rounded-full transition-colors",
            props.enabled ? "bg-ok/90" : "bg-neutral-700",
            enableBlocked && "opacity-40"
          )}
        >
          <span
            className={cn(
              "inline-block h-3 w-3 rounded-full bg-neutral-950 transition-transform motion-reduce:transition-none",
              props.enabled ? "translate-x-[17px]" : "translate-x-[3px]"
            )}
          />
        </span>
        <span className={cn(props.enabled ? "text-neutral-100" : "text-neutral-500", narrow && "sr-only")}>{props.enabled ? "On" : "Off"}</span>
      </button>
      <SaveState state={props.saveState} error={props.saveError} onRetry={props.onRetrySave} iconOnly={density !== "full"} />

      <div className="ml-auto flex shrink-0 items-center gap-0.5">
        {editing && minimal ? (
          <>
            <ToolButton
              ref={moreRef}
              label="More editor actions"
              aria-haspopup="dialog"
              aria-expanded={moreOpen}
              onClick={() => setMoreOpen((open) => !open)}
              className={cn(moreOpen && "bg-neutral-800 text-neutral-100")}
            >
              <MoreHorizontal size={16} />
            </ToolButton>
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
                <div aria-hidden className="mx-1 my-1 h-px bg-neutral-800" />
                <MenuRow icon={<LayoutGrid size={14} />} label="Tidy up" disabled={readOnly} onClick={fromMenu(props.onTidy)} />
                <MenuRow icon={<Maximize size={14} />} label="Fit to view" hint="Shift 1" onClick={fromMenu(props.onFit)} />
                <MenuRow icon={<Plus size={15} />} label="Zoom in" onClick={fromMenu(props.onZoomIn)} />
                <MenuRow icon={<Minus size={15} />} label="Zoom out" onClick={fromMenu(props.onZoomOut)} />
              </div>
            </Popover>
            <Divider />
          </>
        ) : editing ? (
          <>
            <ToolButton label="Undo" shortcut="⌘/Ctrl Z" disabled={readOnly || !props.canUndo} onClick={props.onUndo}>
              <Undo2 size={15} />
            </ToolButton>
            <ToolButton label="Redo" shortcut="⌘/Ctrl ⇧ Z" disabled={readOnly || !props.canRedo} onClick={props.onRedo}>
              <Redo2 size={15} />
            </ToolButton>
            <Divider />
            <button
              type="button"
              onClick={props.onTidy}
              disabled={readOnly}
              aria-label="Tidy up"
              title="Tidy up — lay the blocks out left to right"
              className={cn(
                "inline-flex h-8 shrink-0 items-center justify-center gap-1.5 whitespace-nowrap rounded-md px-2 text-[12px] font-medium text-neutral-300 transition-colors coarse:h-10 coarse:min-w-10",
                "hover:bg-neutral-800 hover:text-neutral-100 active:bg-neutral-700/70 disabled:pointer-events-none disabled:opacity-35",
                FOCUS_RING
              )}
            >
              <LayoutGrid size={14} aria-hidden />
              {density === "full" ? <span>Tidy up</span> : null}
            </button>
            {density === "full" ? (
              <>
                <ToolButton label="Zoom out" onClick={props.onZoomOut}>
                  <Minus size={15} />
                </ToolButton>
                <ToolButton label="Zoom in" onClick={props.onZoomIn}>
                  <Plus size={15} />
                </ToolButton>
              </>
            ) : null}
            {density !== "tight" ? (
              <ToolButton label="Fit to view" shortcut="Shift 1" onClick={props.onFit}>
                <Maximize size={14} />
              </ToolButton>
            ) : null}
            <Divider />
          </>
        ) : null}
        <div className="relative shrink-0">
          <Segmented<EditorMode>
            label="Editor or runs"
            size="sm"
            value={mode}
            onChange={props.onMode}
            // A finger gets taller segments than the 24 px `sm` size.
            className={cn(minimal ? "w-[104px]" : density === "tight" ? "w-[116px]" : "w-[136px]", "coarse:[&>button]:h-9")}
            options={[
              { id: "editor", label: "Editor" },
              {
                id: "runs",
                label: (
                  <>
                    Runs
                    {props.liveRuns > 0 ? <span aria-label={`${props.liveRuns} running`} className="h-1.5 w-1.5 rounded-full bg-info motion-safe:animate-pulse" /> : null}
                  </>
                )
              }
            ]}
          />
        </div>
        <button
          ref={props.runButtonRef}
          type="button"
          onClick={props.onRunNow}
          aria-label="Run now"
          title="Run now"
          className={cn(
            "ml-1.5 inline-flex h-8 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-md bg-neutral-100 text-[12.5px]",
            minimal ? "w-8 justify-center coarse:w-10" : "px-3",
            "font-semibold text-neutral-900 transition-colors hover:bg-neutral-50 active:bg-neutral-300 coarse:h-10",
            "focus:outline-none focus-visible:ring-2 focus-visible:ring-neutral-400 focus-visible:ring-offset-2 focus-visible:ring-offset-neutral-950"
          )}
        >
          <Play size={13} aria-hidden className="fill-current" />
          {minimal ? null : density === "tight" ? "Run" : "Run now"}
        </button>
        <ToolButton label="Workflow settings" onClick={props.onSettings}>
          <Settings2 size={15} />
        </ToolButton>
      </div>
    </div>
  );
};
