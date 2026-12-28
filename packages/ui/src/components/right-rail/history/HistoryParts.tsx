/**
 * The History panel's small shared pieces: the timeline, the diff counts,
 * the Insert / Send pair (styled as the Saved prompts panel's), the card's
 * secondary actions, its one feedback line, and the inline rewind confirm.
 * Presentational only: every piece takes props.
 */

import React from "react";
import { ArrowUpRight, Check, LoaderCircle, Undo2 } from "lucide-react";

import type { DiffSummary } from "../../../lib/prompt-history/checkpoints.logic";
import type { RewindOutcome, RewindPrompt } from "../../../lib/prompt-history/rewind.logic";
import { cn } from "../../../lib/cn";
import { rewindDroppedTurnCount, RewindConfirmPanel } from "../../agent-chat/composer/RewindControl";
import { Button } from "../../ui";
import { RailSectionLabel, railCardClass } from "../primitives";
import { dayLabel, diffSummaryTitle, filesLabel, previewText, rewindCost, type Feedback } from "./history-format";

/**
 * A disabled button still answers the pointer, so its title — the reason it
 * is disabled — shows on hover (`Button` drops pointer events on `:disabled`;
 * a disabled `<button>` never fires `click` either way). The hover paint is
 * cancelled so it does not read as clickable.
 */
const DISABLED_EXPLAINS_ITSELF = "disabled:pointer-events-auto disabled:cursor-not-allowed";

/** What a point of the timeline stands for: a turn that changed files, one that did not, a message that joined one. */
export type TimelinePoint = "changes" | "turn" | "joined";

/**
 * One moment of the timeline: its point on the line, and the row that opens
 * in place beside it. The line runs on from row to row and
 * ends at the day's last point.
 */
export function TimelineItem({
  point,
  expanded,
  children,
  ...rest
}: {
  point: TimelinePoint;
  expanded: boolean;
  children: React.ReactNode;
} & React.HTMLAttributes<HTMLDivElement>): React.ReactElement {
  return (
    <div
      data-moment=""
      className="group/moment relative pl-5 [&:not(:has(+[data-moment]))>[data-line]]:bottom-auto [&:not(:has(+[data-moment]))>[data-line]]:h-4"
      {...rest}
    >
      <span aria-hidden data-line="" className="absolute bottom-0 left-[5.5px] top-0 w-px bg-neutral-800" />
      <span
        aria-hidden
        className={cn(
          // Ringed in the pane's own tone, so the line stops short of it.
          "absolute left-1.5 top-[1.0625rem] coarse:top-[1.1875rem] -translate-x-1/2 -translate-y-1/2 rounded-full ring-[3px] ring-neutral-950 transition-colors duration-150",
          point === "joined" ? "h-1.5 w-1.5" : "h-2 w-2",
          expanded
            ? "bg-accent"
            : point === "changes"
              ? "bg-neutral-400 can-hover:group-hover/moment:bg-neutral-200"
              : "bg-neutral-600 can-hover:group-hover/moment:bg-neutral-400"
        )}
      />
      <div className={railCardClass(expanded)}>{children}</div>
    </div>
  );
}

/**
 * Rows, newest first, under the day each happened. `stamp` may be no date:
 * that row stays with the ones before it.
 */
export function timelineRows<T>(
  items: readonly T[],
  stampOf: (item: T) => string,
  keyOf: (item: T) => string,
  render: (item: T) => React.ReactNode,
  now: Date = new Date()
): React.ReactNode[] {
  const rows: React.ReactNode[] = [];
  let day = "";
  for (const item of items) {
    const label = dayLabel(stampOf(item), now);
    if (label !== "" && label !== day) {
      day = label;
      rows.push(
        <RailSectionLabel key={`day:${label}:${keyOf(item)}`} className={rows.length > 0 ? "px-1 pb-1.5 pt-4" : "px-1 pb-1.5 pt-1"}>
          {label}
        </RailSectionLabel>
      );
    }
    rows.push(render(item));
  }
  return rows;
}

/** "+20 −4" in the diff colours the timeline's changed-files card uses; zero counts are left out. */
export function DiffStat({
  additions,
  deletions,
  className
}: {
  additions: number;
  deletions: number;
  className?: string;
}): React.ReactElement | null {
  if (additions <= 0 && deletions <= 0) return null;
  return (
    <span className={cn("shrink-0 font-mono text-micro tabular-nums", className)}>
      {additions > 0 ? <span className="text-[color:var(--diff-add-fg)]">+{additions}</span> : null}
      {additions > 0 && deletions > 0 ? " " : null}
      {deletions > 0 ? <span className="text-[color:var(--diff-del-fg)]">−{deletions}</span> : null}
    </span>
  );
}

