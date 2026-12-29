/** The project overview's past conversations in a DOM: which account a click resumes one under. */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import type { AgentAccount, AgentConversationSummary } from "@orquester/api";
import type { ProviderSnapshot } from "@orquester/api/agent-chat";

import type { ApiClient } from "../../lib/api-client";
import { click, installDom, settle } from "../../testing/dom";

// Loaded once the DOM globals exist: react-dom decides at load time which DOM events it can use.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let RecentConversationsList: typeof import("./ProjectOverview").RecentConversationsList;
let OrquesterProvider: typeof import("../../context/orquester-context").OrquesterProvider;
let useAppStore: typeof import("../../store/app").useAppStore;

installDom();

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ RecentConversationsList } = await import("./ProjectOverview"));
  ({ OrquesterProvider } = await import("../../context/orquester-context"));
  ({ useAppStore } = await import("../../store/app"));
});

const conversation: AgentConversationSummary = { id: "conv-1", agentRefId: "claude", title: "Fix the build", updatedAt: "2026-12-01T10:00:00.000Z", home: "system" };
const account = { id: "acc-kept", agent: "claude", label: "Kept" } as AgentAccount;
const claude = {
  id: "claude",
  refIds: ["claude"],
  installed: true,
  version: null,
  status: "ready",
  auth: { status: "authenticated" },
  checkedAt: "2026-12-01T10:00:00.000Z",
  models: [{ slug: "default", name: "Default", isDefault: true, capabilities: null }],
  slashCommands: [],
  skills: []
} as unknown as ProviderSnapshot;

describe("resuming a past conversation", () => {
  let root: Root;
  let initial: ReturnType<typeof useAppStore.getState>;
  let opened: Parameters<ReturnType<typeof useAppStore.getState>["openTab"]>[0][];

  beforeEach(() => {
    initial = useAppStore.getState();
    opened = [];
    const host = document.createElement("div");
    document.body.replaceChildren(host);
    root = createRoot(host);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    useAppStore.setState(initial, true);
  });

  const resumeWith = async (preferred: string) => {
    useAppStore.setState({
      registry: { ...initial.registry, agents: [{ id: "claude", name: "Claude Code", enabled: true }] as never },
      agentConversationsByProject: { "/w/p": [conversation] },
      agentAccounts: { accounts: [account], defaults: { claude: null, codex: null, grok: null } },
      preferredAccountByAgent: { claude: preferred },
      openTab: async (input) => {
        opened.push(input);
        return undefined;
      }
    });
    await act(async () =>
      root.render(
        createElement(OrquesterProvider, {
          runtime: "web",
          api: { agentChat: { providers: async () => ({ providers: [claude] }) } } as unknown as ApiClient,
          useTitlebar: false,
          children: createElement(RecentConversationsList, { projectPath: "/w/p" })
        })
      )
    );
    await settle();
    await click([...document.querySelectorAll("button")].find((button) => button.textContent?.includes(conversation.title)));
    assert.equal(opened.length, 1);
    return { tab: opened[0]!.accountId, chat: opened[0]!.chat?.accountId };
  };

  it("launches under the remembered account, or under none when that account was deleted", async () => {
    assert.deepEqual(await resumeWith("acc-kept"), { tab: "acc-kept", chat: "acc-kept" });
    opened = [];
    assert.deepEqual(await resumeWith("acc-deleted"), { tab: undefined, chat: undefined });
  });
});
