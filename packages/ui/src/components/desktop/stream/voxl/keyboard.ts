// The hardware keyboard of the voxl stream client: `KeyboardEvent`s in, X keysym presses and
// releases out, with the platform rules noVNC's `core/input/keyboard.js` applies on the RFB path.
//
// Portions derived from voxl (https://github.com/tembo/voxl), MIT License, Copyright (c) 2026 Tembo
// (web/src/client/keyboard.ts).

import { XK, isModifierCode, keysymForKeyEvent } from "../../desktop-keys";

export type KeyboardPlatform = "apple" | "windows" | "other";

type KeyInput = Pick<KeyboardEvent, "key" | "code" | "keyCode" | "repeat" | "metaKey" | "isComposing" | "timeStamp" | "preventDefault">;

/** Windows raises AltGr as a ControlLeft and an AltRight keydown at most this far apart. */
const ALTGR_WITHIN_MS = 50;
/** A ControlLeft with no AltRight after it goes out this late. */
const CONTROL_HOLD_MS = 100;

export class VoxlKeyboard {
  /** `code` → the keysym sent, so a release matches its press. */
  private readonly held = new Map<string, number>();
  /** A Windows ControlLeft not sent yet: it may be the first half of AltGr. */
  private control: { at: number; timer: ReturnType<typeof setTimeout> } | null = null;

  constructor(
    private readonly platform: KeyboardPlatform,
    private readonly send: (keysym: number, down: boolean) => void
  ) {}

  down(e: KeyInput): void {
    const altGr = this.control !== null && e.code === "AltRight" && e.timeStamp - this.control.at < ALTGR_WITHIN_MS;
    if (altGr) this.dropControl();
    else this.flush();
    if (e.isComposing || e.keyCode === 229) return;
    const keysym = altGr ? XK.ISO_Level3_Shift : keysymForKeyEvent(e, this.platform === "apple");
    if (keysym === null) return;
    e.preventDefault();
    const id = keyId(e);
    const held = this.held.get(id);
    // The desktop repeats a held key itself.
    if (e.repeat && held !== undefined) return;
    if (this.platform === "apple" && (e.code === "CapsLock" || (e.metaKey && !isModifierCode(e.code)))) {
      // macOS sends no keyup for keys released while Cmd is down, and for CapsLock one event per
      // toggle (a keydown for on, a keyup for off): tap them.
      this.tap(keysym);
      return;
    }
    if (this.platform === "windows" && e.code === "ControlLeft" && held === undefined) {
      this.control = { at: e.timeStamp, timer: setTimeout(() => this.flush(), CONTROL_HOLD_MS) };
      return;
    }
    // A key already down keeps the keysym it went down with.
    const sent = held ?? keysym;
    this.held.set(id, sent);
    this.send(sent, true);
  }

  up(e: KeyInput): void {
    this.flush();
    if (this.platform === "apple" && e.code === "CapsLock") {
      e.preventDefault();
      this.tap(XK.Caps_Lock);
      return;
    }
    const id = keyId(e);
    const keysym = this.held.get(id);
    if (keysym === undefined) return;
    e.preventDefault();
    this.held.delete(id);
    this.send(keysym, false);
  }

  /** Send a ControlLeft still waiting for its AltRight: other input follows it. */
  flush(): void {
    if (!this.control) return;
    this.dropControl();
    this.held.set("ControlLeft", XK.Control_L);
    this.send(XK.Control_L, true);
  }

  /** Release every held key. */
  release(): void {
    for (const keysym of this.held.values()) this.send(keysym, false);
    this.reset();
  }

  /** Forget the held keys without sending their releases. */
  reset(): void {
    this.dropControl();
    this.held.clear();
  }

  private dropControl(): void {
    if (this.control) clearTimeout(this.control.timer);
    this.control = null;
  }

  private tap(keysym: number): void {
    this.send(keysym, true);
    this.send(keysym, false);
  }
}

function keyId(e: KeyInput): string {
  return e.code || `key:${e.key}`;
}
