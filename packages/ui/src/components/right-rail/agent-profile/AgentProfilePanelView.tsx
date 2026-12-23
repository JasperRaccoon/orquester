/**
 * The Agent config page's editor as drawn (agent profile spec §7.3): the agent picker, the
 * instructions row, the search, the kind tabs and — for the shown kind — how
 * many are on and its Add button, pinned at the top; under them the notice,
 * the files that could not be read and the shown tab's items, or, while
 * searching, the matches of every kind grouped by kind.
 *
 * Presentational — `AgentProfilePanel` owns the store, the editor bridge and
 * the confirms. The layout follows the panel's own width (`useElementWidth`),
 * never the viewport's: it was built for the rail (260–560 px) and now sits
 * in a Settings page card.
 */

import React from "react";
import { Plus } from "lucide-react";

import {
  AGENT_PROFILE_AGENT_LABELS,
  PROFILE_ITEM_KIND_LABELS,
  type AgentProfileAgentId,
  type AgentProfileSnapshot,
  type ProfileConflictPolicy,
  type DaemonPointingReason,
  type ProfileItem,
  type ProfileItemKind
} from "@orquester/api";

import { useElementWidth } from "../../../hooks/use-element-width";
import { cn } from "../../../lib/cn";
import type { AgentProfileNotice } from "../../../lib/agent-profile/store";
import { Button } from "../../ui/button";
import { RailEmptyState, RailLoading, RailNotice, RailSearchInput, RailSectionLabel } from "../primitives";
import { NoticeLine, UnreadableNote } from "../session-profiles/NoticeLine";
import { AgentPicker } from "./AgentPicker";
import { InstructionsCard } from "./InstructionsCard";
import { KindTabs, kindTabId, PROFILE_KIND_ICONS } from "./KindTabs";
import {
  agentPickerLayout,
  emptyKindTitle,
  isProfileSearchActive,
  NOT_INSTALLED_HINT,
  notInstalledTitle,
  type AgentProfileAgentOption,
  type AgentProfileEmptyState,
  type ProfileItemGroup,
  type ProfileKindTab
} from "./list.logic";
import { ProfileItemRow, type ProfileRowConfirm } from "./ProfileItemRow";

/** What a row does; the container wires each to the store, the editor or a confirm. */
export interface ProfileItemActions {
  toggle: (item: ProfileItem, enabled: boolean) => void;
  edit: (item: ProfileItem) => void;
  copyTo: (item: ProfileItem, agent: AgentProfileAgentId) => void;
  copyPath: (item: ProfileItem) => void;
  /** Ask to delete: a dialog docked, the row itself in the sheet. */
  remove: (item: ProfileItem) => void;
  trust: (item: ProfileItem) => void;
  manageIn: (agent: AgentProfileAgentId) => void;
  confirmRemove: () => void;
  resolveConflict: (policy: ProfileConflictPolicy) => void;
  cancelConfirm: () => void;
}

interface AgentProfilePanelViewProps {
  variant: "docked" | "sheet";
  /** Why an MCP row's server reaches this Orquester's own /mcp (`daemonPointingReasonFor`), or null. */
  daemonPointingFor?: (item: ProfileItem) => DaemonPointingReason | null;
  agent: AgentProfileAgentId;
  agents: readonly AgentProfileAgentOption[];
  onAgentChange: (agent: AgentProfileAgentId) => void;
  query: string;
  onQueryChange: (query: string) => void;
  /** The kind tab shown (the search, while on, looks past it). */
  kind: ProfileItemKind;
  onKindChange: (kind: ProfileItemKind) => void;
  tabs: readonly ProfileKindTab[];
  snapshot: AgentProfileSnapshot | null;
  /** The shown tab's items, or while searching the matches of every kind — grouped by kind. */
  groups: readonly ProfileItemGroup[];
  /** What the list shows instead of rows, or `null`. */
  empty: AgentProfileEmptyState | null;
  /** A refresh that failed over a snapshot still shown. */
  loadError: string | null;
  onRetry: () => void;
  notice: AgentProfileNotice | null;
  onDismissNotice: () => void;
  /** The clock the instructions card's "edited 2h ago" reads. */
  now: number;
  /** Ids of this agent's items with a change in flight. */
  pendingIds: ReadonlySet<string>;
  /** The item the editor just saved. */
  highlightId: string | null;
  /** The question a row asks on itself (the sheet only). */
  confirming: ({ itemId: string } & ProfileRowConfirm) | null;
  copyTargetsFor: (item: ProfileItem) => readonly AgentProfileAgentId[];
  actions: ProfileItemActions;
  onOpenInstructions: () => void;
  /** The kinds that can be added for this agent. */
  creatableKinds: readonly ProfileItemKind[];
  onAdd: (kind: ProfileItemKind) => void;
  /** The scrolling list (where a saved item is scrolled into view). */
  listRef?: React.Ref<HTMLDivElement>;
}

