// Adapted from T3 Code (MIT): apps/web/src/components/chat/ComposerFooterControls.tsx
/**
 * The composer's resting controls (§7.4): attach, the rewind picker, the model,
 * option, permission-mode, plan, profile and account chips, and the "When you
 * return" compaction chip.
 *
 * Its own memoised component so typing does not re-render it: the draft lives
 * in `ChatComposer`, and nothing here reads the draft's text. Every prop is a
 * value the draft does not move or a callback held stable by the composer
 * (`returnFocusTo`, `onPickFiles`, `onNotice`), so a keystroke leaves the
 * whole bar — and the popovers its chips own — alone.
 */

import React from "react";
import { ChevronLeft, ChevronRight, Paperclip } from "lucide-react";
import type {
  InteractionMode,
  ModelSelection,
  ProviderSnapshot,
  RuntimeMode,
  SelectProviderOptionDescriptor
} from "@orquester/api/agent-chat";

import { cn } from "../../../lib/cn";
import type { ChatAccountOption } from "../../../lib/agent-chat/account-switch";
import type { AgentChatActions } from "../../../lib/agent-chat/contracts";
import type { RewindTarget } from "../../../lib/agent-chat/rewind.logic";
import { AccountChip, ModelChip, OptionChip, PlanChip, RuntimeModeChip } from "./ComposerChips";
import { optionDescriptors, resolveSelectedModel } from "./composer-model";
import { ProfileChip, type ProfileChipProps } from "./ProfileChip";
import { ResumeCompactionChip } from "./ResumeCompactionChip";
import { RewindControl } from "./RewindControl";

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
}

const NO_MODELS: NonNullable<ProviderSnapshot["models"]> = [];

/**
 * One sideways-scrolling row — on a touch screen, and below `sm` whatever the
 * pointer — with the scrollbar hidden and an edge faded while chips sit past
 * it. Spelled out per variant because Tailwind only sees literal classes.
 */
const STRIP = [
  // `p-0.5 -m-0.5`: a scroller clips at its padding box, so without the
  // margin a focused chip's ring was shaved off on every side.
  "coarse:flex-nowrap coarse:overflow-x-auto coarse:overscroll-x-contain coarse:[scrollbar-width:none]",
  "coarse:[&::-webkit-scrollbar]:hidden coarse:[&>*]:shrink-0 coarse:-m-0.5 coarse:p-0.5",
  "max-sm:flex-nowrap max-sm:overflow-x-auto max-sm:overscroll-x-contain max-sm:[scrollbar-width:none]",
  "max-sm:[&::-webkit-scrollbar]:hidden max-sm:[&>*]:shrink-0 max-sm:-m-0.5 max-sm:p-0.5",
  "coarse:data-[fade-end=true]:[mask-image:linear-gradient(to_right,black_calc(100%-1.5rem),transparent)]",
  "coarse:data-[fade-start=true]:[mask-image:linear-gradient(to_right,transparent,black_1.5rem)]",
  "coarse:data-[fade-start=true]:data-[fade-end=true]:[mask-image:linear-gradient(to_right,transparent,black_1.5rem,black_calc(100%-1.5rem),transparent)]",
  "max-sm:data-[fade-end=true]:[mask-image:linear-gradient(to_right,black_calc(100%-1.5rem),transparent)]",
  "max-sm:data-[fade-start=true]:[mask-image:linear-gradient(to_right,transparent,black_1.5rem)]",
  "max-sm:data-[fade-start=true]:data-[fade-end=true]:[mask-image:linear-gradient(to_right,transparent,black_1.5rem,black_calc(100%-1.5rem),transparent)]",
  // The same in a narrow composer on a wide screen (a grid-view pane, a
  // squeezed split): the footer row is the size container. Wrapped there, the
  // chips stacked one per row, each cut to a letter or two.
  "[@container(max-width:30rem)]:flex-nowrap [@container(max-width:30rem)]:overflow-x-auto [@container(max-width:30rem)]:overscroll-x-contain [@container(max-width:30rem)]:[scrollbar-width:none]",
  "[@container(max-width:30rem)]:[&::-webkit-scrollbar]:hidden [@container(max-width:30rem)]:[&>*]:shrink-0 [@container(max-width:30rem)]:-m-0.5 [@container(max-width:30rem)]:p-0.5",
  "[@container(max-width:30rem)]:data-[fade-end=true]:[mask-image:linear-gradient(to_right,black_calc(100%-1.5rem),transparent)]",
  "[@container(max-width:30rem)]:data-[fade-start=true]:[mask-image:linear-gradient(to_right,transparent,black_1.5rem)]",
  "[@container(max-width:30rem)]:data-[fade-start=true]:data-[fade-end=true]:[mask-image:linear-gradient(to_right,transparent,black_1.5rem,black_calc(100%-1.5rem),transparent)]"
].join(" ");

