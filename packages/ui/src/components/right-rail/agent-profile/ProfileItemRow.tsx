/**
 * One item of an agent's profile: its name (truncated, the full name in a
 * tooltip), a one-line description, the source badge, the on/off switch and
 * the "…" menu (Edit · Manage in … · Copy to … · Copy file path · Delete).
 * The second line is the adapter's `meta` as words (`profileItemMetaParts`)
 * and the description. The name and description are a button too: a tap opens
 * the editor, or what is known of an item that is not edited here. Off rows
 * are dimmed; locked rows carry a lock; warnings are amber lines under the
 * row — with a Trust button where the agent offers one, and Copy path where
 * the fix is in a file; an inherited row names its owner in the badge and
 * offers "Manage in …" in the menu. An MCP server that reaches this Orquester's own `/mcp` carries a red "Disabled
 * inside Orquester chats" line (unified MCP design §12.1).
 *
 * The row never shifts: the switch and the menu keep fixed widths (the menu's
 * place is held when it has nothing to offer), the badge shrinks before the
 * name does. On a phone (`sheet`) every target is 40 px, and Delete and a
 * copy's name collision ask on the row itself; docked the panel asks in a
 * dialog.
 *
 * Presentational: everything arrives as props.
 */

import React from "react";
import { ArrowUpRight, FileText, Info, Loader2, Lock, MoreHorizontal, Pencil, ShieldAlert, ShieldCheck, Trash2 } from "lucide-react";

import {
  AGENT_PROFILE_AGENT_LABELS,
  type AgentProfileAgentId,
  type DaemonPointingReason,
  type ProfileConflictPolicy,
  type ProfileItem
} from "@orquester/api";

import { cn } from "../../../lib/cn";
import { AdaptiveMenu } from "../../ui/adaptive-menu";
import { Badge } from "../../ui/badge";
import { Button } from "../../ui/button";
import { DropdownItem, DropdownLabel, DropdownSeparator } from "../../ui/dropdown";
import { menuFocusIndex } from "../saved-prompts/SavedPromptItem";
import { RailSwitch, railCardClass } from "../primitives";
import { agentIcon } from "./AgentPicker";
import { WarningLine } from "./InstructionsCard";
import { DAEMON_POINTING_LABEL, daemonPointingTitle } from "./daemon-pointing.logic";
import {
  manageInAgent,
  profileItemDisplayName,
  profileItemSecondLine,
  switchDisabledReason,
  switchLabel,
  switchTitle
} from "./list.logic";

const FOCUS_RING = "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent";
const DANGER_ACTION = "text-danger can-hover:hover:bg-danger-500/10 can-hover:hover:text-danger";

/** A question asked on the row itself (the sheet): delete it, or what to do about a name taken on a copy. */
export type ProfileRowConfirm = { kind: "delete" } | { kind: "conflict"; toAgent: AgentProfileAgentId };

interface ProfileItemRowProps {
  item: ProfileItem;
  agent: AgentProfileAgentId;
  variant: "docked" | "sheet";
  /** A change to this item is in flight. */
  busy: boolean;
  /** Just saved by the editor: outlined for a moment. */
  highlighted: boolean;
  /** The agents "Copy to…" offers (installed, and having this kind). */
  copyTargets: readonly AgentProfileAgentId[];
  confirm: ProfileRowConfirm | null;
  /** This MCP server reaches this Orquester's own `/mcp` (`daemonPointingReasonFor`): Orquester denies it in its chats. */
  daemonPointing?: DaemonPointingReason | null;
  onToggle: (enabled: boolean) => void;
  onEdit: () => void;
  onCopyTo: (agent: AgentProfileAgentId) => void;
  onCopyPath: () => void;
  onDelete: () => void;
  onTrust: () => void;
  onManageIn: (agent: AgentProfileAgentId) => void;
  onConfirmDelete: () => void;
  onResolveConflict: (policy: ProfileConflictPolicy) => void;
  onCancelConfirm: () => void;
}

/** Arrow keys, Home and End move between the menu's items (the menu promises them). */
function moveMenuFocus(event: React.KeyboardEvent<HTMLElement>): void {
  const items = Array.from(event.currentTarget.querySelectorAll<HTMLElement>('[role="menuitem"]:not([disabled])'));
  const next = menuFocusIndex(event.key, items.length, items.indexOf(document.activeElement as HTMLElement));
  if (next === null) return;
  event.preventDefault();
  items[next]?.focus();
}

