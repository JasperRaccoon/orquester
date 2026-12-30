import assert from "node:assert/strict";
import { afterEach, beforeEach, mock, test } from "node:test";
import { installDom, layoutStubs, settle } from "../../testing/dom";
import { DEFAULT_VOICE, type VoicePreferences } from "./preferences";

/** The microphone's side: what the page hears next, and whether it is on. */
let hear: (seconds: number) => void = () => {};
let listening = false;

class Socket {
  static all: Socket[] = [];
  static get latest(): Socket { return Socket.all.at(-1)!; }
  onopen = (): void => {};
  onclose = (): void => {};
  onmessage = (_event: { data: string }): void => {};
  samples = 0;
  unheard = 0;
  finished = false;
  constructor() { Socket.all.push(this); }
  send(data: string | Int16Array): void {
    if (typeof data !== "string") {
      this.samples += data.length;
      this.unheard++;
    } else if (data.includes("finish")) this.finished = true;
  }
  close(): void {}
  receive(event: object): void { this.onmessage({ data: JSON.stringify(event) }); }
  /** The recognizer hears all it is sent. */
  ready(): void {
    this.onopen();
    this.receive({ type: "ready" });
    while (this.unheard-- > 0) this.receive({ type: "ack" });
  }
}

const tracks = () => [{ stop: () => { listening = false; } }];
const dom = installDom({}, {
  ...layoutStubs(),
  isSecureContext: true,
  WebSocket: Socket,
  AudioWorkletProcessor: class {},
  registerProcessor: () => {},
  AudioWorkletNode: class {
    port = {
      close() {},
      onmessage(_event: { data: unknown }) {},
      postMessage(message: string) {
        if (message === "stop") return this.onmessage({ data: "stopped" });
        listening = true;
        hear = (seconds) => this.onmessage({ data: new Int16Array(seconds * 16_000) });
      }
    };
    disconnect() {}
  },
  AudioContext: class {
    audioWorklet = { addModule: async () => {} };
    async resume() {}
    async close() {}
    createMediaStreamSource() { return { connect() {} }; }
  },
  OfflineAudioContext: class {
    /** Each byte of a test file is a second. */
    async decodeAudioData(bytes: ArrayBuffer) {
      return { numberOfChannels: 1, getChannelData: () => new Float32Array(bytes.byteLength * 16_000) };
    }
  }
});
Object.assign(dom.window.navigator, { mediaDevices: { getUserMedia: async () => ({ getTracks: tracks, getAudioTracks: tracks }) } });

const voice = await import("./dictation");
const { updateThreadDraft } = await import("../agent-chat/store");
const { readPersistedDrafts } = await import("../agent-chat/composer.logic");

let prefs: VoicePreferences;
let chat = "";
let chats = 0;
const written = (sessionId = chat): string => readPersistedDrafts()[sessionId]?.text ?? "";
const phases = () => voice.dictations().map(({ phase }) => phase);
/** Several turns: the microphone's permission, its worklet's module and a file's bytes come in their own. */
const until = async (done: () => boolean): Promise<void> => {
  for (let turn = 0; turn < 500 && !done(); turn++) await settle();
  assert.ok(done());
};
async function record(sessionId = chat): Promise<string> {
  const { id } = voice.startRecording("server", sessionId);
  await until(() => voice.dictations().find((entry) => entry.id === id)?.phase === "recording");
  return id;
}

/** The chat's composer, on screen. */
function composer() {
  const state = { text: "", accepted: [] as [string, string | undefined][] };
  voice.registerVoiceReceiver(chat, {
    composing: () => false,
    visible: () => true,
    sendTarget: () => state.text,
    accept(text, { send }) {
      state.accepted.push([text, send]);
      state.text += text;
    },
    caret: () => ({ text: state.text, at: state.text.length })
  });
  return state;
}

beforeEach(() => {
  mock.timers.enable({ apis: ["setTimeout"] });
  Socket.all = [];
  chat = `chat-${++chats}`;
  prefs = { ...DEFAULT_VOICE };
  voice.provideSpeechHost({ id: "server", url: () => "ws://localhost", prefs: () => prefs, agreed: () => true, agree() {} });
});
afterEach(() => {
  voice.resetDictations();
  mock.timers.reset();
});

