import assert from "node:assert/strict";
import { afterEach, before, beforeEach, mock, test } from "node:test";
import type { ComposerDraftRecord, PutComposerDraftRequest } from "@orquester/api";
import { installDom, settle } from "../../testing/dom";
import type { ComposerDraft } from "./composer.logic";

installDom();

let sync: typeof import("./draft-sync");
let updateThreadDraft: typeof import("./store").updateThreadDraft;
let readPersistedDrafts: typeof import("./composer.logic").readPersistedDrafts;
let registerComposerHandle: typeof import("../../components/agent-chat/composer/composer-bridge").registerComposerHandle;

/** The daemon as `composer-drafts.ts` there behaves, and another device writing to it. */
class Daemon {
  drafts = new Map<string, ComposerDraftRecord>();
  revision = 100;
  puts: PutComposerDraftRequest[] = [];
  down = false;
  /** Runs once a write arrived, before it is judged. */
  onPut = (): void => {};
  async listComposerDrafts() {
    return { drafts: [...this.drafts.values()] };
  }
  async putComposerDraft(sessionId: string, request: PutComposerDraftRequest) {
    if (this.down) throw new Error("offline");
    this.puts.push(request);
    this.onPut();
    const current = this.drafts.get(sessionId);
    if (request.base !== (current?.revision ?? 0)) {
      throw Object.assign(new Error("conflict"), { status: 409, body: { code: "COMPOSER_DRAFT_CONFLICT", current } });
    }
    const { base: _base, ...content } = request;
    return this.write(sessionId, content);
  }
  write(sessionId: string, content: Partial<ComposerDraftRecord>) {
    const record: ComposerDraftRecord = { sessionId, revision: ++this.revision, text: "", attachments: [], quotes: [], updatedAt: "", clientId: "phone", ...content };
    this.drafts.set(sessionId, record);
    sync.applyComposerDraftEvent({ payload: record });
    return record;
  }
}

let daemon: Daemon;
let chats = 0;
let chat: string;
const text = (value: string): ComposerDraft => ({ text: value, attachments: [] });
const type = (value: string) => updateThreadDraft(chat, () => text(value));
const here = () => readPersistedDrafts()[chat]?.text ?? "";
const there = () => daemon.drafts.get(chat)?.text;
const pass = async () => {
  await settle();
  mock.timers.tick(1000);
  await settle();
};

before(async () => {
  sync = await import("./draft-sync");
  ({ updateThreadDraft } = await import("./store"));
  ({ readPersistedDrafts } = await import("./composer.logic"));
  ({ registerComposerHandle } = await import("../../components/agent-chat/composer/composer-bridge"));
});
beforeEach(async () => {
  mock.timers.enable({ apis: ["setTimeout"] });
  chat = `chat-${++chats}`;
  daemon = new Daemon();
  await sync.connectDraftSync(daemon, (id) => id === chat);
});
afterEach(() => {
  sync.stopDraftSync();
  mock.timers.reset();
});

test("a draft goes to the daemon as it is typed, and another device's shows here", async () => {
  type("fix");
  type("fix the");
  await pass();
  assert.equal(there(), "fix the");
  assert.equal(daemon.puts.length, 1);
  daemon.write(chat, { text: "fix the login" });
  assert.equal(here(), "fix the login");
  await pass();
  assert.equal(daemon.puts.length, 1, "what came from there does not go back");
});

test("a draft sent on another device leaves this one, and one sent here leaves the daemon at once", async () => {
  type("hola");
  await pass();
  daemon.write(chat, {});
  assert.equal(here(), "");
  type("again");
  await pass();
  type("");
  await settle();
  assert.equal(there(), "");
});

test("two devices writing at once keep both", async () => {
  type("one two");
  await pass();
  type("one two three");
  // The phone's write reaches the daemon first, and its event is still on the way when this one is refused.
  daemon.onPut = () => {
    daemon.onPut = () => {};
    const current = daemon.drafts.get(chat)!;
    daemon.drafts.set(chat, { ...current, revision: ++daemon.revision, text: "zero one two", clientId: "phone" });
  };
  await pass();
  await pass();
  assert.equal(here(), "zero one two three");
  assert.equal(there(), "zero one two three");
});

test("what was typed while a write was out follows it", async () => {
  type("a");
  daemon.onPut = () => {
    daemon.onPut = () => {};
    type("ab");
  };
  await pass();
  await pass();
  assert.equal(there(), "ab");
  assert.equal(here(), "ab");
});

test("a draft written offline is merged with the daemon's on reconnect", async () => {
  type("base");
  await pass();
  daemon.down = true;
  type("base here");
  await pass();
  sync.stopDraftSync();
  daemon.write(chat, { text: "there base" });
  assert.equal(here(), "base here");
  daemon.down = false;
  await sync.connectDraftSync(daemon, (id) => id === chat);
  await pass();
  assert.equal(here(), "there base here");
  assert.equal(there(), "there base here");
});

test("a write whose connection died is sent again, though nothing reconnects", async () => {
  daemon.down = true;
  type("on the train");
  await pass();
  assert.equal(there(), undefined);
  daemon.down = false;
  await pass();
  await pass();
  assert.equal(there(), "on the train");
});

test("drafts of another daemon's chats are not written to this one", async () => {
  updateThreadDraft("elsewhere", () => text("private"));
  sync.stopDraftSync();
  await sync.connectDraftSync(daemon, (id) => id === chat);
  await pass();
  assert.deepEqual(daemon.puts, []);
});

test("an open composer shows the other device's draft, but not in the middle of a composed word", async () => {
  let composing = true;
  const shown: string[] = [];
  const unregister = registerComposerHandle(chat, {
    sync: { composing: () => composing, flush: () => {}, replace: (draft: ComposerDraft) => shown.push(draft.text) }
  } as never);
  daemon.write(chat, { text: "from the phone" });
  assert.deepEqual(shown, []);
  composing = false;
  mock.timers.tick(1000);
  assert.deepEqual(shown, ["from the phone"]);
  unregister();
});
