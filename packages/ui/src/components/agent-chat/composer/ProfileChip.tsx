/**
 * The composer's Agent Profile chip (agent profiles spec §5.3), between the
 * permission / plan controls and the account chip: the thread's profile icon
 * and name, or "Global". Its menu lists Global, a separator, then every
 * profile with its counts; a profile not ready for this chat's agent
 * (preparing, or preparing it failed) is disabled with the reason as its
 * second line. Picking one switches the running chat — the agent restarts
 * with it and the conversation is kept — and the menu says so in one line.
 * Global is reported even when the chat is already Global: it still clears
 * the agent's remembered profile (the caller does not switch the chat then).
 *
 * Gated like the account chip: only while the thread is idle.
 */

import React from "react";
import { Globe, Layers } from "lucide-react";

import type { SessionProfileAgentId, SessionProfileSummary } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { PROFILE_SWITCH_NOTE, profileChipEntries, profileChipLabel } from "../../../lib/session-profiles/logic";
import {
  ComposerMenuLabel,
  ComposerMenuNote,
  ComposerMenuRow,
  ComposerMenuSeparator,
  ComposerPopover
} from "../primitives/ComposerPopover";
import { COMPOSER_CHIP, COMPOSER_CHIP_WIDE_ONLY } from "./chip";

const BUSY_TITLE = "Available when the agent is idle";

export interface ProfileChipProps {
  /** The chat's agent, for each profile's readiness; `null` when it has none a profile serves. */
  agent: SessionProfileAgentId | null;
  /** Every profile, or `null` while the list loads. */
  profiles: readonly SessionProfileSummary[] | null;
  /** The thread's profile (`ThreadHead.profileId`); absent = Global. */
  selectedId: string | null;
  /** False while a turn, a request, a queue or a revert is in flight. */
  canSwitch: boolean;
  /** Why a closed chip is closed, when the host said; absent ⇒ "available when idle". */
  disabledReason?: string | null;
  onChange: (profileId: string | null) => void;
  returnFocusTo?: () => HTMLElement | null;
}

const glyph = (icon: string | undefined, size = 14): React.ReactNode =>
  icon ? <span className="text-ui leading-none">{icon}</span> : <Layers size={size} aria-hidden />;

/** The thread's profile as the chip and the "+" menu name it. */
export function profileChoice(props: Pick<ProfileChipProps, "selectedId" | "profiles">): {
  label: string;
  icon: React.ReactNode;
  missing: boolean;
} {
  const shown = profileChipLabel(props.selectedId, props.profiles);
  return {
    label: shown.label,
    icon: props.selectedId ? glyph(shown.icon) : <Globe size={14} aria-hidden />,
    missing: shown.missing === true
  };
}

/** Why the profile cannot be switched now; null when it can. */
export function profileBlockedReason(props: Pick<ProfileChipProps, "canSwitch" | "disabledReason">): string | null {
  return props.canSwitch ? null : (props.disabledReason ?? BUSY_TITLE);
}

export function ProfileChip(props: ProfileChipProps): React.ReactElement {
  const { selectedId, returnFocusTo } = props;
  const shown = profileChoice(props);
  const blocked = profileBlockedReason(props);
  return (
    <ComposerPopover
      label="Agent Profile"
      width="w-72"
      returnFocusTo={returnFocusTo}
      renderTrigger={(triggerProps) => (
        <button
          {...triggerProps}
          type="button"
          disabled={blocked !== null}
          data-composer-profile-chip=""
          title={
            blocked ?? `${selectedId ? `Agent Profile: ${shown.label}` : "Global — the agent's own setup"} — click to switch`
          }
          className={cn(COMPOSER_CHIP, "max-w-40", COMPOSER_CHIP_WIDE_ONLY, shown.missing && "text-warn")}
        >
          <span className="flex shrink-0 items-center">{shown.icon}</span>
          <span className="truncate">{shown.label}</span>
        </button>
      )}
    >
      {(close) => (
        <>
          <ComposerMenuLabel>Agent Profile</ComposerMenuLabel>
          <ProfileMenu {...props} close={close} />
        </>
      )}
    </ComposerPopover>
  );
}

/** The choices themselves: the chip's menu, and a page of the "+" menu while the chat is Global. */
export function ProfileMenu({
  agent,
  profiles,
  selectedId,
  onChange,
  close
}: ProfileChipProps & { close: () => void }): React.ReactElement {
  const entries = profileChipEntries(profiles ?? [], agent);
  return (
    <>
      <ComposerMenuRow
        icon={<Globe size={14} aria-hidden />}
        selected={!selectedId}
        hint="Each agent's own setup"
        onClick={() => {
          close();
          // Always reported, even in a Global chat: picking Global is also this device's
          // choice for the agent's next chats (the caller switches only what differs).
          onChange(null);
        }}
      >
        Global
      </ComposerMenuRow>
      <ComposerMenuSeparator />
      {profiles === null ? (
        <div className="px-2 py-1.5 text-xs text-neutral-400">Loading profiles…</div>
      ) : entries.length === 0 ? (
        <div className="px-2 py-1.5 text-xs text-neutral-400">No profiles yet — create one in Agent Profiles.</div>
      ) : (
        entries.map((entry) => (
          <ComposerMenuRow
            key={entry.id}
            icon={glyph(entry.icon)}
            selected={entry.id === selectedId}
            disabled={entry.disabledReason !== null && entry.id !== selectedId}
            data-profile-entry={entry.id}
            hint={entry.disabledReason ?? entry.counts}
            onClick={() => {
              close();
              if (entry.id !== selectedId) onChange(entry.id);
            }}
          >
            {entry.name}
          </ComposerMenuRow>
        ))
      )}
      <ComposerMenuNote>{PROFILE_SWITCH_NOTE}</ComposerMenuNote>
    </>
  );
}
