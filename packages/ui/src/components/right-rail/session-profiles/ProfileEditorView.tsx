/**
 * One Agent Profile, drilled into from the library (agent profiles spec
 * §5.2, "Option A"): a header with the back arrow, the icon and name, the
 * gear (profile settings) and a "⋯" menu (Rename · Duplicate · Export · Delete);
 * what the profile is for and whether each agent is ready for it; the
 * Instructions row; the segmented bar of the five kinds; "N of M on" with
 * Import and "Add <kind>"; then the shown kind's rows. An empty kind — or a
 * profile with nothing in it — offers its ways in the open instead. The
 * library and the editor are never side by side.
 *
 * Presentational: the container (`SessionProfilesPanel`) owns the store, the
 * dialogs and the item editor.
 */

import React from "react";
import {
  AlertTriangle,
  ArrowLeft,
  ChevronRight,
  Copy,
  Download,
  FileText,
  MoreHorizontal,
  Pencil,
  Plus,
  Settings2,
  Trash2
} from "lucide-react";

import {
  SESSION_PROFILE_ITEM_KINDS,
  type SessionProfileDetail,
  type SessionProfileItem,
  type SessionProfileItemKind,
  type SessionProfilePrepareStatus
} from "@orquester/api";

import { cn } from "../../../lib/cn";
import {
  agentLabel,
  enabledLine,
  itemsOfKind,
  PROFILE_KIND_LABELS,
  profileStatusPill,
  readinessText,
  readinessTitle
} from "../../../lib/session-profiles/logic";
import type { SessionProfilesNotice } from "../../../lib/session-profiles/store";
import { ActivityPulse } from "../../ui/activity-pulse";
import { AdaptiveMenu } from "../../ui/adaptive-menu";
import { Button } from "../../ui/button";
import { DropdownItem, DropdownSeparator } from "../../ui/dropdown";
import { agentIcon } from "../agent-profile/AgentPicker";
import { PROFILE_KIND_ICONS } from "../agent-profile/KindTabs";
import { RailEmptyState, RailLoading, railCardClass } from "../primitives";
import { NoticeLine, UnreadableNote } from "./NoticeLine";
import { ProfileIcon } from "./ProfileIcon";
import { ProfileImportMenu, ProfileImportWays, type ProfileImportActionHandlers } from "./ProfileImportActions";
import { profileKindTabId, ProfileKindBar } from "./ProfileKindBar";
import { SessionProfileItemRow } from "./SessionProfileItemRow";

const FOCUS_RING = "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent";

export interface ProfileEditorActions {
  back: () => void;
  openSettings: () => void;
  rename: () => void;
  duplicate: () => void;
  /** "⋯ → Export": a portable `.zip` (no secret values). Absent: not offered. */
  exportProfile?: () => void;
  remove: () => void;
  openInstructions: () => void;
  add: (kind: Exclude<SessionProfileItemKind, "plugin">) => void;
  toggle: (item: SessionProfileItem, enabled: boolean) => void;
  edit: (item: SessionProfileItem) => void;
  removeItem: (item: SessionProfileItem) => void;
  retry: () => void;
  dismissNotice: () => void;
}

export interface ProfileEditorViewProps {
  sheet: boolean;
  /** The profile, or `null` while it loads (the summary's name and icon stand in). */
  profile: SessionProfileDetail | null;
  fallback: { name: string; icon?: string } | null;
  loadError: string | null;
  kind: SessionProfileItemKind;
  onKindChange: (kind: SessionProfileItemKind) => void;
  pendingIds: ReadonlySet<string>;
  highlightId: string | null;
  notice: SessionProfilesNotice | null;
  actions: ProfileEditorActions;
  /**
   * The imports and the Plugins tab's "Add plugin"
   * (`ProfileImportActions`). Absent: nothing is drawn for them.
   */
  importActions?: ProfileImportActionHandlers;
}

