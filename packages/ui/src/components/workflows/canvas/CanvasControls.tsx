/**
 * The canvas's own controls, one quiet bar in its bottom-left corner: zoom
 * (the figure goes back to 100%), fit, the minimap and, while the workflow can
 * be edited, the keyboard shortcuts. A phone pinches instead and has none.
 */

import React, { useRef, useState } from "react";
import { Panel, useReactFlow, useStore } from "@xyflow/react";
import { Keyboard, Map as MapIcon, Maximize, Minus, Plus } from "lucide-react";

import { cn } from "../../../lib/cn";
import { IconButton } from "../../ui/icon-button";
import { Kbd } from "../../ui/kbd";
import { Tooltip } from "../../ui/tooltip";
import { Popover } from "../ui/Popover";

const SHORTCUTS: { label: string; rows: [text: string, ...keys: string[]][] }[] = [
  {
    label: "Blocks",
    rows: [
      ["Add a block at the pointer", "Tab"],
      ["Add a block there", "Double-click"],
      ["Copy, paste, duplicate", "⌘/Ctrl", "C", "V", "D"],
      ["Undo, redo", "⌘/Ctrl", "Z", "⇧ Z"]
    ]
  },
  {
    label: "Selection",
    rows: [
      ["Select every block", "⌘/Ctrl", "A"],
      ["Select an area", "⇧ drag"],
      ["Nudge, ten times as far", "Arrows", "⇧"],
      ["Remove", "Delete"]
    ]
  },
  {
    label: "View",
    rows: [
      ["Pan", "Scroll"],
      ["Zoom", "Pinch"],
      ["Fit to view", "⇧ 1"]
    ]
  }
];

const Shortcuts: React.FC = () => {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLButtonElement | null>(null);
  return (
    <>
      <IconButton
        ref={ref}
        type="button"
        label="Keyboard shortcuts"
        tooltipSide="top"
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
        className={cn("coarse:hidden", open && "bg-neutral-800 text-neutral-100")}
      >
        <Keyboard size={15} aria-hidden />
      </IconButton>
      <Popover
        open={open}
        anchor={{ element: ref.current }}
        onClose={() => setOpen(false)}
        ignoreOutside={(target) => ref.current?.contains(target) ?? false}
        ariaLabel="Keyboard shortcuts"
        className="w-[320px] max-w-[calc(100vw-16px)]"
      >
        <div className="min-h-0 space-y-3 overflow-y-auto p-3">
          {SHORTCUTS.map((group) => (
            <section key={group.label}>
              <h3 className="pb-1 text-xs font-medium text-neutral-400">{group.label}</h3>
              <dl>
                {group.rows.map(([text, ...keys]) => (
                  <div key={text} className="flex min-h-7 items-center justify-between gap-3">
                    <dt className="text-ui text-neutral-200">{text}</dt>
                    <dd className="flex shrink-0 items-center gap-1">
                      {keys.map((key) => (
                        <Kbd key={key}>{key}</Kbd>
                      ))}
                    </dd>
                  </div>
                ))}
              </dl>
            </section>
          ))}
        </div>
      </Popover>
    </>
  );
};

/** Fit shows everything, however far out that is: a card's name grows as it goes. */
export const FIT_ALL = { padding: 0.12, maxZoom: 1, minZoom: 0.2 };

const zoomPercent = (state: { transform: [number, number, number] }): number => Math.round(state.transform[2] * 100);

export const CanvasControls: React.FC<{
  editable: boolean;
  minimap: boolean;
  onToggleMinimap?: () => void;
}> = ({ editable, minimap, onToggleMinimap }) => {
  const flow = useReactFlow();
  const percent = useStore(zoomPercent);
  const atMin = useStore((state) => state.transform[2] <= state.minZoom);
  const atMax = useStore((state) => state.transform[2] >= state.maxZoom);
  return (
    <Panel
      position="bottom-left"
      className="flex items-center rounded-lg border border-neutral-800 bg-neutral-900 p-0.5 shadow-md"
      role="toolbar"
      aria-label="Canvas view"
    >
      <IconButton type="button" label="Zoom out" tooltipSide="top" disabled={atMin} onClick={() => void flow.zoomOut({ duration: 180 })}>
        <Minus size={15} aria-hidden />
      </IconButton>
      <Tooltip label="Zoom to 100%" side="top">
        <button
          type="button"
          aria-label={`Zoom to 100%, now ${percent}%`}
          onClick={() => void flow.zoomTo(1, { duration: 180 })}
          className="h-7 w-11 rounded-md text-xs tabular-nums text-neutral-300 transition-colors hover:bg-neutral-800 hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-10"
        >
          {percent}%
        </button>
      </Tooltip>
      <IconButton type="button" label="Zoom in" tooltipSide="top" disabled={atMax} onClick={() => void flow.zoomIn({ duration: 180 })}>
        <Plus size={15} aria-hidden />
      </IconButton>
      <IconButton
        type="button"
        label="Fit to view"
        shortcut={editable ? "⇧ 1" : undefined}
        tooltipSide="top"
        className="ml-1.5"
        onClick={() => void flow.fitView({ ...FIT_ALL, duration: 260 })}
      >
        <Maximize size={14} aria-hidden />
      </IconButton>
      {onToggleMinimap ? (
        <IconButton
          type="button"
          label={minimap ? "Hide the minimap" : "Show the minimap"}
          tooltipSide="top"
          aria-pressed={minimap}
          onClick={onToggleMinimap}
          // A short window or a narrow canvas never shows the map (workflows.css hides both).
          className={cn("wf-minimap-toggle short:hidden", minimap && "bg-neutral-800 text-neutral-100")}
        >
          <MapIcon size={15} aria-hidden />
        </IconButton>
      ) : null}
      {editable ? <Shortcuts /> : null}
    </Panel>
  );
};
