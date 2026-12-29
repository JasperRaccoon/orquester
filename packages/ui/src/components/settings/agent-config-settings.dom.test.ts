/**
 * Settings → Agent config in a DOM: the per-agent
 * global config editor renders as a Settings page, and its editor opens over
 * Settings, where Escape closes the editor and leaves Settings open.
 */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, describe, it, mock } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { EPHEMERAL_VMS_PLUGIN_ID } from "@orquester/api";
import type { AgentProfileAgentId, AgentProfileSnapshot, ProfileImportScanResponse, ProfileItem, ProfileItemDraft } from "@orquester/api";

import { OrquesterProvider } from "../../context/orquester-context";
import { profileItem } from "../../lib/agent-profile/fixtures.test-helpers";
import type { ApiClient } from "../../lib/api-client";
import { useAppStore } from "../../store/app";
import { openAgentProfileEditor } from "../right-rail/agent-profile/editor-bridge";
import { buttonNamed, click, installDom, matchMediaStub, settle, type } from "../../testing/dom";

// Loaded once the DOM globals exist: react-dom decides at load time which DOM events it can use
// (the editor's text fields need the `input` event).
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let EditorView: typeof import("@uiw/react-codemirror").EditorView;
let SettingsModal: typeof import("./SettingsModal").SettingsModal;

// A desktop viewport: `useIsDesktop` reads `(min-width: 768px)`.
const dom = installDom({ pretendToBeVisual: true }, { matchMedia: matchMediaStub((query) => query === "(min-width: 768px)") });

before(async () => {
  // JSDOM does no layout: the modal scrolls a new page to its top.
  (dom.window.HTMLElement.prototype as unknown as { scrollTo: () => void }).scrollTo = () => undefined;
  // jsdom has no layout: CodeMirror measures its cursor with these.
  Object.assign(dom.window.Range.prototype, { getClientRects: () => [], getBoundingClientRect: () => new dom.window.DOMRect() });
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ EditorView } = await import("@uiw/react-codemirror"));
  ({ SettingsModal } = await import("./SettingsModal"));
});

const mcp: ProfileItem = {
  id: "mcp:jira", kind: "mcp", name: "jira", enabled: true, toggleable: true, editable: true, deletable: true,
  locked: false, source: { type: "user", label: "User" }, revision: "r1", path: "/h/.claude.json",
  warnings: [{ code: "invalid", message: "The entry is not valid.", action: "open-file" }]
};

function snapshot(agent: AgentProfileAgentId): AgentProfileSnapshot {
  return {
    agent, installed: true, revision: `s-${agent}`, items: agent === "claude" ? [mcp] : [], fileErrors: [],
    readAt: "2026-10-18T00:00:00Z",
    instructions: { path: "/h/.claude/CLAUDE.md", exists: true, bytes: 5, lines: 1, revision: "i1", warnings: [] }
  };
}

/** Answers the Git scan in flight. */
let answerGitScan: (scan: ProfileImportScanResponse) => void;

/** What the editor saved. */
let saved: ProfileItemDraft | undefined;

const fakeApi = {
  connection: { id: "c1" },
  getAgentProfileItem: async () => ({
    item: mcp, kind: "mcp", mcp: { name: "jira", transport: "stdio", command: "jira-mcp", advanced: { startup_timeout_sec: 45, tool_timeout_sec: 60 } }
  }),
  updateAgentProfileItem: async (agent: AgentProfileAgentId, id: string, { draft }: { draft: ProfileItemDraft }) => {
    saved = draft;
    return { itemIds: [id], notes: [], snapshot: snapshot(agent) };
  },
  scanAgentProfileGitImport: () => new Promise<ProfileImportScanResponse>((resolve) => (answerGitScan = resolve)),
  getAgentProfileOverview: async () => ({
    agents: (["claude", "codex", "grok", "opencode"] as const).map((agent) => ({ agent, installed: agent === "claude", counts: {} }))
  }),
  getAgentProfileInstructions: async (agent: AgentProfileAgentId) => ({ agent, text: "Be brief.", info: snapshot(agent).instructions }),
  getAgentProfile: async (agent: AgentProfileAgentId) => snapshot(agent),
  getDaemonMcpServers: async () => ({ servers: [] }),
  agentChat: { providers: async () => ({ hostInstanceId: "h", providers: [] }) }
} as unknown as ApiClient;

