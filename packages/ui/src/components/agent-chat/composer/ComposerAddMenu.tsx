import React from "react";
import { ArrowLeft, CalendarClock, ChevronRight, Layers, ListTodo, Paperclip, Plus, Undo2, UserRound } from "lucide-react";
import { RUNTIME_MODE_LABELS, type InteractionMode } from "@orquester/api/agent-chat";

import { cn } from "../../../lib/cn";
import type { RewindTarget } from "../../../lib/agent-chat/rewind.logic";
import { Kbd } from "../primitives";
import { ComposerMenuRow, ComposerMenuSeparator, ComposerPopover } from "../primitives/ComposerPopover";
import { COMPOSER_ICON_BUTTON } from "./chip";
import {
  accountBlockedReason,
  AccountMenu,
  accountPickable,
  RUNTIME_MODE_ICONS,
  RuntimeModeRows,
  ToggleRow,
  type AccountChipProps,
  type RequestedControl,
  type RuntimeModeChipProps
} from "./ComposerChips";
import { SchedulePanel, type ComposerSchedule } from "./ComposerSchedule";
import { profileBlockedReason, profileChoice, ProfileMenu, type ProfileChipProps } from "./ProfileChip";
import { REWIND_BUSY_TITLE, RewindPickerPanel } from "./RewindControl";

export interface ComposerAddMenuProps {
  disabled: boolean;
  /** Opens the file picker. */
  onAttach: () => void;
  attachmentsFull: boolean;
  /** "Send later". Absent: the daemon cannot, or a plan is waiting. */
  schedule: ComposerSchedule | null;
  /** The rewind picker (§5.5); absent while there is nothing to go back to. */
  rewind: { targets: readonly RewindTarget[]; enabled: boolean; onRewind: (target: RewindTarget) => void } | null;
  /** The access level's page; absent while its own chip is in the row. */
  permissions: Pick<RuntimeModeChipProps, "mode" | "onChange"> | null;
  /** Plan mode's switch. Absent where the provider has none. */
  plan: { on: boolean; onChange: (mode: InteractionMode) => void } | null;
  /** The profile's page; absent when none applies. */
  profile: ProfileChipProps | null;
  /** The account's page, or its line where there is nothing to pick. */
  account: AccountChipProps | null;
  returnFocusTo: () => HTMLElement | null;
  requested: RequestedControl;
}

type Page = "root" | "schedule" | "rewind" | "mode" | "profile" | "account";

const PAGE_TITLES: Record<Exclude<Page, "root">, string> = {
  schedule: "Send later",
  rewind: "Rewind to an earlier message",
  mode: "Permissions",
  profile: "Agent Profile",
  account: "Account"
};

/**
 * The composer's "+": what goes with a message (files), what happens to it
 * (send later), and the choices the row has no place for: plan mode while it is
 * off, the Agent Profile, the account.
 *
 * It absorbs those controls, so it carries their `data-composer-shortcut`
 * tokens: the double Escape reaches the rewind picker through it
 * (`openControl("rewind")`), and lands on that page. A token is there only
 * while its control could act, as a disabled button's never matched.
 */
