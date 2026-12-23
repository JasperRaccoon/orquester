/**
 * The profile editor's icon segmented bar (agent profiles spec §5.2, "Option
 * A"): five equal cells — MCP, Skills, Plugins, Hooks, Commands — each its
 * icon, its item count and a small label. The selected neutral glides between
 * them; a kind whose items want attention carries a warning mark.
 * Settings is not a cell (it is the header's gear).
 *
 * A WAI-ARIA tablist: one tab stop, ←/→ (wrapping) and Home/End move and
 * select. Only those keys are handled; Escape passes, for the dock.
 */

import React from "react";
import { AlertTriangle } from "lucide-react";

import type { SessionProfileItemKind } from "@orquester/api";

import { useElementWidth } from "../../../hooks/use-element-width";
import { cn } from "../../../lib/cn";
import { PROFILE_KIND_LABELS, PROFILE_KIND_ORDER } from "../../../lib/session-profiles/logic";
import { Glide } from "../../ui/glide";
import { PROFILE_KIND_ICONS } from "../agent-profile/KindTabs";

/** Below this bar width (px) a cell cannot fit "Commands": the narrow dock shows "Cmds" (the full word in its tooltip). */
const NARROW_BAR_PX = 320;
const NARROW_LABELS: Partial<Record<SessionProfileItemKind, string>> = { command: "Cmds" };
const barLayout = (width: number): "narrow" | "wide" => (width > 0 && width < NARROW_BAR_PX ? "narrow" : "wide");

export function profileKindTabId(baseId: string, kind: SessionProfileItemKind): string {
  return `${baseId}-kind-${kind}`;
}

export const ProfileKindBar: React.FC<{
  value: SessionProfileItemKind;
  counts: Record<SessionProfileItemKind, number>;
  /** How many items of a kind an agent skips. */
  issues?: Partial<Record<SessionProfileItemKind, number>>;
  onChange: (kind: SessionProfileItemKind) => void;
  baseId: string;
  panelId: string;
  sheet: boolean;
}> = ({ value, counts, issues = {}, onChange, baseId, panelId, sheet }) => {
  const [barRef, layout] = useElementWidth<HTMLDivElement, "narrow" | "wide">(barLayout);
  const onKeyDown = (event: React.KeyboardEvent<HTMLDivElement>): void => {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const index = PROFILE_KIND_ORDER.indexOf(value);
    const count = PROFILE_KIND_ORDER.length;
    const target =
      event.key === "ArrowRight"
        ? (index + 1) % count
        : event.key === "ArrowLeft"
          ? (index - 1 + count) % count
          : event.key === "Home"
            ? 0
            : event.key === "End"
              ? count - 1
              : null;
    if (target === null) return;
    event.preventDefault();
    event.stopPropagation();
    const next = PROFILE_KIND_ORDER[target]!;
    onChange(next);
    event.currentTarget.ownerDocument.getElementById(profileKindTabId(baseId, next))?.focus();
  };

  return (
    <div
      ref={barRef}
      role="tablist"
      aria-label="Item kinds"
      onKeyDown={onKeyDown}
      className="relative grid grid-cols-5 gap-0.5 rounded-lg bg-neutral-800/50 p-0.5"
    >
      <Glide active={value} className="bg-neutral-700/80 shadow-sm [[data-mode=light]_&]:bg-neutral-950" />
      {PROFILE_KIND_ORDER.map((kind) => {
        const selected = kind === value;
        const wanting = issues[kind] ?? 0;
        const attention = wanting > 0 ? `, ${wanting} ${wanting === 1 ? "needs" : "need"} attention` : "";
        const Icon = PROFILE_KIND_ICONS[kind];
        const label = (layout === "narrow" ? NARROW_LABELS[kind] : undefined) ?? PROFILE_KIND_LABELS[kind].short;
        return (
          <button
            key={kind}
            id={profileKindTabId(baseId, kind)}
            type="button"
            role="tab"
            aria-selected={selected}
            aria-controls={panelId}
            tabIndex={selected ? 0 : -1}
            data-kind-cell={kind}
            data-glide={selected ? "" : undefined}
            title={`${PROFILE_KIND_LABELS[kind].many}: ${counts[kind]}${attention}`}
            aria-label={`${PROFILE_KIND_LABELS[kind].many}, ${counts[kind]}${attention}`}
            onClick={() => onChange(kind)}
            className={cn(
              "relative flex min-w-0 flex-col items-center justify-center gap-0.5 rounded-md transition-colors duration-150",
              "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
              sheet ? "h-14" : "h-12 coarse:h-14",
              selected
                ? "text-neutral-50"
                : "text-neutral-400 can-hover:hover:text-neutral-200"
            )}
          >
            <span className="flex items-center gap-1">
              <Icon size={sheet ? 15 : 13} aria-hidden className={selected ? "text-neutral-200" : "text-neutral-500"} />
              <span className={cn("text-xs font-medium tabular-nums", counts[kind] === 0 && "text-neutral-500")}>{counts[kind]}</span>
              {wanting > 0 ? <AlertTriangle size={10} aria-hidden className="text-warn" /> : null}
            </span>
            <span className="w-full truncate px-0.5 text-center text-micro leading-3">{label}</span>
          </button>
        );
      })}
    </div>
  );
};