/** "3 files +20 −4", or "No file changes". */
export function DiffSummaryChip({ summary }: { summary: DiffSummary }): React.ReactElement {
  return (
    <span title={diffSummaryTitle(summary)} className="inline-flex shrink-0 items-center gap-1.5 text-micro tabular-nums text-neutral-400">
      {filesLabel(summary.fileCount)}
      <DiffStat additions={summary.additions} deletions={summary.deletions} />
    </span>
  );
}

/** A spinner for a control whose own request is in flight. */
export function Spinner({ size = 12 }: { size?: number }): React.ReactElement {
  return <LoaderCircle size={size} strokeWidth={1.8} aria-hidden className="shrink-0 animate-spin" />;
}

/**
 * Insert and Send, exactly as the Saved prompts panel offers them: Insert puts
 * the text into the chat's composer at the caret, Send sends it as the user's
 * message. Disabled, saying why, while the whole text is not at hand.
 */
export function DeliveryButtons({
  disabledReason,
  onInsert,
  onSend,
  sheet = false
}: {
  disabledReason: string | null;
  onInsert: () => void;
  onSend: () => void;
  /** On a phone: finger-sized. */
  sheet?: boolean;
}): React.ReactElement {
  const disabled = disabledReason !== null;
  return (
    <div className="grid grid-cols-2 gap-2">
      <Button
        type="button"
        onClick={onInsert}
        disabled={disabled}
        title={disabledReason ?? "Insert into the chat's message box"}
        className={cn("w-full", sheet ? "h-10" : "coarse:h-10", DISABLED_EXPLAINS_ITSELF, "disabled:hover:bg-accent-solid")}
      >
        Insert
      </Button>
      <Button
        type="button"
        variant="secondary"
        onClick={onSend}
        disabled={disabled}
        title={disabledReason ?? "Send to the chat as your message"}
        className={cn("w-full", sheet ? "h-10" : "coarse:h-10", DISABLED_EXPLAINS_ITSELF, "disabled:hover:bg-neutral-800")}
      >
        Send
        <ArrowUpRight size={14} aria-hidden />
      </Button>
    </div>
  );
}

export interface CardActionProps {
  icon: React.ReactNode;
  label: string;
  /** The click, with its button — a caller that opens something returns focus to it after. */
  onClick: (event: React.MouseEvent<HTMLButtonElement>) => void;
  disabled?: boolean;
  /** The tooltip — the reason, when disabled. */
  title?: string;
  /** Its own request is in flight: a spinner, and not pressable again. */
  busy?: boolean;
  busyLabel?: string;
  /** On a phone: finger-sized. */
  sheet?: boolean;
}

/** One of a card's small secondary actions: Save as prompt, Jump to, View diff. */
export const CardAction = React.forwardRef<HTMLButtonElement, CardActionProps>(function CardAction(
  { icon, label, onClick, disabled = false, title, busy = false, busyLabel, sheet = false },
  ref
) {
  return (
    <Button
      ref={ref}
      variant="ghost"
      size="sm"
      onClick={onClick}
      disabled={disabled || busy}
      aria-busy={busy ? true : undefined}
      title={title ?? label}
      className={cn(
        "gap-1.5 text-xs font-normal text-neutral-300",
        sheet ? "h-10 px-2.5" : "h-7 px-2 coarse:h-10 coarse:px-2.5",
        DISABLED_EXPLAINS_ITSELF,
        "disabled:hover:bg-transparent disabled:hover:text-neutral-400"
      )}
    >
      {busy ? <Spinner /> : icon}
      {busy && busyLabel ? busyLabel : label}
    </Button>
  );
});

/**
 * A card's feedback line: `show(feedback, ms)` replaces it, and clears it
 * again after `ms` (success) or never (a refusal stays until the next action).
 */
export function useCardFeedback(): [
  Feedback | null,
  (next: Feedback | null, ms?: number | null) => void
] {
  const [feedback, setFeedback] = React.useState<Feedback | null>(null);
  const timer = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  React.useEffect(
    () => () => {
      if (timer.current !== null) clearTimeout(timer.current);
    },
    []
  );
  const show = React.useCallback((next: Feedback | null, ms: number | null = null) => {
    if (timer.current !== null) {
      clearTimeout(timer.current);
      timer.current = null;
    }
    setFeedback(next);
    if (next !== null && ms !== null) {
      timer.current = setTimeout(() => {
        timer.current = null;
        setFeedback(null);
      }, ms);
    }
  }, []);
  return [feedback, show];
}

/**
 * Keep the keyboard on a card across its own toggle: open and closed render
 * different header controls, so the one that was pressed unmounts. After a
 * toggle the card asked for ({@link noteToggle}), focus moves to the new
 * header and the card scrolls into view — never after another card's toggle
 * closed this one.
 */