export function ComposerAddMenu({
  disabled,
  onAttach,
  attachmentsFull,
  schedule,
  rewind,
  permissions,
  plan,
  profile,
  account,
  returnFocusTo,
  requested
}: ComposerAddMenuProps): React.ReactElement {
  const [page, setPage] = React.useState<Page>("root");
  const accountBlocked = account ? accountBlockedReason(account) : null;
  const PermissionsIcon = RUNTIME_MODE_ICONS[permissions?.mode ?? "approval-required"];
  const profileBlocked = profile ? profileBlockedReason(profile) : null;
  const tokens = [
    "attach",
    ...(rewind?.enabled ? ["rewind"] : []),
    ...(permissions ? ["mode"] : []),
    ...(plan ? ["plan"] : []),
    ...(account && accountPickable(account) && accountBlocked === null ? ["account"] : [])
  ];
  return (
    <ComposerPopover
      label="Add to the message"
      width={page === "rewind" ? "w-96" : "w-72"}
      returnFocusTo={returnFocusTo}
      renderTrigger={(triggerProps) => (
        <button
          {...triggerProps}
          type="button"
          disabled={disabled}
          data-composer-shortcut={tokens.join(" ")}
          aria-label="Add files and options"
          title="Add files and options"
          onClick={() => {
            const wanted = requested.current;
            if (wanted === "attach") return onAttach();
            if (wanted === "plan" && plan) return plan.onChange(plan.on ? "default" : "plan");
            setPage(wanted === "rewind" || wanted === "mode" || wanted === "account" ? wanted : "root");
            triggerProps.onClick();
          }}
          className={COMPOSER_ICON_BUTTON}
        >
          <Plus
            size={18}
            strokeWidth={1.75}
            aria-hidden
            className={cn(
              "transition-transform duration-200 ease-out-expo motion-reduce:transition-none",
              triggerProps["aria-expanded"] && "rotate-45"
            )}
          />
        </button>
      )}
    >
      {(close) =>
        page === "root" ? (
          <>
            <ComposerMenuRow
              icon={<Paperclip size={14} aria-hidden />}
              disabled={attachmentsFull}
              hint={attachmentsFull ? "This message holds as many files as it can" : undefined}
              onClick={() => {
                close();
                onAttach();
              }}
            >
              Attach files
            </ComposerMenuRow>
            {schedule ? (
              <ComposerMenuRow
                icon={<CalendarClock size={14} aria-hidden />}
                disabled={schedule.disabledReason !== null}
                hint={schedule.disabledReason ?? undefined}
                trailing={<Chevron />}
                onClick={() => setPage("schedule")}
              >
                Send later
              </ComposerMenuRow>
            ) : null}
            {rewind ? (
              <ComposerMenuRow
                icon={<Undo2 size={14} aria-hidden />}
                disabled={!rewind.enabled}
                hint={rewind.enabled ? undefined : REWIND_BUSY_TITLE}
                trailing={
                  <span className="flex items-center gap-1">
                    <Kbd>Esc</Kbd>
                    <Kbd>Esc</Kbd>
                    <Chevron />
                  </span>
                }
                onClick={() => setPage("rewind")}
              >
                Rewind
              </ComposerMenuRow>
            ) : null}
            {plan ? (
              <ToggleRow
                icon={<ListTodo size={14} aria-hidden />}
                label="Plan mode"
                hint="The agent proposes before it acts"
                on={plan.on}
                onToggle={(on) => {
                  close();
                  plan.onChange(on ? "plan" : "default");
                }}
              />
            ) : null}
            {profile || account || permissions ? <ComposerMenuSeparator /> : null}
            {permissions ? (
              <ComposerMenuRow
                icon={<PermissionsIcon size={14} aria-hidden />}
                trailing={<Current>{RUNTIME_MODE_LABELS[permissions.mode]}</Current>}
                onClick={() => setPage("mode")}
              >
                Permissions
              </ComposerMenuRow>
            ) : null}
            {profile ? (
              <ComposerMenuRow
                icon={<Layers size={14} aria-hidden />}
                disabled={profileBlocked !== null}
                hint={profileBlocked ?? undefined}
                trailing={<Current>{profileChoice(profile).label}</Current>}
                onClick={() => setPage("profile")}
              >
                Agent Profile
              </ComposerMenuRow>
            ) : null}
            {account && accountPickable(account) ? (
              <ComposerMenuRow
                icon={<UserRound size={14} aria-hidden />}
                disabled={accountBlocked !== null}
                hint={accountBlocked ?? undefined}
                trailing={<Current>{account.label}</Current>}
                onClick={() => setPage("account")}
              >
                Account
              </ComposerMenuRow>
            ) : account ? (
              <p className="flex min-h-8 items-center gap-2.5 px-2 text-ui text-neutral-400" title={account.note}>
                <UserRound size={14} aria-hidden className="shrink-0" />
                <span className="min-w-0 truncate">Running as {account.label}</span>
              </p>
            ) : null}
          </>
        ) : (
          <>
            <button
              type="button"
              onClick={() => setPage("root")}
              className="ac-press flex h-7 w-full items-center gap-1.5 rounded-lg px-1.5 text-left text-xs font-medium text-neutral-400 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent can-hover:hover:text-neutral-100 coarse:h-10"
            >
              <ArrowLeft size={14} aria-hidden />
              <span className="sr-only">Back from </span>
              <span className="truncate">{PAGE_TITLES[page]}</span>
            </button>
            {page === "schedule" && schedule ? <SchedulePanel onSchedule={schedule.onSchedule} close={close} /> : null}
            {page === "rewind" && rewind ? (
              <RewindPickerPanel
                targets={rewind.targets}
                busy={!rewind.enabled}
                onRewind={(target) => {
                  close();
                  rewind.onRewind(target);
                }}
              />
            ) : null}
            {page === "mode" && permissions ? <RuntimeModeRows {...permissions} close={close} /> : null}
            {page === "profile" && profile ? <ProfileMenu {...profile} close={close} /> : null}
            {page === "account" && account ? <AccountMenu {...account} close={close} /> : null}
          </>
        )
      }
    </ComposerPopover>
  );
}

function Chevron(): React.ReactElement {
  return <ChevronRight size={14} aria-hidden className="text-neutral-500" />;
}

/** What a row's page would change, before it opens. */
function Current({ children }: { children: string }): React.ReactElement {
  return (
    <span className="flex max-w-32 items-center gap-1 text-xs text-neutral-400">
      <span className="truncate">{children}</span>
      <Chevron />
    </span>
  );
}