/**
 * Marks which ends of the chip row have chips scrolled out of sight
 * (`data-fade-start` / `data-fade-end`), so the row fades exactly those edges.
 * Re-read on scroll, on resize and after every render (chips come and go with
 * the provider). The marks are written straight onto the element rather than
 * kept as state: a scroll never re-renders the bar, and a measurement can
 * never feed back into a render.
 */
function useScrollStripEdges(): {
  ref: React.RefCallback<HTMLDivElement>;
  onScroll: () => void;
  page: (direction: 1 | -1) => void;
} {
  const node = React.useRef<HTMLDivElement | null>(null);
  const measure = React.useCallback(() => {
    const element = node.current;
    if (!element) return;
    const max = element.scrollWidth - element.clientWidth;
    const mark = (name: string, on: boolean) => {
      if (on) element.setAttribute(name, "true");
      else element.removeAttribute(name);
    };
    mark("data-fade-start", max > 1 && element.scrollLeft > 1);
    mark("data-fade-end", max > 1 && element.scrollLeft < max - 1);
  }, []);
  React.useLayoutEffect(measure);
  const observer = React.useRef<ResizeObserver | null>(null);
  const ref = React.useCallback(
    (element: HTMLDivElement | null) => {
      observer.current?.disconnect();
      observer.current = null;
      node.current = element;
      if (!element || typeof ResizeObserver === "undefined") return;
      const watch = new ResizeObserver(measure);
      watch.observe(element);
      observer.current = watch;
    },
    [measure]
  );
  const page = React.useCallback((direction: 1 | -1) => {
    const element = node.current;
    if (!element) return;
    const smooth = !window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    element.scrollBy({ left: direction * element.clientWidth * 0.7, behavior: smooth ? "smooth" : "auto" });
  }, []);
  return { ref, onScroll: measure, page };
}

/**
 * The visible "more this way" cue at an end of the chip strip, shown only
 * while chips sit past that edge (`peer-data-[fade-*]`). A fade alone was not
 * enough: on a phone the row could end exactly between two borderless chips,
 * leaving nothing on screen to say the effort, access, plan, profile and
 * account chips were there to swipe to. A tap pages the strip; keyboard users
 * reach every chip by Tab (which scrolls it), so the cue stays out of the tab
 * order and the accessibility tree.
 */
const EDGE_CUE =
  "pointer-events-auto absolute inset-y-0 hidden w-7 items-center coarse:w-10 text-neutral-500 hover:text-neutral-200 focus:outline-none";