export function useCardFocus(expanded: boolean): {
  headerRef: React.RefObject<HTMLButtonElement>;
  noteToggle: () => void;
} {
  const headerRef = React.useRef<HTMLButtonElement>(null);
  const requested = React.useRef(false);
  React.useEffect(() => {
    if (!requested.current) return;
    requested.current = false;
    const header = headerRef.current;
    if (header === null) return;
    header.focus({ preventScroll: true });
    header.parentElement?.scrollIntoView?.({ block: "nearest" });
  }, [expanded]);
  const noteToggle = React.useCallback(() => {
    requested.current = true;
  }, []);
  return { headerRef, noteToggle };
}

/** The card's one line of feedback: what the last action did, or why it could not. */
export function FeedbackLine({ feedback }: { feedback: Feedback | null }): React.ReactElement | null {
  if (feedback === null) return null;
  return feedback.tone === "error" ? (
    <p role="alert" className="block break-words text-xs text-danger">
      {feedback.text}
    </p>
  ) : (
    <p role="status" className="flex animate-fade-in items-center gap-1 text-xs text-neutral-300 motion-reduce:animate-none">
      <Check size={13} aria-hidden className="shrink-0 text-ok" />
      {feedback.text}
    </p>
  );
}

/** Where a card's "Rewind to here" stands. */
type RewindPhase = "idle" | "confirm" | "running";

export interface RewindView {
  /** Turns the rewind removes, the prompt's own included. */
  droppedTurnCount: number;
  /** The "Rewind to here" action: focus comes back to it when the confirm closes. */
  buttonRef?: React.Ref<HTMLButtonElement>;
  /** Why it must wait right now (a turn running, a rewind in flight, a request pending); null when it may go. */
  busyReason: string | null;
  phase: RewindPhase;
  onStart: () => void;
  onCancel: () => void;
  onConfirm: () => void;
}

interface RewindPhaseControls {
  phase: RewindPhase;
  /** For {@link RewindView.buttonRef}. */
  buttonRef: React.RefObject<HTMLButtonElement>;
  /** "Rewind to here" pressed: the confirm opens. */
  confirm: () => void;
  /** Back, or Escape: the confirm closes and the keyboard returns to the action. */
  cancel: () => void;
  /** Rewind pressed in the confirm. */
  run: () => void;
  /** The rewind failed: its reason shows by the action, which gets the keyboard back. */
  fail: () => void;
  /** The rewind landed; the card closes (and usually leaves), so nothing is focused here. */
  land: () => void;
  /** The card closed: an open confirm goes, a running rewind keeps running. */
  reset: () => void;
}

/**
 * A card's rewind: the confirm's phase, and the "Rewind to here" action's
 * ref, focused again whenever the confirm closes without the card leaving —
 * Back, Escape, a failure — so the keyboard stays where the user was.
 */
function useRewindPhase(): RewindPhaseControls {
  const [phase, setPhase] = React.useState<RewindPhase>("idle");
  const buttonRef = React.useRef<HTMLButtonElement>(null);
  const refocus = React.useRef(false);
  React.useEffect(() => {
    if (phase !== "idle" || !refocus.current) return;
    refocus.current = false;
    buttonRef.current?.focus({ preventScroll: true });
  }, [phase]);
  // Stable for the card's life: an effect may depend on them.
  const transitions = React.useMemo(
    () => ({
      confirm: () => setPhase("confirm"),
      cancel: () => {
        refocus.current = true;
        setPhase("idle");
      },
      run: () => setPhase("running"),
      fail: () => {
        refocus.current = true;
        setPhase("idle");
      },
      land: () => setPhase("idle"),
      reset: () => setPhase((current: RewindPhase) => (current === "running" ? current : "idle"))
    }),
    []
  );
  return { phase, buttonRef, ...transitions };
}

/**
 * A card's rewind to `prompt`, its confirm included; `rewind` is null when there
 * is no prompt to go back to or it is not offered. The card opens clean — no
 * feedback left from a request that answered while it was closed — and closes
 * forgetting any open confirm. `alive` is false once the card is unmounted.
 */
