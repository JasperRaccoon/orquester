import React from "react";
import { X } from "lucide-react";
import { cn } from "../../../lib/cn";
import { ChatIconButton } from "./ChatIconButton";
import { TONE_TEXT, type ChatTone } from "./tone";

export type BannerVariant = "default" | "info" | "success" | "warning" | "error";
export type BannerDensity = "compact" | "default" | "spacious";

const VARIANT_TONE: Record<BannerVariant, ChatTone> = {
  default: "neutral",
  info: "info",
  success: "ok",
  warning: "warn",
  error: "danger"
};

/**
 * Density is not decoration: it says how much of the user's attention the card
 * is entitled to. `compact` for an ambient notice, `default` for most things,
 * `spacious` only for a card the user must act on before the turn continues —
 * an approval or a question.
 * *T3: apps/web/src/components/chat/ComposerBanner.tsx:164-166, and
 * `ChatComposer.tsx:6150-6155` which picks `spacious` exactly for approvals*
 *
 * With the hairline, its words start 16px in: on the composer's own text.
 */
const DENSITY: Record<BannerDensity, string> = {
  compact: "px-[15px] py-2",
  default: "px-[15px] py-2.5",
  spacious: "px-[15px] py-3 [@container(min-width:30rem)]:py-[15px] short:!py-2.5"
};

export interface BannerCardProps {
  variant?: BannerVariant;
  density?: BannerDensity;
  /** 14–16px lucide glyph, in the variant's tone: the only colour on the card. */
  icon?: React.ReactNode;
  title: React.ReactNode;
  /** One line, truncated. Anything longer belongs in `children`. */
  description?: React.ReactNode;
  /** `1/N` when several requests are queued behind this one. */
  counter?: React.ReactNode;
  /** Buttons: on the title's row, or in a footer under the body of a card that has one. */
  actions?: React.ReactNode;
  /** Beside the actions of a card with a body, at the start of its footer: a key hint, an expiry. */
  footnote?: React.ReactNode;
  /** The expanded body — detail blocks, option lists. */
  children?: React.ReactNode;
  onDismiss?: () => void;
  dismissLabel?: string;
  /** Skips the enter animation, e.g. for a banner present on first paint. */
  noEnterAnimation?: boolean;
  className?: string;
}

/**
 * The docked card — the chat's one interruption surface.
 *
 * Everything that needs the user *now* renders here, between the status line
 * and the composer: approvals, questions, the plan-ready prompt, the
 * background-work stop button, errors. Nothing of the sort goes in the
 * timeline, because the timeline scrolls away and a request that scrolls away
 * is a turn that hangs.
 *
 *  - **The composer's own material.** The same surface, corner and hairline,
 *    one gap above it: a second object of the same kind, not a coloured
 *    drawer. The variant colours the icon alone, so the words and the one
 *    accent button are what the eye lands on.
 *  - **It never steals focus.** The user can keep typing with an approval
 *    sitting there (spec §7.5). No autofocus, no modal, no focus trap.
 *  - **Its title and its decision stay in view.** The dock is as tall as the
 *    room above the composer allows (a phone with its keyboard open leaves
 *    little), and the card's body is what shrinks and scrolls.
 *  - **It leaves downwards.** `ac-banner-exit` drops it behind the composer.
 *
 * A card with a body reads top to bottom — what is asked, what it is about,
 * then the decision, right-aligned under it — at every width; one without a
 * body keeps its actions on the title's row, and drops them under it when the
 * CARD (it is a size container) is narrow.
 */
export function BannerCard({
  variant = "default",
  density = "default",
  icon,
  title,
  description,
  counter,
  actions,
  footnote,
  children,
  onDismiss,
  dismissLabel = "Dismiss",
  noEnterAnimation = false,
  className
}: BannerCardProps): React.ReactElement {
  const tone = VARIANT_TONE[variant];
  const hasBody = Boolean(children);
  const detail = description ? (
    <span
      className={cn(
        "min-w-0 text-xs leading-5 text-neutral-400",
        // Beside a compact title, or on its own line when less than 10rem is left there.
        density === "compact" ? "flex-1 basis-40 truncate" : "basis-full truncate"
      )}
    >
      {description}
    </span>
  ) : null;
  return (
    <div
      data-variant={variant}
      data-density={density}
      className={cn(
        "rounded-2xl border border-neutral-700/70 bg-neutral-900 text-xs text-neutral-300 shadow-md [container-type:inline-size]",
        "flex min-h-0 min-w-0 flex-col",
        !noEnterAnimation && "ac-banner-enter",
        className
      )}
    >
      <div className={cn("flex min-h-0 flex-col", DENSITY[density])}>
        <div className={cn("flex min-w-0 shrink-0 flex-wrap justify-end gap-x-2 gap-y-1.5", hasBody ? "items-start" : "items-center")}>
          <div className="flex min-w-0 flex-1 basis-52 items-start gap-2">
            {icon ? (
              <span className={cn("flex h-5 w-4 shrink-0 items-center justify-center", TONE_TEXT[tone])}>{icon}</span>
            ) : null}
            <div className="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-2">
              <span className="min-w-0 text-ui font-medium leading-5 text-neutral-50 [overflow-wrap:anywhere]">{title}</span>
              {detail}
            </div>
            {counter ? (
              <span className="shrink-0 text-xs tabular-nums leading-5 text-neutral-400">{counter}</span>
            ) : null}
          </div>
          {actions && !hasBody ? (
            <div className="-my-1 -mr-1 flex shrink-0 items-center gap-1.5 [&>button]:whitespace-nowrap">{actions}</div>
          ) : null}
          {onDismiss ? (
            <ChatIconButton label={dismissLabel} size="xs" onClick={onDismiss} className="-my-0.5 -mr-1 coarse:-my-1.5">
              <X size={14} aria-hidden />
            </ChatIconButton>
          ) : null}
        </div>
        {hasBody ? (
          // The 4px around it leaves room for a focus ring inside the clip.
          <div
            className={cn(
              "ac-scroll-thin -mx-1 -mb-1 flex min-h-0 min-w-0 flex-col overflow-y-auto overflow-x-hidden p-1 [&>*]:shrink-0",
              density === "spacious" ? "mt-1.5" : "mt-1"
            )}
          >
            {children}
          </div>
        ) : null}
        {hasBody && (actions || footnote) ? (
          <div className="mt-3 flex min-w-0 shrink-0 items-center justify-end gap-2">
            {footnote ? <div className="mr-auto min-w-0 text-xs text-neutral-400">{footnote}</div> : null}
            {actions}
          </div>
        ) : null}
      </div>
    </div>
  );
}
