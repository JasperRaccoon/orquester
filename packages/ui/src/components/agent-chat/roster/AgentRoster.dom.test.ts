/**
 * A live subagent, a nested one and a background shell each carry their own
 * Stop where the provider can stop one task: it stops that task alone and
 * never opens it, while the row around it still opens the agent.
 */

import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";

import { deriveAgentPanelModel } from "@orquester/api/agent-chat";
import { subagent } from "../../../lib/agent-chat/test-helpers";
import { installDom } from "../../../testing/dom";
import { AgentRoster } from "./AgentRoster";

const dom = installDom();

let root: Root;

beforeEach(() => {
  const mount = dom.window.document.createElement("div");
  dom.window.document.body.replaceChildren(mount);
  root = createRoot(mount);
});

afterEach(async () => {
  await act(async () => root.unmount());
});

const agents = [
  subagent("reviewer"),
  subagent("nested", { parentAgentId: "reviewer" }),
  subagent("tests", { agentKind: "background" })
];

const button = (name: string): HTMLButtonElement => {
  const found = [...dom.window.document.querySelectorAll("button")].find(
    (element) => element.getAttribute("aria-label") === name
  );
  assert.ok(found, `a button labelled "${name}"`);
  return found;
};

async function renderRoster(input: { stoppingTaskIds?: readonly string[] } = {}) {
  const opened: string[] = [];
  const stopped: string[] = [];
  await act(async () => {
    root.render(
      createElement(AgentRoster, {
        sessionId: "s1",
        agents,
        panel: deriveAgentPanelModel({ agents }),
        expanded: false,
        onExpandedChange: () => {},
        onOpenAgent: (id: string) => opened.push(id),
        canStopTasks: true,
        stoppingTaskIds: input.stoppingTaskIds ?? [],
        onStopTask: (id: string) => stopped.push(id)
      })
    );
  });
  return { opened, stopped };
}

describe("a roster row's own Stop", () => {
  it("stops that task alone without opening it, and the row still opens", async () => {
    const { opened, stopped } = await renderRoster();
    await act(async () => {
      button("Stop nested").click();
      button("Stop tests").click();
    });
    assert.deepEqual(stopped, ["nested", "tests"]);
    assert.deepEqual(opened, []);

    await act(async () => {
      button("reviewer — Working").click();
    });
    assert.deepEqual(opened, ["reviewer"]);
    assert.deepEqual(stopped, ["nested", "tests"]);
  });

  it("cannot be clicked again while the stop is in flight", async () => {
    const { stopped } = await renderRoster({ stoppingTaskIds: ["reviewer"] });
    const stopping = button("Stopping reviewer");
    assert.equal(stopping.disabled, true);
    await act(async () => {
      stopping.click();
    });
    assert.deepEqual(stopped, []);
  });
});
