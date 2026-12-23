// Ported from T3 Code (MIT): apps/web/src/components/chat/ComposerPrimaryActions.tsx
import React from "react";
import { ArrowUp } from "lucide-react";

import { cn } from "../../../lib/cn";

export interface ComposerPrimaryActionsProps {
  /** A turn is live: Stop is present, and a sendable draft queues or steers. */
  isRunning: boolean;
  /** A plan is waiting to be implemented: the send button becomes Implement/Refine. */
  showPlanFollowUp: boolean;
  promptHasText: boolean;
  hasSendableContent: boolean;
  /** A send is in flight — the button spins rather than accepting a second click. */
  isSendBusy: boolean;
  /** Non-null disables send and becomes the button's accessible name. */
  sendDisabledReason: string | null;
  /** True once a plain send would queue rather than steer (§7.4). */
  willQueue: boolean;
  /**
   * What Send does to the card in front of the user, when one is up ("Decline
   * and redirect the agent", "Answer the question"): the button's label and
   * tooltip say so.
   */
  pendingSendLabel?: string | null | undefined;
  onInterrupt: () => void;
}

/** One shape for both, so Stop takes Send's place without the row moving. */
const SHAPE =
  "ac-press inline-flex h-8 shrink-0 items-center justify-center rounded-lg coarse:h-10 " +
  "focus:outline-none focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent " +
  "disabled:pointer-events-none";
const SQUARE = "w-8 coarse:w-10";
/** The composer's one filled accent; with nothing to send it is a quiet surface, not a faded accent. */
const PRIMARY =
  "bg-accent-solid text-accent-ink can-hover:hover:bg-accent-solid-hover disabled:bg-neutral-800 disabled:text-neutral-500";

/**
 * Send, Stop, and the plan follow-up pair.
 *
 * **While a turn runs, Stop and Send sit side by side.** T3 learned that
 * hiding send during a turn is wrong: a sendable draft has somewhere to go —
 * it steers or it queues — and taking the button away makes the user think it
 * does not.
 *
 * The plan follow-up is one button with two meanings, never two buttons:
 * **Implement** on an empty draft, **Refine** once there is text. They are the
 * same submit — `resolvePlanFollowUpSubmission` decides which — so the label
 * always describes what pressing it will actually do.
 *
 * differs from T3: T3's Implement is a split button whose menu offers
 * "Implement in a new thread". Orquester has no new-thread action in
 * `AgentChatActions` (a new thread is a new tab, opened from the launch flow),
 * so the split would hang off nothing and the button is plain.
 *
 * *T3: `ComposerPrimaryActions.tsx:161-216, 218-284`.*
 */
export const ComposerPrimaryActions = React.memo(function ComposerPrimaryActions({
  isRunning,
  showPlanFollowUp,
  promptHasText,
  hasSendableContent,
  isSendBusy,
  sendDisabledReason,
  willQueue,
  pendingSendLabel = null,
  onInterrupt
}: ComposerPrimaryActionsProps): React.ReactElement {
  const sendDisabled = sendDisabledReason !== null || isSendBusy || !hasSendableContent;

  const stopButton = (
    <button
      type="button"
      data-composer-shortcut="stop"
      onPointerDown={(event) => event.preventDefault()}
      onClick={onInterrupt}
      aria-label="Stop generation"
      title="Stop generation (Esc)"
      // Not red: stopping a turn loses nothing. The square says what it is.
      className={cn(SHAPE, SQUARE, "bg-neutral-700/70 text-neutral-50 can-hover:hover:bg-neutral-700")}
    >
      <svg width="12" height="12" viewBox="0 0 12 12" fill="currentColor" aria-hidden="true">
        <rect x="2" y="2" width="8" height="8" rx="1.5" />
      </svg>
    </button>
  );

  if (showPlanFollowUp) {
    return (
      <div className="flex items-center justify-end gap-1.5">
        {isRunning ? stopButton : null}
        <button
          type="submit"
          data-composer-shortcut="send"
          onPointerDown={(event) => event.preventDefault()}
          disabled={sendDisabledReason !== null || isSendBusy}
          title={sendDisabledReason ?? undefined}
          className={cn(SHAPE, PRIMARY, "px-3.5 text-ui font-medium coarse:px-5")}
        >
          {isSendBusy ? "Sending…" : promptHasText ? "Refine" : "Implement"}
        </button>
      </div>
    );
  }

  const sendButton = (
    <button
      type="submit"
      data-composer-shortcut="send"
      onPointerDown={(event) => event.preventDefault()}
      disabled={sendDisabled}
      title={sendDisabledReason ?? pendingSendLabel ?? undefined}
      aria-label={
        sendDisabledReason ??
        (isSendBusy
          ? "Sending"
          : (pendingSendLabel ??
            (isRunning ? (willQueue ? "Queue message" : "Steer the agent") : "Send message")))
      }
      className={cn(SHAPE, SQUARE, PRIMARY, isSendBusy && "disabled:bg-accent-solid disabled:text-accent-ink")}
    >
      {isSendBusy ? (
        <span className="ac-spin h-3.5 w-3.5 rounded-full border-2 border-current border-t-transparent" />
      ) : (
        <ArrowUp size={18} strokeWidth={2.25} aria-hidden />
      )}
    </button>
  );

  if (!isRunning) return sendButton;

  return (
    <div className="flex items-center justify-end gap-1.5">
      {stopButton}
      {hasSendableContent ? sendButton : null}
    </div>
  );
});
