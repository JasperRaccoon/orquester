let measured: number | null = null;

/**
 * What a `.ac-scroll-thin` scroller gives up to its bar: some px where bars
 * take room (Windows, Linux), 0 where they float over the content.
 */
export function thinScrollbarWidth(): number {
  if (measured !== null) return measured;
  if (typeof document === "undefined" || !document.body) return 0;
  const probe = document.createElement("div");
  probe.className = "ac-scroll-thin";
  probe.style.cssText = "position:absolute;visibility:hidden;width:50px;height:50px;overflow:scroll";
  document.body.appendChild(probe);
  measured = probe.offsetWidth - probe.clientWidth;
  probe.remove();
  return measured;
}
