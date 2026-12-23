import { SPEECH_MAX_SECONDS, SPEECH_RATE } from "@orquester/api";
import type { VoicePreferences } from "./preferences";

export function microphoneProblem() {
  if (!window.isSecureContext) return "Microphone access requires HTTPS or localhost.";
  const policy = (document as Document & { featurePolicy?: { allowsFeature(name: string): boolean } }).featurePolicy;
  if (policy && !policy.allowsFeature("microphone"))
    return "This site's Permissions-Policy blocks the microphone. Allow microphone=(self) on the app page.";
  if (!navigator.mediaDevices?.getUserMedia || typeof AudioContext === "undefined" || typeof AudioWorkletNode === "undefined")
    return "This browser does not support microphone capture.";
  return null;
}

export interface CaptureEvents {
  started(): void;
  level(value: number, seconds: number): void;
  frame(pcm: Int16Array<ArrayBuffer>): void;
  stopped(): void;
  error(message: string): void;
}

/** Start the audio context and permission request in the user gesture, including on iOS. */
export function captureVoice(
  { microphone, echoCancellation }: Pick<VoicePreferences, "microphone" | "echoCancellation">,
  events: CaptureEvents,
  limitSeconds = SPEECH_MAX_SECONDS
) {
  const context = new AudioContext();
  let stream: MediaStream | undefined;
  let node: AudioWorkletNode | undefined;
  let timer: ReturnType<typeof setTimeout>;
  let canceled = false;
  let stopping = false;
  let samples = 0;
  const maxSamples = limitSeconds * SPEECH_RATE;

  function close() {
    if (canceled) return;
    canceled = true;
    clearTimeout(timer);
    node?.disconnect();
    node?.port.close();
    stream?.getTracks().forEach(track => track.stop());
    void context.close().catch(() => {});
  }
  function finish() {
    if (canceled) return;
    close();
    events.stopped();
  }
  function stop() {
    if (canceled || stopping) return;
    stopping = true;
    if (!node) return finish();
    clearTimeout(timer);
    // Keep the worklet alive through the resampler tail, even for very short recordings.
    node.port.postMessage("stop");
    timer = setTimeout(finish, 1000);
  }
  function failed(error: unknown) {
    if (canceled) return;
    close();
    const name = error instanceof Error ? error.name : "";
    events.error(name === "NotAllowedError" ? "Allow microphone access in browser and system settings, then retry."
      : name === "NotFoundError" ? "No microphone found. Connect a microphone and retry."
        : "Could not read the microphone. Check the input device and retry.");
  }
  const media = navigator.mediaDevices.getUserMedia({ audio: {
    channelCount: 1, echoCancellation, noiseSuppression: true, autoGainControl: true,
    ...(microphone ? { deviceId: { ideal: microphone } } : {})
  } }).then(captured => {
    if (canceled) captured.getTracks().forEach(track => track.stop());
    else stream = captured;
  });
  const worklet = import("./pcmWorklet.ts?worker&url").then(({ default: url }) => {
    if (!canceled) return context.audioWorklet.addModule(url);
  });
  void Promise.all([media, worklet, context.resume()]).then(() => {
    if (canceled || !stream) return;
    node = new AudioWorkletNode(context, "orquester-pcm", { channelCount: 1, numberOfOutputs: 0 });
    node.port.onmessage = ({ data }: MessageEvent<Int16Array<ArrayBuffer> | number | "stopped">) => {
      if (canceled) return;
      if (data === "stopped") return finish();
      if (typeof data === "number") return events.level(data, Math.floor(samples / SPEECH_RATE));
      const pcm = samples + data.length <= maxSamples ? data : data.subarray(0, maxSamples - samples);
      samples += pcm.length;
      if (pcm.length) events.frame(pcm);
      if (samples >= maxSamples) finish();
    };
    node.onprocessorerror = failed;
    stream.getAudioTracks()[0].onended = stop;
    context.createMediaStreamSource(stream).connect(node);
    node.port.postMessage("start");
    timer = setTimeout(stop, limitSeconds * 1000);
    events.started();
  }).catch(failed);
  return { close, stop };
}
