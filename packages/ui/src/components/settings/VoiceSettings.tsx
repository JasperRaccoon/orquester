import React from "react";
import { SPEECH_RATE, speechLanguages, speechModels, type SpeechLanguage, type SpeechModel } from "@orquester/api";
import { DEFAULT_VOICE, type VoicePreferences } from "../../lib/voice/preferences";
import { useAppStore } from "../../store/app";
import { captureVoice, microphoneProblem } from "../../lib/voice/capture";
import { Button, Segmented } from "../ui";
import {
  SelectField,
  SettingRow,
  SettingsFold,
  SettingsPage,
  SettingsSection,
  TEXTAREA_CLASS,
  ToggleRow
} from "./primitives";

const MODEL_NOTE: Partial<Record<string, string>> = { nemotron: "live", turbo: "most accurate" };
const shortcutOptions = [
  { value: "auto", label: "Auto" }, { value: "hold", label: "Hold" }, { value: "toggle", label: "Toggle" }
] as const;
const audioFileOptions = [
  { value: "ask", label: "Ask" }, { value: "transcribe", label: "Transcribe" }, { value: "attach", label: "Attach" }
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
    <SettingsPage title="Voice">
      <SettingsSection title="Dictation" scope="device">
        <ToggleRow
          label="Dictate in chat"
          name="Microphone in chat"
          description="A microphone beside the message box. Stop to review the text, Send to send it, Esc to discard."
          details={<p>Up to half an hour at a time, and you can leave the chat meanwhile. Your server transcribes the audio and then discards it; this device keeps a copy only until the text arrives.</p>}
          checked={prefs.enabled}
          onChange={(enabled) => change({ enabled })}
        />
        {prefs.enabled && (
          <>
            <SettingRow label="Speech model" htmlFor="voice-model" description="Downloaded to the server the first time you dictate.">
              <SelectField
                id="voice-model"
                wrapClassName="w-72 max-sm:w-full"
                value={prefs.model}
                onChange={(e) => change({ model: e.target.value as SpeechModel })}
              >
                {Object.entries(speechModels).map(([id, model]) => (
                  <option key={id} value={id}>
                    {model.name} · {MODEL_NOTE[id] ?? "smallest"} · {model.mb} MB
                  </option>
                ))}
              </SelectField>
            </SettingRow>
            <SettingRow label="Language" htmlFor="voice-language" description="Auto follows the language you speak in each recording.">
              <SelectField
                id="voice-language"
                wrapClassName="w-40"
                value={prefs.language}
                onChange={(e) => change({ language: e.target.value as SpeechLanguage })}
              >
                {speechLanguages.map((lang) => (
                  <option key={lang} value={lang}>
                    {lang === "auto" ? "Auto" : names.of(lang)}
                  </option>
                ))}
              </SelectField>
            </SettingRow>
            <SettingRow
              label="Microphone"
              htmlFor="voice-mic"
              stacked
              description="Test it to allow access and see your devices by name. One that is unplugged falls back to the default."
            >
              <SelectField
                id="voice-mic"
                wrapClassName="w-72 max-sm:w-full"
                value={prefs.microphone}
                onChange={(e) => change({ microphone: e.target.value })}
              >
                <option value="">System default</option>
                {inputs.map((input, i) => (
                  <option key={input.deviceId} value={input.deviceId}>
                    {input.label || `Microphone ${i + 1}`}
                  </option>
                ))}
              </SelectField>
              <MicrophoneTest key={`${prefs.echoCancellation}:${prefs.microphone}`} prefs={prefs} onPermission={refreshInputs} />
            </SettingRow>
            <ToggleRow
              label="Echo cancellation"
              description="Turn on if your microphone picks up your speakers. Leave off with headphones to avoid voice dropouts while music plays."
              checked={prefs.echoCancellation}
              onChange={(echoCancellation) => change({ echoCancellation })}
            />
            <SettingRow
              label="Shortcut"
              description="⌘/Ctrl+Shift+D. Auto: tap to start and stop, or hold while you talk."
            >
              <Segmented
                wrap
                label="Dictation shortcut"
                options={shortcutOptions}
                value={prefs.shortcut}
                onChange={(shortcut) => change({ shortcut })}
              />
            </SettingRow>
          </>
        )}
      </SettingsSection>

      {prefs.enabled && (
        <SettingsSection title="Transcript" scope="device">
          <SettingRow
            label="Audio files"
            description="What happens to a voice note or another audio file you put in a message."
          >
            <Segmented
              wrap
              label="Audio files"
              options={audioFileOptions}
              value={prefs.audioFiles}
              onChange={(audioFiles) => change({ audioFiles })}
            />
          </SettingRow>
          <SettingRow
            label="Dictionary"
            htmlFor="voice-dictionary"
            stacked
            description="Names and terms it should spell right, one per line. After = add what it hears instead."
          >
            <textarea
              id="voice-dictionary"
              rows={3}
              className={TEXTAREA_CLASS}
              placeholder="Orquester = orchestra, orquester"
              maxLength={5000}
              value={prefs.dictionary}
              onChange={(e) => change({ dictionary: e.target.value })}
            />
          </SettingRow>
          <ToggleRow
            label="Remove filler sounds"
            description="Drops hesitations like “umm” and “ehm”."
            checked={prefs.removeFillers}
            onChange={(removeFillers) => change({ removeFillers })}
          />
          <SettingsFold label="Advanced" description="Streaming, silence and the processor">
            <ToggleRow
              label="Transcribe while speaking"
              name="Streaming transcription"
              description="Off keeps the audio on this device until you stop."
              checked={prefs.streaming}
              onChange={(streaming) => change({ streaming })}
            />
            <ToggleRow
              label="Skip silence"
              name="Filter silence"
              description="Leaves out quiet parts, where false words come from."
              checked={prefs.filterSilence}
              onChange={(filterSilence) => change({ filterSilence })}
            />
            <ToggleRow
              label="Use the CPU only"
              name="CPU only"
              description="Off uses the server's GPU when it has one."
              checked={prefs.cpuOnly}
              onChange={(cpuOnly) => change({ cpuOnly })}
            />
          </SettingsFold>
        </SettingsSection>
      )}
    </SettingsPage>
  );
}

/** A short, local loopback through the same input and resampler as the composer. */
function MicrophoneTest({ prefs, onPermission }: { prefs: VoicePreferences; onPermission(): void }) {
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
      capture.current = captureVoice(prefs, {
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
  return (
    <div className="mt-2.5 flex flex-wrap items-center gap-2 text-xs text-neutral-400">
      <Button size="sm" type="button" variant="outline" onClick={test}>
        {testing ? "Stop test" : "Test microphone"}
      </Button>
      {testing && <meter aria-label="Input level" min={0} max={1} ref={meter} />}
      {clip && (
        <Button size="sm" type="button" variant="ghost" onClick={play}>
          Play recording
        </Button>
      )}
      <span role={error ? "alert" : "status"} className={error ? "text-danger" : undefined}>
        {error ?? (testing ? "Speak now" : clip ? "Kept on this device only" : "Ten seconds, on this device only")}
      </span>
    </div>
  );
}
