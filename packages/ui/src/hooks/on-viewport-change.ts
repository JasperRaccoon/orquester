/**
 * Runs `update` at once and after every change of the visual viewport; returns the cleanup.
 * The keyboard animation fires resize and scroll many times per frame, so `update` runs at most
 * once per frame.
 */
export function onViewportChange(update: () => void): () => void {
  let frame = 0;
  const schedule = () => {
    if (frame !== 0) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      update();
    });
  };
  update();
  window.visualViewport?.addEventListener("resize", schedule);
  // iOS scrolls the layout viewport under the keyboard and only reports the final height on a
  // visualViewport `scroll`: without this the height stays the one from before the keyboard.
  window.visualViewport?.addEventListener("scroll", schedule);
  window.addEventListener("resize", schedule);
  window.addEventListener("orientationchange", schedule);
  return () => {
    if (frame !== 0) cancelAnimationFrame(frame);
    window.visualViewport?.removeEventListener("resize", schedule);
    window.visualViewport?.removeEventListener("scroll", schedule);
    window.removeEventListener("resize", schedule);
    window.removeEventListener("orientationchange", schedule);
  };
}
