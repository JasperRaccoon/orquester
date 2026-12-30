import assert from "node:assert/strict";
import test from "node:test";
import { act, createElement } from "react";
import { installDom } from "../../../testing/dom";
import type { ApiClient } from "../../../lib/api-client";
import { DEFAULT_VOICE } from "../../../lib/voice/preferences";

test("replacing the API client during dictation and transcription preserves audio and the send intent", async () => {
  let started!: () => void;
  const recording = new Promise<void>(resolve => { started = resolve; });
  let frame!: (data: Int16Array | "stopped") => void;
  class Socket {
    static current: Socket;
    constructor() { Socket.current = this; }
    onopen!: () => void;
    onmessage!: (event: { data: string }) => void;
    closed = false;
    audio: number[] = [];
    send(data: Int16Array | string) { if (typeof data !== "string") this.audio.push(...data); }
    close() { this.closed = true; }
    receive(event: object) { this.onmessage({ data: JSON.stringify(event) }); }
  }
  const dom = installDom({}, {
    isSecureContext: true,
    AudioContext: class {
      audioWorklet = { addModule: async () => {} };
      async resume() {}
      async close() {}
      createMediaStreamSource() { return { connect() {} }; }
    },
    // Node loads the worklet module itself where Vite would return its URL.
    AudioWorkletProcessor: class {},
    registerProcessor: () => {},
    AudioWorkletNode: class {
      constructor() { frame = data => this.port.onmessage({ data }); }
      port = {
        close() {},
        onmessage(_event: unknown) {},
        postMessage(message: string) { if (message === "start") started(); else frame("stopped"); }
      };
      disconnect() {}
    },
    WebSocket: Socket
  });
  const tracks = () => [{ stop() {} }];
  Object.assign(dom.window.navigator, { mediaDevices: { getUserMedia: async () => ({ getTracks: tracks, getAudioTracks: tracks }) } });
  const { createRoot } = await import("react-dom/client");
  const { OrquesterProvider } = await import("../../../context/orquester-context");
  const { useAppStore } = await import("../../../store/app");
  const { useComposerVoice } = await import("./ComposerVoice");
  const endpoint = "http://localhost";
  const chatPrefs = useAppStore.getState().chatPrefs;
  useAppStore.setState({ chatPrefs: { ...chatPrefs, voice: { ...DEFAULT_VOICE, destination: JSON.stringify([endpoint, DEFAULT_VOICE.model]) } } });
  const accepted: unknown[] = [];
  const shell = { current: { getClientRects: () => [{ width: 1 }] } as unknown as HTMLElement };
  let voice!: ReturnType<typeof useComposerVoice>;
  function Composer() {
    voice = useComposerVoice({
      sessionId: "chat", active: true, disabled: false, shell, sendTarget: () => "same",
      submit: assert.fail, attach: () => assert.fail(), notify: assert.fail,
      composing: () => false, caret: () => ({ text: "", at: 0 }),
      accept: (text, { send }) => accepted.push([text, send])
    });
    return null;
  }
  const root = createRoot(document.createElement("div"));
  const reconnect = () => act(() => {
    const api = { connection: { id: "local", endpoint }, speechSocketUrl: () => "ws://localhost" } as unknown as ApiClient;
    root.render(createElement(OrquesterProvider, { runtime: "web", api, useTitlebar: false, children: createElement(Composer) }));
  });
  try {
    reconnect();
    await act(async () => { voice.shortcut(); await recording; });
    const socket = Socket.current;
    socket.onopen();
    socket.receive({ type: "ready" });
    frame(new Int16Array([1]));
    reconnect();
    assert.equal(socket.closed, false);
    frame(new Int16Array([2]));
    act(() => voice.submit("foreground"));
    reconnect();
    assert.deepEqual(socket.audio, [1, 2]);
    act(() => socket.receive({ type: "result", text: "hola" }));
    assert.deepEqual(accepted, [["hola", "foreground"]]);
  } finally {
    act(() => root.unmount());
    useAppStore.setState({ chatPrefs });
  }
});