export const AgentProfilePanelView: React.FC<AgentProfilePanelViewProps> = (props) => {
  const sheet = props.variant === "sheet";
  // Only the picker's layout is kept, so a dock drag re-renders the panel
  // when it crosses the breakpoint, never on every pixel.
  const [rootRef, measuredLayout] = useElementWidth<HTMLDivElement, "segmented" | "dropdown">(agentPickerLayout);
  const pickerLayout = measuredLayout ?? agentPickerLayout(null);
  const label = AGENT_PROFILE_AGENT_LABELS[props.agent];
  const { snapshot, empty } = props;
  const notInstalled = empty?.kind === "not-installed";
  const hasSnapshot = snapshot !== null && !notInstalled;
  const searching = isProfileSearchActive(props.query);
  const items = snapshot?.items ?? [];
  const ofKind = items.filter((item) => item.kind === props.kind);
  const wantsAttention = (item: ProfileItem) => item.warnings.length > 0 || (props.daemonPointingFor?.(item) ?? null) !== null;
  const issues: Partial<Record<ProfileItemKind, number>> = {};
  for (const item of items) if (wantsAttention(item)) issues[item.kind] = (issues[item.kind] ?? 0) + 1;
  const wanting = issues[props.kind] ?? 0;
  const baseId = React.useId();
  const panelId = `${baseId}-list`;
  // In a list of fifty the one with a problem is far down: its count is the way to it.
  const showFirstIssue = () => {
    const first = props.groups.flatMap((group) => group.items).find(wantsAttention);
    const rows = document.getElementById(panelId)?.querySelectorAll<HTMLElement>("[data-profile-item]") ?? [];
    [...rows].find((row) => row.getAttribute("data-profile-item") === first?.id)?.scrollIntoView({ block: "nearest" });
  };

  return (
    <div ref={rootRef} className="flex min-h-0 flex-1 flex-col">
      <div className="shrink-0 space-y-2.5 px-3 pb-1.5 pt-1">
        <AgentPicker
          agents={props.agents}
          value={props.agent}
          onChange={props.onAgentChange}
          layout={pickerLayout}
          sheet={sheet}
        />
        {hasSnapshot ? (
          <>
            <InstructionsCard
              info={snapshot.instructions}
              now={props.now}
              sheet={sheet}
              compact={pickerLayout === "dropdown"}
              onOpen={props.onOpenInstructions}
            />
            <RailSearchInput
              value={props.query}
              onChange={props.onQueryChange}
              // Short, so the narrowest dock never clips it; the name says whose.
              placeholder="Search config…"
              label={`Search ${label}'s config`}
            />
            <KindTabs
              tabs={props.tabs}
              value={props.kind}
              onChange={props.onKindChange}
              issues={issues}
              searching={searching}
              sheet={sheet}
              baseId={baseId}
              panelId={panelId}
            />
            {/* An empty tab says so and offers its Add in the list itself. */}
            {!searching && ofKind.length > 0 ? (
              <div className="flex min-h-7 items-center gap-2 pl-1">
                <span className="shrink-0 text-xs tabular-nums text-neutral-400">
                  {ofKind.filter((item) => item.enabled).length} of {ofKind.length} on
                </span>
                {wanting > 0 ? (
                  <button
                    type="button"
                    onClick={showFirstIssue}
                    title="Show the first one"
                    className={cn(
                      "min-w-0 truncate rounded px-1 text-xs tabular-nums text-warn underline-offset-2 can-hover:hover:underline",
                      "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
                      sheet ? "min-h-10" : "coarse:min-h-10"
                    )}
                  >
                    {wanting} {wanting === 1 ? "needs" : "need"} attention
                  </button>
                ) : null}
                <span className="flex-1" />
                {props.creatableKinds.includes(props.kind) ? (
                  <AddButton kind={props.kind} sheet={sheet} onAdd={props.onAdd} />
                ) : null}
              </div>
            ) : null}
          </>
        ) : null}
      </div>

      <div
        ref={props.listRef}
        id={panelId}
        tabIndex={-1}
        // The shown tab's panel; while searching, the results of every kind.
        role={hasSnapshot && !searching ? "tabpanel" : undefined}
        aria-labelledby={hasSnapshot && !searching ? kindTabId(baseId, props.kind) : undefined}
        aria-label={
          !hasSnapshot ? `${label}'s config` : searching ? `Search results in ${label}'s config` : undefined
        }
        aria-busy={empty?.kind === "loading" ? true : undefined}
        className="min-h-0 flex-1 space-y-1 overflow-y-auto px-2 pb-3 focus:outline-none"
      >
        {props.notice !== null ? (
          <NoticeLine notice={props.notice} onDismiss={props.onDismissNotice} announce={false} />
        ) : null}
        {props.loadError !== null && hasSnapshot ? (
          <RailNotice onRetry={props.onRetry}>{props.loadError}</RailNotice>
        ) : null}
        {hasSnapshot && snapshot.fileErrors.length > 0 ? (
          <UnreadableNote entries={snapshot.fileErrors.map((error) => ({ name: error.path, message: error.message }))}>
            {snapshot.fileErrors.length === 1
              ? "A file could not be read. This list is partial, and Orquester won't write to that file until it is fixed."
              : "Some files could not be read. This list is partial, and Orquester won't write to them until they are fixed."}
          </UnreadableNote>
        ) : null}

        {empty !== null ? (
          <EmptyState
            empty={empty}
            agentLabel={label}
            sheet={sheet}
            creatable={props.creatableKinds}
            onAdd={props.onAdd}
            onRetry={props.onRetry}
            onClearSearch={() => props.onQueryChange("")}
          />
        ) : (
          props.groups.map((group) => (
            // One section per kind; while searching (every kind), its label heads it.
            <section key={group.kind} aria-label={group.label} className={cn("space-y-0.5", searching && "pt-2")}>
              {searching ? (
                <RailSectionLabel count={group.items.length} className="px-2 pb-0.5">
                  {group.label}
                </RailSectionLabel>
              ) : null}
              {group.items.map((item) => (
                <ProfileItemRow
                  key={item.id}
                  item={item}
                  agent={props.agent}
                  variant={props.variant}
                  busy={props.pendingIds.has(item.id)}
                  highlighted={props.highlightId === item.id}
                  copyTargets={props.copyTargetsFor(item)}
                  daemonPointing={props.daemonPointingFor?.(item) ?? null}
                  confirm={
                    props.confirming?.itemId === item.id
                      ? props.confirming.kind === "delete"
                        ? { kind: "delete" }
                        : { kind: "conflict", toAgent: props.confirming.toAgent }
                      : null
                  }
                  onToggle={(enabled) => props.actions.toggle(item, enabled)}
                  onEdit={() => props.actions.edit(item)}
                  onCopyTo={(target) => props.actions.copyTo(item, target)}
                  onCopyPath={() => props.actions.copyPath(item)}
                  onDelete={() => props.actions.remove(item)}
                  onTrust={() => props.actions.trust(item)}
                  onManageIn={props.actions.manageIn}
                  onConfirmDelete={props.actions.confirmRemove}
                  onResolveConflict={props.actions.resolveConflict}
                  onCancelConfirm={props.actions.cancelConfirm}
                />
              ))}
            </section>
          ))
        )}
        {hasSnapshot ? (
          <p className="text-pretty px-2 pt-2 text-xs leading-4 text-neutral-500">
            {props.agent === "opencode"
              ? "Changes apply to new sessions. OpenCode servers restart when idle."
              : "Changes apply to new sessions."}
          </p>
        ) : null}
      </div>

      {/* The notice, read out: always mounted, so a new text is announced. */}
      <div role="status" className="sr-only">
        {props.notice?.tone === "ok" ? props.notice.text : ""}
      </div>
      <div role="alert" className="sr-only">
        {props.notice?.tone === "error" ? props.notice.text : ""}
      </div>
    </div>
  );
};