export const ProfileItemRow: React.FC<ProfileItemRowProps> = (props) => {
  const { item, variant } = props;
  const sheet = variant === "sheet";
  const disabledReason = switchDisabledReason(item);
  const owner = manageInAgent(item);
  const name = profileItemDisplayName(item);
  const detail = profileItemSecondLine(item);
  // A hook is told apart by when it runs; the commands of one list often read alike.
  const eventFirst = item.kind === "hook" && detail.length > 0;
  const secondLine = eventFirst ? name : detail;
  const menuButton = cn(
    "inline-flex shrink-0 items-center justify-center rounded-md text-neutral-500 transition-colors can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100",
    sheet ? "h-10 w-10" : "h-7 w-7 coarse:h-10 coarse:w-10"
  );
  const daemonPointing = props.daemonPointing ?? null;
  const showFooter = item.warnings.length > 0 || daemonPointing !== null;

  return (
    <div
      data-profile-item={item.id}
      aria-busy={props.busy ? true : undefined}
      className={cn(
        railCardClass(false),
        props.highlighted && "bg-accent-solid/15"
      )}
    >
      <div className={cn("flex items-center gap-1 pr-1", sheet ? "min-h-14" : "min-h-12")}>
        <button
          type="button"
          onClick={props.onEdit}
          data-item-open=""
          title={item.editable ? undefined : "Show details"}
          className={cn(
            "min-w-0 flex-1 self-stretch rounded-lg px-2 py-1.5 text-left transition-opacity duration-150 focus-visible:ring-inset",
            FOCUS_RING,
            !item.enabled && "opacity-55"
          )}
        >
          {/* Clips, so a dock squeezed below its minimum never draws the badge over the switch. */}
          <span className="flex min-w-0 items-center gap-1.5 overflow-hidden">
            {item.locked ? (
              <span className="inline-flex shrink-0 text-neutral-500" title={disabledReason ?? "Locked"}>
                <Lock size={11} aria-hidden />
                <span className="sr-only">(locked)</span>
              </span>
            ) : null}
            <span title={eventFirst ? detail : item.name} className="min-w-0 truncate text-ui font-medium text-neutral-100">
              {eventFirst ? detail : name}
            </span>
            {!item.enabled ? <span className="sr-only">(off)</span> : null}
            {item.source.type !== "user" ? (
              // Shrinks first (a large shrink factor), down to a stub.
              <Badge title={item.source.label} className="min-w-[2.5rem] shrink-[100] justify-start text-neutral-400">
                <span className="truncate">{item.source.label}</span>
              </Badge>
            ) : null}
            {props.busy ? <Loader2 size={12} aria-hidden className="shrink-0 animate-spin text-neutral-500 motion-reduce:animate-none" /> : null}
          </span>
          {secondLine.length > 0 ? (
            <span title={eventFirst ? item.name : secondLine} className="mt-0.5 block truncate text-xs leading-4 text-neutral-400">
              {secondLine}
            </span>
          ) : null}
        </button>

        {/* A span carries the reason: a disabled button shows no tooltip in every browser. */}
        <span className="inline-flex shrink-0" title={disabledReason ?? undefined}>
          <RailSwitch
            checked={item.enabled}
            sheet={sheet}
            label={switchLabel(item)}
            title={disabledReason === null ? switchTitle(item) : undefined}
            disabled={disabledReason !== null}
            busy={props.busy}
            onChange={props.onToggle}
          />
        </span>

          <AdaptiveMenu
            align="right"
            width="w-56"
            title={name}
            focusOnOpen
            triggerClassName={cn("shrink-0 rounded-md", FOCUS_RING)}
            trigger={
              // A span, not a button: the menu wraps its trigger in its own <button>.
              <span title="More actions" className={menuButton}>
                <MoreHorizontal size={15} aria-hidden />
                <span className="sr-only">More actions for {item.name}</span>
              </span>
            }
          >
            <div role="none" onKeyDown={moveMenuFocus}>
              <DropdownItem
                icon={item.editable ? <Pencil size={14} /> : <Info size={14} />}
                onClick={props.onEdit}
                className={cn(sheet && "py-3")}
              >
                {item.editable ? "Edit" : "Details"}
              </DropdownItem>
              {owner !== null ? (
                <DropdownItem
                  icon={<ArrowUpRight size={14} />}
                  onClick={() => props.onManageIn(owner)}
                  className={cn(sheet && "py-3")}
                >
                  Manage in {AGENT_PROFILE_AGENT_LABELS[owner]}
                </DropdownItem>
              ) : null}
              {props.copyTargets.length > 0 ? (
                <>
                  <DropdownLabel>Copy to…</DropdownLabel>
                  {props.copyTargets.map((target) => (
                    <DropdownItem
                      key={target}
                      icon={agentIcon(target)}
                      onClick={() => props.onCopyTo(target)}
                      className={cn(sheet && "py-3")}
                    >
                      Copy to {AGENT_PROFILE_AGENT_LABELS[target]}
                    </DropdownItem>
                  ))}
                </>
              ) : null}
              {item.path !== undefined ? (
                <DropdownItem
                  icon={<FileText size={14} />}
                  title={item.path}
                  onClick={props.onCopyPath}
                  className={cn(sheet && "py-3")}
                >
                  Copy file path
                </DropdownItem>
              ) : null}
              {item.deletable ? (
                <>
                  <DropdownSeparator />
                  <DropdownItem
                    icon={<Trash2 size={14} />}
                    onClick={props.onDelete}
                    className={cn(DANGER_ACTION, sheet && "py-3")}
                  >
                    Delete
                  </DropdownItem>
                </>
              ) : null}
            </div>
          </AdaptiveMenu>
      </div>

      {showFooter ? (
        <div className="flex flex-col items-start gap-1.5 px-2 pb-2">
          {daemonPointing !== null ? (
            <span
              data-daemon-pointing={daemonPointing}
              title={daemonPointingTitle(daemonPointing)}
              className="inline-flex min-w-0 max-w-full items-start gap-1.5 text-xs leading-4 text-danger"
            >
              <ShieldAlert size={12} aria-hidden className="mt-0.5 shrink-0" />
              <span className="min-w-0 [overflow-wrap:anywhere]">{DAEMON_POINTING_LABEL}</span>
            </span>
          ) : null}
          {item.warnings.map((warning, index) => (
            // Wraps: in a narrow panel the action goes under its message rather than squeezing it.
            <span key={`${index}:${warning.code}`} className="inline-flex min-w-0 max-w-full flex-wrap items-center gap-x-2 gap-y-1">
              <WarningLine message={warning.message} />
              {warning.action === "trust" ? (
                <Button
                  type="button"
                  size="sm"
                  variant="secondary"
                  disabled={props.busy}
                  title={`Trust ${item.name} as it is now`}
                  onClick={props.onTrust}
                  className={cn("shrink-0 gap-1 px-2", sheet ? "h-10" : "h-6 coarse:h-10")}
                >
                  <ShieldCheck size={12} aria-hidden />
                  Trust
                </Button>
              ) : warning.action === "open-file" && item.path !== undefined ? (
                // The fix is in the file itself, on the daemon's host: hand over its path.
                <Button
                  type="button"
                  size="sm"
                  variant="secondary"
                  title={`Copy ${item.path}`}
                  onClick={props.onCopyPath}
                  className={cn("shrink-0 gap-1 px-2", sheet ? "h-10" : "h-6 coarse:h-10")}
                >
                  <FileText size={12} aria-hidden />
                  Copy path
                </Button>
              ) : null}
            </span>
          ))}
        </div>
      ) : null}

      {props.confirm !== null ? <RowConfirm {...props} confirm={props.confirm} sheet={sheet} /> : null}
    </div>
  );
};