export const ProfileEditorView: React.FC<ProfileEditorViewProps> = (props) => {
  const { sheet, profile, kind, actions } = props;
  const name = profile?.name ?? props.fallback?.name ?? "Profile";
  const icon = profile?.icon ?? props.fallback?.icon;
  const baseId = React.useId();
  const panelId = `${baseId}-items`;
  const iconButton = cn(
    "inline-flex shrink-0 items-center justify-center rounded-md text-neutral-400 transition-colors can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 active:bg-neutral-800",
    FOCUS_RING,
    sheet ? "h-10 w-10" : "h-7 w-7 coarse:h-10 coarse:w-10"
  );
  const counts = {} as Record<SessionProfileItemKind, number>;
  for (const each of SESSION_PROFILE_ITEM_KINDS) counts[each] = profile ? itemsOfKind(profile.items, each).length : 0;
  const shown = profile ? itemsOfKind(profile.items, kind) : [];
  const issues: Partial<Record<SessionProfileItemKind, number>> = {};
  for (const item of profile?.items ?? []) {
    if (item.unsupported && item.unsupported.length > 0) issues[item.kind] = (issues[item.kind] ?? 0) + 1;
  }
  const addPlugin = props.importActions?.addPlugin;
  const add =
    profile === null
      ? undefined
      : kind !== "plugin"
        ? () => actions.add(kind)
        : addPlugin !== undefined
          ? () => addPlugin(profile)
          : undefined;

  return (
    // A landscape phone (`short:`) scrolls the whole editor: the pinned header alone would leave the items a sliver.
    <div className="flex min-h-0 flex-1 flex-col short:overflow-y-auto short:overscroll-contain">
      <div className="shrink-0 space-y-2.5 px-3 pb-1.5 pt-1">
        <div className="flex items-center gap-1.5">
          <button type="button" onClick={actions.back} data-profile-back="" title="Back to all profiles" className={cn(iconButton, "-ml-1")}>
            <ArrowLeft size={15} aria-hidden />
            <span className="sr-only">Back to all profiles</span>
          </button>
          <ProfileIcon icon={icon} size="sm" />
          {/* Two lines before it ellipsizes: a long name stays readable without a tooltip (touch has none). */}
          <h3 title={name} className="line-clamp-2 min-w-0 flex-1 text-ui font-semibold leading-5 text-neutral-100 [overflow-wrap:anywhere]">
            {name}
          </h3>
          <button
            type="button"
            onClick={actions.openSettings}
            disabled={profile === null}
            title="Profile settings"
            className={cn(iconButton, "disabled:opacity-40")}
          >
            <Settings2 size={15} aria-hidden />
            <span className="sr-only">Profile settings</span>
          </button>
          <AdaptiveMenu
            align="right"
            width="w-52"
            title={name}
            focusOnOpen
            triggerClassName={cn("shrink-0 rounded-md", FOCUS_RING)}
            trigger={
              <span title="More actions" className={iconButton}>
                <MoreHorizontal size={15} aria-hidden />
                <span className="sr-only">More actions for {name}</span>
              </span>
            }
          >
            <DropdownItem icon={<Pencil size={14} />} onClick={actions.rename} className={cn(sheet && "py-3")}>
              Rename
            </DropdownItem>
            <DropdownItem icon={<Copy size={14} />} onClick={actions.duplicate} className={cn(sheet && "py-3")}>
              Duplicate
            </DropdownItem>
            {actions.exportProfile ? (
              <DropdownItem icon={<Download size={14} />} onClick={actions.exportProfile} className={cn(sheet && "py-3")}>
                Export…
              </DropdownItem>
            ) : null}
            <DropdownSeparator />
            <DropdownItem
              icon={<Trash2 size={14} />}
              onClick={actions.remove}
              className={cn("text-danger can-hover:hover:bg-danger-500/10 can-hover:hover:text-danger", sheet && "py-3")}
            >
              Delete…
            </DropdownItem>
          </AdaptiveMenu>
        </div>
        {profile !== null ? (
          <>
            <div className="space-y-1.5 px-0.5">
              {profile.description ? (
                <p title={profile.description} className="line-clamp-2 text-xs leading-4 text-neutral-400 [overflow-wrap:anywhere]">
                  {profile.description}
                </p>
              ) : null}
              <ReadinessLine preparation={profile.preparation} />
            </div>
            <button
              type="button"
              onClick={actions.openInstructions}
              data-profile-instructions=""
              className={cn(
                railCardClass(false),
                "group -mx-1 flex w-[calc(100%+0.5rem)] items-center gap-2.5 px-2 text-left active:bg-neutral-800/60",
                FOCUS_RING,
                sheet ? "min-h-14 py-2" : "min-h-12 py-1.5"
              )}
            >
              <span aria-hidden className="flex h-8 w-8 shrink-0 items-center justify-center rounded-md bg-neutral-800 text-neutral-300">
                <FileText size={15} />
              </span>
              <span className="min-w-0 flex-1">
                <span className="block text-ui font-medium text-neutral-100">Instructions</span>
                <span className="line-clamp-2 text-xs leading-4 text-neutral-400">
                  {profile.hasInstructions ? "Every agent reads them in this profile's chats" : "None yet. Write what every chat should know"}
                </span>
              </span>
              <ChevronRight
                size={15}
                aria-hidden
                className="shrink-0 text-neutral-600 transition-[color,transform] duration-150 can-hover:group-hover:translate-x-0.5 can-hover:group-hover:text-neutral-300 motion-reduce:transition-none motion-reduce:group-hover:translate-x-0"
              />
            </button>
            <ProfileKindBar
              value={kind}
              counts={counts}
              issues={issues}
              onChange={props.onKindChange}
              baseId={baseId}
              panelId={panelId}
              sheet={sheet}
            />
            {/* An empty tab says so and offers its ways in the list itself. */}
            {shown.length > 0 ? (
              <div className="flex min-h-7 items-center gap-1 pl-1">
                <span data-enabled-line="" className="min-w-0 flex-1 truncate text-xs tabular-nums text-neutral-400">
                  {enabledLine(shown)}
                </span>
                {add ? (
                  <Button type="button" size="sm" variant="secondary" onClick={add} className={cn("shrink-0", sheet && "h-10")}>
                    <Plus size={13} aria-hidden />
                    Add {PROFILE_KIND_LABELS[kind].one}
                  </Button>
                ) : null}
                {props.importActions ? (
                  <ProfileImportMenu profile={profile} kind={kind} handlers={props.importActions} sheet={sheet} />
                ) : null}
              </div>
            ) : null}
          </>
        ) : null}
      </div>

      <div
        id={panelId}
        role={profile !== null ? "tabpanel" : undefined}
        aria-labelledby={profile !== null ? profileKindTabId(baseId, kind) : undefined}
        aria-busy={profile === null && props.loadError === null ? true : undefined}
        className="min-h-0 flex-1 space-y-0.5 overflow-y-auto px-2 pb-3 short:flex-none short:overflow-visible"
      >
        {props.notice !== null ? <NoticeLine notice={props.notice} sheet={sheet} onDismiss={actions.dismissNotice} /> : null}
        {profile === null ? (
          props.loadError !== null ? (
            <RailEmptyState
              title="Couldn't load the profile"
              hint={props.loadError}
              action={
                <Button type="button" size="sm" variant="outline" onClick={actions.retry} className={cn(sheet ? "h-10" : "coarse:h-10")}>
                  Retry
                </Button>
              }
            />
          ) : (
            <RailLoading label="Loading the profile" className="pt-1" />
          )
        ) : (
          <>
            {shown.length === 0 ? (
              <EmptyKind profile={profile} kind={kind} sheet={sheet} onAdd={add} importActions={props.importActions} />
            ) : (
              shown.map((item) => (
                <SessionProfileItemRow
                  key={item.id}
                  item={item}
                  sheet={sheet}
                  busy={props.pendingIds.has(item.id)}
                  highlighted={props.highlightId === item.id}
                  onToggle={(enabled) => actions.toggle(item, enabled)}
                  onEdit={() => actions.edit(item)}
                  onDelete={() => actions.removeItem(item)}
                />
              ))
            )}
            {profile.itemErrors.length > 0 ? (
              <UnreadableNote entries={profile.itemErrors.map((error) => ({ name: error.itemId, message: error.message }))}>
                {profile.itemErrors.length === 1
                  ? "An item could not be read. It stays on disk and is never loaded."
                  : "Some items could not be read. They stay on disk and are never loaded."}
              </UnreadableNote>
            ) : null}
          </>
        )}
      </div>
    </div>
  );
};

