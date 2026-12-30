import assert from "node:assert/strict";
import test from "node:test";
import { isAudioFile, readAudioFile } from "./audio-file";

/** 1.3 s of a 440 Hz tone, as WhatsApp writes a voice note: `ffmpeg -f lavfi -i sine=frequency=440:duration=1.3 -c:a libopus -b:a 6k -ac 1 -page_duration 200000`. */
const VOICE_NOTE = "T2dnUwACAAAAAAAAAAAFB41PAAAAADMJ9JYBE09wdXNIZWFkAQE4AYC7AAAAAABPZ2dTAAAAAAAAAAAAAAUHjU8BAAAAxJ7xdQE+T3B1c1RhZ3MNAAAATGF2ZjYwLjE2LjEwMAEAAAAdAAAAZW5jb2Rlcj1MYXZjNjAuMzEuMTAyIGxpYm9wdXNPZ2dTAACAJQAAAAAAAAUHjU8CAAAA9zbT0QoNFg8QEBEQDxAPCINtgtAc/epJ/gE/wAinGqWr+vJF027nO3V6xRDuzC/QvOAIoTjQdzKqZvaEVJzw3mgIoTjQdysqGXl1oWVBPPeWCKE40HcvR41mHU0jkr8ugAihTMA96uaZjPPW/syOHVIgCKE40HcyqlvwvQi7s4DnOQihONB3L0eHHhFPNOni4AihONB3L0d5XtCcOjyntVgIoTjQdzKqXpRhZPaK2mxPZ2dTAAAASwAAAAAAAAUHjU8DAAAA06qmmwoREBEQERAOEA8OCKFIA0bVUnNh1Uh0dtfHAooIoTjQdzKqVkffFc+dZoMUCKEvEORd+8G/7xtet5e3OvwIoTjQdzKqVz8obDL0gUI5CKE40Hcyql5St1qxecK3doAIoUgDRtVSfVs4ntdLlSWUCKE4zvwGRj22cSpXA4AIoTjQdzKqW+stzm8LIoc8CKE40Hcyqla9XaihJMJoCKE40Hcyql6P9gbomcBPZ2dTAACAcAAAAAAAAAUHjU8EAAAAZRTO1AoODw0MDwwPDg8NCKFIA0bVUlxYsLlIBxAIoVF9jRp11gXp7hqfNuAIoTjQdzKqXk2vS/zwCKKLhK96sn7A8iiwCKKBLvwCMxg2xTn3XoHYCKKLhLHlsyDtbgjACKKLhLG7ApCGsz6Q39ScCKKLhLHlsyDtg1a3BPAIoouEseWzIO1uPYRkNEAIooEu/AIzGDbFOfKgT2dnUwAAAJYAAAAAAAAFB41PBQAAANLzsBEKCw4LDQ4NDgwODQg6lEWeMTBpQt+wCDqRBqKeaBGB34sfScAIOpRFnjE4qvWdzgg6lEWeMTC+5YkT14IIOpRFni8xp7Aul30GQAg6lEWeLxx17GFr6uQIOpEGop5oFc2Cjy+BCAg6lEWeMTio+DWriAg6lEWeMTDCuYbcWafACDqURZ4vMXRZctOH6E9nZ1MAAIC7AAAAAAAABQeNTwYAAAAW9DkXCgwNCwwNDwwLDg0IOpRFni8lprm2AsAIOpEGop5nPo4Ig8HgCDqURZ4xPM7ai+AIOpRFnjEwR4HPHWwIOpRFni8xReu+l1vcCDqURZ4vG/0mW0EHb56ACDqRBqKedb+8J+faCDqURZ4xOJtflKwIOpRFnjEwxy4pEZDW8wg6lEWeLzFzc56QpEZPZ2dTAAAA4QAAAAAAAAUHjU8HAAAArs5P9QoODgsNDQwOCw0OCDqURZ4vHHXPfH5B3IAIOpEGop5LXpzUqbBw+Ag6lEWeMTie6queCDqURZ4xMIUjr6swlgg6lEWeLzFzgXQFpOAIOpRFni8bO0DLvMAIOpEGop5oFdM1EB+B6Ag6lEWeMTzO2kVgCDqURZ4xML8LWBeU1gg6lEWeLzFIFzeQeZkQT2dnUwAE+PQAAAAAAAAFB41PCAAAADXlSV4GDg4NDg0PCDqURZ4vJh1yGaTERYAIOpEGop5oFedeXnuxQAg6lEWeMTjftkf5K4AIOpRFnjEwvuclwGK+wAg6lEWeLzBTTLvsBNgIBjp+QjevBKq8WsQRfK4=";

test("a voice note the browser can't decode itself is still read, at the recognizer's rate", async (t) => {
  const scope = globalThis as Record<string, unknown>;
  const { OfflineAudioContext, Worker } = scope;
  scope.OfflineAudioContext = class {
    async decodeAudioData() { throw new DOMException("Unable to decode", "EncodingError"); }
  };
  // The decoder's package subclasses it on load.
  scope.Worker ??= class {};
  t.after(() => Object.assign(scope, { OfflineAudioContext, Worker }));

  const frames = await readAudioFile(new Blob([Buffer.from(VOICE_NOTE, "base64")]));
  const audio = frames.flatMap((frame) => [...frame]);
  assert.ok(Math.abs(audio.length / 16_000 - 1.3) < 0.05, `${audio.length} samples`);
  const middle = audio.slice(4_000, 20_000);
  const rises = middle.filter((sample, i) => i > 0 && middle[i - 1] < 0 && sample >= 0).length;
  assert.ok(Math.abs(rises - 440) <= 5, `${rises} Hz`);

  await assert.rejects(readAudioFile(new Blob(["not audio"])));
});

test("audio is told by its type, or by its name when the system gives none", () => {
  const audio = [["PTT-20260101-WA0001.opus", ""], ["note.ogg", "application/ogg"], ["voice", "audio/mpeg"], ["a.M4A", ""]];
  const other = [["a.png", "image/png"], ["song.mp3.txt", "text/plain"], ["clip.mp4", "video/mp4"]];
  for (const [name, type] of audio) assert.equal(isAudioFile({ name, type }), true, name);
  for (const [name, type] of other) assert.equal(isAudioFile({ name, type }), false, name);
});
