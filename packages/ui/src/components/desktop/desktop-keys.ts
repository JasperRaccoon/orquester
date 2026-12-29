/**
 * X keysyms for the desktop viewer's touch keyboard (hidden input + key bar).
 * noVNC's own keysym tables live in `core/input/*`, which the package does not
 * export, so the handful of values used here are spelled out (X11
 * `keysymdef.h`).
 */

/** noVNC's own Mac/iOS test (`core/util/browser.js`): there Cmd is sent as Alt. */
export const APPLE_PLATFORM = typeof navigator !== "undefined" && /mac|ipad|iphone|ipod/i.test(navigator.platform);
/** noVNC's own Windows test: there AltGr arrives as Ctrl and Alt. */
export const WINDOWS_PLATFORM = typeof navigator !== "undefined" && /win/i.test(navigator.platform);

export const XK = {
  BackSpace: 0xff08,
  Tab: 0xff09,
  Return: 0xff0d,
  Escape: 0xff1b,
  Delete: 0xffff,
  Home: 0xff50,
  Left: 0xff51,
  Up: 0xff52,
  Right: 0xff53,
  Down: 0xff54,
  Page_Up: 0xff55,
  Page_Down: 0xff56,
  End: 0xff57,
  F1: 0xffbe,
  Shift_L: 0xffe1,
  Control_L: 0xffe3,
  Caps_Lock: 0xffe5,
  Alt_L: 0xffe9,
  Alt_R: 0xffea,
  Super_L: 0xffeb,
  Super_R: 0xffec,
  Mode_switch: 0xff7e,
  ISO_Level3_Shift: 0xfe03,
  V: 0x0056,
  v: 0x0076
} as const;

/** The modifiers held for a local paste chord (Ctrl+V, Ctrl+Shift+V, Cmd+V). */
export interface PasteChord {
  shift: boolean;
  alt: boolean;
  meta: boolean;
}

export interface KeyStep {
  keysym: number;
  code: string;
  down: boolean;
}

/**
 * The keystroke that pastes the desktop's clipboard for a local paste chord,
 * as noVNC `sendKey` steps. noVNC has already sent the chord's modifier
 * presses (its keyboard handler saw them); only the V was held back.
 *
 * - Shift stays held, and the keysym is `V`: Xvnc maps keysyms, so a
 *   lowercase `v` under Shift made it release Shift and terminals got a bare
 *   Ctrl+V instead of their Ctrl+Shift+V paste.
 * - Alt and Cmd/Super are released first: Linux apps paste with Ctrl, and
 *   Cmd+V on a Mac (which noVNC forwards as Alt) must not arrive as Ctrl+Alt+V.
 *   noVNC maps left/right Cmd to Alt_L/Super_L and left/right Option to
 *   Mode_switch/ISO_Level3_Shift on Apple platforms. The chord does not say
 *   which side is held, so both are released (a release of a key that is not
 *   down is ignored by the server).
 */
export function pasteKeystroke(chord: PasteChord | null, apple: boolean): KeyStep[] {
  const steps: KeyStep[] = [];
  const release = (keysym: number, code: string) => steps.push({ keysym, code, down: false });
  if (chord?.meta) {
    release(apple ? XK.Alt_L : XK.Super_L, "MetaLeft");
    release(apple ? XK.Super_L : XK.Super_R, "MetaRight");
  }
  if (chord?.alt) {
    release(apple ? XK.Mode_switch : XK.Alt_L, "AltLeft");
    release(apple ? XK.ISO_Level3_Shift : XK.Alt_R, "AltRight");
  }
  const v = chord?.shift ? XK.V : XK.v;
  steps.push(
    { keysym: XK.Control_L, code: "ControlLeft", down: true },
    { keysym: v, code: "KeyV", down: true },
    { keysym: v, code: "KeyV", down: false },
    { keysym: XK.Control_L, code: "ControlLeft", down: false }
  );
  return steps;
}

export type LatchModifier = "shift" | "ctrl" | "alt" | "super";

/** The key bar's modifiers, in the order they are pressed. */
export const LATCH_MODIFIERS: readonly LatchModifier[] = ["shift", "ctrl", "alt", "super"];

export const MODIFIER_KEYSYM: Record<LatchModifier, number> = {
  shift: XK.Shift_L,
  ctrl: XK.Control_L,
  alt: XK.Alt_L,
  super: XK.Super_L
};

/** F1–F12 (`n` 1-based). */
export function functionKeysym(n: number): number {
  return XK.F1 + n - 1;
}

/**
 * The keysym a key gives with Shift held: a lowercase Latin-1 letter becomes
 * its capital (Xvnc maps keysyms, and a lowercase one under Shift would make it
 * release Shift); anything else is unchanged.
 */
export function shiftedKeysym(keysym: number): number {
  if (keysym >= 0x61 && keysym <= 0x7a) return keysym - 0x20;
  if (keysym >= 0xe0 && keysym <= 0xfe && keysym !== 0xf7) return keysym - 0x20;
  return keysym;
}

