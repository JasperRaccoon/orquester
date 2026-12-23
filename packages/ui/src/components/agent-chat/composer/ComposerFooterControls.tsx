// Adapted from T3 Code (MIT): apps/web/src/components/chat/ComposerFooterControls.tsx
/**
 * The composer's row of choices (§7.4), one sentence with the send button at
 * its end: the "+" menu, the access level, then only what differs from the
 * default (plan mode, an Agent Profile, an account, the "When you return"
 * compaction), and on the right the model with how it runs.
 *
 * It never scrolls and never wraps: on a phone or in a narrow pane the words
 * beside the icons go first, then the model's name is cut.
 *
 * Its own memoised component so typing does not re-render it: the draft lives
 * in `ChatComposer`, and nothing here reads the draft's text. Every prop is a
 * value the draft does not move or a callback held stable by the composer
 * (`returnFocusTo`, `onPickFiles`, `onNotice`), so a keystroke leaves the
 * whole bar — and the popovers its chips own — alone.
 */

import React from "react";
import type {
  InteractionMode,
  ModelSelection,
  ProviderSnapshot,
  RuntimeMode
} from "@orquester/api/agent-chat";

import type { ChatAccountOption } from "../../../lib/agent-chat/account-switch";
import type { AgentChatActions } from "../../../lib/agent-chat/contracts";
import type { RewindTarget } from "../../../lib/agent-chat/rewind.logic";
import { useUsageNow } from "../../../hooks/use-usage-display";
import { ComposerAddMenu } from "./ComposerAddMenu";
import {
  AccountChip,
  accountShownInRow,
  ModelChip,
  PlanChip,
  RuntimeModeChip,
  type AccountChipProps,
  type RequestedControl
} from "./ComposerChips";
import { resolveSelectedModel } from "./composer-model";
import type { ComposerSchedule } from "./ComposerSchedule";
import { ProfileChip, type ProfileChipProps } from "./ProfileChip";
import { ResumeCompactionChip } from "./ResumeCompactionChip";
import { rewindPickerEnabled } from "./RewindControl";

export interface ComposerFooterControlsProps {
  /** A revert is rewriting the thread: every control waits (§7.5). */
  reverting: boolean;
  /** The attach button is disabled when the tray is full. */
  attachmentsFull: boolean;
  /** Files the picker chose, staged like a drop. */
  onPickFiles: (files: readonly File[]) => void;
  rewindTargets: readonly RewindTarget[];
  isTurnActive: boolean;
  hasPendingRequest: boolean;
  isSending: boolean;
  onRewind: (target: RewindTarget) => void;
  /** Where focus goes back to when a chip's popover closes: the composer's field. */
  returnFocusTo: () => HTMLElement | null;
  provider: ProviderSnapshot | null;
  modelSelection: ModelSelection | null;
  onModelSelectionChange: (selection: ModelSelection) => void;
  runtimeMode: RuntimeMode;
  showPlanModeToggle: boolean;
  interactionMode: InteractionMode;
  onPlanModeChange: (mode: InteractionMode) => void;
  profileChip?: Omit<ProfileChipProps, "onChange" | "returnFocusTo"> | undefined;
  accountLabel: string | null;
  accountOptions?: readonly ChatAccountOption[] | undefined;
  accountId?: string | undefined;
  accountSwitchEnabled?: boolean | undefined;
  accountSwitchRefusal?: string | null | undefined;
  accountNote?: string | undefined;
  resumeCompactionTokens: number | null;
  keepFullHistory: boolean;
  onToggleFullHistory: () => void;
  /** The thread's commands: the mode, profile and account switches. */
  actions: Pick<AgentChatActions, "setMode" | "setProfile" | "setAccount">;
  /** A refused switch is said on the composer's status line. */
  onNotice: (text: string) => void;
  /** Why the draft cannot be sent later now; null when it can. */
  scheduleBlocked: string | null;
  /** Absent: no "Send later". */
  onSchedule?: ComposerSchedule["onSchedule"] | undefined;
  /** What `openControl` is opening, so a control that absorbed several opens at the right place. */
  requested: RequestedControl;
}

const NO_MODELS: NonNullable<ProviderSnapshot["models"]> = [];

function failureText(error: unknown, fallback: string): string {
  return error instanceof Error ? error.message : fallback;
}

/** The composer's row at or under this has no room for both the access level and plan mode. */
const TINY_ROW_REM = 18;

