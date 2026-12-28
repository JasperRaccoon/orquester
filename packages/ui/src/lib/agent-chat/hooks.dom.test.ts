/** The chat view's chrome must not re-render on every streamed delta. */
import assert from "node:assert/strict";
import { after, before, it } from "node:test";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { JSDOM } from "jsdom";

import type { AgentChatStreamFrame } from "@orquester/api/agent-chat";

import { OrquesterProvider, type OrquesterProviderProps } from "../../context/orquester-context";
import { useAgentChatThreadChrome, type AgentChatThreadChrome } from "./hooks";
import { ensureThreadStore } from "./store";
import { ev, foldTurn, head, message, snapshot } from "./test-helpers";
import type { AgentChatTransport } from "./transport";

const globals = ["window", "document"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();
let dom: JSDOM;

before(() => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/" });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, {
      value: (dom.window as unknown as Record<string, unknown>)[name],
      configurable: true,
      writable: true
    });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
  dom.window.close();
});

it("a streamed delta re-renders none of the chrome, a title change does", async () => {
  const sessionId = "chrome";
  let push!: (frame: AgentChatStreamFrame) => void;
  const transport = {
    stream(_sessionId: string, _options: unknown, handlers: { onFrames: (frames: AgentChatStreamFrame[]) => void }) {
      push = (frame) => handlers.onFrames([frame]);
      return { lastSeq: 0, hostInstanceId: null, retry() {}, close() {} };
    }
  } as unknown as AgentChatTransport;
  let renders = 0;
  let chrome: AgentChatThreadChrome | undefined;
  function Chrome() {
    renders += 1;
    chrome = useAgentChatThreadChrome(sessionId).slice;
    return null;
  }
  const context = { useTitlebar: false, api: { agentChat: transport } } as unknown as OrquesterProviderProps;
  const root = createRoot(document.createElement("div"));
  try {
    await act(async () =>
      root.render(createElement(OrquesterProvider, { ...context, children: createElement(Chrome) }))
    );
    await act(async () =>
      push({
        kind: "snapshot",
        thread: snapshot({
          seq: 5,
          head: head({ id: sessionId, session: { status: "running", activeTurnId: "t1" } }),
          turns: [{ ...foldTurn("t1", "u1"), state: "running", completedAt: null, assistantMessageId: "a1" }],
          items: [
            message("user", "go", { id: "u1" }),
            message("assistant", "Half", { id: "a1", turnId: "t1", streaming: true })
          ]
        })
      })
    );
    const store = ensureThreadStore(sessionId, { transport });
    const text = () =>
      store.getState().slice.entries.map((item) => (item.kind === "message" ? item.text : "")).join("|");
    const before = renders;

    await act(async () =>
      push({
        kind: "event",
        seq: 6,
        event: ev(
          "thread.message-sent",
          { messageId: "a1", role: "assistant", text: " an answer", streaming: true, turnId: "t1" },
          { seq: 6, threadId: sessionId }
        )
      })
    );
    assert.equal(text(), "go|Half an answer");
    assert.equal(renders, before);

    await act(async () =>
      push({
        kind: "event",
        seq: 7,
        event: ev("thread.meta-updated", { title: "Renamed" }, { seq: 7, threadId: sessionId })
      })
    );
    assert.equal(chrome?.head?.title, "Renamed");
    assert.ok(renders > before);
  } finally {
    await act(async () => root.unmount());
  }
});
