/** One authenticated socket per recording. Audio is little-endian mono PCM16 at 16 kHz. */
export const SPEECH_SOCKET = "/ws-speech";
export const SPEECH_RATE = 16_000;
export const SPEECH_MAX_SECONDS = 300;
export const SPEECH_FRAME_BYTES = SPEECH_RATE * 2; // at most one second per binary frame
export const speechModels = {
  nemotron: { name: "Nemotron Streaming 3.5", mb: 751 },
  turbo: { name: "Whisper Large v3 Turbo", mb: 886 },
  small: { name: "Whisper Small", mb: 270 }
} as const;
export type SpeechModel = keyof typeof speechModels;
export const speechLanguages = [
  "auto", "es", "en", "fr", "it", "pt", "nl", "de", "tr", "ru", "ar", "hi", "ja", "ko",
  "vi", "uk", "pl", "sv", "cs", "da", "bg", "fi", "hr", "sk", "zh", "hu", "ro", "et"
] as const;
export type SpeechLanguage = typeof speechLanguages[number];

export interface SpeechOptions {
  model: SpeechModel;
  language: SpeechLanguage;
  filterSilence: boolean;
  cpuOnly: boolean;
}

export type SpeechCommand =
  | { type: "prepare"; model: SpeechModel; cpuOnly: boolean; download: boolean }
  | ({ type: "start" } & SpeechOptions)
  | { type: "finish" };

export type SpeechEvent =
  | { type: "progress"; percent: number }
  | { type: "prepared" | "ready" }
  | { type: "ack"; preview?: string }
  | { type: "result"; text: string }
  | { type: "error"; message: string; needsDownload?: boolean; busy?: boolean };
