/** An audio file (a voice note, a recorded call) as the frames dictation sends to the recognizer. */
import { SPEECH_RATE } from "@orquester/api";

const AUDIO_NAME = /\.(?:mp3|ogg|oga|opus|m4a|wav|aac|flac|weba)$/i;
const MAX_BYTES = 200 * 1024 * 1024;
const MAX_MINUTES = 90;
const FRAME_SAMPLES = SPEECH_RATE / 10;
const UNREADABLE = "This browser can't read that audio. Attach it as a file instead.";

export function isAudioFile({ name, type }: { name: string; type: string }): boolean {
  return type.startsWith("audio/") || AUDIO_NAME.test(name);
}

/** Rejects with a message for the user. */
export async function readAudioFile(file: Blob): Promise<Int16Array<ArrayBuffer>[]> {
  if (file.size > MAX_BYTES) throw new Error("That audio is too large to transcribe here. Attach it as a file instead.");
  const bytes = await file.arrayBuffer();
  let channels: Float32Array[];
  try {
    // It resamples to the context's rate. The buffer it is given is gone afterwards, even if it fails.
    const audio = await new OfflineAudioContext(1, 1, SPEECH_RATE).decodeAudioData(bytes.slice(0));
    channels = Array.from({ length: audio.numberOfChannels }, (_, i) => audio.getChannelData(i));
  } catch {
    // WhatsApp's voice notes are Ogg Opus, which Safari only reads since 18.4.
    const packets = opusPackets(new Uint8Array(bytes));
    if (!packets) throw new Error(UNREADABLE);
    channels = await decodeOpus(packets.channels, packets.audio);
  }
  const samples = channels[0]?.length ?? 0;
  if (samples === 0) throw new Error(UNREADABLE);
  if (samples > MAX_MINUTES * 60 * SPEECH_RATE) throw new Error(`Only audio of up to ${MAX_MINUTES} minutes can be transcribed.`);
  const frames: Int16Array<ArrayBuffer>[] = [];
  for (let at = 0; at < samples; at += FRAME_SAMPLES) {
    const frame = new Int16Array(Math.min(FRAME_SAMPLES, samples - at));
    for (let i = 0; i < frame.length; i++) {
      let sum = 0;
      for (const channel of channels) sum += channel[at + i];
      frame[i] = Math.round(Math.max(-1, Math.min(1, sum / channels.length)) * 32767);
    }
    frames.push(frame);
  }
  return frames;
}

async function decodeOpus(channels: number, packets: Uint8Array[]): Promise<Float32Array[]> {
  let decoder: import("opus-decoder").OpusDecoder<16000> | undefined;
  try {
    const { OpusDecoder } = await import("opus-decoder");
    decoder = new OpusDecoder({ sampleRate: SPEECH_RATE, channels });
    await decoder.ready;
    const parts: Float32Array[][] = [];
    for (let at = 0; at < packets.length; at += 500) {
      parts.push(decoder.decodeFrames(packets.slice(at, at + 500)).channelData);
      // Ten seconds of audio at a time, so the page keeps responding.
      await new Promise(resolve => setTimeout(resolve));
    }
    return Array.from({ length: channels }, (_, channel) => {
      const whole = new Float32Array(parts.reduce((sum, part) => sum + part[channel].length, 0));
      let at = 0;
      for (const part of parts) {
        whole.set(part[channel], at);
        at += part[channel].length;
      }
      return whole;
    });
  } catch {
    throw new Error(UNREADABLE);
  } finally {
    decoder?.free();
  }
}

/** The Opus packets of an Ogg file (RFC 3533, RFC 7845), or null when it is not one. */
export function opusPackets(bytes: Uint8Array): { channels: number; audio: Uint8Array[] } | null {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const packets: Uint8Array[] = [];
  let open: Uint8Array[] = [];
  let serial: number | undefined;
  let at = 0;
  while (at + 27 <= bytes.length && view.getUint32(at) === 0x4f676753 /* OggS */) {
    const lengths = bytes.subarray(at + 27, at + 27 + bytes[at + 26]);
    const stream = view.getUint32(at + 14);
    let body = at + 27 + lengths.length;
    serial ??= stream;
    for (const length of lengths) {
      if (stream === serial) {
        open.push(bytes.subarray(body, body + length));
        // A packet goes on for as long as its pieces are full, across pages too.
        if (length < 255) {
          packets.push(open.length === 1 ? open[0] : joined(open));
          open = [];
        }
      }
      body += length;
    }
    at = body;
  }
  const [head, , ...audio] = packets;
  if (!head || head.length < 19 || new TextDecoder().decode(head.subarray(0, 8)) !== "OpusHead") return null;
  // More than two channels need a mapping table; no voice note has them.
  return head[9] === 1 || head[9] === 2 ? { channels: head[9], audio } : null;
}

function joined(parts: Uint8Array[]): Uint8Array {
  const whole = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0));
  let at = 0;
  for (const part of parts) {
    whole.set(part, at);
    at += part.length;
  }
  return whole;
}
