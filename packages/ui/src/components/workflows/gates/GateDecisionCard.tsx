/**
 * A gate's decision card, the one every surface shows —
 * the gate's block on the run canvas, the block's run details, the workflow's
 * rail row and a phone's bottom sheet: the question, its details (Markdown;
 * folded where the card shares a narrow list), one row per choice in its
 * colour saying where it leads ("→ Deploy", "↺ Fix", "→ End"), and a comment
 * box for a choice that asks for one (Send stays disabled while a required
 * comment is empty). While an agent decides, it says so — the person can
 * still decide first.
 *
 * With the approval card's guards:
 *
 *  - **No autofocus.** Nothing takes focus when it appears; picking a choice
 *    that asks for a comment moves focus into the box (the user's own act).
 *  - **Keyboard delay.** Enter or Space on a choice (and ⌘/Ctrl+Enter in the
 *    box) does nothing for {@link TOOL_APPROVAL_KEYBOARD_GUARD_MS} after the
 *    card appears or changes.
 *  - **Double-click guard.** A click inside `TOOL_APPROVAL_POINTER_GUARD_MS`
 *    of the card appearing or changing is ignored (the second click of a
 *    double click meant for something else), and one decision is in flight
 *    at a time.
 *
 * Presentational: the gate, where its choices lead and how to decide arrive
 * as props (`GateDecision.tsx` wires them to the store).
 */

import React from "react";
import { Loader2 } from "lucide-react";
import { TOOL_APPROVAL_KEYBOARD_GUARD_MS } from "@orquester/api/agent-chat";
import type { WorkflowGateChoiceColor, WorkflowGateChoiceView, WorkflowGateState } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { isComposingKey } from "../../../lib/ime";
import { relativeTime } from "../../../lib/relative-time";
import { commentRule, gateDeciderNote, type ChoiceDestination } from "../../../lib/workflows/gates";
import { formatClock } from "../../../lib/workflows/run-view";
import { toolApprovalClickGuarded } from "../../agent-chat/banners/banner-model";
import { DisclosureChevron } from "../../agent-chat/primitives";
import { ChatMarkdown } from "../../agent-chat/timeline/markdown/ChatMarkdown";
import { ActivityPulse } from "../../ui/activity-pulse";
import { Button } from "../../ui/button";
import { Textarea } from "../../ui/input";

export type GateCardVariant = "docked" | "sheet" | "node";

export type GateDecideResult = { ok: true } | { ok: false; error: string };

export interface GateDecisionCardProps {
  gate: WorkflowGateState;
  /** The card's title (`gateTitle`): the question, or which loop reached its limit. */
  title: string;
  /** Where each choice leads, by choice id (`gateChoiceDestinations`); a missing one shows no destination. */
  destinations: Readonly<Record<string, ChoiceDestination>>;
  /** The gate's block name, where the block is not on screen (rail card, sheet, runs mode). */
  context?: string;
  variant: GateCardVariant;
  now: number;
  /** Decide; resolves once the daemon answered (the toast and the record are the caller's). */
  onDecide: (choice: string, comment: string | undefined) => Promise<GateDecideResult>;
  /** The clock the guards read (tests). */
  clock?: () => number;
  className?: string;
}

const COLOR: Record<WorkflowGateChoiceColor, string> = {
  default: "bg-neutral-800 text-neutral-100 can-hover:hover:bg-neutral-700",
  primary: "bg-accent-solid text-accent-ink can-hover:hover:bg-accent-solid/90",
  success: "bg-ok/15 text-ok can-hover:hover:bg-ok/25",
  warning: "bg-warn/15 text-warn can-hover:hover:bg-warn/25",
  danger: "bg-danger/15 text-danger can-hover:hover:bg-danger/25"
};

const FOCUS = "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent";

const systemClock = (): number => Date.now();

/** What "appears or changes" means for the guards: another gate, phase, choice set or open comment box. */
function guardKey(gate: WorkflowGateState, selected: string | null): string {
  return JSON.stringify([gate.runId, gate.gateId, gate.phase, gate.question, gate.choices, selected]);
}

