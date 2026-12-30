import { speechLanguages, speechModels, type SpeechOptions } from "@orquester/api";
import { isRecord } from "@orquester/config/json";

export interface VoicePreferences extends SpeechOptions {
  enabled: boolean;
  removeFillers: boolean;
  streaming: boolean;
  /** What becomes of an audio file put in a message. */
  audioFiles: "ask" | "transcribe" | "attach";
  shortcut: "auto" | "hold" | "toggle";
  microphone: string;
  echoCancellation: boolean;
  dictionary: string;
  /** Consent is for this server and model. Switching either prompts again. */
  destination: string;
}

export const DEFAULT_VOICE: VoicePreferences = {
  enabled: true, removeFillers: false, streaming: true, audioFiles: "ask", model: "nemotron", language: "auto", filterSilence: true, cpuOnly: false,
  shortcut: "auto", microphone: "", echoCancellation: false, dictionary: "", destination: ""
};

export function readVoicePreferences(value: unknown): VoicePreferences {
  const out = { ...DEFAULT_VOICE };
  if (!isRecord(value)) return out;
  const raw = value as Record<string, unknown>;
  for (const key of ["enabled", "cpuOnly", "filterSilence", "removeFillers", "streaming", "echoCancellation"] as const) {
    if (typeof raw[key] === "boolean") out[key] = raw[key];
  }
  for (const key of ["destination", "microphone", "dictionary"] as const) {
    if (typeof raw[key] === "string" && raw[key].length <= 5000) out[key] = raw[key];
  }
  if (typeof raw.model === "string" && Object.hasOwn(speechModels, raw.model)) out.model = raw.model as SpeechOptions["model"];
  out.language = speechLanguages.find(language => language === raw.language) ?? "auto";
  if (raw.shortcut === "hold" || raw.shortcut === "toggle") out.shortcut = raw.shortcut;
  if (raw.audioFiles === "transcribe" || raw.audioFiles === "attach") out.audioFiles = raw.audioFiles;
  return out;
}

/** One preferred spelling per line with optional comma-separated aliases after "=". */
export function correctTranscript(transcript: string, dictionary: string, removeFillers = false) {
  // Restrict cleanup to hesitations that do not carry meaning in either Spanish or English.
  if (removeFillers) {
    transcript = transcript.replace(/(?<![\p{L}\p{N}_])(?:uh+|uhm+|umm+|ehh+|ehm+|ahm+|hmm+|mmm+)(?![\p{L}\p{N}_])[,.]?/giu, "")
      .replace(/[^\S\n\r]{2,}/g, " ");
  }
  const terms = new Map<string, string>();
  for (const line of dictionary.split("\n").slice(0, 100)) {
    const [term, aliases = ""] = line.split("=").map(value => value.trim());
    if (!term) continue;
    for (const alias of [term, ...aliases.split(",")]) {
      const key = alias.trim().toLowerCase();
      if (key) terms.set(key, term);
    }
  }
  if (!terms.size) return transcript.trim();
  const pattern = [...terms.keys()].sort((a, b) => b.length - a.length)
    .map(word => word.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|");
  const token = new RegExp(`(?<![\\p{L}\\p{N}_])(?:${pattern})(?![\\p{L}\\p{N}_])`, "giu");
  return transcript.trim().replace(token, match => terms.get(match.toLowerCase()) ?? match);
}

/** Replace the selected text and preserve punctuation, indentation and the rest of the draft. */
export function insertTranscript(text: string, start: number, end: number, transcript: string) {
  const before = text.slice(0, start);
  const after = text.slice(end);
  const left = before && !/[\s([{¿¡]$/u.test(before) && !/^[.,;:!?]/u.test(transcript) ? " " : "";
  const right = after && !/^[\s.,;:!?)}\]]/u.test(after) ? " " : "";
  const prefix = before + left + transcript;
  return { text: prefix + right + after, cursor: prefix.length };
}

/** An audio file's text: a paragraph of its own, after what the draft says. */
export function appendTranscript(text: string, transcript: string) {
  const next = text.trim() ? `${text.trimEnd()}\n\n${transcript}` : transcript;
  return { text: next, cursor: next.length };
}
