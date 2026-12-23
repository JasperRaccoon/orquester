/**
 * The kind tabs: one per kind the agent has — icon, label and a count badge —
 * single-select, WRAPPING onto more lines rather than scrolling, so no tab is
 * ever cut off at any panel width (the dock's 260–560 px, a phone's sheet).
 *
 * The shown tab sits on the app's selected neutral, which glides from tab to
 * tab; a kind with nothing in it reads muted, and one whose items want
 * attention carries a warning mark, so trouble shows without opening the tab.
 * While the search is on it looks across every kind, so the tabs step back
 * (no selection, dimmed) and a line says so; picking a tab then leaves the
 * search for that tab (the container's `onChange`).
 *
 * A WAI-ARIA tablist: one tab stop (the selected tab), ←/→ (wrapping) and
 * Home/End move and select. Only those keys are handled — and kept from
 * travelling on; Escape passes, for the dock (`dock-keyboard.ts`).
 */

import React from "react";
import { AlertTriangle, Puzzle, Search, Server, Sparkles, SquareSlash, Store, Webhook, type LucideIcon } from "lucide-react";

import type { ProfileItemKind } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { Glide } from "../../ui/glide";
import type { ProfileKindTab } from "./list.logic";

export const PROFILE_KIND_ICONS: Record<ProfileItemKind, LucideIcon> = {
  mcp: Server,
  skill: Sparkles,
  plugin: Puzzle,
  marketplace: Store,
  hook: Webhook,
  command: SquareSlash
};

/** The DOM id of `kind`'s tab under the tablist `baseId` (the list's `aria-labelledby`). */
export function kindTabId(baseId: string, kind: ProfileItemKind): string {
  return `${baseId}-tab-${kind}`;
}

/** Where a roving key moves from `index` among `count` tabs, or `null` for a key the tabs leave alone. */
function kindTabKeyTarget(key: string, index: number, count: number): number | null {
  if (count === 0) return null;
  switch (key) {
    case "ArrowRight":
      return (index + 1) % count;
    case "ArrowLeft":
      return (index - 1 + count) % count;
    case "Home":
      return 0;
    case "End":
      return count - 1;
    default:
      return null;
  }
}

interface KindTabsProps {
  tabs: readonly ProfileKindTab[];
  value: ProfileItemKind;
  onChange: (kind: ProfileItemKind) => void;
  /** How many items of a kind carry a warning. */
  issues?: Partial<Record<ProfileItemKind, number>>;
  /** The search is on and looks across every kind: the tabs step back. */
  searching: boolean;
  sheet: boolean;
  /** Prefix of the tabs' ids. */
  baseId: string;
  /** The id of the list the tabs control. */
  panelId: string;
}

export const KindTabs: React.FC<KindTabsProps> = ({ tabs, value, onChange, issues = {}, searching, sheet, baseId, panelId }) => {
  const onKeyDown = (event: React.KeyboardEvent<HTMLDivElement>): void => {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    // From the focused tab, else the selected one.
    const focused = (event.target as HTMLElement).getAttribute?.("data-kind-tab");
    const index = tabs.findIndex((tab) => tab.id === (focused ?? value));
    const target = kindTabKeyTarget(event.key, Math.max(index, 0), tabs.length);
    if (target === null) return;
    event.preventDefault();
    event.stopPropagation();
    const next = tabs[target]!;
    onChange(next.id);
    const button = event.currentTarget.ownerDocument.getElementById(kindTabId(baseId, next.id));
    button?.focus();
  };

  return (
    <div className="space-y-1.5">
      <div
        role="tablist"
        aria-label="Kinds"
        aria-orientation="horizontal"
        onKeyDown={onKeyDown}
        className={cn(
          "relative -mx-1 flex flex-wrap gap-0.5 transition-opacity duration-150",
          searching && "opacity-60 can-hover:hover:opacity-100 focus-within:opacity-100"
        )}
      >
        <Glide active={searching ? null : value} />
        {tabs.map((tab) => {
          const selected = tab.id === value;
          const lit = selected && !searching;
          const wanting = issues[tab.id] ?? 0;
          const empty = tab.count === 0;
          const Icon = PROFILE_KIND_ICONS[tab.id];
          return (
            <button
              key={tab.id}
              id={kindTabId(baseId, tab.id)}
              type="button"
              role="tab"
              aria-selected={selected}
              aria-controls={panelId}
              tabIndex={selected ? 0 : -1}
              data-kind-tab={tab.id}
              data-glide={lit ? "" : undefined}
              title={wanting > 0 ? `${tab.label}: ${wanting} ${wanting === 1 ? "needs" : "need"} attention` : undefined}
              onClick={() => onChange(tab.id)}
              className={cn(
                "relative inline-flex max-w-full shrink-0 items-center gap-1.5 whitespace-nowrap rounded-md font-medium transition-colors duration-150",
                "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
                // A 40 px target on a phone (and on any touch screen); snug in the dock.
                sheet ? "h-10 px-2 text-ui" : "h-8 px-2 text-xs coarse:h-10",
                lit
                  ? "text-neutral-50"
                  : empty
                    ? "text-neutral-500 can-hover:hover:text-neutral-300"
                    : "text-neutral-300 can-hover:hover:bg-neutral-800/40 can-hover:hover:text-neutral-100"
              )}
            >
              <Icon
                size={sheet ? 15 : 14}
                aria-hidden
                className={cn("shrink-0", lit ? "text-neutral-200" : empty ? "text-neutral-600" : "text-neutral-500")}
              />
              {tab.label}
              <span className={cn("text-micro font-normal tabular-nums", lit ? "text-neutral-300" : "text-neutral-500")}>
                <span className="sr-only">, </span>
                {tab.count}
              </span>
              {wanting > 0 ? (
                <span className="inline-flex text-warn">
                  <AlertTriangle size={11} aria-hidden />
                  <span className="sr-only">, {wanting} {wanting === 1 ? "needs" : "need"} attention</span>
                </span>
              ) : null}
            </button>
          );
        })}
      </div>
      {searching ? (
        <p className="flex animate-fade-in items-center gap-1.5 text-xs leading-4 text-neutral-400 motion-reduce:animate-none">
          <Search size={12} aria-hidden className="shrink-0 text-neutral-500" />
          <span className="min-w-0 break-words">
            Searching every kind. Clear it to return to {tabs.find((tab) => tab.id === value)?.label ?? "the tab"}.
          </span>
        </p>
      ) : null}
    </div>
  );
};