/** What each empty kind tab teaches: what the kind is, in a sentence. */
const EMPTY_KIND_HINTS: Record<SessionProfileItemKind, string> = {
  mcp: "A server gives the agent tools of its own, such as a browser or a database.",
  skill: "Written know-how the agent reads when a task calls for it.",
  plugin: "A bundle from an agent's marketplace, installed into this profile only.",
  hook: "A command that runs by itself on one agent's events.",
  command: "A prompt you write once and run by typing / and its name."
};

/**
 * A tab with nothing in it: what the kind is, its Add button, and the ways to
 * import, spelled out. In a profile with nothing at all, the quickest start is
 * what the agents already have, so Import from Global leads.
 */
const EmptyKind: React.FC<{
  profile: SessionProfileDetail;
  kind: SessionProfileItemKind;
  sheet: boolean;
  onAdd: (() => void) | undefined;
  importActions: ProfileImportActionHandlers | undefined;
}> = ({ profile, kind, sheet, onAdd, importActions }) => {
  const Icon = PROFILE_KIND_ICONS[kind];
  const labels = PROFILE_KIND_LABELS[kind];
  const fromGlobal = profile.items.length === 0 ? importActions?.importFromGlobal : undefined;
  const size = cn(sheet && "h-10");
  return (
    <>
      <RailEmptyState
        icon={<Icon size={22} strokeWidth={1.5} aria-hidden />}
        title={
          fromGlobal !== undefined
            ? "This profile is empty"
            : `No ${labels.many.replace(/^(?!MCP)./, (first) => first.toLowerCase())} in this profile`
        }
        hint={
          fromGlobal !== undefined
            ? "Its chats load nothing yet. Pick from what your agents already have, or add items one by one."
            : EMPTY_KIND_HINTS[kind]
        }
        action={
          <div className="flex flex-wrap items-center justify-center gap-2">
            {fromGlobal !== undefined ? (
              <Button type="button" size="sm" onClick={() => fromGlobal(profile, kind)} className={size}>
                Import from Global
              </Button>
            ) : null}
            {onAdd ? (
              <Button type="button" size="sm" variant={fromGlobal !== undefined ? "secondary" : "default"} onClick={onAdd} className={size}>
                <Plus size={13} aria-hidden />
                Add {labels.one}
              </Button>
            ) : null}
          </div>
        }
      />
      {importActions ? (
        <ProfileImportWays profile={profile} kind={kind} handlers={importActions} sheet={sheet} skipGlobal={fromGlobal !== undefined} />
      ) : null}
    </>
  );
};

