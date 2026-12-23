/**
 * The Agent Profiles library (agent profiles spec §5.1): the search and
 * "New", Global first (not editable here — it is each agent's own setup,
 * managed in Settings → Agent config), then one row per profile: its icon,
 * name, description, what is in it, and while it is being prepared, or when
 * that failed, its state. A row drills into the profile's editor. With no
 * profile yet the page says what one is and offers to make it.
 *
 * Presentational: the container (`SessionProfilesPanel`) owns the store.
 */

import React from "react";
import { AlertTriangle, ArrowUpRight, ChevronRight, FileUp, Layers, Plus } from "lucide-react";

import type { SessionProfileItemKind, SessionProfileListError, SessionProfileSummary } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { profileStatusPill } from "../../../lib/session-profiles/logic";
import type { SessionProfilesNotice } from "../../../lib/session-profiles/store";
import { ActivityPulse } from "../../ui/activity-pulse";
import { AdaptiveMenu } from "../../ui/adaptive-menu";
import { Button } from "../../ui/button";
import { DropdownItem } from "../../ui/dropdown";
import { RailEmptyState, RailLoading, RailSearchInput, railCardClass } from "../primitives";
import { NoticeLine, UnreadableNote } from "./NoticeLine";
import { ProfileIcon } from "./ProfileIcon";

const FOCUS_RING = "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent";

/** What a profile is, for someone who has never made one. */
const PROFILE_IS = "A profile is a kit for one kind of work. A chat that uses one loads only what is in it.";

export interface ProfileLibraryProps {
  sheet: boolean;
  /** `null` while the first load runs. */
  profiles: readonly SessionProfileSummary[] | null;
  /** The profiles the search keeps. */
  shown: readonly SessionProfileSummary[];
  errors: readonly SessionProfileListError[];
  loadError: string | null;
  query: string;
  onQueryChange: (query: string) => void;
  notice: SessionProfilesNotice | null;
  onDismissNotice: () => void;
  onNew: () => void;
  /** "New" → "Import profile from file" (an export `.zip`); absent: "New" makes a new profile directly. */
  onImportFile?: () => void;
  onOpen: (profileId: string) => void;
  onOpenAgentConfig: () => void;
  onRetry: () => void;
}

export const ProfileLibrary: React.FC<ProfileLibraryProps> = (props) => {
  const { sheet, profiles } = props;
  const searching = props.query.trim() !== "";
  // Nothing to search or to list: the page is its explanation and its one next step.
  const none = profiles !== null && profiles.length === 0;
  const button = cn(sheet && "h-10");
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* A phone's section bar already names the page, as it does the other sections'. */}
      {sheet ? <h3 className="sr-only">Agent Profiles</h3> : null}
      {none ? null : (
        <div className="flex shrink-0 items-center gap-2 px-3 pb-2 pt-0.5">
          <RailSearchInput
            value={props.query}
            onChange={props.onQueryChange}
            // Short in the sidebar, which is narrow, with New beside it.
            placeholder={sheet ? "Search profiles…" : "Search…"}
            label="Search profiles"
          />
          <NewButton sheet={sheet} onNew={props.onNew} onImportFile={props.onImportFile} />
        </div>
      )}

      <div
        aria-label="Agent Profiles"
        aria-busy={profiles === null && props.loadError === null ? true : undefined}
        className="min-h-0 flex-1 space-y-0.5 overflow-y-auto px-2 pb-3"
      >
        {props.notice !== null ? <NoticeLine notice={props.notice} onDismiss={props.onDismissNotice} /> : null}

        {searching || none ? null : <GlobalCard sheet={sheet} onOpenAgentConfig={props.onOpenAgentConfig} />}

        {profiles === null ? (
          props.loadError !== null ? (
            <RailEmptyState
              title="Couldn't load the profiles"
              hint={props.loadError}
              action={
                <Button type="button" size="sm" variant="secondary" onClick={props.onRetry} className={button}>
                  Retry
                </Button>
              }
            />
          ) : (
            <RailLoading label="Loading the profiles" />
          )
        ) : props.shown.length === 0 ? (
          searching ? (
            <RailEmptyState
              title={`No profiles match “${props.query.trim()}”`}
              action={
                <Button type="button" size="sm" variant="secondary" onClick={() => props.onQueryChange("")} className={button}>
                  Clear search
                </Button>
              }
            />
          ) : (
            <RailEmptyState
              icon={<Layers size={24} strokeWidth={1.5} aria-hidden />}
              title="Make a kit for each kind of work"
              hint={PROFILE_IS}
              action={
                <div className="flex flex-wrap items-center justify-center gap-2">
                  <Button type="button" size="sm" onClick={props.onNew} className={button}>
                    <Plus size={13} aria-hidden />
                    New profile
                  </Button>
                  {props.onImportFile ? (
                    <Button type="button" size="sm" variant="ghost" onClick={props.onImportFile} className={button}>
                      Import from a file
                    </Button>
                  ) : null}
                </div>
              }
            />
          )
        ) : (
          props.shown.map((profile) => (
            <ProfileCard key={profile.id} profile={profile} sheet={sheet} onOpen={() => props.onOpen(profile.id)} />
          ))
        )}

        {props.errors.length > 0 ? (
          <UnreadableNote entries={props.errors.map((error) => ({ name: error.profileId, message: error.message }))}>
            {props.errors.length === 1
              ? "A profile could not be read. It stays on disk and is never loaded."
              : "Some profiles could not be read. They stay on disk and are never loaded."}
          </UnreadableNote>
        ) : null}

        {none ? (
          <GlobalCard sheet={sheet} onOpenAgentConfig={props.onOpenAgentConfig} />
        ) : profiles !== null && !searching ? (
          <p className="text-pretty px-2 pt-3 text-xs leading-4 text-neutral-500">{PROFILE_IS}</p>
        ) : null}
      </div>
    </div>
  );
};

