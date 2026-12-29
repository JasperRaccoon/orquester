/** Escape anywhere on the visible chat tab, as the mounted chat view hears it. */

import assert from "node:assert/strict";
import { before, it, mock } from "node:test";
import { createElement } from "react";
import type { AgentChatStreamFrame } from "@orquester/api/agent-chat";

import type { OrquesterProviderProps } from "../../context/orquester-context";
import { setActiveChatTab } from "../../lib/agent-chat-active-tab";
import { foldTurn, head, message, snapshot } from "../../lib/agent-chat/test-helpers";
import { installDom, key, layoutStubs, settle } from "../../testing/dom";
import type { AgentChatViewProps } from "./contracts";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let OrquesterProvider: typeof import("../../context/orquester-context").OrquesterProvider;
let AgentChatView: typeof import("./AgentChatView").AgentChatView;

installDom({ pretendToBeVisual: true }, layoutStubs());

before(async () => {
  // jsdom has no layout: the timeline scrolls to its end.
  HTMLElement.prototype.scrollTo = () => undefined;
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ OrquesterProvider } = await import("../../context/orquester-context"));
  ({ AgentChatView } = await import("./AgentChatView"));
});

it("an Escape that dismisses an input-method candidate leaves the turn running, the next one stops it", async () => {
  const sessionId = "escape";
  let push!: (frames: AgentChatStreamFrame[]) => void;
  const command = mock.fn(async (_sessionId: string, _name: string) => ({ seq: 6 }));
  const agentChat = {
    stream(_sessionId: string, _options: unknown, handlers: { onFrames: typeof push }) {
      push = handlers.onFrames;
      return { lastSeq: 0, hostInstanceId: null, retry() {}, close() {} };
    },
    providers: async () => ({ hostInstanceId: "h", providers: [] }),
    command
  };
  const context = { runtime: "web", useTitlebar: false, api: { connection: { id: "c1" }, agentChat } } as unknown as OrquesterProviderProps;
  const session = { id: sessionId, refId: "claude", kind: "agent-chat", title: "Chat", cwd: "/repo" } as unknown as AgentChatViewProps["session"];
  const mount = document.body.appendChild(document.createElement("div"));
  const root = createRoot(mount);
  try {
    await act(async () =>
      root.render(createElement(OrquesterProvider, { ...context, children: createElement(AgentChatView, { session, projectPath: "", active: true }) }))
    );
    await act(async () =>
      push([{
        kind: "snapshot",
        thread: snapshot({
          seq: 5,
          head: head({ id: sessionId, session: { status: "running", activeTurnId: "t1" } }),
          turns: [{ ...foldTurn("t1", "u1"), state: "running", completedAt: null }],
          items: [message("user", "go", { id: "u1" })]
        })
      }])
    );
    act(() => setActiveChatTab(sessionId));
    key(document.body, { key: "Escape", keyCode: 229 });
    await settle();
    assert.equal(command.mock.callCount(), 0);
    key(document.body, { key: "Escape" });
    await settle();
    assert.equal(command.mock.callCount(), 1);
    assert.equal(command.mock.calls[0]!.arguments[1], "interrupt");
  } finally {
    await act(async () => root.unmount());
  }
});
