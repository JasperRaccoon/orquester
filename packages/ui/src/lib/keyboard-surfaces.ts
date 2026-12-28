/**
 * Surfaces outside a chat that own the keys typed in them: roots with
 * {@link KEYBOARD_SURFACE_PROPS}, and `aria-modal` dialogs and sheets.
 *
 * The visible chat's chords are capture-phase `window` listeners, so they run before a surface
 * can stop the key: without {@link insideKeyboardSurface} a chord typed in a dialog would open the
 * model menu behind it, steal its focus or send the queued message. Chat popovers are menus, so
 * chords still work there; the question card's digits stand down in menus too
 * ({@link insideKeyboardOwner}), since an answer cannot be taken back.
 *
 * Target-based: an open hover popover owns no chord typed elsewhere. The question digits also read
 * the open layers (`lib/open-layers.ts`).
 */

export const KEYBOARD_SURFACE_ATTRIBUTE = "data-keyboard-surface";

/** Spread onto a surface's root element. */
export const KEYBOARD_SURFACE_PROPS = { [KEYBOARD_SURFACE_ATTRIBUTE]: "" } as const;

const SURFACE_SELECTOR = `[${KEYBOARD_SURFACE_ATTRIBUTE}], [aria-modal="true"]`;
const OWNER_SELECTOR = `${SURFACE_SELECTOR}, [role="menu"], [role="menuitem"], [role="listbox"], [role="option"]`;

function closestMatches(target: EventTarget | null, selector: string): boolean {
  const element = target as { closest?: (selector: string) => unknown } | null;
  return typeof element?.closest === "function" && element.closest(selector) !== null;
}

/** True when a key event's target sits inside a rail surface or a modal dialog/sheet. */
export function insideKeyboardSurface(target: EventTarget | null): boolean {
  return closestMatches(target, SURFACE_SELECTOR);
}

/** {@link insideKeyboardSurface}, or inside an open menu or listbox. */
export function insideKeyboardOwner(target: EventTarget | null): boolean {
  return closestMatches(target, OWNER_SELECTOR);
}
