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
const REACH = 3;
const EYES = [31, 65] as const;
const EYE_Y = 62;

/** The stem and the ears: the icon's black, on dark surfaces a grey that still shows. */
const INK = "fill-neutral-600 [[data-mode=light]_&]:fill-neutral-50";
/** Inside the head it stays the icon's black in both modes. */
const RIM = "fill-neutral-950 [[data-mode=light]_&]:fill-neutral-50";

/**
 * The robot of the app's icon (`icon-512.png`, on a 96-unit grid), drawn in
 * the scheme's accent. For moments with no content of their own — a first
 * screen, an empty conversation, the sign-in, a crash — one per screen, never
 * beside work in progress. Decorative: the words beside it carry the meaning.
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

  const asleep = mood === "asleep";
  const alert = mood === "alert";

  return (
    <svg
      ref={svgRef}
      aria-hidden
      viewBox="0 0 96 92"
      width={size}
      height={(size * 92) / 96}
      // Awake it only blinks and looks; asleep it breathes.
      className={cn("shrink-0 overflow-visible", asleep && "animate-float motion-reduce:animate-none", className)}
    >
      {/* The antenna: lit, off while it sleeps, knocked askew when something failed. */}
      <g transform={alert ? "rotate(17 48 29)" : undefined}>
        <rect x="46" y="18" width="4" height="12" className={INK} />
        <circle cx="48" cy="11.5" r="8" className={alert ? "fill-danger" : asleep ? INK : "fill-accent-solid"} />
      </g>
      <rect x="3.5" y="39.5" width="10" height="35.5" rx="4" className={INK} />
      <rect x="82.5" y="39.5" width="10" height="35.5" rx="4" className={INK} />
      <path
        d="M10 62.5C10 41.5 26.5 27 48 27s38 14.5 38 35.5v14.7c0 2.7-1.4 4.7-3.8 5.9C74.1 87 62.3 89 48 89s-26.1-2-34.2-5.9c-2.4-1.2-3.8-3.2-3.8-5.9Z"
        className="fill-accent-solid"
      />
      {EYES.map((x) => (
        <circle key={x} cx={x} cy={EYE_Y} r="13" className={RIM} />
      ))}
      {asleep ? (
        <>
          {EYES.map((x) => (
            <circle key={x} cx={x} cy={EYE_Y} r="9.2" className="fill-accent-solid" />
          ))}
          <g fill="none" strokeWidth="3" strokeLinecap="round" className="stroke-neutral-950 [[data-mode=light]_&]:stroke-neutral-50">
            {EYES.map((x) => (
              <path key={x} d={`M${x - 5.2} ${EYE_Y + 1}q5.2 4.6 10.4 0`} />
            ))}
          </g>
          <g fill="none" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round" className="stroke-neutral-400">
            <path d="M76 22h7l-7 8h7" />
            <path d="M88 7h5l-5 6h5" />
          </g>
        </>
      ) : (
        <g className="origin-[48px_62px] animate-blink motion-reduce:animate-none">
          {EYES.map((x) => (
            <circle key={x} cx={x} cy={EYE_Y} r={alert ? 10 : 9.2} className="fill-white" />
          ))}
          <g ref={pupilsRef} className="transition-transform duration-200 ease-out-expo">
            {EYES.map((x) => (
              <circle key={x} cx={x} cy={EYE_Y} r={alert ? 3.4 : 5} className={alert ? RIM : "fill-accent-solid"} />
            ))}
          </g>
        </g>
      )}
    </svg>
  );
};
