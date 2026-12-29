/**
 * Shared presentational primitives for the agent chat GUI.
 *
 * Every chat surface — timeline, composer, banners, roster, status line —
 * builds from these, so that four independently-written components end up
 * being one interface. If you find yourself writing a second shimmer, a second
 * status dot or a second disclosure, extend the one here instead.
 *
 * The motion they depend on lives in `packages/ui/src/styles/agent-chat.css`
 * (the `ac-*`
 * utilities).
 */

export { ShimmerText } from "./ShimmerText";
export { StatusDot } from "./StatusDot";
export { IndeterminateBar } from "./IndeterminateBar";
export { DisclosurePanel, DisclosureChevron } from "./Disclosure";
export { MeterRing } from "./MeterRing";
export { ElapsedTicker } from "./ElapsedTicker";
export { BannerCard } from "./BannerCard";
export { ChatIconButton } from "./ChatIconButton";
export { CopyButton, COPY_FEEDBACK_MS } from "./CopyButton";
export { isAppleLike } from "./shortcut";
export type { ChatTone } from "./tone";
