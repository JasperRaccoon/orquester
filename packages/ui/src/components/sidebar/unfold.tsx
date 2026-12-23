import React from "react";
import { cn } from "../../lib/cn";

const EASE = "cubic-bezier(0.16, 1, 0.3, 1)";

export function prefersReducedMotion(): boolean {
  return typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches === true;
}

export interface UnfoldProps {
  open: boolean;
  className?: string;
  children: React.ReactNode;
}

interface Closing {
  height: number;
  /** What was showing, kept on screen while its room closes: the store has already let go of it. */
  ghost: Node | null;
}

/**
 * Rows that open under their heading and close back into it. What is below
 * moves with the edge, and rows that arrive late (a list still loading) grow
 * the open part instead of making it jump. The children exist only while open;
 * a closing one shows a picture of them. Any change interrupts the one before
 * from where it stands. Without motion (reduced, or no Web Animations) it just
 * opens and closes.
 */
export class Unfold extends React.Component<UnfoldProps> {
  private readonly outer = React.createRef<HTMLDivElement>();
  private readonly inner = React.createRef<HTMLDivElement>();
  private observer: ResizeObserver | null = null;
  private running: Animation | null = null;
  private ghost: HTMLElement | null = null;
  /** The content's settled height; null until it was measured once. */
  private height: number | null = null;

  override componentDidMount(): void {
    if (this.props.open) this.watch();
  }

  override getSnapshotBeforeUpdate(previous: UnfoldProps): Closing | null {
    if (previous.open === this.props.open) return null;
    const outer = this.outer.current;
    if (!outer) return null;
    const keep = previous.open && this.moves(outer) ? this.inner.current?.cloneNode(true) : null;
    return { height: outer.offsetHeight, ghost: keep ?? null };
  }

  override componentDidUpdate(previous: UnfoldProps, _state: unknown, at: Closing | null): void {
    if (previous.open === this.props.open) return;
    this.observer?.disconnect();
    this.dropGhost();
    if (this.props.open) {
      this.height = at?.height ?? null;
      this.watch();
      return;
    }
    this.height = null;
    const outer = this.outer.current;
    if (outer && at?.ghost instanceof HTMLElement && at.height > 0) {
      const ghost = at.ghost;
      ghost.setAttribute("aria-hidden", "true");
      ghost.setAttribute("inert", "");
      for (const named of ghost.querySelectorAll("[id]")) named.removeAttribute("id");
      outer.appendChild(ghost);
      this.ghost = ghost;
      ghost.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 160, fill: "forwards" });
      this.glide(outer, at.height, 0, 180);
    } else {
      this.settle();
    }
  }

  override componentWillUnmount(): void {
    this.observer?.disconnect();
    this.running?.cancel();
    this.dropGhost();
  }

  private moves(outer: HTMLElement): boolean {
    return typeof outer.animate === "function" && outer.getClientRects().length > 0 && !prefersReducedMotion();
  }

  private watch(): void {
    const inner = this.inner.current;
    if (!inner || typeof ResizeObserver === "undefined") return;
    // Called after layout and before paint: the new height never shows unanimated.
    this.observer = new ResizeObserver(() => {
      const outer = this.outer.current;
      if (!outer) return;
      const next = inner.offsetHeight;
      const from = this.running ? outer.offsetHeight : this.height;
      const changed = this.height !== next;
      this.height = next;
      if (from === null || !changed || !this.moves(outer)) return;
      // A part inside that is itself unfolding leads: follow its edge.
      if (inner.querySelector("[data-unfolding]")) return this.settle();
      this.glide(outer, from, next, 240);
    });
    this.observer.observe(inner);
  }

  private glide(outer: HTMLElement, from: number, to: number, duration: number): void {
    this.running?.cancel();
    outer.style.overflow = "hidden";
    outer.dataset.unfolding = "";
    const run = outer.animate([{ height: `${from}px` }, { height: `${to}px` }], { duration, easing: EASE });
    this.running = run;
    run.onfinish = () => {
      if (this.running !== run) return;
      this.dropGhost();
      this.settle();
    };
  }

  private settle(): void {
    this.running?.cancel();
    this.running = null;
    const outer = this.outer.current;
    if (!outer) return;
    outer.style.overflow = "";
    delete outer.dataset.unfolding;
  }

  private dropGhost(): void {
    this.ghost?.remove();
    this.ghost = null;
  }

  override render(): React.ReactNode {
    const { open, className, children } = this.props;
    return <div ref={this.outer}>{open ? <div ref={this.inner} className={cn("flow-root", className)}>{children}</div> : null}</div>;
  }
}
