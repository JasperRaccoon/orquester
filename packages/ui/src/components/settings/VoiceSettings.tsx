import React from "react";
import { SPEECH_RATE, speechLanguages, speechModels, type SpeechLanguage, type SpeechModel } from "@orquester/api";
import { DEFAULT_VOICE, type VoicePreferences } from "../../lib/voice/preferences";
import { useAppStore } from "../../store/app";
import { captureVoice, microphoneProblem } from "../../lib/voice/capture";
import { Button, Switch } from "../ui";
import { SegmentedControl, SettingRow, SettingsSection } from "./primitives";

const field =
  "w-full min-w-0 max-w-full rounded-lg border border-neutral-700 bg-neutral-900 px-2 py-1.5 text-sm text-neutral-100 transition-colors focus:border-neutral-500 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500";
const shortcutOptions = [
  { value: "auto", label: "Auto" }, { value: "hold", label: "Hold" }, { value: "toggle", label: "Toggle" }
] as const;
const names = new Intl.DisplayNames(["en"], { type: "language" });

export function VoiceSettings() {
  const prefs = useAppStore(s => s.chatPrefs.voice ?? DEFAULT_VOICE);
  const save = useAppStore(s => s.setChatPrefs);
  const change = (patch: Partial<VoicePreferences>) => save({ voice: { ...prefs, ...patch } });
  const [deviceRevision, refreshInputs] = React.useReducer(n => n + 1, 0);
  const [inputs, setInputs] = React.useState<MediaDeviceInfo[]>([]);
  React.useEffect(() => {
    const devices = navigator.mediaDevices;
    if (!devices?.enumerateDevices || !prefs.enabled) return;
    let active = true;
    const refresh = () => void devices.enumerateDevices().then(all => {
      if (active) setInputs(all.filter(d => d.kind === "audioinput" && d.deviceId && d.deviceId !== "default"));
    }).catch(() => {});
    refresh();
    devices.addEventListener("devicechange", refresh);
    return () => { active = false; devices.removeEventListener("devicechange", refresh); };
  }, [prefs.enabled, deviceRevision]);

  return (
    <SettingsSection title="Voice dictation" description="Saved on this device. Audio goes to your connected Orquester server for transcription and is discarded.">
      <SettingRow label="Microphone in chat" description="Stop to review the draft, Send to submit it, or Esc to discard. Up to five minutes.">
        <Switch label="Microphone in chat" checked={prefs.enabled} onChange={enabled => change({ enabled })} />
      </SettingRow>
      {prefs.enabled && <>
        <SettingRow label="Speech model" stacked htmlFor="voice-model"
          description="Downloaded once on the server when you enable dictation in a chat. Whisper transcribes in longer segments.">
          <select id="voice-model" className={field} value={prefs.model} onChange={e => change({ model: e.target.value as SpeechModel })}>
            {Object.entries(speechModels).map(([id, model]) =>
              <option key={id} value={id}>{model.name} · {id === "nemotron" ? "Live" : id === "turbo" ? "High accuracy" : "Lightweight"} · {model.mb} MB</option>)}
          </select>
        </SettingRow>
        <SettingRow label="Language" htmlFor="voice-language" description="Choose Auto to transcribe each recording in the language you speak.">
          <select id="voice-language" className={field} value={prefs.language} onChange={e => change({ language: e.target.value as SpeechLanguage })}>
            {speechLanguages.map(lang => <option key={lang} value={lang}>{lang === "auto" ? "Auto" : names.of(lang)}</option>)}
          </select>
        </SettingRow>
        <SettingRow label="Dictation shortcut" stacked description="⌘/Ctrl+Shift+D. Auto toggles on a tap and stops on release after a long press.">
          <SegmentedControl ariaLabel="Dictation shortcut" options={shortcutOptions} value={prefs.shortcut} onChange={shortcut => change({ shortcut })} />
        </SettingRow>
        <SettingRow label="Microphone" htmlFor="voice-mic" stacked description="Test your microphone to grant access and see device names. Disconnected devices fall back to the system default.">
          <select id="voice-mic" className={field} value={prefs.microphone} onChange={e => change({ microphone: e.target.value })}>
            <option value="">System default</option>
            {inputs.map((input, i) => <option key={input.deviceId} value={input.deviceId}>{input.label || `Microphone ${i + 1}`}</option>)}
          </select>
          <MicrophoneTest key={prefs.microphone} microphone={prefs.microphone} onPermission={refreshInputs} />
        </SettingRow>
        <SettingRow label="Dictionary" htmlFor="voice-dictionary" stacked description="One spelling per line, up to 100. Add alternate spellings after = and separate them with commas.">
          <textarea id="voice-dictionary" rows={3} className={field} placeholder="Orquester = orchestra, orquester" maxLength={5000}
            value={prefs.dictionary} onChange={e => change({ dictionary: e.target.value })} />
        </SettingRow>
        <SettingRow label="Remove filler sounds" description="Strip hesitations like “umm” and “ehm” from the finished transcript.">
          <Switch label="Remove filler sounds" checked={prefs.removeFillers} onChange={removeFillers => change({ removeFillers })} />
        </SettingRow>
        <SettingRow label="Streaming transcription" description="Start transcribing as you speak. Turn this off to keep audio on this device until you stop recording.">
          <Switch label="Streaming transcription" checked={prefs.streaming} onChange={streaming => change({ streaming })} />
        </SettingRow>
        <SettingRow label="Filter silence" description="Use Silero to skip quiet sections and reduce false transcripts.">
          <Switch label="Filter silence" checked={prefs.filterSilence} onChange={filterSilence => change({ filterSilence })} />
        </SettingRow>
        <SettingRow label="CPU only" description="Off allows GPU acceleration with automatic CPU fallback.">
          <Switch label="CPU only" checked={prefs.cpuOnly} onChange={cpuOnly => change({ cpuOnly })} />
        </SettingRow>
      </>}
    </SettingsSection>
  );
}

