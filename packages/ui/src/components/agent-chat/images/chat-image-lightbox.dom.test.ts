/**
 * The enlarged chat image in a DOM, with no app around it — its bytes come from the chat's host:
 * ←/→ page through its row's images from wherever focus is in it, a focused action that goes away
 * while the next image loads included.
 */

import assert from "node:assert/strict";
import { after, afterEach, before, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";

import { installDom } from "../../../testing/dom";
import type { ChatHost } from "../chat-host";
import type { ChatImageItem } from "./chat-image";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let chatHost: typeof import("../chat-host");
let ChatImageLightbox: typeof import("./ChatImageLightbox").ChatImageLightbox;

installDom();

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  chatHost = await import("../chat-host");
  ({ ChatImageLightbox } = await import("./ChatImageLightbox"));
});

let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  // A closed Modal gives focus back a tick later: let that run while the DOM exists.
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  root = null;
});

const settle = () => new Promise<void>((resolve) => setImmediate(resolve));
const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).buffer;
const item = (name: string): ChatImageItem => ({
  key: name,
  source: { kind: "file", path: `/w/ws/app/${name}.png` },
  alt: name
});

describe("ChatImageLightbox", () => {
  it("keeps paging with → after the focused action goes away while the next image loads", async () => {
    // The first image loads; the second never does, so its actions never show.
    const host: ChatHost = {
      ...chatHost.STANDALONE_CHAT_HOST,
      readFileBytes: (path: string) => (path.endsWith("one.png") ? Promise.resolve(PNG) : new Promise<never>(() => {}))
    };
    const container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
    const steps: number[] = [];
    const items = [item("one"), item("two")];
    const view = (index: number) =>
      createElement(chatHost.ChatHostProvider, {
        host,
        children: createElement(ChatImageLightbox, {
          items,
          index,
          onIndexChange: (next: number) => steps.push(next),
          onClose: () => undefined
        })
      });
    await act(async () => {
      root!.render(view(0));
      await settle();
    });
    const copy = document.querySelector<HTMLElement>('button[aria-label="Copy image"]');
    assert.ok(copy, "the loaded image offers its actions");
    copy.focus();

    const pressRight = () =>
      (document.activeElement ?? document.body).dispatchEvent(
        new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true, cancelable: true })
      );
    await act(async () => {
      pressRight();
      await settle();
    });
    assert.deepEqual(steps, [1]);
    await act(async () => {
      root!.render(view(1));
      await settle();
    });
    assert.equal(document.querySelector('button[aria-label="Copy image"]') === null, true, "the actions went with the image");

    await act(async () => {
      pressRight();
      await settle();
    });
    assert.deepEqual(steps, [1, 0]);
  });
});
