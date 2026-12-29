/**
 * The add menu: opened by a "+" on an output, by the
 * "+" on a hovered edge, by Tab or a double-click on empty canvas. Search
 * first, arrows to move, Enter to add. From an output or into an edge it
 * offers only blocks that take an input.
 *
 * One line per block, so the whole catalogue is scanned at once; what the
 * block under the highlight does is said below the list. A touch screen has no
 * highlight, so there each row says it itself.
 */

import React, { useEffect, useMemo, useRef, useState } from "react";
import { Bot, Search } from "lucide-react";

import { WORKFLOW_BLOCK_CATALOG, type WorkflowNodeType } from "@orquester/api";

import { getRegistryIcon } from "../../icons";
import { cn } from "../../lib/cn";
import { isComposingKey } from "../../lib/ime";
import { accentClass, BLOCK_ICONS, filterPalette } from "../../lib/workflows/catalog-ui";
import { Input } from "../ui/input";
import { Kbd } from "../ui/kbd";
import { Popover } from "./ui/Popover";

export interface AddBlockMenuProps {
  open: boolean;
  point: { x: number; y: number };
  /** False when the new block is wired from an output (a trigger cannot take input). */
  allowTriggers: boolean;
  /** A short line saying where the block goes ("After Review · failure"). */
  context?: string | null;
  onPick: (type: WorkflowNodeType) => void;
  onClose: () => void;
}

/**
 * A block's glyph at a lucide `size`: an agent block configured with a known
 * agent shows that agent's logo (on a neutral colour, so a monochrome logo
 * does not take the accent), anything else its type's icon in the accent.
 * Logos fill their box edge to edge where lucide icons keep a margin, so they
 * are drawn a little smaller to read the same size; a non-square logo is
 * centred by its viewBox.
 */
export function blockGlyph(type: WorkflowNodeType, agent: string | undefined, size: number): React.ReactNode {
  if (type === "agent" && agent) {
    const logo = getRegistryIcon("agent", agent, Math.round(size * 0.87));
    // The registry falls back to the generic Bot for an agent it has no artwork for; keep the block's own then.
    if (React.isValidElement(logo) && logo.type !== Bot) {
      return <span className="flex items-center justify-center text-neutral-100">{logo}</span>;
    }
  }
  const Icon = BLOCK_ICONS[type];
  return <Icon size={size} strokeWidth={1.9} />;
}

/** A block's tile; pass `agent` (`blockAgent(node)`) for a configured block, leave it out for a catalogue entry. */
export const BlockTile: React.FC<{ type: WorkflowNodeType; agent?: string; size?: "sm" | "md" }> = ({ type, agent, size = "md" }) => (
  <span
    aria-hidden
    className={cn(
      "flex shrink-0 items-center justify-center rounded-md",
      "bg-neutral-800/80 text-[rgb(var(--wf-accent))]",
      accentClass(type),
      size === "sm" ? "h-7 w-7" : "h-8 w-8"
    )}
  >
    {blockGlyph(type, agent, size === "sm" ? 14 : 15)}
  </span>
);

export const AddBlockMenu: React.FC<AddBlockMenuProps> = ({ open, point, allowTriggers, context, onPick, onClose }) => {
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    setQuery("");
    setActive(0);
    const frame = requestAnimationFrame(() => inputRef.current?.focus());
    return () => cancelAnimationFrame(frame);
  }, [open]);

  const groups = useMemo(() => filterPalette(query, { allowTriggers, allowNotes: allowTriggers }), [query, allowTriggers]);
  const flat = useMemo(() => groups.flatMap((group) => group.types), [groups]);

  useEffect(() => {
    setActive((current) => Math.min(current, Math.max(0, flat.length - 1)));
  }, [flat.length]);

  useEffect(() => {
    listRef.current?.querySelector(`[data-index="${active}"]`)?.scrollIntoView({ block: "nearest" });
  }, [active]);

  const highlighted = flat[active];
  let index = -1;
  return (
    <Popover open={open} anchor={{ point }} onClose={onClose} ariaLabel="Add a block" className="w-[300px] max-w-[calc(100vw-16px)]">
      <div className="shrink-0 p-2 pb-1">
        {context ? (
          <div className="truncate px-1 pb-1.5 text-xs text-neutral-400" title={context}>
            {context}
          </div>
        ) : null}
        <div className="relative">
          <Search size={14} aria-hidden className="pointer-events-none absolute left-2.5 top-1/2 z-[1] -translate-y-1/2 text-neutral-500" />
          <Input
            ref={inputRef}
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setActive(0);
            }}
            onKeyDown={(event) => {
              if (isComposingKey(event)) return;
              if (event.key === "ArrowDown") {
                event.preventDefault();
                setActive((current) => Math.min(flat.length - 1, current + 1));
              } else if (event.key === "ArrowUp") {
                event.preventDefault();
                setActive((current) => Math.max(0, current - 1));
              } else if (event.key === "Enter") {
                event.preventDefault();
                const type = flat[active];
                if (type) onPick(type);
              }
            }}
            placeholder="Search blocks…"
            aria-label="Search blocks"
            role="combobox"
            aria-expanded="true"
            aria-controls="wf-add-block-list"
            aria-activedescendant={highlighted ? `wf-add-block-${highlighted}` : undefined}
            className="pl-8 coarse:text-base"
          />
        </div>
      </div>
      <div ref={listRef} id="wf-add-block-list" role="listbox" aria-label="Blocks" className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2 pb-2">
        {flat.length === 0 ? (
          <div className="px-3 py-6 text-center text-ui text-neutral-400 [overflow-wrap:anywhere]">No block matches “{query}”.</div>
        ) : (
          groups.map((group) => (
            <div key={group.id} role="group" aria-label={group.label}>
              <div className="px-1.5 pb-1 pt-2 text-xs font-medium text-neutral-400">{group.label}</div>
              {group.types.map((type) => {
                index += 1;
                const current = index;
                const entry = WORKFLOW_BLOCK_CATALOG[type];
                return (
                  <button
                    key={type}
                    id={`wf-add-block-${type}`}
                    type="button"
                    role="option"
                    aria-selected={current === active}
                    data-index={current}
                    onMouseMove={() => setActive(current)}
                    onClick={() => onPick(type)}
                    className={cn(
                      "flex w-full items-center gap-2.5 rounded-md p-1 pr-2 text-left coarse:items-start coarse:py-2",
                      "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
                      current === active && "bg-neutral-800 coarse:bg-transparent coarse:active:bg-neutral-800"
                    )}
                  >
                    <BlockTile type={type} size="sm" />
                    <span className="min-w-0 flex-1">
                      <span className={cn("block truncate text-ui coarse:text-sm", current === active ? "text-neutral-50" : "text-neutral-200")}>{entry.title}</span>
                      <span className="hidden text-xs text-neutral-400 coarse:line-clamp-2">{entry.description}</span>
                    </span>
                  </button>
                );
              })}
            </div>
          ))
        )}
      </div>
      {highlighted ? (
        <div className="flex shrink-0 items-start gap-3 border-t border-neutral-800 px-3 py-2.5 coarse:hidden short:hidden">
          <p className="line-clamp-2 min-h-8 min-w-0 flex-1 text-xs text-neutral-400">{WORKFLOW_BLOCK_CATALOG[highlighted].description}</p>
          <Kbd>Enter</Kbd>
        </div>
      ) : null}
    </Popover>
  );
};