/** "Add skill", "Install plugin": the kind as its button says it. */
function addLabel(kind: ProfileItemKind): string {
  if (kind === "plugin") return "Install plugin";
  return `Add ${kindWords(PROFILE_ITEM_KIND_LABELS[kind].one)}`;
}

/** A kind's label inside a sentence: "MCP server", "skill". */
const kindWords = (label: string): string => label.replace(/^(?!MCP)./, (first) => first.toLowerCase());

const AddButton: React.FC<{
  kind: ProfileItemKind;
  sheet: boolean;
  primary?: boolean;
  onAdd: (kind: ProfileItemKind) => void;
}> = ({ kind, sheet, primary = false, onAdd }) => (
  <Button
    type="button"
    size="sm"
    variant={primary ? "default" : "secondary"}
    onClick={() => onAdd(kind)}
    className={cn("shrink-0", sheet && "h-10")}
  >
    <Plus size={13} aria-hidden />
    {addLabel(kind)}
  </Button>
);

/** What each kind is, for an empty tab: one sentence. */
const KIND_HINTS: Record<ProfileItemKind, string> = {
  mcp: "A server that gives the agent tools of its own: a browser, a database, an issue tracker.",
  skill: "Written know-how the agent reads when a task calls for it.",
  plugin: "A bundle of skills, commands and servers from a marketplace.",
  marketplace: "A Git repository that lists plugins to install.",
  hook: "A command that runs by itself when something happens in a session.",
  command: "A prompt you write once and run by typing / and its name."
};

