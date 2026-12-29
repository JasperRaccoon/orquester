/**
 * One item of an Agent Profile: its name, then a short description
 * on the second line — led by the agents it is for when that is not all of
 * them ("Claude only") — the on/off switch and a "…" menu (Edit · Delete). The
 * name and description are a button too: a tap opens the editor (the menu's Edit).
 * Agents in scope that cannot load it (an MCP transport the agent lacks) are
 * an amber line — the item still loads for the others; so is an MCP server
 * whose env or header value is missing, which no chat loads. Off rows are dimmed;
 * the row never shifts around its controls.
 *
 * Presentational: everything arrives as props.
 */

import React from "react";
import { Loader2, MoreHorizontal, Pencil, Trash2 } from "lucide-react";

import type { SessionProfileItem } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { agentLabel, missingSecretKeys, scopeLabel } from "../../../lib/session-profiles/logic";
import { AdaptiveMenu } from "../../ui/adaptive-menu";
import { DropdownItem, DropdownSeparator } from "../../ui/dropdown";
import { Switch } from "../../ui/switch";
import { FOCUS_RING } from "../agent-profile/editor/fields";
import { WarningLine } from "../agent-profile/InstructionsCard";
import { railCardClass } from "../primitives";

export const SessionProfileItemRow: React.FC<{
  item: SessionProfileItem;
  sheet: boolean;
  busy: boolean;
  /** Just saved by the editor: outlined for a moment. */
  highlighted?: boolean;
  onToggle: (enabled: boolean) => void;
  onEdit: () => void;
  onDelete: () => void;
}> = ({ item, sheet, busy, highlighted = false, onToggle, onEdit, onDelete }) => {
  const secondLine =
    item.description ??
    (item.kind === "mcp"
      ? item.mcp.transport === "stdio"
        ? [item.mcp.command, ...(item.mcp.args ?? [])].filter(Boolean).join(" ")
        : (item.mcp.url ?? "")
      : item.kind === "hook"
        ? `${item.hook.event}${item.hook.matcher ? ` · ${item.hook.matcher}` : ""}`
        : item.kind === "plugin"
          ? [item.plugin.marketplace, item.plugin.version].filter(Boolean).join(" · ")
          : "");
  const scope = scopeLabel(item.agents);
  const missing = missingSecretKeys(item);
  const unsupported = item.unsupported ?? [];
  // Every agent is the rule: only a narrower scope is worth a word on the row.
  const narrowed = scope !== scopeLabel("all");
  return (
    <div
      data-session-profile-item={item.id}
      aria-busy={busy ? true : undefined}
      className={cn(railCardClass(false), highlighted && "bg-accent-solid/15")}
    >
      <div className={cn("flex items-center gap-1 pr-1", sheet ? "min-h-14" : "min-h-12")}>
        <button
          type="button"
          onClick={onEdit}
          data-item-open=""
          className={cn(
            "min-w-0 flex-1 self-stretch rounded-lg px-2 py-1.5 text-left transition-opacity duration-150 focus-visible:ring-inset",
            FOCUS_RING,
            !item.enabled && "opacity-55"
          )}
        >
          {/* The name has the first line (two, when it is long) to itself. */}
          <span className="flex min-w-0 items-center gap-1.5">
            <span title={item.name} className="line-clamp-2 min-w-0 text-ui font-medium leading-5 text-neutral-100 [overflow-wrap:anywhere]">
              {item.name}
            </span>
            {!item.enabled ? <span className="sr-only">(off)</span> : null}
            {busy ? <Loader2 size={12} aria-hidden className="shrink-0 animate-spin text-neutral-500 motion-reduce:animate-none" /> : null}
          </span>
          {narrowed || secondLine ? (
            // Flows inline and wraps to two lines: a narrow dock still shows a useful part of a command or URL.
            <span
              title={secondLine || undefined}
              className={cn(
                "mt-0.5 line-clamp-2 text-xs leading-4 text-neutral-400 [overflow-wrap:anywhere]",
                // A command line or URL fills the first line rather than jumping whole to the second.
                item.description === undefined && (item.kind === "mcp" || item.kind === "hook") && "break-all"
              )}
            >
              {narrowed ? (
                <span data-scope-tag="" title={`Applies to ${scope}`} className="text-neutral-200">
                  {scope}
                </span>
              ) : null}
              {narrowed && secondLine ? <span aria-hidden> · </span> : null}
              {secondLine}
            </span>
          ) : null}
        </button>
        <Switch
          checked={item.enabled}
          label={`${item.name} ${item.enabled ? "on" : "off"}`}
          title={item.enabled ? "On — click to turn it off for this profile" : "Off — click to turn it on"}
          busy={busy}
          onChange={onToggle}
        />
        <AdaptiveMenu
          align="right"
          width="w-48"
          title={item.name}
          focusOnOpen
          triggerClassName={cn("shrink-0 rounded-md", FOCUS_RING)}
          trigger={
            <span
              title="More actions"
              className={cn(
                "inline-flex shrink-0 items-center justify-center rounded-md text-neutral-500 transition-colors can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100",
                sheet ? "h-10 w-10" : "h-7 w-7 coarse:h-10 coarse:w-10"
              )}
            >
              <MoreHorizontal size={15} aria-hidden />
              <span className="sr-only">More actions for {item.name}</span>
            </span>
          }
        >
          <DropdownItem icon={<Pencil size={14} />} onClick={onEdit} className={cn(sheet && "py-3")}>
            {item.kind === "plugin" ? "Details" : "Edit"}
          </DropdownItem>
          <DropdownSeparator />
          <DropdownItem
            icon={<Trash2 size={14} />}
            onClick={onDelete}
            className={cn("text-danger can-hover:hover:bg-danger-500/10 can-hover:hover:text-danger", sheet && "py-3")}
          >
            Delete
          </DropdownItem>
        </AdaptiveMenu>
      </div>
      {missing.length > 0 || unsupported.length > 0 ? (
        <div className="flex flex-col items-start gap-1 px-2 pb-2">
          {missing.length > 0 ? <WarningLine message={`Skipped in chats: enter the value of ${missing.join(", ")} again`} /> : null}
          {unsupported.map((entry) => (
            <WarningLine key={entry.agent} message={`Skipped for ${agentLabel(entry.agent)}: ${entry.reason}`} />
          ))}
        </div>
      ) : null}
    </div>
  );
};
