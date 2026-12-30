import assert from "node:assert/strict";
import test from "node:test";
import { captureVoice } from "./capture";
import { readVoicePreferences } from "./preferences";

test("dictation requests echo cancellation only when explicitly enabled", t => {
  const requests: MediaTrackConstraints[] = [];
  const original = globalThis.AudioContext;
  globalThis.AudioContext = class {
    async resume() {}
    async close() {}
  } as unknown as typeof AudioContext;
  Object.defineProperty(navigator, "mediaDevices", { configurable: true, value: {
    async getUserMedia({ audio }: { audio: MediaTrackConstraints }) {
      requests.push(audio);
      return { getTracks: () => [] };
    }
  } });
  t.after(() => {
    globalThis.AudioContext = original;
    Reflect.deleteProperty(navigator, "mediaDevices");
  });

  for (const stored of [{ microphone: "usb" }, { echoCancellation: true }, { echoCancellation: "false" }]) {
    captureVoice(readVoicePreferences(stored), {
      started() {}, level() {}, frame() {}, stopped() {}, error: assert.fail
    }, 10).close();
  }
  assert.deepEqual(requests.map(audio => audio.echoCancellation), [false, true, false]);
  assert.deepEqual(requests[0].deviceId, { ideal: "usb" });
});