/**
 * One line: whether the profile is ready, in words, and the four agents (the
 * state and its reason on hover). A failure's reason is also written under
 * the line: a touch screen has no hover to read it from.
 */
const ReadinessLine: React.FC<{ preparation: readonly SessionProfilePrepareStatus[] }> = ({ preparation }) => {
  const failures = preparation.filter((status) => status.state === "failed" && status.reason);
  const pill = profileStatusPill({ preparation: [...preparation] });
  const allReady = preparation.length > 0 && preparation.every((status) => status.state === "ready");
  return (
    <div className="space-y-1">
      <div className="flex items-center gap-2.5 text-xs leading-4">
        <ul aria-label="Readiness per agent" className="flex shrink-0 items-center gap-1.5">
          {preparation.map((status) => (
            <li
              key={status.agent}
              data-readiness={status.agent}
              data-state={status.state}
              title={readinessTitle(status)}
              className={cn(
                "inline-flex h-4 w-4 items-center justify-center transition-opacity duration-200",
                status.state === "not-prepared" && "opacity-50"
              )}
            >
              <span aria-hidden className="inline-flex">
                {agentIcon(status.agent, 13)}
              </span>
              <span className="sr-only">
                {agentLabel(status.agent)}: {readinessText(status)}
              </span>
            </li>
          ))}
        </ul>
        <span
          aria-hidden
          className={cn(
            "inline-flex min-w-0 items-center gap-1.5",
            pill?.tone === "danger" ? "text-danger" : pill?.tone === "busy" ? "text-neutral-200" : "text-neutral-400"
          )}
        >
          {pill?.tone === "busy" ? <ActivityPulse /> : null}
          {pill?.tone === "danger" ? <AlertTriangle size={12} className="shrink-0" /> : null}
          <span className="min-w-0 truncate">
            {pill !== null ? pill.text : allReady ? "Ready for every agent" : "Gets ready when a chat first uses it"}
          </span>
        </span>
      </div>
      {failures.length > 0 ? (
        <ul aria-hidden className="space-y-0.5 text-xs leading-4 text-neutral-400">
          {failures.map((status) => (
            <li key={status.agent} className="line-clamp-3 [overflow-wrap:anywhere]">
              {agentLabel(status.agent)}: {status.reason}
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
};