/**
 * The keysym for one Unicode code point: Latin-1 printable characters map
 * directly, a newline is Return, a tab is Tab, anything else is the Unicode
 * keysym `0x01000000 + codepoint` (which Xvnc maps onto a spare keycode).
 */
export function keysymForCodePoint(cp: number): number | null {
  if (cp === 0x0a || cp === 0x0d) return XK.Return;
  if (cp === 0x09) return XK.Tab;
  if (cp === 0x08) return XK.BackSpace;
  if (cp < 0x20 || cp === 0x7f || (cp >= 0x80 && cp < 0xa0)) return null; // control characters
  if (cp <= 0xff) return cp;
  if (cp > 0x10ffff) return null;
  return 0x01000000 + cp;
}

/** Keysyms for a text string, one per code point, unknown ones dropped. */
export function keysymsForText(text: string): number[] {
  const out: number[] = [];
  for (const ch of text) {
    const keysym = keysymForCodePoint(ch.codePointAt(0) ?? 0);
    if (keysym !== null) out.push(keysym);
  }
  return out;
}

/** Non-text `KeyboardEvent.key` values the hidden input forwards itself. */
const NAMED_KEYS: Record<string, number> = {
  Backspace: XK.BackSpace,
  Tab: XK.Tab,
  Enter: XK.Return,
  Escape: XK.Escape,
  Delete: XK.Delete,
  Home: XK.Home,
  End: XK.End,
  PageUp: XK.Page_Up,
  PageDown: XK.Page_Down,
  ArrowLeft: XK.Left,
  ArrowUp: XK.Up,
  ArrowRight: XK.Right,
  ArrowDown: XK.Down
};

export function keysymForNamedKey(key: string): number | null {
  return NAMED_KEYS[key] ?? null;
}

/** Keysyms by `KeyboardEvent.key` for keys without a left/right pair (X11 `keysymdef.h`). */
const EVENT_KEYS: Record<string, number> = {
  ...NAMED_KEYS,
  Insert: 0xff63,
  Pause: 0xff13,
  ScrollLock: 0xff14,
  PrintScreen: 0xff61,
  ContextMenu: 0xff67,
  CapsLock: XK.Caps_Lock,
  NumLock: 0xff7f,
  AltGraph: XK.ISO_Level3_Shift
};

/** Modifier keys by `KeyboardEvent.key`: [left, right] keysyms. */
const SIDED_KEYS: Record<string, readonly [number, number]> = {
  Shift: [XK.Shift_L, 0xffe2],
  Control: [XK.Control_L, 0xffe4],
  Alt: [XK.Alt_L, XK.Alt_R],
  Meta: [XK.Super_L, XK.Super_R],
  OS: [XK.Super_L, XK.Super_R]
};

/** The parts of a `KeyboardEvent` the keysym depends on. */
export interface KeyEventLike {
  key: string;
  code: string;
}

/**
 * The keysym a hardware key event sends, the way noVNC's keyboard derives it for the RFB path
 * (`core/input/util.js` `getKeysym`, `core/input/keyboard.js`): named keys and modifiers by
 * `key` (the side from `code`), F1–F24, printable characters by code point (layout-aware: the
 * browser's `key` already went through the local layout), and on Apple platforms Cmd → Alt_L /
 * Super_L and Option → Mode_switch / ISO_Level3_Shift (TigerVNC's mapping, which
 * {@link pasteKeystroke} releases). Null for keys with no keysym (dead keys, IME processing).
 */
export function keysymForKeyEvent(e: KeyEventLike, apple: boolean): number | null {
  const sided = SIDED_KEYS[e.key];
  if (sided) {
    // Chromium reports a Meta key for Alt on some layouts; noVNC sends Meta_L/R then.
    if (e.key === "Meta" && (e.code === "AltLeft" || e.code === "AltRight")) return e.code === "AltLeft" ? 0xffe7 : 0xffe8;
    const keysym = e.code.endsWith("Right") ? sided[1] : sided[0];
    if (!apple) return keysym;
    switch (keysym) {
      case XK.Super_L:
        return XK.Alt_L;
      case XK.Super_R:
        return XK.Super_L;
      case XK.Alt_L:
        return XK.Mode_switch;
      case XK.Alt_R:
        return XK.ISO_Level3_Shift;
      default:
        return keysym;
    }
  }
  const named = EVENT_KEYS[e.key];
  if (named !== undefined) return named;
  const fn = /^F([1-9]|1[0-9]|2[0-4])$/.exec(e.key);
  if (fn) return functionKeysym(Number(fn[1]));
  const chars = [...e.key];
  if (chars.length !== 1) return null; // Dead, Unidentified, Process, other named keys
  return keysymForCodePoint(chars[0]!.codePointAt(0)!);
}

/** A modifier key's `code`: these stay held while Cmd is down on a Mac. */
export function isModifierCode(code: string): boolean {
  return /^(Shift|Control|Alt|Meta|OS)/.test(code);
}
