import assert from "node:assert/strict";
import { afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { buttonNamed, installDom, key, matchMediaStub } from "../../testing/dom";

// Loaded once the DOM globals exist: React DOM and xterm read them when they load.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let OrquesterProvider: typeof import("../../context/orquester-context").OrquesterProvider;
let TerminalView: typeof import("./TerminalView").TerminalView;
let openTerminalFind: typeof import("./TerminalFind").openTerminalFind;
let useAppStore: typeof import("../../store/app").useAppStore;

let root: Root;
/** The terminal box's width in px. */
let width = 800;
let height = 480;
let boxChanged: () => void = () => {};

const dom = installDom({ url: "http://192.168.0.2/", pretendToBeVisual: true }, {
  matchMedia: matchMediaStub(),
  ResizeObserver: class {
    constructor(callback: () => void) { boxChanged = callback; }
    observe() {}
    disconnect() {}
  },
  IntersectionObserver: class { observe() {} disconnect() {} }
});

before(async () => {
  dom.window.HTMLCanvasElement.prototype.getContext = () => null;
  Object.defineProperty(dom.window.document, "fonts", { value: { check: () => true, load: async () => [{}] } });
  // jsdom has no layout: the box is `width` by `height`, and a character is as wide as its font size.
  Object.defineProperties(dom.window.HTMLElement.prototype, {
    offsetWidth: {
      configurable: true,
      get(this: HTMLElement) {
        return this.style.fontSize ? parseFloat(this.style.fontSize) * (this.textContent?.length ?? 0) : width;
      }
    },
    offsetHeight: { configurable: true, get(this: HTMLElement) { return this.style.fontSize ? parseFloat(this.style.fontSize) : height; } }
  });
  const computed = dom.window.getComputedStyle.bind(dom.window);
  globalThis.getComputedStyle = dom.window.getComputedStyle = (el: Element) => {
    const style = computed(el);
    return new Proxy(style, {
      get: (target, key) => {
        if (key !== "getPropertyValue") return Reflect.get(target, key, target);
        return (name: string) => (name === "width" ? `${width}px` : name === "height" ? `${height}px` : target.getPropertyValue(name) || "0px");
      }
    });
  };
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ OrquesterProvider } = await import("../../context/orquester-context"));
  ({ TerminalView } = await import("./TerminalView"));
  ({ openTerminalFind } = await import("./TerminalFind"));
  ({ useAppStore } = await import("../../store/app"));
});

afterEach(async () => {
  await act(async () => root.unmount());
});

/** Shows a shell; answers the sizes sent for it, and where its output goes in. */
async function openTerminal() {
  const sizes: string[] = [];
  let output: (chunk: string) => void = () => {};
  const api = {
    connection: { id: "c1", endpoint: "http://192.168.0.2", password: "" },
    transportKind: "http",
    resizeSession: async (_id: string, cols: number, rows: number) => void sizes.push(`${cols}x${rows}`),
    sendSessionInput: async () => undefined,
    openSessionOutput: (_id: string, handlers: { onData: (chunk: string) => void }) => {
      output = handlers.onData;
      return { close() {} };
    }
  };
  const mount = dom.window.document.createElement("div");
  dom.window.document.body.replaceChildren(mount);
  root = createRoot(mount);
  await act(async () => {
    root.render(
      createElement(OrquesterProvider, {
        runtime: "web",
        api: api as never,
        useTitlebar: false,
        children: createElement(TerminalView, { session: { id: "s1", kind: "shell", refId: "bash", status: "running" } as never, active: true })
      })
    );
  });
  return { sizes, mount, output: (chunk: string) => output(chunk) };
}

it("sends the grid again when it returns to the size it had before a font change", async () => {
  useAppStore.setState({ terminalFontSize: 11 });
  const { sizes } = await openTerminal();
  const before = sizes.at(-1);
  await act(async () => useAppStore.setState({ terminalFontSize: 22 }));
  assert.notEqual(sizes.at(-1), before);

  // Room for as many of the larger characters as there were of the smaller.
  width = 1580;
  height = 940;
  boxChanged();
  assert.equal(sizes.at(-1), before);
});

it("copies a selection with Ctrl+C where the browser has no clipboard API", async () => {
  const { mount, output } = await openTerminal();
  const input = mount.querySelector("textarea")!;
  const shown = new Promise<void>((resolve) =>
    new dom.window.MutationObserver(() => {
      if (mount.textContent?.includes("hello")) resolve();
    }).observe(mount, { childList: true, subtree: true })
  );
  output("hello");
  await shown;
  await act(async () => {
    input.dispatchEvent(new dom.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
  });
  const selectAll = buttonNamed("Select all");
  await act(async () => selectAll!.click());

  const copied: string[] = [];
  dom.window.document.execCommand = () => copied.push((dom.window.document.activeElement as HTMLTextAreaElement).value) > 0;
  await act(async () => {
    input.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "c", code: "KeyC", keyCode: 67, ctrlKey: true, bubbles: true, cancelable: true }));
  });
  assert.deepEqual(copied.map((text) => text.trim()), ["hello"]);
  assert.equal(dom.window.document.activeElement, input, "the terminal keeps the keyboard");
});

it("keeps the find bar open on the Escape of an input-method candidate", async () => {
  const { mount } = await openTerminal();
  await act(async () => openTerminalFind("s1"));
  const field = () => mount.querySelector<HTMLInputElement>('[aria-label="Find text"]');
  key(field()!, { key: "Escape", isComposing: true });
  key(field()!, { key: "Escape", keyCode: 229 });
  assert.ok(field());
  key(field()!, { key: "Escape" });
  assert.equal(field(), null);
});
