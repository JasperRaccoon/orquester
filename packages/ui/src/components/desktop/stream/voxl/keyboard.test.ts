import test, { type TestContext } from "node:test";
import assert from "node:assert/strict";

import { XK } from "../../desktop-keys.ts";
import { VoxlKeyboard, type KeyboardPlatform } from "./keyboard.ts";

function harness(t: TestContext, platform: KeyboardPlatform) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const sent: [keysym: number, down: boolean][] = [];
  const keyboard = new VoxlKeyboard(platform, (keysym, down) => sent.push([keysym, down]));
  const event = (key: string, code: string, timeStamp: number) => ({
    key,
    code,
    timeStamp,
    keyCode: 0,
    repeat: false,
    metaKey: false,
    isComposing: false,
    preventDefault: () => undefined
  });
  return {
    keyboard,
    down: (key: string, code: string, at = 0) => keyboard.down(event(key, code, at)),
    up: (key: string, code: string, at = 0) => keyboard.up(event(key, code, at)),
    tick: (ms: number) => t.mock.timers.tick(ms),
    sent: () => sent.splice(0)
  };
}

test("on Windows an AltGr character goes out without the fake Ctrl", (t) => {
  const k = harness(t, "windows");
  k.down("Control", "ControlLeft", 1000);
  k.down("AltGraph", "AltRight", 1001);
  k.down("@", "KeyQ", 1200);
  k.up("@", "KeyQ", 1250);
  k.up("Control", "ControlLeft", 1300);
  k.up("AltGraph", "AltRight", 1301);
  k.tick(1000);
  assert.deepEqual(k.sent(), [
    [XK.ISO_Level3_Shift, true],
    [0x40, true],
    [0x40, false],
    [XK.ISO_Level3_Shift, false]
  ]);
});

test("on Windows a real Ctrl is held for the next key, for a pointer press, and on its own", (t) => {
  const k = harness(t, "windows");
  const control = [XK.Control_L, true];
  k.down("Control", "ControlLeft", 1000);
  k.down("c", "KeyC", 1020);
  assert.deepEqual(k.sent(), [control, [0x63, true]]);
  k.keyboard.release();
  k.sent();

  k.down("Control", "ControlLeft", 2000);
  k.keyboard.flush();
  assert.deepEqual(k.sent(), [control]);
  k.keyboard.release();
  k.sent();

  k.down("Control", "ControlLeft", 3000);
  k.tick(100);
  assert.deepEqual(k.sent(), [control]);
  k.up("Control", "ControlLeft", 3200);
  assert.deepEqual(k.sent(), [[XK.Control_L, false]]);
});

test("losing focus drops a Ctrl that was not sent yet", (t) => {
  const k = harness(t, "windows");
  k.down("Control", "ControlLeft", 1000);
  k.keyboard.release();
  k.tick(1000);
  assert.deepEqual(k.sent(), []);
});

test("on a Mac every CapsLock toggle is a full tap", (t) => {
  const k = harness(t, "apple");
  const tap = [
    [XK.Caps_Lock, true],
    [XK.Caps_Lock, false]
  ];
  k.down("CapsLock", "CapsLock");
  assert.deepEqual(k.sent(), tap);
  k.up("CapsLock", "CapsLock");
  assert.deepEqual(k.sent(), tap);
});
