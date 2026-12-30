import assert from "node:assert/strict";
import { afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { installDom, layoutStubs } from "../../../testing/dom";
import type { AttachmentRef } from "@orquester/api/agent-chat";
import type { ApiClient } from "../../../lib/api-client";
import { DEFAULT_VOICE } from "../../../lib/voice/preferences";
import { NO_PENDING_REQUESTS } from "./composer-pending-send";

const pending = (): Promise<never> => new Promise(() => {});

let act: typeof import("react").act;
let root: Root;
/** The voice server's end of the open dictation. */
let speech: { onmessage(event: { data: string }): void };
/** Answers once a dictation of this composer is recording. */
let recording: Promise<void>;
/** The composer of `sessionId` on the page, its uploads waiting on `transport.upload`. */
let mount: (sessionId: string, transport?: Record<string, unknown>) => Promise<HTMLElement>;

let started = (): void => {};
const dom = installDom({ pretendToBeVisual: true }, {
  ...layoutStubs(),
  isSecureContext: true,
  AudioWorkletNode: class {
    port = {
      close() {},
      onmessage(_event: { data: unknown }) {},
      postMessage(message: string) {
        if (message === "start") started();
        else this.onmessage({ data: "stopped" });
      }
    };
    disconnect() {}
  },
  AudioWorkletProcessor: class {},
  registerProcessor: () => {},
  AudioContext: class {
    audioWorklet = { addModule: async () => {} };
    async resume() {}
    async close() {}
    createMediaStreamSource() {
      return { connect() {} };
    }
  },
  WebSocket: class {
    constructor() {
      speech = this;
    }
    onmessage(_event: { data: string }) {}
    send() {}
    close() {}
  }
});
// jsdom lays nothing out; the composer reads its shell's boxes as "this tab is showing".
dom.window.Element.prototype.getClientRects = () => [{}] as unknown as DOMRectList;
dom.window.HTMLCanvasElement.prototype.getContext = () => null;
const tracks = () => [{ stop() {} }];
const getUserMedia = async () => ({ getTracks: tracks, getAudioTracks: tracks });
Object.assign(dom.window.navigator, { mediaDevices: { getUserMedia } });

before(async () => {
  ({ act } = await import("react"));
  const { createRoot } = await import("react-dom/client");
  const { OrquesterProvider } = await import("../../../context/orquester-context");
  const { ensureThreadStore } = await import("../../../lib/agent-chat/store");
  const { useAppStore } = await import("../../../store/app");
  const { ChatComposer } = await import("./ChatComposer");
  const endpoint = "http://localhost";
  const chatPrefs = useAppStore.getState().chatPrefs;
  useAppStore.setState({
    chatPrefs: { ...chatPrefs, voice: { ...DEFAULT_VOICE, destination: JSON.stringify([endpoint, DEFAULT_VOICE.model]) } }
  });

  mount = async (sessionId, extra = {}) => {
    recording = new Promise((resolve) => (started = resolve));
    const agentChat = {
      stream: () => ({ lastSeq: 0, hostInstanceId: null, retry: () => {}, close: () => {} }),
      command: pending,
      providers: async () => ({ providers: [], hostInstanceId: "h" }),
      ...extra
    };
    const api = { agentChat, connection: { id: "local", endpoint }, speechSocketUrl: () => "ws://localhost" } as unknown as ApiClient;
    const actions = ensureThreadStore(sessionId, { transport: agentChat as never }).getState().actions;
    const page = document.createElement("div");
    document.body.replaceChildren(page);
    root = createRoot(page);
    const composer = createElement(ChatComposer, {
      sessionId,
      provider: null,
      modelSelection: null,
      runtimeMode: "full-access",
      interactionMode: "default",
      showPlanModeToggle: false,
      accountLabel: null,
      isTurnActive: false,
      hasPendingRequest: false,
      pendingRequests: NO_PENDING_REQUESTS,
      queue: [],
      activePlan: null,
      actionableProposedPlan: null,
      reverting: false,
      rewindTargets: [],
      onRewind: () => {},
      actions,
      onHeightChange: () => {}
    });
    await act(async () =>
      root.render(createElement(OrquesterProvider, { runtime: "web", api, useTitlebar: false, children: composer }))
    );
    return page;
  };
});

afterEach(async () => {
  const { resetDictations } = await import("../../../lib/voice/dictation");
  await act(async () => {
    root.unmount();
    resetDictations();
  });
});

/** Pastes into the composer; answers whether the composer took the paste over. */
async function paste(page: HTMLElement, data: { files?: File[]; text?: string }): Promise<boolean> {
  const event = new dom.window.Event("paste", { bubbles: true, cancelable: true });
  Object.assign(event, { clipboardData: { files: data.files ?? [], getData: () => data.text ?? "" } });
  await act(async () => void page.querySelector("textarea")!.dispatchEvent(event));
  return event.defaultPrevented;
}

it("an uploading file's chip fills as its bytes go up", async () => {
  let report: ((sent: number, total: number) => void) | undefined;
  const page = await mount("upload", {
    upload(_session: string, _file: Blob, _meta: unknown, onProgress?: typeof report) {
      report = onProgress;
      return pending();
    }
  });
  await paste(page, { files: [new File(["x"], "notes.zip", { type: "application/zip" })] });
  const fill = () => page.querySelector<HTMLElement>('[data-attachment-chip] [style*="width"]')?.style.width;
  assert.equal(fill(), "0%");
  await act(async () => report?.(40, 100));
  assert.equal(fill(), "40%");
});

it("paste-as-text holds for its own paste only, whatever that one carried", async () => {
  const page = await mount("paste", { upload: pending });
  const long = "x".repeat(40_000);
  const key = (init: KeyboardEventInit): Promise<void> =>
    act(async () => void page.querySelector("textarea")!.dispatchEvent(new dom.window.KeyboardEvent("keydown", { bubbles: true, ...init })));
  const asText = { key: "V", ctrlKey: true, shiftKey: true };

  await key(asText);
  assert.equal(await paste(page, { text: long }), false, "kept in the message");

  await key(asText);
  await paste(page, { files: [new File(["x"], "shot.zip", { type: "application/zip" })] });
  assert.equal(await paste(page, { text: long }), true, "attached after a paste of files");

  // The chord over an empty clipboard: no paste followed it.
  await key(asText);
  await key({ key: "v", ctrlKey: true });
  assert.equal(await paste(page, { text: long }), true, "attached after a chord that pasted nothing");
});

it("a message sent from another surface leaves a running dictation alone", async () => {
  const page = await mount("dictation");
  const { composerHandle } = await import("./composer-bridge");
  await act(async () => {
    page.querySelector<HTMLElement>('[aria-label="Dictate message"]')!.click();
    await recording;
  });
  const stop = () => page.querySelector('[aria-label="Stop dictation"]');
  assert.ok(stop(), "dictating");
  await act(async () => {
    assert.equal(composerHandle("dictation")!.sendText("/goal pause"), true);
  });
  assert.ok(stop(), "still dictating");
});

it("a dictation sent during an upload says it waits for the file, however far the bytes got", async () => {
  let report: ((sent: number, total: number) => void) | undefined;
  const page = await mount("dictation-upload", {
    upload(_session: string, _file: Blob, _meta: unknown, onProgress?: typeof report) {
      report = onProgress;
      return pending();
    }
  });
  await paste(page, { files: [new File(["x"], "notes.zip", { type: "application/zip" })] });
  await act(async () => {
    page.querySelector<HTMLElement>('[aria-label="Dictate message"]')!.click();
    await recording;
  });
  const receive = (event: object) => act(async () => speech.onmessage({ data: JSON.stringify(event) }));
  await receive({ type: "ready" });
  await act(async () => {
    page.querySelector("form")!.dispatchEvent(new dom.window.Event("submit", { bubbles: true, cancelable: true }));
  });
  await act(async () => report?.(40, 100));
  await receive({ type: "result", text: "hola" });
  assert.equal(page.querySelector("textarea")!.value, "hola");
  assert.match(page.textContent ?? "", /Waiting for attachments/);
});

const uploaded = (name: string): AttachmentRef => ({ type: "file", id: name, name, mimeType: "application/zip", sizeBytes: 1, path: `/up/${name}` });
const submit = (page: HTMLElement): Promise<void> =>
  act(async () => void page.querySelector("form")!.dispatchEvent(new dom.window.Event("submit", { bubbles: true, cancelable: true })));

it("a file still uploading when its chat is left is in the message on the way back", async () => {
  const uploads: ((ref: AttachmentRef) => void)[] = [];
  const upload = () => new Promise<AttachmentRef>((resolve) => uploads.push(resolve));
  const page = await mount("leave-upload", { upload });
  const names = ["a.zip", "b.zip"];
  await paste(page, { files: names.map((name) => new File(["x"], name, { type: "application/zip" })) });
  await act(async () => root.unmount());
  await act(async () => uploads[0]!(uploaded("a.zip")));

  const back = await mount("leave-upload", { upload });
  assert.equal(back.querySelector("textarea")!.value, "/up/a.zip");
  assert.equal(back.querySelectorAll("[data-attachment-chip]").length, 2);
  await act(async () => uploads[1]!(uploaded("b.zip")));
  assert.match(back.querySelector("textarea")!.value, /b\.zip/);
});

it("a Send made while a file uploads goes out once it is up", async () => {
  let finish!: (ref: AttachmentRef) => void;
  const sent: string[] = [];
  const page = await mount("send-upload", {
    upload: () => new Promise<AttachmentRef>((resolve) => (finish = resolve)),
    command: (_session: string, name: string, payload: { input?: string }) => {
      sent.push(`${name}: ${payload.input}`);
      return pending();
    }
  });
  await paste(page, { files: [new File(["x"], "a.zip", { type: "application/zip" })] });
  await submit(page);
  assert.deepEqual(sent, []);
  await act(async () => finish(uploaded("a.zip")));
  assert.deepEqual(sent, ["turn: /up/a.zip"]);
  assert.equal(page.querySelector("textarea")!.value, "");
});

it("an audio file asks whether to transcribe or attach it, and Attach attaches it", async () => {
  const attached: string[] = [];
  const page = await mount("audio", {
    upload: (_session: string, _file: Blob, meta: { name: string }) => {
      attached.push(meta.name);
      return pending();
    }
  });
  await paste(page, { files: [new File(["x"], "PTT-1.ogg", { type: "audio/ogg" }), new File(["x"], "a.zip", { type: "application/zip" })] });
  assert.deepEqual(attached, ["a.zip"]);
  const button = (label: string) => [...page.querySelectorAll("button")].find((entry) => entry.textContent === label);
  assert.ok(button("Transcribe"));
  await act(async () => button("Attach as file")!.click());
  assert.deepEqual(attached, ["a.zip", "PTT-1.ogg"]);
  assert.equal(button("Transcribe"), undefined);
});