describe("Settings → Agent config", () => {
  let root: Root;
  const initial = { ...useAppStore.getState() };

  beforeEach(() => {
    // Modals and the editor hand focus back on a timer after they close: run those here, not after the DOM is gone.
    mock.timers.enable({ apis: ["setTimeout"] });
    const mount = document.createElement("div");
    document.body.replaceChildren(mount);
    root = createRoot(mount);
  });

  afterEach(() => {
    act(() => root.unmount());
    mock.timers.runAll();
    mock.timers.reset();
    useAppStore.setState(initial, true);
  });

  const open = async (section: string, api = fakeApi) => {
    useAppStore.setState({
      connectionStatus: "connected",
      settingsOpen: true,
      settingsSection: section,
      loadAgentAccounts: async () => undefined
    } as never);
    await act(async () => {
      root.render(
        createElement(OrquesterProvider, {
          runtime: "web",
          api,
          useTitlebar: false,
          children: createElement(SettingsModal)
        })
      );
    });
    // The overview, the snapshot and the daemon-pointing read each settle on their own promise.
    await settle();
  };

  const navButton = (label: string) =>
    [...document.querySelectorAll<HTMLButtonElement>('nav[aria-label="Settings sections"] button')].find(
      (button) => button.textContent?.trim() === label
    );

  it("opens on Agent config, with the editor's list in it", async () => {
    await open("agent-config");
    const heading = document.querySelector("h2");
    assert.equal(heading?.textContent, "Agent config");
    assert.equal(navButton("Agent config")?.getAttribute("aria-current"), "page");
    assert.ok(document.querySelector('[data-profile-item="mcp:jira"]'), "Claude's MCP server is listed");
    assert.ok(document.querySelector('input[aria-label="Search Claude\'s config"]'), "the search names the config");
  });

  it("goes to a requested section again after the user moved on inside the open modal", async () => {
    await open("agent-config");
    await act(async () => navButton("General")!.click());
    assert.notEqual(document.querySelector("h2")?.textContent, "Agent config");
    await act(async () => useAppStore.getState().openSettings("agent-config"));
    assert.equal(document.querySelector("h2")?.textContent, "Agent config");
  });

  it("goes to one setting of a section, when the opener names it", async () => {
    await open("agent-config");
    await act(async () => useAppStore.getState().openSettings("chat", "Usage limits"));
    assert.equal(document.querySelector("h2")?.textContent, "Agent chat");
    assert.equal(document.querySelector("[data-found]")?.textContent, "Usage limits");
  });

  it("is listed under Agents and found by a search for skills or MCP", async () => {
    await open("general");
    assert.ok(navButton("Agent config"), "in the nav");
    const search = document.querySelector<HTMLInputElement>('input[aria-label="Search settings"]')!;
    for (const query of ["skills", "mcp", "CLAUDE.md"]) {
      await type(search, query);
      assert.ok(navButton("Agent config"), `"${query}" finds it`);
    }
  });

  it("says a path was copied only when the copy went through", async () => {
    await open("agent-config");
    const copy = async (copied: boolean) => {
      Object.assign(document, { execCommand: () => copied });
      await act(async () => document.querySelector<HTMLButtonElement>('button[title="Copy /h/.claude.json"]')!.click());
      return {
        status: document.querySelector('[role="status"]')?.textContent,
        alert: document.querySelector('[role="alert"]')?.textContent
      };
    };
    assert.deepEqual(await copy(false), { status: "", alert: "Couldn't copy /h/.claude.json" });
    assert.deepEqual(await copy(true), { status: "Copied /h/.claude.json", alert: "" });
  });

  it("a Git import: the URL is fixed while it is scanned, and unticking what exists withdraws the Replace question", async () => {
    await open("agent-config");
    await act(async () => {
      openAgentProfileEditor({ mode: "create", agent: "claude", kind: "skill" });
    });
    await act(async () => buttonNamed("Git URL")!.click());
    const url = document.querySelector<HTMLInputElement>('input[type="url"]')!;
    await type(url, "https://github.com/acme/a");
    assert.equal(url.readOnly, false);
    await act(async () => buttonNamed("Scan")!.click());
    assert.equal(url.readOnly, true, "while the clone runs");

    await act(async () =>
      answerGitScan({
        importId: "i1",
        candidates: [
          { ref: "skills/old", kind: "skill", name: "old", exists: true },
          { ref: "skills/new", kind: "skill", name: "new", exists: false }
        ],
        notes: []
      })
    );
    const [old] = document.querySelectorAll<HTMLInputElement>('[role="dialog"] input[type="checkbox"]');
    if (!old!.checked) await act(async () => old!.click());
    await act(async () => buttonNamed("Import 2")!.click());
    assert.ok(buttonNamed("Keep both"), "a pick that exists asks first");
    await act(async () => old!.click());
    assert.ok(!buttonNamed("Keep both"), "nothing left to replace");
    assert.ok(buttonNamed("Import 1"), "the rest can still be imported");
  });

  it("clearing an advanced field of a server on disk saves it as null", async () => {
    await open("agent-config");
    await act(async () => void openAgentProfileEditor({ mode: "edit", agent: "grok", itemId: "mcp:jira" }));
    await settle();
    const [startup] = document.querySelectorAll<HTMLInputElement>('[role="dialog"] input[inputmode="decimal"]');
    assert.equal(startup!.value, "45");
    await type(startup, "");
    await click(buttonNamed("Save"));
    assert.deepEqual(saved, {
      kind: "mcp",
      mcp: { name: "jira", transport: "stdio", command: "jira-mcp", advanced: { startup_timeout_sec: null, tool_timeout_sec: 60 } }
    });
  });

  it("typed instructions survive a reconnect, which replaces the client", async () => {
    await open("agent-config");
    await act(async () => void openAgentProfileEditor({ mode: "instructions", agent: "claude" }));
    await settle();
    const editor = () => EditorView.findFromDOM(document.querySelector<HTMLElement>("[data-code-area] .cm-editor")!)!;
    await act(async () => editor().dispatch({ changes: { from: 0, insert: "Typed. " } }));
    await open("agent-config", { ...fakeApi } as ApiClient);
    assert.equal(editor().state.doc.toString(), "Typed. Be brief.");
  });

  it("the lists of Add plugin and Copy from agent stay through a reconnect", async () => {
    const lists = {
      ...fakeApi,
      getAgentProfile: async (agent: AgentProfileAgentId) => ({
        ...snapshot(agent),
        items: [
          profileItem({ id: "marketplace:acme", kind: "marketplace" }),
          ...(agent === "claude" ? [] : [profileItem({ id: "skill:review", kind: "skill" })])
        ]
      }),
      listAgentProfileMarketplacePlugins: async () => ({ plugins: [{ name: "superpowers", installed: false }] })
    } as unknown as ApiClient;
    const never = () => new Promise<never>(() => undefined);
    const replaced = { ...lists, getAgentProfile: never, listAgentProfileMarketplacePlugins: never } as unknown as ApiClient;
    const shown = () => document.querySelectorAll('[role="dialog"]')[1]?.textContent ?? "";

    await open("agent-config", lists);
    await act(async () => void openAgentProfileEditor({ mode: "create", agent: "claude", kind: "plugin" }));
    await settle();
    assert.match(shown(), /superpowers/);
    await open("agent-config", replaced);
    assert.match(shown(), /superpowers/);

    await open("agent-config", lists);
    await act(async () => void openAgentProfileEditor({ mode: "create", agent: "claude", kind: "skill" }));
    await settle();
    await click([...document.querySelectorAll('[role="dialog"] label, [role="dialog"] button')].find((node) => node.textContent?.includes("Copy from agent")));
    assert.match(shown(), /review/);
    await open("agent-config", replaced);
    assert.match(shown(), /review/);
  });

  it("the Run in box switch of an MCP server stays usable through a reconnect", async () => {
    const boxes = {
      ...fakeApi,
      getBoxMcpRunInBox: async () => ({ servers: [{ agent: "claude", name: "jira", runInBox: true }] })
    } as unknown as ApiClient;
    const replaced = { ...boxes, getBoxMcpRunInBox: () => new Promise<never>(() => undefined) } as unknown as ApiClient;
    const runInBox = () =>
      [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] [role="switch"]')].find((node) =>
        `${node.getAttribute("aria-label")} ${node.closest("label, div")?.textContent}`.includes("Run in box")
      )!;
    useAppStore.setState({ plugins: [{ id: EPHEMERAL_VMS_PLUGIN_ID, scope: "global", enabled: true }] } as never);

    await open("agent-config", boxes);
    await act(async () => void openAgentProfileEditor({ mode: "edit", agent: "claude", itemId: "mcp:jira" }));
    await settle();
    assert.equal(runInBox().getAttribute("aria-checked"), "true");
    await open("agent-config", replaced);
    assert.equal(runInBox().disabled, false);
    assert.equal(runInBox().getAttribute("aria-checked"), "true");
  });

  it("opens the editor over Settings; Escape closes the editor and leaves Settings open", async () => {
    await open("agent-config");
    // What "+ Add" → MCP server asks for; the page mounts the editor's host.
    let opened = false;
    await act(async () => {
      opened = openAgentProfileEditor({ mode: "create", agent: "claude", kind: "mcp" });
    });
    assert.equal(opened, true, "Settings → Agent config hosts the editor");
    const dialogs = () => document.querySelectorAll('[role="dialog"][aria-modal="true"]').length;
    assert.equal(dialogs(), 2, "the editor is open over Settings");

    await act(async () => {
      document.body.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    assert.equal(dialogs(), 1, "only the editor closed");
    assert.equal(useAppStore.getState().settingsOpen, true);
  });
});