/** The question asked on the row (the sheet). Escape answers Cancel. */
const RowConfirm: React.FC<ProfileItemRowProps & { confirm: ProfileRowConfirm; sheet: boolean }> = ({
  item,
  agent,
  confirm,
  sheet,
  onConfirmDelete,
  onResolveConflict,
  onCancelConfirm
}) => {
  const onKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if (event.key !== "Escape") return;
    event.preventDefault();
    event.stopPropagation();
    onCancelConfirm();
  };
  const button = cn("w-full", sheet && "h-10");
  if (confirm.kind === "delete") {
    return (
      <div
        role="group"
        aria-label={`Delete ${item.name}`}
        onKeyDown={onKeyDown}
        className="mx-2 mb-2 animate-fade-in space-y-2.5 pt-1 motion-reduce:animate-none"
      >
        <p className="text-ui leading-5 text-neutral-200 [overflow-wrap:anywhere]">
          Delete <span className="font-medium text-neutral-100">{item.name}</span> from{" "}
          {AGENT_PROFILE_AGENT_LABELS[agent]}? A backup of the file is kept.
        </p>
        <div className="grid grid-cols-2 gap-2">
          <Button type="button" variant="secondary" autoFocus onClick={onCancelConfirm} className={button}>
            Cancel
          </Button>
          <Button
            type="button"
            variant="danger"
            onClick={onConfirmDelete}
            className={button}
          >
            Delete
          </Button>
        </div>
      </div>
    );
  }
  const target = AGENT_PROFILE_AGENT_LABELS[confirm.toAgent];
  return (
    <div
      role="group"
      aria-label={`${target} already has ${item.name}`}
      onKeyDown={onKeyDown}
      className="mx-2 mb-2 animate-fade-in space-y-2.5 pt-1 motion-reduce:animate-none"
    >
      <p className="text-ui leading-5 text-neutral-200 [overflow-wrap:anywhere]">
        {target} already has <span className="font-medium text-neutral-100">{item.name}</span>. Replace it, or keep
        both (the copy gets a new name)?
      </p>
      <div className="grid grid-cols-3 gap-2">
        <Button type="button" onClick={() => onResolveConflict("replace")} className={button}>
          Replace
        </Button>
        <Button type="button" variant="secondary" onClick={() => onResolveConflict("keep-both")} className={button}>
          Keep both
        </Button>
        <Button type="button" variant="ghost" autoFocus onClick={onCancelConfirm} className={button}>
          Cancel
        </Button>
      </div>
    </div>
  );
};