export const GateDecisionCard: React.FC<GateDecisionCardProps> = ({
  gate,
  title,
  destinations,
  context,
  variant,
  now,
  onDecide,
  clock = systemClock,
  className
}) => {
  const node = variant === "node";
  const sheet = variant === "sheet";
  const [selected, setSelected] = React.useState<string | null>(null);
  const [comment, setComment] = React.useState("");
  const [detailsOpen, setDetailsOpen] = React.useState(sheet || !context);
  const [sending, setSending] = React.useState<string | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const inFlight = React.useRef(false);
  const commentRef = React.useRef<HTMLTextAreaElement | null>(null);
  /** Each choice's button, by choice id: Cancel hands focus back to the one that opened the box. */
  const choiceRefs = React.useRef(new Map<string, HTMLButtonElement>());
  const focusComment = React.useRef(false);
  const ids = React.useId();

  // A choice that no longer exists (the gate changed under the card) closes its box.
  const selectedChoice = selected ? (gate.choices.find((choice) => choice.id === selected) ?? null) : null;
  React.useEffect(() => {
    if (selected !== null && selectedChoice === null) setSelected(null);
  }, [selected, selectedChoice]);

  const key = guardKey(gate, selectedChoice?.id ?? null);
  const shownAt = React.useRef(clock());
  const lastKey = React.useRef(key);
  if (lastKey.current !== key) {
    lastKey.current = key;
    shownAt.current = clock();
  }

  React.useEffect(() => {
    if (!focusComment.current) return;
    focusComment.current = false;
    commentRef.current?.focus({ preventScroll: node });
  }, [selected, node]);

  const keyboardGuarded = (): boolean => clock() - shownAt.current < TOOL_APPROVAL_KEYBOARD_GUARD_MS;
  const clickGuarded = (): boolean => toolApprovalClickGuarded({ now: clock(), shownAt: shownAt.current });

  const send = async (choice: WorkflowGateChoiceView, text: string | undefined): Promise<void> => {
    if (inFlight.current) return;
    inFlight.current = true;
    setSending(choice.id);
    setError(null);
    try {
      const result = await onDecide(choice.id, text);
      if (!result.ok) setError(result.error);
    } catch (failure) {
      setError(failure instanceof Error && failure.message ? failure.message : "The decision did not go through. Try again.");
    } finally {
      inFlight.current = false;
      setSending(null);
    }
  };

  const pick = (choice: WorkflowGateChoiceView): void => {
    if (inFlight.current) return;
    if (commentRule(choice, "").asks) {
      if (selected === choice.id) return;
      focusComment.current = true;
      setSelected(choice.id);
      setError(null);
      return;
    }
    void send(choice, undefined);
  };

  /** Cancel or Escape: the box closes empty, and focus goes back to its choice (not to the page). */
  const closeComment = (): void => {
    const choiceId = selected;
    setSelected(null);
    setComment("");
    if (choiceId !== null) choiceRefs.current.get(choiceId)?.focus({ preventScroll: true });
  };

  const submitComment = (): void => {
    if (!selectedChoice) return;
    const rule = commentRule(selectedChoice, comment);
    if (!rule.canSend) return;
    const text = comment.trim();
    void send(selectedChoice, text.length > 0 ? text : undefined);
  };

  const choiceKeys = {
    onKeyDown: (event: React.KeyboardEvent<HTMLButtonElement>) => {
      if ((event.key === "Enter" || event.key === " ") && keyboardGuarded()) event.preventDefault();
    },
    onKeyUp: (event: React.KeyboardEvent<HTMLButtonElement>) => {
      if (event.key === " " && keyboardGuarded()) event.preventDefault();
    }
  };

  const deciderNote = gateDeciderNote(gate);
  const asked = relativeTime(gate.openedAt, now);
  const until = gate.phase === "person" && gate.phaseDeadlineAt ? formatClock(gate.phaseDeadlineAt, now) : "";
  /** In a rail row, whose own dot already says it wants the user. */
  const inRow = variant === "docked" && context !== undefined;
  const agent = gate.phase === "agent";
  const facts = [
    context,
    gate.source === "loop_limit" ? "loop limit" : null,
    gate.pass && gate.pass > 1 ? `pass ${gate.pass}` : null,
    asked ? `asked ${asked}` : null,
    until ? `until ${until}` : null
  ].filter((part): part is string => Boolean(part));
  const details = gate.details?.trim() ?? "";
  // Why the agent handed it over (its comment, its failure, its silence), in the daemon's words.
  const escalationReason = gate.escalationReason?.trim() ?? "";
  const rule = selectedChoice ? commentRule(selectedChoice, comment) : null;
  const busy = sending !== null;

  return (
    <div
      role="group"
      aria-label={`Decision: ${title}`}
      data-gate-card={gate.gateId}
      className={cn(
        "min-w-0",
        // On the canvas it is part of its block, which already has a frame.
        node ? "nodrag nopan nowheel cursor-default space-y-2" : "space-y-3 rounded-xl p-3 ring-1 ring-inset",
        !node && (agent ? "bg-neutral-900 ring-neutral-800" : "bg-warn/[0.06] ring-warn/25"),
        className
      )}
    >
      <div className="space-y-1">
        {node ? null : (
          <p className="flex min-w-0 flex-wrap items-baseline gap-x-2 text-xs text-neutral-400">
            <span className={cn("inline-flex shrink-0 items-center gap-2 font-medium", agent ? "text-neutral-200" : "text-warn")}>
              {agent ? <ActivityPulse size={10} className="text-accent" /> : inRow ? null : <span aria-hidden className="h-1.5 w-1.5 rounded-full bg-warn" />}
              {agent ? "An agent is deciding" : "Needs your decision"}
            </span>
            <span className="min-w-0 tabular-nums [overflow-wrap:anywhere]">{facts.join(" · ")}</span>
          </p>
        )}
        <p className={cn("font-medium text-neutral-50 [overflow-wrap:anywhere]", node ? "text-xs" : sheet ? "text-read" : "text-sm")}>{title}</p>
        {deciderNote ? (
          <p className={cn("text-neutral-300 [overflow-wrap:anywhere]", node ? "text-micro" : "text-xs")}>{deciderNote}</p>
        ) : gate.escalated && !node ? (
          <p className="text-xs text-neutral-300 [overflow-wrap:anywhere]">
            {gate.decider.label} handed this to you{escalationReason ? `: ${escalationReason}` : "."}
          </p>
        ) : null}
      </div>

      {details && !node ? (
        <div>
          <button
            type="button"
            aria-expanded={detailsOpen}
            aria-controls={detailsOpen ? `${ids}-details` : undefined}
            onClick={() => setDetailsOpen(!detailsOpen)}
            className={cn(
              "-ml-1 inline-flex items-center gap-1 rounded-md px-1 text-xs font-medium text-neutral-400 transition-colors duration-150 can-hover:hover:text-neutral-100",
              FOCUS,
              sheet ? "min-h-10" : "min-h-6 coarse:min-h-10"
            )}
          >
            <DisclosureChevron open={detailsOpen} />
            Details
          </button>
          {detailsOpen ? (
            <div id={`${ids}-details`} className="mt-1 max-h-72 overflow-y-auto overscroll-contain">
              <ChatMarkdown text={details} remoteImages="click" className="text-ui text-neutral-200" />
            </div>
          ) : null}
        </div>
      ) : null}

      <div role="group" aria-label="Choices" className={cn("flex gap-1.5", node ? "flex-wrap" : "flex-col")}>
        {gate.choices.length === 0 ? <p className="text-xs text-neutral-400">This gate offers no choice to make.</p> : null}
        {gate.choices.map((choice) => {
          const destination = destinations[choice.id];
          const on = selected === choice.id;
          return (
            <button
              key={choice.id}
              ref={(element) => {
                if (element) choiceRefs.current.set(choice.id, element);
                else choiceRefs.current.delete(choice.id);
              }}
              type="button"
              aria-label={destination ? `${choice.label}, ${destination.spoken}` : choice.label}
              aria-expanded={commentRule(choice, "").asks ? on : undefined}
              aria-controls={on ? `${ids}-comment` : undefined}
              disabled={busy}
              onClick={(event) => {
                if (clickGuarded()) {
                  event.preventDefault();
                  return;
                }
                pick(choice);
              }}
              {...choiceKeys}
              className={cn(
                "ac-press inline-flex min-w-0 items-center gap-2 rounded-lg font-medium transition-colors duration-150",
                "disabled:pointer-events-none disabled:opacity-60",
                FOCUS,
                COLOR[choice.color ?? "default"],
                on && "ring-2 ring-neutral-400",
                node
                  ? "min-h-8 px-2.5 text-xs"
                  : cn("w-full justify-between", sheet ? "min-h-11 px-3.5 text-sm" : "min-h-8 px-3 text-ui coarse:min-h-10")
              )}
            >
              <span className="flex min-w-0 items-center gap-1.5">
                {sending === choice.id ? <Loader2 size={12} aria-hidden className="shrink-0 motion-safe:animate-spin" /> : null}
                <span className="truncate">{choice.label}</span>
              </span>
              {destination ? (
                <span aria-hidden className={cn("min-w-0 truncate font-normal opacity-75", node ? "text-micro" : "text-xs")}>
                  {destination.text}
                </span>
              ) : null}
            </button>
          );
        })}
      </div>

      {selectedChoice && rule ? (
        <div id={`${ids}-comment`} className="animate-rise space-y-1.5 motion-reduce:animate-none">
          <label htmlFor={`${ids}-comment-input`} className={cn("block font-medium text-neutral-300", node ? "text-micro" : "text-xs")}>
            {rule.required ? `Why “${selectedChoice.label}”? (required)` : `Add a comment to “${selectedChoice.label}” (optional)`}
          </label>
          <Textarea
            ref={commentRef}
            id={`${ids}-comment-input`}
            value={comment}
            rows={node ? 2 : 3}
            maxLength={2000}
            aria-required={rule.required || undefined}
            onChange={(event) => setComment(event.target.value)}
            onKeyDown={(event) => {
              event.stopPropagation();
              if (isComposingKey(event)) return;
              if (event.key === "Enter" && (event.metaKey || event.ctrlKey) && !event.shiftKey && !event.altKey) {
                event.preventDefault();
                if (!event.repeat && !keyboardGuarded()) submitComment();
              } else if (event.key === "Escape") {
                event.preventDefault();
                closeComment();
              }
            }}
            placeholder={rule.required ? "Say why. The next step reads it." : "Anything the next step should know"}
            className={cn(node && "text-xs", sheet && "text-base")}
          />
          <div className="flex flex-wrap items-center justify-end gap-1.5">
            <Button type="button" size="sm" variant="ghost" onClick={closeComment} disabled={busy} className={cn(sheet && "h-11")}>
              Cancel
            </Button>
            <button
              type="button"
              disabled={!rule.canSend || busy}
              title={rule.canSend ? undefined : "Write a comment first"}
              onClick={(event) => {
                if (clickGuarded()) {
                  event.preventDefault();
                  return;
                }
                submitComment();
              }}
              {...choiceKeys}
              className={cn(
                "ac-press inline-flex items-center gap-1.5 rounded-md px-3 text-xs font-medium transition-colors duration-150",
                "disabled:pointer-events-none disabled:opacity-50",
                FOCUS,
                COLOR[selectedChoice.color ?? "default"],
                sheet ? "min-h-11" : "min-h-7 coarse:min-h-10"
              )}
            >
              {sending === selectedChoice.id ? <Loader2 size={12} aria-hidden className="motion-safe:animate-spin" /> : null}
              Send {selectedChoice.label}
            </button>
          </div>
        </div>
      ) : null}

      {error ? (
        <p role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">
          {error}
        </p>
      ) : null}
    </div>
  );
};
