/** The pieces every docked card shares: the block that shows what is asked, and its diff lines. */

import React from "react";

import { cn } from "../../../lib/cn";
import { diffLineTones, type DiffLineTone } from "./approval-detail";

/**
 * The recessed block that shows the thing itself — a command, a diff, a
 * message. Capped and scrollable, so a long one never pushes the decision
 * off a phone; give it `tabIndex={0}` so the keyboard can scroll it.
 */
export const CARD_WELL =
  "ac-scroll-thin block w-full min-w-0 overflow-auto overscroll-contain rounded-lg bg-neutral-950 px-3 py-2 text-xs leading-5 text-neutral-200 " +
  "focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent";

/** How tall the block may grow before it scrolls; in a card short of room it gives up height first. */
export const CARD_WELL_HEIGHT = "!shrink min-h-9 max-h-[min(14rem,30dvh)] short:max-h-[20dvh]";

/** A decision button: shares the row on a narrow card, its own width on a wide one. */
export const CARD_DECISION = "min-w-0 flex-1 [@container(min-width:30rem)]:flex-none";

const DIFF_TONE: Record<DiffLineTone, string> = {
  added: "bg-ok-soft/40 text-ok-300",
  removed: "bg-danger-soft/40 text-danger-300",
  meta: "text-neutral-500",
  context: "text-neutral-300"
};

/**
 * A unified diff, one toned line per line: an addition and a removal must be
 * told apart at a glance before anyone approves them. The wash runs the full
 * width of the longest line, so it holds while the block scrolls sideways.
 */
export function DiffLines({ text }: { text: string }): React.ReactElement {
  const tones = diffLineTones(text);
  return (
    <span className="-mx-3 block w-max min-w-[calc(100%+1.5rem)]">
      {text.split("\n").map((line, index) => (
        <span key={index} className={cn("block px-3", DIFF_TONE[tones[index]!])}>
          {line === "" ? "\u00a0" : line}
        </span>
      ))}
    </span>
  );
}
