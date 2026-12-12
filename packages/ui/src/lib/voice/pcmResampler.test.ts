import assert from "node:assert/strict";
import test from "node:test";
import { PcmResampler } from "./pcmResampler";

test("a 48 kHz microphone and an 8 kHz headset produce continuous 16 kHz audio across worklet blocks", () => {
  for (const rate of [48000, 8000]) {
    const input = Float32Array.from({ length: rate }, (_, at) => Math.sin(2 * Math.PI * 440 * at / rate) * 1.01);
    const resampler = new PcmResampler(rate);
    const samples = [...resampler.push(input.subarray(0, 333)), ...resampler.push(input.subarray(333))];
    assert.ok(Math.abs(samples.length - 16000) <= 1);
    assert.deepEqual(samples, [...new PcmResampler(rate).push(input)]);
    assert.ok(samples.every(value => Math.abs(value) <= 1));
    assert.ok(samples.some(value => value > 0.9));
  }
});
