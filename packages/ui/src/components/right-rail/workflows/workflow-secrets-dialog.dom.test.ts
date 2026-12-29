/** The Workflow secrets dialog in a DOM: the scope it shows is the one its Delete acts on. */

import assert from "node:assert/strict";
import { after, before, describe, it, mock } from "node:test";
import { createElement } from "react";

import type { WorkflowSummary } from "@orquester/api";
import { buttonNamed, click, installDom, settle } from "../../../testing/dom";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let WorkflowSecretsDialog: typeof import("./WorkflowSecretsDialog").WorkflowSecretsDialog;
let OrquesterProvider: typeof import("../../../context/orquester-context").OrquesterProvider;
let store: typeof import("../../../lib/workflows/store");
let useAppStore: typeof import("../../../store/app").useAppStore;

installDom();

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ WorkflowSecretsDialog } = await import("./WorkflowSecretsDialog"));
  ({ OrquesterProvider } = await import("../../../context/orquester-context"));
  store = await import("../../../lib/workflows/store");
  ({ useAppStore } = await import("../../../store/app"));
});

const workflow = (id: string): WorkflowSummary => ({
  id,
  name: id,
  enabled: true,
  revision: 1,
  project: { kind: "existing", projectPath: "/w/acme/app" },
  triggers: [],
  nodeCount: 1,
  errorCount: 0,
  activeRuns: [],
  createdAt: "",
  updatedAt: ""
});

describe("the Workflow secrets dialog", () => {
  it("opened before the workflows are known, One workflow lists and deletes that workflow's own secrets", async (t) => {
    // A closing modal hands focus back on a setTimeout; run it before the DOM goes.
    mock.timers.enable({ apis: ["setTimeout"] });
    const initial = useAppStore.getState();
    store.resetWorkflows();
    const deleted: [string, string | null | undefined][] = [];
    const secret = (name: string, scope: "global" | "workflow") => ({ name, scope, updatedAt: "" });
    const api = {
      connection: { id: "local" },
      listWorkflowSecrets: async (id?: string | null) => ({
        secrets: [secret("SHARED", "global"), ...(id ? [secret("OWN", "workflow")] : [])]
      }),
      deleteWorkflowSecret: async (name: string, id?: string | null) => void deleted.push([name, id])
    };
    useAppStore.setState({ connectionStatus: "connected", api: api as never });
    const mount = document.createElement("div");
    document.body.replaceChildren(mount);
    const root = createRoot(mount);
    t.after(() => {
      act(() => root.unmount());
      mock.timers.runAll();
      mock.timers.reset();
      store.resetWorkflows();
      useAppStore.setState(initial, true);
    });
    const render = async (workflows: WorkflowSummary[]) => {
      await act(async () =>
        root.render(
          createElement(OrquesterProvider, {
            runtime: "web",
            api: api as never,
            useTitlebar: false,
            children: createElement(WorkflowSecretsDialog, { workflows, onClose: () => undefined })
          })
        )
      );
      await settle();
    };
    const names = () => [...document.querySelectorAll('section[aria-label$="secrets"] li')].map((row) => row.querySelector("[title]")?.getAttribute("title"));

    await render([]);
    assert.deepEqual(names(), ["SHARED"]);
    await render([workflow("wf-1")]);
    await click(buttonNamed("One workflow"));
    assert.deepEqual(names(), ["OWN"]);
    const askDelete = () => click([...document.querySelectorAll("button")].find((button) => /^Delete OWN/.test(button.getAttribute("aria-label") ?? button.textContent ?? "")));
    await askDelete();
    await render([workflow("wf-2")]);
    assert.deepEqual(names(), ["OWN"]);
    await askDelete(); // asks again: the first question was about another workflow's secret
    await click(buttonNamed("Delete"));
    assert.deepEqual(deleted, [["OWN", "wf-2"]]);
  });
});
