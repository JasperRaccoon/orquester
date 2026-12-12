import assert from "node:assert/strict";
import test from "node:test";
import { createSpeechAudio } from "./audio.ts";

test("streaming skips silence but restores the onset and includes a short last frame exactly once", () => {
  const audio = createSpeechAudio({
    frameSamples: 512, filterSilence: true, nativeStreaming: true, longForm: false, maxAudioMs: 0
  });
  audio.append(new Float32Array(512 * 32));
  audio.score(0, Array(32).fill(0));
  assert.deepEqual(audio.take(), []);
  audio.append(new Float32Array(512).fill(1));
  audio.score(32, [0.8]);
  assert.deepEqual(audio.take(), []);
  audio.append(new Float32Array(512).fill(2));
  audio.score(33, [0.9]);
  const [speech] = audio.take();
  assert.ok(speech.length > 1024);
  assert.deepEqual([...speech.slice(-1024)], [...Array(512).fill(1), ...Array(512).fill(2)]);
  audio.append(new Float32Array(7).fill(3));
  audio.score(34, [0.4]);
  assert.deepEqual(audio.take(true), [new Float32Array(7).fill(3)]);
});
