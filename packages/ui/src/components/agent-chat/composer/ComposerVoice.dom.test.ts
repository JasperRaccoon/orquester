import assert from "node:assert/strict";
import test from "node:test";
import { JSDOM } from "jsdom";
import { act, createElement } from "react";
import type { ApiClient } from "../../../lib/api-client";
import { DEFAULT_VOICE } from "../../../lib/voice/preferences";

test("replacing the API client during dictation and transcription preserves audio and the send intent", async t => {
  const dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/" });
  const global = (name: string, value: unknown) => {
    const saved = Object.getOwnPropertyDescriptor(globalThis, name);
    Object.defineProperty(globalThis, name, { value, writable: true, configurable: true });
    t.after(() => {
      if (saved) Object.defineProperty(globalThis, name, saved);
      else Reflect.deleteProperty(globalThis, name);
    });
  };
  global("window", dom.window);
  global("document", dom.window.document);
  global("IS_REACT_ACT_ENVIRONMENT", true);
  Object.assign(dom.window, { isSecureContext: true });
  const track = { stop() {} };
  const tracks = () => [track];
  global("navigator", { userAgent: dom.window.navigator.userAgent, mediaDevices: { getUserMedia: async () => ({ getTracks: tracks, getAudioTracks: tracks }) } });
  global("AudioContext", class {
    audioWorklet = { addModule: async () => {} };
    async resume() {}
    async close() {}
    createMediaStreamSource() { return { connect() {} }; }
  });
  // Node loads the worklet module itself where Vite would return its URL.
  global("AudioWorkletProcessor", class {});
  global("registerProcessor", () => {});
  let started!: () => void;
  const recording = new Promise<void>(resolve => { started = resolve; });
  let frame!: (data: Int16Array | "stopped") => void;
  global("AudioWorkletNode", class {
    constructor() { frame = data => this.port.onmessage({ data }); }
    port = {
      close() {},
      onmessage(_event: unknown) {},
      postMessage(message: string) { if (message === "start") started(); else frame("stopped"); }
    };
    disconnect() {}
  });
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
  global("WebSocket", Socket);
  const { createRoot } = await import("react-dom/client");
  const { OrquesterProvider } = await import("../../../context/orquester-context");
  const { useAppStore } = await import("../../../store/app");
  const { useComposerVoice } = await import("./ComposerVoice");
  const endpoint = "http://localhost";
  const chatPrefs = useAppStore.getState().chatPrefs;
  useAppStore.setState({ chatPrefs: { ...chatPrefs, voice: { ...DEFAULT_VOICE, destination: JSON.stringify([endpoint, DEFAULT_VOICE.model]) } } });
  const accepted: unknown[] = [];
  const draft = {};
  const shell = { current: { getClientRects: () => [{ width: 1 }] } as unknown as HTMLElement };
  let voice!: ReturnType<typeof useComposerVoice>;
  function Composer() {
    voice = useComposerVoice({
      sessionId: "chat", active: true, disabled: false, shell, draft, sendTarget: () => "same",
      submit: assert.fail, accept: (...args) => accepted.push(args)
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
    dom.window.close();
  }
});
