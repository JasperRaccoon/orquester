/**
 * The block palette: the catalogue grouped Triggers ·
 * Agents · Code · Flow · Integrations, searchable, collapsible to a rail of
 * icons. Drag a block onto the canvas, or click it to add it in the middle of
 * the view (wired after the selected block when one is selected).
 */

import React, { useMemo, useState } from "react";
import { PanelLeftClose, PanelLeft, Search, X } from "lucide-react";

import { WORKFLOW_BLOCK_CATALOG, type WorkflowNodeType } from "@orquester/api";

import { cn } from "../../lib/cn";
import { isComposingKey } from "../../lib/ime";
import { accentClass, filterPalette, PALETTE_GROUPS } from "../../lib/workflows/catalog-ui";
import { IconButton } from "../ui/icon-button";
import { Input } from "../ui/input";
import { Kbd } from "../ui/kbd";
import { Tooltip } from "../ui/tooltip";
import { blockGlyph, BlockTile } from "./AddBlockMenu";
import { BLOCK_DRAG_TYPE } from "./canvas/WorkflowCanvas";
import { FOCUS_RING } from "./ui/controls";

export interface BlockPaletteProps {
  open: boolean;
  onToggle: () => void;
  onAdd: (type: WorkflowNodeType) => void;
  disabled?: boolean;
}

function dragStart(event: React.DragEvent, type: WorkflowNodeType): void {
  event.dataTransfer.setData(BLOCK_DRAG_TYPE, type);
  event.dataTransfer.setData("text/plain", WORKFLOW_BLOCK_CATALOG[type].title);
  event.dataTransfer.effectAllowed = "copy";
}

export const BlockPalette: React.FC<BlockPaletteProps> = ({ open, onToggle, onAdd, disabled }) => {
  const [query, setQuery] = useState("");
  const groups = useMemo(() => filterPalette(query), [query]);

  if (!open) {
    return (
      <aside
        aria-label="Blocks"
        // A short window (a laptop, a tablet on its side) scrolls the rail rather than clipping its last blocks.
        className="flex w-12 shrink-0 flex-col items-center overflow-y-auto overflow-x-hidden overscroll-contain border-r border-neutral-800 bg-neutral-950 py-2 [scrollbar-width:none] coarse:w-14 [&::-webkit-scrollbar]:hidden"
      >
        <IconButton type="button" onClick={onToggle} label="Show the block palette" tooltipSide="right" className="shrink-0">
          <PanelLeft size={16} aria-hidden />
        </IconButton>
        {PALETTE_GROUPS.map((group) => (
          // A gap between groups, as the open palette's headings are.
          <div key={group.id} role="group" aria-label={group.label} className="mt-2 flex flex-col items-center">
            {group.types.map((type) => (
              <Tooltip key={type} label={WORKFLOW_BLOCK_CATALOG[type].title} side="right">
                <button
                  type="button"
                  draggable={!disabled}
                  disabled={disabled}
                  onDragStart={(event) => dragStart(event, type)}
                  onClick={() => onAdd(type)}
                  aria-label={`Add ${WORKFLOW_BLOCK_CATALOG[type].title}`}
                  className={cn(
                    "flex h-8 w-8 shrink-0 cursor-grab items-center justify-center rounded-md text-[rgb(var(--wf-accent))] transition-[background-color,transform] duration-150 active:scale-95 active:cursor-grabbing disabled:opacity-40 can-hover:hover:bg-neutral-800 motion-reduce:transition-none coarse:h-10 coarse:w-10",
                    accentClass(type),
                    FOCUS_RING
                  )}
                >
                  {blockGlyph(type, undefined, 16)}
                </button>
              </Tooltip>
            ))}
          </div>
        ))}
      </aside>
    );
  }

  return (
    <aside aria-label="Blocks" className="flex w-[232px] shrink-0 flex-col border-r border-neutral-800 bg-neutral-950">
      <div className="flex shrink-0 items-center gap-1 p-2 pr-1.5">
        <div className="relative min-w-0 flex-1">
          <Search size={14} aria-hidden className="pointer-events-none absolute left-2.5 top-1/2 z-[1] -translate-y-1/2 text-neutral-500" />
          <Input
            type="search"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (isComposingKey(event)) return;
              if (event.key === "Escape" && query) {
                event.preventDefault();
                event.stopPropagation();
                setQuery("");
              }
            }}
            placeholder="Search blocks"
            aria-label="Search blocks"
            className="pl-8 pr-7 coarse:text-base [&::-webkit-search-cancel-button]:appearance-none"
          />
          {query ? (
            <button
              type="button"
              aria-label="Clear search"
              onClick={() => setQuery("")}
              className={cn(
                "absolute right-1 top-1/2 flex h-6 w-6 -translate-y-1/2 items-center justify-center rounded text-neutral-500 hover:text-neutral-200 coarse:h-8 coarse:w-8",
                FOCUS_RING
              )}
            >
              <X size={12} aria-hidden />
            </button>
          ) : null}
        </div>
        <IconButton type="button" onClick={onToggle} label="Hide the block palette">
          <PanelLeftClose size={16} aria-hidden />
        </IconButton>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-3">
        {groups.length === 0 ? <p className="px-2 py-4 text-ui text-neutral-400 [overflow-wrap:anywhere]">No block matches “{query}”.</p> : null}
        {groups.map((group) => (
          <div key={group.id} role="group" aria-label={group.label} className="mb-2">
            <div className="px-1.5 pb-1 pt-1.5 text-xs font-medium text-neutral-400">{group.label}</div>
            {group.types.map((type) => {
              const entry = WORKFLOW_BLOCK_CATALOG[type];
              return (
                <button
                  key={type}
                  type="button"
                  draggable={!disabled}
                  disabled={disabled}
                  onDragStart={(event) => dragStart(event, type)}
                  onClick={() => onAdd(type)}
                  title={entry.description}
                  className={cn(
                    "group flex w-full cursor-grab items-center gap-2.5 rounded-md p-1 text-left transition-colors active:cursor-grabbing active:bg-neutral-800 coarse:py-2",
                    "can-hover:hover:bg-neutral-800/70 disabled:cursor-not-allowed disabled:opacity-40",
                    FOCUS_RING
                  )}
                >
                  <BlockTile type={type} size="sm" />
                  <span className="min-w-0 flex-1 truncate text-ui text-neutral-200 group-hover:text-neutral-50">
                    {entry.title}
                  </span>
                </button>
              );
            })}
          </div>
        ))}
      </div>
      <p className="px-3.5 pb-3 pt-1 text-xs text-neutral-400 short:hidden">
        <span className="coarse:hidden">Drag onto the canvas, or press <Kbd>Tab</Kbd> over it.</span>
        <span className="hidden coarse:inline">Tap a block to add it, or drag it onto the canvas.</span>
      </p>
    </aside>
  );
};