function failureText(error: unknown, fallback: string): string {
  return error instanceof Error ? error.message : fallback;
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
  onNotice
}: ComposerFooterControlsProps): React.ReactElement {
  const fileInputRef = React.useRef<HTMLInputElement>(null);
  const models = provider?.models ?? NO_MODELS;
  const selectedModel = resolveSelectedModel(models, modelSelection);
  const selectDescriptors = React.useMemo(
    () =>
      optionDescriptors(selectedModel).filter(
        (descriptor): descriptor is SelectProviderOptionDescriptor => descriptor.type === "select"
      ),
    [selectedModel]
  );

  const strip = useScrollStripEdges();

  return (
    <div className="relative flex min-w-0">
      <div
        ref={strip.ref}
        onScroll={strip.onScroll}
        data-chat-composer-resting-controls="true"
        className={cn(
          "peer flex min-w-0 items-center gap-0.5",
          // With a mouse the chips wrap onto a second row when the box is narrow.
          // On a phone, or anywhere touch drives, they stay ONE row that swipes
          // sideways: wrapped, they stacked four or five rows deep and pushed the
          // draft up half the screen. A faded edge and its chevron say there is more.
          "flex-wrap",
          STRIP
        )}
      >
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
        <button
          type="button"
          data-composer-shortcut="attach"
          aria-label="Attach files"
          title="Attach files"
          disabled={reverting || attachmentsFull}
          onClick={() => fileInputRef.current?.click()}
          className={cn(
            "ac-press inline-flex h-7 w-7 items-center justify-center rounded-md coarse:h-10 coarse:w-10",
            "text-neutral-500 hover:bg-neutral-800 hover:text-neutral-100 active:bg-neutral-800",
            "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500",
            "disabled:pointer-events-none disabled:opacity-40"
          )}
        >
          <Paperclip size={14} aria-hidden className="coarse:h-4 coarse:w-4" />
        </button>
        {/* The rewind picker — the double Escape's destination (§5.5).
            Renders nothing while there is no message to go back to. */}
        <RewindControl
          targets={rewindTargets}
          isTurnActive={isTurnActive}
          reverting={reverting}
          hasPendingRequest={hasPendingRequest}
          isSending={isSending}
          onRewind={onRewind}
          returnFocusTo={returnFocusTo}
        />

        <ModelChip
          models={models}
          selection={modelSelection}
          selectedModel={selectedModel}
          disabled={reverting}
          onChange={onModelSelectionChange}
          returnFocusTo={returnFocusTo}
        />
        {selectDescriptors.map((descriptor) => (
          <OptionChip
            key={descriptor.id}
            descriptor={descriptor}
            selection={modelSelection}
            fallbackModelSlug={selectedModel?.slug ?? ""}
            disabled={reverting}
            onChange={onModelSelectionChange}
            returnFocusTo={returnFocusTo}
          />
        ))}
        <RuntimeModeChip
          mode={runtimeMode}
          disabled={reverting}
          onChange={(mode) => {
            void actions.setMode({ runtimeMode: mode }).catch((error: unknown) => {
              onNotice(failureText(error, "Could not change the permission mode."));
            });
          }}
          returnFocusTo={returnFocusTo}
        />
        {showPlanModeToggle ? (
          <PlanChip interactionMode={interactionMode} disabled={reverting} onChange={onPlanModeChange} />
        ) : null}
        {profileChip ? (
          <ProfileChip
            {...profileChip}
            canSwitch={profileChip.canSwitch && !reverting}
            onChange={(next) => {
              void actions.setProfile({ profileId: next }).catch((error: unknown) => {
                onNotice(failureText(error, "Could not switch the profile."));
              });
            }}
            returnFocusTo={returnFocusTo}
          />
        ) : null}
        {accountLabel ? (
          <AccountChip
            label={accountLabel}
            {...(accountOptions ? { options: accountOptions } : {})}
            {...(accountId !== undefined ? { selectedId: accountId } : {})}
            canSwitch={accountSwitchEnabled === true && !reverting}
            disabledReason={accountSwitchRefusal}
            {...(accountNote ? { note: accountNote } : {})}
            {...(accountOptions
              ? {
                  onChange: (next: string) => {
                    void actions.setAccount({ accountId: next }).catch((error: unknown) => {
                      onNotice(failureText(error, "Could not switch the account."));
                    });
                  }
                }
              : {})}
            returnFocusTo={returnFocusTo}
          />
        ) : null}
        {resumeCompactionTokens !== null ? (
          <ResumeCompactionChip
            tokens={resumeCompactionTokens}
            keepFullHistory={keepFullHistory}
            disabled={reverting}
            onToggle={onToggleFullHistory}
          />
        ) : null}
      </div>
      <button
        type="button"
        tabIndex={-1}
        aria-hidden
        // Keep focus (and a phone's keyboard) in the draft.
        onPointerDown={(event) => event.preventDefault()}
        onClick={() => strip.page(-1)}
        className={cn(EDGE_CUE, "left-0 justify-start bg-gradient-to-r from-neutral-900 from-50% to-transparent peer-data-[fade-start=true]:flex")}
      >
        <ChevronLeft size={14} />
      </button>
      <button
        type="button"
        tabIndex={-1}
        aria-hidden
        // Keep focus (and a phone's keyboard) in the draft.
        onPointerDown={(event) => event.preventDefault()}
        onClick={() => strip.page(1)}
        className={cn(EDGE_CUE, "right-0 justify-end bg-gradient-to-l from-neutral-900 from-50% to-transparent peer-data-[fade-end=true]:flex")}
      >
        <ChevronRight size={14} />
      </button>
    </div>
  );
});
