/** The schedule form, mounted: what the cron box shows while its text is edited. */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";

import type { Workflow } from "@orquester/api";

import { OrquesterProvider } from "../../../context/orquester-context";
import type { ApiClient } from "../../../lib/api-client";
import { node, workflow } from "../../../lib/workflows/testing";
import { installDom } from "../../../testing/dom";

let act: typeof import("react").act;
let createRoot: typeof import("react-dom/client").createRoot;
let ScheduleSettings: typeof import("./TriggerSettings").ScheduleSettings;
let InspectorContext: typeof import("./inspector-context").InspectorContext;

let root: Root;

const dom = installDom({ pretendToBeVisual: true });

before(async () => {
  ({ act } = await import("react"));
  ({ createRoot } = await import("react-dom/client"));
  ({ ScheduleSettings } = await import("./TriggerSettings"));
  ({ InspectorContext } = await import("./inspector-context"));
});

beforeEach(() => {
  const mount = document.createElement("div");
  document.body.replaceChildren(mount);
  root = createRoot(mount);
});

afterEach(() => {
  act(() => root.unmount());
});

let current: Workflow;

const savedCron = (): string => (current.nodes[0]!.config as { cron: string }).cron;
const box = (): HTMLInputElement => document.querySelector<HTMLInputElement>('input[placeholder="0 9 * * 1-5"]')!;

/** The inspector around the form; the editor applies each change and draws again. */
function render(): void {
  const value = {
    editor: {
      change: (recipe: (draft: Workflow) => Workflow) => {
        current = recipe(current);
        render();
      }
    },
    workflow: current,
    node: current.nodes[0],
    readOnly: false,
    problems: [],
    reveal: null
  } as never;
  act(() =>
    root.render(
      createElement(OrquesterProvider, {
        runtime: "web",
        api: { previewWorkflowSchedule: () => new Promise(() => undefined) } as unknown as ApiClient,
        useTitlebar: false,
        children: createElement(InspectorContext.Provider, { value }, createElement(ScheduleSettings))
      })
    )
  );
}

describe("the cron box", () => {
  beforeEach(() => {
    current = workflow([node("t", "trigger.schedule", { preset: { kind: "cron" }, cron: "0 9 * * 1" })]);
    render();
  });

  it("keeps the space left by a deleted last field, and follows a change made elsewhere", () => {
    act(() => {
      Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!.call(box(), "0 9 * * ");
      box().dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    assert.equal(savedCron(), "0 9 * *");
    assert.equal(box().value, "0 9 * * ");
    current = { ...current, nodes: [node("t", "trigger.schedule", { preset: { kind: "cron" }, cron: "0 9 * * 1" })] };
    render();
    assert.equal(box().value, "0 9 * * 1");
  });
});
