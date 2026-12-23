import React, { useEffect, useRef } from "react";
import { cn } from "../../lib/cn";

/** `idle` looks around and blinks; `asleep` for nothing here yet; `alert` for something that failed. */
export type MascotMood = "idle" | "asleep" | "alert";

export interface MascotProps {
  mood?: MascotMood;
  /** Rendered width in px. */
  size?: number;
  /** The eyes follow the pointer (a mouse, and only without reduced motion). */
  watchful?: boolean;
  className?: string;
}

/** How far a pupil travels, in the drawing's units. */
const REACH = 3.2;

/**
 * The robot of the app's icon, drawn in the scheme's accent. For moments with
 * no content of their own — a first screen, an empty conversation, the sign-in,
 * a crash — one per screen, never beside work in progress. Decorative: the
 * words beside it carry the meaning.
 */
export const Mascot: React.FC<MascotProps> = ({ mood = "idle", size = 72, watchful = mood === "idle", className }) => {
  const svgRef = useRef<SVGSVGElement>(null);
  const pupilsRef = useRef<SVGGElement>(null);

  useEffect(() => {
    if (!watchful || typeof window.matchMedia !== "function") return undefined;
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return undefined;
    let frame = 0;
    const onMove = (event: PointerEvent) => {
      if (event.pointerType !== "mouse" || frame !== 0) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        const box = svgRef.current?.getBoundingClientRect();
        if (!box || box.width === 0) return;
        const dx = event.clientX - (box.left + box.width / 2);
        const dy = event.clientY - (box.top + box.height * 0.65);
        const far = Math.hypot(dx, dy) || 1;
        const pull = Math.min(1, far / 160) * REACH;
        pupilsRef.current?.style.setProperty("transform", `translate(${(dx / far) * pull}px, ${(dy / far) * pull}px)`);
      });
    };
    window.addEventListener("pointermove", onMove, { passive: true });
    return () => {
      window.removeEventListener("pointermove", onMove);
      cancelAnimationFrame(frame);
    };
  }, [watchful]);

  return (
    <svg
      ref={svgRef}
      aria-hidden
      viewBox="0 0 96 92"
      width={size}
      height={(size * 92) / 96}
      className={cn("shrink-0 overflow-visible", mood !== "alert" && "animate-float motion-reduce:animate-none", className)}
    >
      <rect x="46" y="14" width="4" height="14" className="fill-neutral-600" />
      <circle cx="48" cy="9" r="8" className={mood === "alert" ? "fill-danger" : "fill-accent-solid"} />
      <rect x="1" y="38" width="8" height="34" rx="4" className="fill-neutral-600" />
      <rect x="87" y="38" width="8" height="34" rx="4" className="fill-neutral-600" />
      <path d="M8 62C8 40 25 26 48 26s40 14 40 36v14c0 9-18 14-40 14S8 85 8 76Z" className="fill-accent-solid" />
      {mood === "asleep" ? (
        <g fill="none" strokeWidth="4" strokeLinecap="round" className="stroke-accent-ink">
          <path d="M22 62c4 5 14 5 18 0" />
          <path d="M56 62c4 5 14 5 18 0" />
        </g>
      ) : (
        <g className="origin-[48px_61px] animate-blink motion-reduce:animate-none">
          <circle cx="31" cy="61" r="12" className="fill-white" />
          <circle cx="65" cy="61" r="12" className="fill-white" />
          <g ref={pupilsRef} className="transition-transform duration-200 ease-out-expo">
            <circle cx="31" cy="61" r={mood === "alert" ? 3.4 : 5.4} className="fill-neutral-950 [[data-mode=light]_&]:fill-neutral-50" />
            <circle cx="65" cy="61" r={mood === "alert" ? 3.4 : 5.4} className="fill-neutral-950 [[data-mode=light]_&]:fill-neutral-50" />
          </g>
        </g>
      )}
    </svg>
  );
};
