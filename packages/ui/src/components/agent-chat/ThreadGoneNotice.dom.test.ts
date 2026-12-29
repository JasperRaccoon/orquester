/**
 * The gone notice covers its chat: focus that was in the chat (the composer)
 * moves to its way out, so keys no longer go to a composer under the overlay;
 * focus elsewhere in the app stays where it is.
 */

import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import { act } from "react-dom/test-utils";
import { createRoot, type Root } from "react-dom/client";

import { installDom } from "../../testing/dom";
import { ThreadGoneNotice } from "./ThreadGoneNotice";

const dom = installDom();

let elsewhere: HTMLInputElement;
let root: Root;

beforeEach(() => {
  const document = dom.window.document;
  const mount = document.createElement("div");
  elsewhere = document.createElement("input");
  document.body.replaceChildren(mount, elsewhere);
  root = createRoot(mount);
});

afterEach(async () => {
  await act(async () => root.unmount());
});

/** The chat's box with its composer, and the notice over it once the thread is gone — as AgentChatView places it. */
const chat = (gone: boolean) =>
  createElement(
    "div",
    { "data-chat": "" },
    createElement("textarea"),
    gone ? createElement(ThreadGoneNotice, { onClose: () => {}, onRetry: () => {} }) : null
  );

const show = async () => {
  await act(async () => {
    root.render(chat(true));
  });
};

describe("the gone notice", () => {
  it("takes focus from the chat it covers", async () => {
    await act(async () => {
      root.render(chat(false));
    });
    dom.window.document.querySelector("textarea")!.focus();
    await show();
    assert.equal(dom.window.document.activeElement?.textContent, "Close tab");
  });

  it("takes focus when nothing had it", async () => {
    await show();
    assert.equal(dom.window.document.activeElement?.textContent, "Close tab");
  });

  it("leaves focus that is elsewhere in the app", async () => {
    elsewhere.focus();
    await show();
    assert.ok(dom.window.document.activeElement === elsewhere, "focus stays in the other pane");
  });
});
