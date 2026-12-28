/**
 * The tones every agent-chat surface speaks in, and the Orquester tokens
 * each one maps to.
 *
 * There is no other tone and no per-component colour: an icon, a dot, a banner
 * and a row heading that mean the same thing must pick the same tone here, or
 * the surface stops being readable at a glance. In particular:
 *
 *   - a non-zero command exit is `muted`, not `danger` — only a `runtime.error`
 *     or a `*.failed` lifecycle event earns the destructive treatment;
 *   - `runtime.warning` is `warn`, distinct from both;
 *   - an idle-but-resumable agent is `muted`, never `info` — a live-coloured
 *     idle dot reads as stuck.
 *     *T3: apps/web/src/components/AgentsPanel.tsx:42-44*
 */
export type ChatTone = "muted" | "neutral" | "info" | "ok" | "warn" | "danger";

/** Foreground/icon colour per tone. */
export const TONE_TEXT: Record<ChatTone, string> = {
  muted: "text-neutral-500",
  neutral: "text-neutral-300",
  info: "text-info",
  ok: "text-ok",
  warn: "text-warn",
  danger: "text-danger"
};

/** `currentcolor` carrier for a filled shape (status dot, meter arc). */
export const TONE_FILL: Record<ChatTone, string> = {
  muted: "text-neutral-600",
  neutral: "text-neutral-400",
  info: "text-info",
  ok: "text-ok",
  warn: "text-warn",
  danger: "text-danger"
};
