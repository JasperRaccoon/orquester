import React from "react";
import { cn } from "../../../lib/cn";
import { TONE_FILL, type ChatTone } from "./tone";
import { useVisibleAnimation } from "./visible-animation";

/** 6px: every dot sits inside a dense row or a banner. */
const SIZE = "h-1.5 w-1.5";

export interface StatusDotProps {
  tone: ChatTone;
  /**
   * The one-shot-per-cycle halo. Reserved for *act now* (a pending approval,
   * a question waiting).
   */
  ping?: boolean;
  /** Announced to assistive tech. Omit only when adjacent text says the same. */
  label?: string;
}

/**
 * The status light.
 *
 * Three rules, all of them learned the hard way in T3's live tests:
 *
 *  - **Colour is spent on three meanings only** — act-now, in-motion and
 *    broken. Resting is unlabelled and uncoloured. A palette where everything
 *    is tinted tells you nothing.
 *    *T3: apps/web/src/components/Sidebar.logic.ts:805-818*
 *  - **Idle reads as settled.** An idle-but-resumable agent gets `muted`, not
 *    `info` — T3 shipped a live-coloured idle dot and users read it as stuck.
 *    *T3: apps/web/src/components/AgentsPanel.tsx:42-44*
 *  - **In-flight states all present as one steady look.** `pending`,
 *    `running` and `waiting` are the fleet doing its job; only settled states
 *    differentiate. Do not invent a fourth in-motion colour.
 *    *T3: apps/web/src/components/AgentsPanel.tsx:32-37*
 *
 * The dot is a `span`, not an icon, so it costs nothing to render hundreds of
 * them; the halo is duty-cycled and pauses off-screen.
 */
export function StatusDot({
  tone,
  ping = false,
  label
}: StatusDotProps): React.ReactElement {
  const animate = useVisibleAnimation();
  return (
    <span
      ref={ping ? animate : undefined}
      className="relative inline-flex shrink-0 items-center justify-center"
      role={label ? "img" : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : true}
    >
      {ping ? (
        <span className={cn("ac-dot ac-dot-ping absolute", SIZE, TONE_FILL[tone])} />
      ) : null}
      <span className={cn("ac-dot relative", SIZE, TONE_FILL[tone])} />
    </span>
  );
}