test("leaving the chat neither stops a recording nor its transcription, which waits in the draft", async () => {
  updateThreadDraft(chat, () => ({ text: "Look at this. Thanks", attachments: [] }));
  const close = voice.registerVoiceReceiver(chat, {
    composing: () => false, visible: () => true, sendTarget: () => "", accept: assert.fail,
    caret: () => ({ text: "Look at this. Thanks", at: 14 })
  });
  const id = await record();
  hear(5);
  close();
  hear(5);
  assert.equal(listening, true);
  voice.stopRecording(id);
  Socket.latest.ready();
  assert.equal(Socket.latest.samples, 10 * 16_000);
  Socket.latest.receive({ type: "result", text: "It fails." });
  assert.equal(written(), "Look at this. It fails. Thanks");
  assert.deepEqual(phases(), ["done"]);
});

test("a Send made while transcribing goes out with the text, unless the message changed since", async () => {
  const open = composer();
  for (const edited of [false, true]) {
    open.text = "";
    voice.stopRecording(await record());
    assert.equal(voice.sendWhenTranscribed(chat, "foreground"), true);
    if (edited) open.text = "wait, ";
    Socket.latest.ready();
    Socket.latest.receive({ type: "result", text: "go" });
  }
  assert.deepEqual(open.accepted, [["go", "foreground"], ["go", undefined]]);
  assert.deepEqual(voice.dictations().map(({ unsent }) => unsent), [true]);
});

test("a discarded dictation can be taken back for a moment", async () => {
  const open = composer();
  const id = await record();
  hear(60);
  voice.discardDictation(id);
  assert.equal(listening, false);
  voice.transcribeAgain(id);
  Socket.latest.ready();
  Socket.latest.receive({ type: "result", text: "saved" });
  assert.deepEqual(open.accepted, [["saved", undefined]]);

  const other = await record();
  hear(60);
  voice.discardDictation(other);
  mock.timers.tick(60_000);
  assert.deepEqual(phases(), []);
});

test("a dictation the connection failed goes on by itself once it is back", async () => {
  const open = composer();
  const id = await record();
  hear(2);
  voice.stopRecording(id);
  for (let i = 0; i < 4; i++) {
    Socket.latest.onclose();
    mock.timers.tick(5000);
  }
  assert.deepEqual(phases(), ["error"]);
  dom.window.dispatchEvent(new dom.window.Event("online"));
  Socket.latest.ready();
  Socket.latest.receive({ type: "result", text: "back" });
  assert.deepEqual(open.accepted, [["back", undefined]]);
});

test("a recognizer that fails while the user speaks does not stop the recording", async () => {
  const open = composer();
  const id = await record();
  Socket.latest.onopen();
  Socket.latest.receive({ type: "error", message: "The model crashed" });
  hear(3);
  assert.deepEqual([listening, ...phases()], [true, "recording"]);
  voice.stopRecording(id);
  Socket.latest.ready();
  assert.equal(Socket.latest.samples, 3 * 16_000);
  Socket.latest.receive({ type: "result", text: "all of it" });
  assert.deepEqual(open.accepted, [["all of it", undefined]]);
});

test("audio files wait for the user's choice, are transcribed in order, and give way to the microphone", async () => {
  const open = composer();
  const files = ["one", "two two"].map((name) => new File([name], `${name}.ogg`));
  voice.takeAudioFiles("server", chat, files, false);
  await settle();
  assert.deepEqual([Socket.all.length, ...phases()], [0, "choosing"]);
  voice.transcribeAudio(voice.dictations()[0]!.id);
  await until(() => Socket.all.length === 1);
  assert.deepEqual(phases(), ["transcribing", "transcribing"]);

  // The first file is being heard when the user speaks.
  voice.stopRecording(await record());
  const texts: Record<number, string> = { 0: "spoken", [3 * 16_000]: "first", [7 * 16_000]: "second" };
  for (const heard of [2, 3, 4]) {
    await until(() => Socket.all.length === heard);
    Socket.latest.ready();
    Socket.latest.receive({ type: "result", text: texts[Socket.latest.samples] });
  }
  assert.deepEqual(open.accepted.map(([text]) => text), ["spoken", "first", "second"]);
});

test("a new recording ends the one of another chat, whose text still arrives there", async () => {
  await record("elsewhere");
  hear(4);
  const id = await record();
  hear(1);
  const [first] = Socket.all;
  assert.equal(first!.finished, false);
  first!.ready();
  assert.equal(first!.finished, true);
  first!.receive({ type: "result", text: "there" });
  voice.stopRecording(id);
  Socket.latest.ready();
  Socket.latest.receive({ type: "result", text: "here" });
  assert.deepEqual([written("elsewhere"), written()], ["there", "here"]);
});
