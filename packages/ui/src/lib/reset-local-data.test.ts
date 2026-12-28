import assert from "node:assert/strict";
import { it } from "node:test";

import { JSDOM } from "jsdom";

import { outboxQueue, writeOutboxQueue } from "../components/agent-chat/composer/composer-outbox";
import { readPersistedDrafts, writePersistedDrafts } from "./agent-chat/composer.logic";
import { resetLocalData } from "./reset-local-data";

it("a reset forgets preferences and sign-in, and keeps unsent drafts and queued messages", () => {
  const { window } = new JSDOM("", { url: "https://orq.example.com/" });
  for (const name of ["localStorage", "sessionStorage"] as const) {
    Object.defineProperty(globalThis, name, { value: window[name], configurable: true });
  }
  localStorage.setItem("orquester:theme", "a payload that breaks the app");
  localStorage.setItem("orquester.session:https://orq.example.com", "token");
  sessionStorage.setItem("orquester:view", "x");
  writePersistedDrafts({ "chat-1": { text: "half-written", attachments: [], context: [] } });
  writeOutboxQueue("chat-1", [
    {
      id: "q-1",
      commandId: "cmd-1",
      text: "queued behind the turn",
      attachments: [],
      context: [],
      interactionMode: "default",
      queuedAfterToolActivityId: null,
      holdUntilUserAction: false,
      queuedAt: "2026-12-01T00:00:00.000Z"
    }
  ]);

  resetLocalData();

  assert.deepEqual([localStorage.length, sessionStorage.length], [1, 1]);
  assert.equal(readPersistedDrafts()["chat-1"]?.text, "half-written");
  assert.deepEqual(outboxQueue("chat-1").map((message) => message.text), ["queued behind the turn"]);
});