/** A short, local loopback through the same input and resampler as the composer. */
function MicrophoneTest({ microphone, onPermission }: { microphone: string; onPermission(): void }) {
  const meter = React.useRef<HTMLMeterElement>(null);
  const capture = React.useRef<ReturnType<typeof captureVoice>>();
  const playback = React.useRef<AudioContext>();
  const [clip, setClip] = React.useState<Float32Array<ArrayBuffer>>();
  const [testing, setTesting] = React.useState(false);
  const [error, setError] = React.useState<string>();
  const stopPlayback = () => {
    const context = playback.current;
    playback.current = undefined;
    if (context && context.state !== "closed") void context.close();
  };
  React.useEffect(() => () => {
    capture.current?.close();
    stopPlayback();
  }, []);
  const test = () => {
    if (testing) return capture.current?.stop();
    stopPlayback();
    setClip(undefined);
    const problem = microphoneProblem();
    if (problem) return setError(problem);
    const pcm = new Float32Array(SPEECH_RATE * 10);
    let at = 0;
    setError(undefined);
    setTesting(true);
    function failed(message: string) {
      setTesting(false);
      setError(message);
    }
    try {
      capture.current = captureVoice(microphone, {
        started: onPermission,
        frame(chunk) { for (const sample of chunk) pcm[at++] = sample / 32768; },
        level(value) { if (meter.current) meter.current.value = value; },
        stopped() {
          setTesting(false);
          if (at) setClip(pcm.subarray(0, at));
        },
        error: failed
      }, 10);
    } catch {
      failed("Microphone unavailable.");
    }
  };
  const play = () => {
    if (!clip) return;
    stopPlayback();
    const context = playback.current = new AudioContext();
    const source = context.createBufferSource();
    source.buffer = context.createBuffer(1, clip.length, SPEECH_RATE);
    source.buffer.copyToChannel(clip, 0);
    source.connect(context.destination);
    source.onended = () => {
      if (playback.current === context) stopPlayback();
    };
    source.start();
  };
  return <div className="mt-2 flex flex-wrap items-center gap-2 text-xs text-neutral-400">
    <Button size="sm" type="button" variant="outline" onClick={test}>{testing ? "Stop test" : "Test microphone"}</Button>
    {testing && <meter aria-label="Input level" min={0} max={1} ref={meter} />}
    {clip && <Button size="sm" type="button" variant="outline" onClick={play}>Play recording</Button>}
    <span role="status">{error ?? "10 seconds · Only on this device"}</span>
  </div>;
}
