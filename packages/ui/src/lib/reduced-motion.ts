/** Whether the user asked for less motion (or there is no way to know: no motion). */
export function reducedMotion(): boolean {
  return typeof window === "undefined" || window.matchMedia?.("(prefers-reduced-motion: reduce)").matches !== false;
}