/** Whether the composer's whole row (this bar and the send button beside it) is that narrow. */
function useRowIsTiny(ref: React.RefObject<HTMLElement>): boolean {
  const [tiny, setTiny] = React.useState(false);
  React.useLayoutEffect(() => {
    const row = ref.current?.parentElement;
    if (!row || typeof ResizeObserver === "undefined") return;
    const measure = (): void => {
      // A hidden tab has no width: it keeps its last answer.
      if (row.clientWidth === 0) return;
      setTiny(row.clientWidth <= TINY_ROW_REM * parseFloat(getComputedStyle(document.documentElement).fontSize || "16"));
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(row);
    return () => observer.disconnect();
  }, [ref]);
  return tiny;
}

export const ComposerFooterControls = React.memo(function ComposerFooterControls({
  reverting,
  attachmentsFull,
  onPickFiles,
  rewindTargets,
  isTurnActive,
  hasPendingRequest,
  isSending,
  onRewind,
  returnFocusTo,
  provider,
  modelSelection,
  onModelSelectionChange,
  runtimeMode,
  showPlanModeToggle,
  interactionMode,
  onPlanModeChange,
  profileChip,
  accountLabel,
  accountOptions,
  accountId,
  accountSwitchEnabled,
  accountSwitchRefusal,
  accountNote,
  resumeCompactionTokens,
  keepFullHistory,
  onToggleFullHistory,
  actions,
  onNotice,
  scheduleBlocked,
  onSchedule,
  requested
}: ComposerFooterControlsProps): React.ReactElement {
  const fileInputRef = React.useRef<HTMLInputElement>(null);
  const now = useUsageNow();
  const models = provider?.models ?? NO_MODELS;
  const selectedModel = resolveSelectedModel(models, modelSelection);
  const planning = showPlanModeToggle && interactionMode === "plan";
  // The narrowest phones have room for one of the two chips: plan mode is the
  // news, and the access level moves into the "+" menu.
  const rowRef = React.useRef<HTMLDivElement>(null);
  const modeInMenu = useRowIsTiny(rowRef) && planning;
  const changeRuntimeMode = (mode: RuntimeMode): void => {
    void actions.setMode({ runtimeMode: mode }).catch((error: unknown) => {
      onNotice(failureText(error, "Could not change the permission mode."));
    });
  };

  const profile: ProfileChipProps | null = profileChip
    ? {
        ...profileChip,
        canSwitch: profileChip.canSwitch && !reverting,
        onChange: (next) => {
          void actions.setProfile({ profileId: next }).catch((error: unknown) => {
            onNotice(failureText(error, "Could not switch the profile."));
          });
        },
        returnFocusTo
      }
    : null;
  const profileInRow = profile !== null && profile.selectedId !== null;

  const account: AccountChipProps | null = accountLabel
    ? {
        label: accountLabel,
        ...(accountOptions ? { options: accountOptions } : {}),
        ...(accountId !== undefined ? { selectedId: accountId } : {}),
        canSwitch: accountSwitchEnabled === true && !reverting,
        disabledReason: accountSwitchRefusal ?? null,
        ...(accountNote ? { note: accountNote } : {}),
        ...(accountOptions
          ? {
              onChange: (next: string) => {
                void actions.setAccount({ accountId: next }).catch((error: unknown) => {
                  onNotice(failureText(error, "Could not switch the account."));
                });
              }
            }
          : {}),
        returnFocusTo
      }
    : null;
  const accountInRow = account !== null && accountShownInRow(account, now);

  return (
    <div ref={rowRef} data-chat-composer-resting-controls="true" className="flex min-w-0 flex-1 items-center gap-0.5">
      <input
        ref={fileInputRef}
        type="file"
        multiple
        className="hidden"
        onChange={(event) => {
          const files = Array.from(event.target.files ?? []);
          event.target.value = "";
          onPickFiles(files);
        }}
      />
      <ComposerAddMenu
        disabled={reverting}
        onAttach={() => fileInputRef.current?.click()}
        attachmentsFull={attachmentsFull}
        schedule={onSchedule ? { disabledReason: scheduleBlocked, onSchedule } : null}
        rewind={
          rewindTargets.length > 0
            ? {
                targets: rewindTargets,
                enabled: rewindPickerEnabled({
                  targetCount: rewindTargets.length,
                  isTurnActive,
                  reverting,
                  hasPendingRequest,
                  isSending
                }),
                onRewind
              }
            : null
        }
        permissions={modeInMenu ? { mode: runtimeMode, onChange: changeRuntimeMode } : null}
        plan={showPlanModeToggle && !planning ? { on: false, onChange: onPlanModeChange } : null}
        // Always both: the row hides its own where it is narrow.
        profile={profile}
        account={account}
        returnFocusTo={returnFocusTo}
        requested={requested}
      />
      {modeInMenu ? null : (
        <RuntimeModeChip mode={runtimeMode} disabled={reverting} onChange={changeRuntimeMode} returnFocusTo={returnFocusTo} />
      )}
      {planning ? <PlanChip disabled={reverting} onChange={onPlanModeChange} /> : null}
      {profile && profileInRow ? <ProfileChip {...profile} /> : null}
      {account && accountInRow ? <AccountChip {...account} /> : null}
      {resumeCompactionTokens !== null ? (
        <ResumeCompactionChip
          tokens={resumeCompactionTokens}
          keepFullHistory={keepFullHistory}
          disabled={reverting}
          onToggle={onToggleFullHistory}
        />
      ) : null}
      <span className="min-w-1 flex-1" />
      <ModelChip
        models={models}
        selection={modelSelection}
        selectedModel={selectedModel}
        disabled={reverting}
        onChange={onModelSelectionChange}
        returnFocusTo={returnFocusTo}
        requested={requested}
      />
    </div>
  );
});