export function useCardRewind(input: {
  prompt: RewindPrompt | null;
  /** The turns the rewind keeps; null when it is not offered. */
  targetTurnCount: number | null;
  startedTurnCount: number;
  /** Why it must wait right now; null when it may go. */
  busyReason: string | null;
  expanded: boolean;
  showFeedback: (next: Feedback | null) => void;
  /** {@link useCardFocus}'s. */
  noteToggle: () => void;
  rewind: (prompt: RewindPrompt) => Promise<RewindOutcome>;
  onRewound: (messageId: string) => void;
  onLeave?: () => void;
}): { rewind: RewindView | null; alive: React.RefObject<boolean> } {
  const { prompt, targetTurnCount, expanded, showFeedback } = input;
  const { phase, buttonRef, confirm, cancel, run, fail, land, reset } = useRewindPhase();
  // Set in the effect, not only at creation: StrictMode's rehearsal unmount
  // would otherwise leave it false for the card's whole life.
  const alive = React.useRef(false);
  React.useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  React.useEffect(() => {
    showFeedback(null);
    if (!expanded) reset();
  }, [expanded, showFeedback, reset]);

  if (prompt === null || targetTurnCount === null) return { rewind: null, alive };
  return {
    alive,
    rewind: {
      droppedTurnCount: rewindDroppedTurnCount({ startedTurnCount: input.startedTurnCount, targetTurnCount }),
      buttonRef,
      // While its own rewind runs the thread reads busy (`reverting`); the
      // action then shows its spinner, not the wait reason.
      busyReason: phase === "running" ? null : input.busyReason,
      phase,
      onStart: () => {
        showFeedback(null);
        confirm();
      },
      onCancel: cancel,
      onConfirm: () => {
        run();
        input
          .rewind(prompt)
          .then((outcome) => {
            // A rewind that landed took this prompt out of the thread, and
            // usually this card with it: the list and the sheet still hear.
            if (outcome.ok) {
              // Should the card stay, the keyboard lands on its header.
              input.noteToggle();
              input.onRewound(prompt.messageId);
              input.onLeave?.();
            }
            if (!alive.current) return;
            if (outcome.ok) {
              land();
            } else {
              fail();
              showFeedback({ tone: "error", text: outcome.reason });
            }
          })
          .catch(() => undefined);
      }
    }
  };
}

/**
 * Going back to this point, apart from the everyday actions because it is not
 * one: what it does is written on it before it is pressed, and while it must
 * wait it says why. The confirm takes its place.
 */
export function RewindAction({
  rewind,
  sheet = false
}: {
  rewind: RewindView;
  sheet?: boolean;
}): React.ReactElement | null {
  if (rewind.phase === "confirm") return null;
  const running = rewind.phase === "running";
  return (
    <button
      ref={rewind.buttonRef}
      type="button"
      onClick={rewind.onStart}
      disabled={rewind.busyReason !== null || running}
      aria-busy={running ? true : undefined}
      title={rewind.busyReason ?? "Rewind the chat to just before this prompt"}
      className={cn(
        "flex w-full items-start gap-2 rounded-md px-2 py-1.5 text-left transition-colors duration-150 can-hover:enabled:hover:bg-neutral-800",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent disabled:cursor-not-allowed",
        sheet ? "min-h-11 py-2" : "coarse:min-h-11 coarse:py-2"
      )}
    >
      <span className={cn("mt-0.5 shrink-0", rewind.busyReason !== null ? "text-neutral-600" : "text-neutral-300")}>
        {running ? <Spinner size={14} /> : <Undo2 size={14} strokeWidth={1.8} aria-hidden />}
      </span>
      <span className="min-w-0 flex-1">
        <span className={cn("block text-xs font-medium", rewind.busyReason !== null ? "text-neutral-500" : "text-neutral-100")}>
          {running ? "Rewinding…" : "Rewind to here"}
        </span>
        <span className="block text-micro text-neutral-500">{rewind.busyReason ?? rewindCost(rewind.droppedTurnCount)}</span>
      </span>
    </button>
  );
}

/**
 * The confirm, inline in the card — the timeline's and the composer picker's
 * own panel and sentence: which turns go, that files stay as they are, and
 * that the prompt comes back to the composer.
 */
export function RewindConfirm({
  rewind,
  text
}: {
  rewind: RewindView;
  /** The prompt the rewind goes back to, quoted so the user knows which one. */
  text: string;
}): React.ReactElement | null {
  if (rewind.phase !== "confirm") return null;
  return (
    <div
      onKeyDown={(event) => {
        // Escape takes the confirm back, and only that: stopped here, it
        // neither closes the card nor leaves the dock or closes the sheet.
        if (event.key === "Escape" && !event.defaultPrevented) {
          event.preventDefault();
          event.stopPropagation();
          rewind.onCancel();
        }
      }}
    >
      {/* The panel's own padding, taken back: it lines up with the card. */}
      <div className="-mx-1 animate-fade-in motion-reduce:animate-none">
        <RewindConfirmPanel
          text={previewText(text)}
          droppedTurnCount={rewind.droppedTurnCount}
          busy={rewind.busyReason !== null}
          onBack={rewind.onCancel}
          onConfirm={rewind.onConfirm}
        />
      </div>
    </div>
  );
}