const EmptyState: React.FC<{
  empty: AgentProfileEmptyState;
  agentLabel: string;
  sheet: boolean;
  creatable: readonly ProfileItemKind[];
  onAdd: (kind: ProfileItemKind) => void;
  onRetry: () => void;
  onClearSearch: () => void;
}> = ({ empty, agentLabel, sheet, creatable, onAdd, onRetry, onClearSearch }) => {
  switch (empty.kind) {
    case "loading":
      return <RailLoading label="Loading the config" className="pt-1" />;
    case "not-installed":
      return <RailEmptyState title={notInstalledTitle(empty.agent)} hint={NOT_INSTALLED_HINT} />;
    case "error":
      return (
        <RailEmptyState
          title={`Couldn't load ${agentLabel}'s config`}
          hint={empty.message}
          action={
            <Button type="button" size="sm" variant="secondary" onClick={onRetry} className={cn(sheet && "h-10")}>
              Retry
            </Button>
          }
        />
      );
    case "empty-kind": {
      const Icon = PROFILE_KIND_ICONS[empty.itemKind];
      return (
        <RailEmptyState
          icon={<Icon size={22} strokeWidth={1.5} aria-hidden />}
          title={emptyKindTitle(empty.itemKind)}
          hint={KIND_HINTS[empty.itemKind]}
          action={
            creatable.includes(empty.itemKind) ? (
              <AddButton kind={empty.itemKind} sheet={sheet} primary onAdd={onAdd} />
            ) : undefined
          }
        />
      );
    }
    case "no-matches":
      return (
        <RailEmptyState
          title={`Nothing matches “${empty.query}”`}
          hint="The search looks at names, descriptions and sources of every kind."
          action={
            <Button type="button" size="sm" variant="secondary" onClick={onClearSearch} className={cn(sheet && "h-10")}>
              Clear search
            </Button>
          }
        />
      );
  }
};