const NewButton: React.FC<{ sheet: boolean; onNew: () => void; onImportFile?: () => void }> = ({ sheet, onNew, onImportFile }) =>
  onImportFile === undefined ? (
    <Button type="button" variant="secondary" onClick={onNew} title="New Agent Profile" className={cn("shrink-0 gap-1.5 px-2.5", sheet && "h-10")}>
      <Plus size={15} aria-hidden />
      New
    </Button>
  ) : (
    <AdaptiveMenu
      align="right"
      width="w-60"
      title="New Agent Profile"
      focusOnOpen
      triggerClassName={cn("shrink-0 rounded-md", FOCUS_RING)}
      trigger={
        // A span dressed as the other panels' New: the menu wraps it in its own <button>.
        <span
          title="New Agent Profile"
          data-profile-new=""
          className={cn(
            "inline-flex items-center gap-1.5 rounded-md bg-neutral-800 px-2.5 text-ui font-medium text-neutral-100 transition-colors duration-150 can-hover:hover:bg-neutral-700",
            sheet ? "h-10" : "h-8 coarse:h-10"
          )}
        >
          <Plus size={15} aria-hidden />
          New
        </span>
      }
    >
      <DropdownItem icon={<Plus size={14} />} onClick={onNew} className={cn(sheet && "py-3")}>
        New profile
      </DropdownItem>
      <DropdownItem icon={<FileUp size={14} />} onClick={onImportFile} className={cn(sheet && "py-3")}>
        Import profile from file
      </DropdownItem>
    </AdaptiveMenu>
  );

/** The glyph at a row's end: where the row goes. */
const ROW_END =
  "shrink-0 text-neutral-600 transition-[color,transform] duration-150 can-hover:group-hover:text-neutral-300 motion-reduce:transition-none motion-reduce:group-hover:translate-x-0";

const rowClass = (sheet: boolean) =>
  cn(
    railCardClass(false),
    "group flex w-full items-center gap-2.5 px-2 text-left active:bg-neutral-800/60",
    FOCUS_RING,
    sheet ? "min-h-14 py-2.5" : "min-h-12 py-2"
  );

const GlobalCard: React.FC<{ sheet: boolean; onOpenAgentConfig: () => void }> = ({ sheet, onOpenAgentConfig }) => (
  <button
    type="button"
    data-profile-card="global"
    title="Open Settings → Agent config"
    onClick={onOpenAgentConfig}
    className={rowClass(sheet)}
  >
    <ProfileIcon global />
    <span className="min-w-0 flex-1">
      <span className="block text-ui font-medium leading-5 text-neutral-100">Global</span>
      <span className="line-clamp-2 text-xs leading-4 text-neutral-400">Each agent's own setup, for chats without a profile</span>
    </span>
    <ArrowUpRight size={14} aria-hidden className={ROW_END} />
  </button>
);

const COUNT_WORDS: readonly [SessionProfileItemKind, string, string][] = [
  ["skill", "skill", "skills"],
  ["mcp", "MCP", "MCPs"],
  ["plugin", "plugin", "plugins"],
  ["hook", "hook", "hooks"],
  ["command", "command", "commands"]
];

/** "2 skills · 1 MCP · instructions": what is in the profile, only the kinds it has. */
function contentsLine(profile: SessionProfileSummary): string {
  const parts = COUNT_WORDS.flatMap(([kind, one, many]) => {
    const total = profile.counts[kind].total;
    // Kept on one line: a count never parts from its word.
    return total > 0 ? [`${total}\u00a0${total === 1 ? one : many}`] : [];
  });
  if (profile.hasInstructions) parts.push("instructions");
  return parts.length > 0 ? parts.join(" · ") : "Nothing in it yet";
}

const ProfileCard: React.FC<{ profile: SessionProfileSummary; sheet: boolean; onOpen: () => void }> = ({
  profile,
  sheet,
  onOpen
}) => {
  const pill = profileStatusPill(profile);
  return (
    <button type="button" data-profile-card={profile.id} onClick={onOpen} title={profile.name} className={rowClass(sheet)}>
      <ProfileIcon icon={profile.icon} />
      <span className="min-w-0 flex-1">
        {/* Up to two lines, never pushing the chevron: a name without spaces breaks anywhere. */}
        <span className="line-clamp-2 text-ui font-medium leading-5 text-neutral-100 [overflow-wrap:anywhere]">{profile.name}</span>
        {profile.description ? (
          <span className="block truncate text-xs leading-4 text-neutral-400">{profile.description}</span>
        ) : null}
        <span className="mt-0.5 line-clamp-2 text-xs leading-4 tabular-nums text-neutral-500">{contentsLine(profile)}</span>
        {pill !== null ? (
          <span
            data-profile-status={pill.tone}
            title={pill.title}
            className={cn(
              "mt-1 flex min-w-0 items-start gap-1.5 text-xs leading-4",
              pill.tone === "busy" ? "text-neutral-200" : "text-danger"
            )}
          >
            <span className="flex h-4 shrink-0 items-center">{pill.tone === "busy" ? <ActivityPulse /> : <AlertTriangle size={12} aria-hidden />}</span>
            <span className="min-w-0 [overflow-wrap:anywhere]">{pill.text}</span>
          </span>
        ) : null}
      </span>
      <ChevronRight size={15} aria-hidden className={cn(ROW_END, "can-hover:group-hover:translate-x-0.5")} />
    </button>
  );
};
