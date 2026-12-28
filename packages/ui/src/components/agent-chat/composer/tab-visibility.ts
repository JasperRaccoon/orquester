// ---------------------------------------------------------------------------
// Escape ownership
// ---------------------------------------------------------------------------

/**
 * Who handles an Escape that reached a `window` capture listener.
 *
 * **Two listeners exist and exactly one of them may act.** The shell
 * (`AgentChatView`) owns Escape everywhere *outside* this thread's composer
 * shell — it leaves an open drill-in, else interrupts. The composer owns it
 * *inside* the shell, because the textarea has to give an open token menu
 * first refusal before the turn is stopped. Both follow one precedence: an
 * open drill-in is left before a turn is interrupted, wherever focus is — so
 * with a child open the composer claims even an idle Escape, to leave it
 * (`composerEscapeAction` says which).
 *
 * The two rules are complements by construction: the shell bails when
 * `target.closest('[data-agent-chat-composer-shell=…]')` matches, and this
 * returns true only when it does. `defaultPrevented` is the belt on top —
 * `stopPropagation()` does **not** silence a sibling listener on the same
 * node, so whichever runs first must be able to tell the other to stand down.
 *
 * Without this, one Escape fired two `actions.interrupt()` calls: two POSTs,
 * two `commandId`s and a redundant queue drain.
 *
 * **Neither owns an Escape while a layer is up** (`layerOpen`, which is
 * `anotherLayerOwnsTheKeyboard()`): a modal, a sheet, a menu, a composer
 * popover, the palette. Each closes on its own Escape from a `document`
 * listener, which both `window` owners run before — so an owner that acted
 * stopped the turn under the open layer. The shell also stops the event, and
 * the layer never saw the key at all.
 */
export function composerOwnsEscape(input: {
  /** The other listener already acted on this event. */
  defaultPrevented: boolean;
  /** The event target is inside THIS thread's composer shell. */
  insideComposerShell: boolean;
  /** The target is the textarea, which handles Escape on its own. */
  isTextarea: boolean;
  isTurnActive: boolean;
  /** A subagent's drill-in is open on this tab. */
  drillInOpen: boolean;
  /** A layer that closes on Escape is up: the key is that layer's. */
  layerOpen: boolean;
}): boolean {
  if (input.defaultPrevented) return false;
  if (input.layerOpen) return false;
  // Nothing to leave and nothing to stop: an idle Escape on a chip is nobody's.
  if (!input.isTurnActive && !input.drillInOpen) return false;
  // The textarea's own handler runs first and owns the menu-vs-interrupt call.
  if (input.isTextarea) return false;
  return input.insideComposerShell;
}

// ---------------------------------------------------------------------------
// The textarea's own Escape
// ---------------------------------------------------------------------------

/**
 * What an Escape the composer's textarea receives does — first match wins:
 *
 * - `"hold"` — a held key's auto-repeat: one press, and the double press keeps
 *   its count.
 * - `"close-menu"` — the token menu (`@`, `/`, `$`) is the textarea's own; not
 *   half of Esc Esc.
 * - `"yield-to-layer"` — another layer is up. This handler runs before the
 *   layer's `document` listener, so it does nothing and the layer closes
 *   itself; the double press starts over.
 * - `"leave-drill-in"` — a subagent's view is open: back to the thread, not
 *   half of Esc Esc. It beats the interrupt, as in `resolveChatEscape`.
 * - `"interrupt"` — a turn is running.
 * - `"rewind-press"` — idle: one half of Esc Esc.
 *
 * The composer's `window` arm, once it owns an Escape (`composerOwnsEscape`),
 * asks the same question for its two actions: leave, else interrupt.
 */
export type ComposerEscapeAction =
  | "hold"
  | "close-menu"
  | "yield-to-layer"
  | "leave-drill-in"
  | "interrupt"
  | "rewind-press";

export interface ComposerEscapeInput {
  /** `KeyboardEvent.repeat`. */
  repeat: boolean;
  /** The token menu is showing (`showMenu`). */
  menuOpen: boolean;
  /** Another layer is up: `anotherLayerOwnsTheKeyboard()`. */
  layerOpen: boolean;
  /** A subagent's drill-in is open on this tab. */
  drillInOpen: boolean;
  isTurnActive: boolean;
}

export function composerEscapeAction(input: ComposerEscapeInput): ComposerEscapeAction {
  if (input.repeat) return "hold";
  if (input.menuOpen) return "close-menu";
  if (input.layerOpen) return "yield-to-layer";
  if (input.drillInOpen) return "leave-drill-in";
  if (input.isTurnActive) return "interrupt";
  return "rewind-press";
}
