import React, { useLayoutEffect, useRef, useState } from "react";
import { cn } from "../../lib/cn";

export interface GlideProps {
  /** Which item is chosen: a change moves the indicator. Null hides it. */
  active: string | number | null;
  className?: string;
}

interface Box {
  x: number;
  y: number;
  width: number;
  height: number;
}

/**
 * The selection of a set of tabs or options, moving to the chosen one instead
 * of jumping. Put it FIRST inside the set's `relative` container and mark the
 * chosen item with `data-glide=""`; items need `relative` to sit over it. It
 * is measured from that item, so it follows a wrap, a resize or a font load,
 * and takes its place without moving on first show.
 */
export const Glide: React.FC<GlideProps> = ({ active, className }) => {
  const ref = useRef<HTMLSpanElement>(null);
  const [box, setBox] = useState<Box | null>(null);
  const [moving, setMoving] = useState(false);

  useLayoutEffect(() => {
    const host = ref.current?.parentElement;
    if (!host) return undefined;
    const measure = () => {
      const item = active === null ? null : host.querySelector<HTMLElement>("[data-glide]");
      if (!item || item.offsetWidth === 0) return setBox(null);
      const next = { x: item.offsetLeft, y: item.offsetTop, width: item.offsetWidth, height: item.offsetHeight };
      setBox((at) =>
        at && at.x === next.x && at.y === next.y && at.width === next.width && at.height === next.height ? at : next
      );
    };
    measure();
    if (typeof ResizeObserver === "undefined") return undefined;
    const observer = new ResizeObserver(measure);
    observer.observe(host);
    const item = host.querySelector<HTMLElement>("[data-glide]");
    if (item) observer.observe(item);
    return () => observer.disconnect();
  }, [active]);

  const shown = box !== null;
  useLayoutEffect(() => {
    if (!shown) {
      setMoving(false);
      return undefined;
    }
    const frame = requestAnimationFrame(() => setMoving(true));
    return () => cancelAnimationFrame(frame);
  }, [shown]);

  return (
    <span
      ref={ref}
      aria-hidden
      className={cn(
        "pointer-events-none absolute left-0 top-0 rounded-md bg-neutral-800",
        moving && "transition-[transform,width,height] duration-200 ease-out-expo motion-reduce:transition-none",
        className
      )}
      style={
        box
          ? { transform: `translate(${box.x}px, ${box.y}px)`, width: box.width, height: box.height }
          : { opacity: 0 }
      }
    />
  );
};
