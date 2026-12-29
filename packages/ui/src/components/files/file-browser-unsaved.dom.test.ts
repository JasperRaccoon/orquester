import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";
import { EXCALIDRAW_PLUGIN_ID, type FsEntry, type PluginInfo } from "@orquester/api";
import { OrquesterProvider } from "../../context/orquester-context";
import type { ApiClient } from "../../lib/api-client";

let act: typeof import("react").act;
let createRoot: typeof import("react-dom/client").createRoot;
let FileBrowser: typeof import("./FileBrowser").FileBrowser;
let useAppStore: typeof import("../../store/app").useAppStore;
let EditorView: typeof import("@uiw/react-codemirror").EditorView;
let dom: JSDOM;
const globals = [
  "window", "document", "HTMLElement", "Element", "Node", "navigator", "Event", "MouseEvent", "localStorage",
  "MutationObserver", "getComputedStyle", "requestAnimationFrame", "cancelAnimationFrame", "DocumentFragment", "Range", "Window", "ResizeObserver"
] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

const ROOT = "/workspace/project";
const file = (name: string): FsEntry => ({ name, path: `${ROOT}/${name}`, kind: "file", size: 8 });
let root: Root;
let entries: FsEntry[];
let contents: Record<string, string>;

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/", pretendToBeVisual: true });
  // jsdom has no layout: CodeMirror measures its cursor with these.
  Object.assign(dom.window.Range.prototype, { getClientRects: () => [], getBoundingClientRect: () => new dom.window.DOMRect() });
  Object.assign(dom.window, { ResizeObserver: class { observe() {} unobserve() {} disconnect() {} } });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    const value = (dom.window as unknown as Record<string, unknown>)[name];
    Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  ({ act } = await import("react"));
  ({ createRoot } = await import("react-dom/client"));
  ({ FileBrowser } = await import("./FileBrowser"));
  await import("./FilePreview");
  ({ useAppStore } = await import("../../store/app"));
  ({ EditorView } = await import("@uiw/react-codemirror"));
});

after(() => {
  dom.window.close();
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

beforeEach(async () => {
  entries = [file("notes.txt"), file("table.csv")];
  contents = { "notes.txt": "saved\n", "table.csv": "a,b\n1,2\n", "new.txt": "", "other.txt": "", "board.excalidraw": "" };
  document.body.innerHTML = "<div id='root'></div>";
  root = createRoot(document.getElementById("root")!);
  const api = {
    listFiles: async (path: string) => ({ path, parent: "/workspace", entries: entries.map((entry) => ({ ...entry })) }),
    readFile: async (path: string) => ({ path, content: contents[path.slice(ROOT.length + 1)], truncated: false }),
    renameFsEntry: async (path: string, name: string) => {
      const old = path.slice(ROOT.length + 1);
      entries = entries.map((entry) => (entry.name === old ? file(name) : entry));
      contents[name] = contents[old]!;
    },
    readParquet: async (_path: string, { offset = 0 }: { offset?: number }) => ({
      supported: true, columns: [{ name: "id", type: "BIGINT" }], rowCount: 3_000_000,
      rows: Array.from({ length: 200 }, (_, i) => [offset + i])
    }),
    createFsEntry: async (path: string) => void entries.push(file(path.slice(ROOT.length + 1))),
    getFsCapabilities: async () => ({ folderZip: true })
  } as unknown as ApiClient;
  await act(async () => root.render(createElement(OrquesterProvider, {
    runtime: "web", api, useTitlebar: false,
    children: createElement(FileBrowser, { rootPath: ROOT, active: false })
  })));
});

afterEach(async () => {
  await act(async () => root.unmount());
});

const byText = (selector: string, text: string) =>
  [...document.querySelectorAll<HTMLElement>(selector)].find((node) => node.textContent?.trim() === text);
const editor = () => {
  const node = document.querySelector<HTMLElement>(".cm-editor");
  return node && EditorView.findFromDOM(node);
};
const open = (name: string) => act(async () => byText("button", name)!.click());
// Icon only: jsdom measures no width, so the header is at its narrowest.
const sourceSwitch = () => document.querySelector<HTMLButtonElement>('[aria-label="Source"]');

async function createFile(name: string): Promise<void> {
  await act(async () => document.querySelector('[aria-label="New file, folder or upload"]')!.closest("button")!.click());
  await act(async () => byText("[role=menuitem]", "New file")!.click());
  await typeName(name);
}

async function rename(name: string, newName: string): Promise<void> {
  await act(async () => void byText("button", name)!.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "F2", bubbles: true })));
  await typeName(newName);
}

async function typeName(name: string): Promise<void> {
  const input = [...document.querySelectorAll<HTMLInputElement>("input")].find((node) => node === document.activeElement)!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!.call(input, name);
    input.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
  });
  await act(async () => void input.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Enter", bubbles: true })));
}

it("creating a file opens it, but never over unsaved edits", async () => {
  await open("notes.txt");
  await createFile("new.txt");
  assert.equal(editor()!.state.doc.toString(), "", "the open file had nothing to lose");

  await open("notes.txt");
  await act(async () => editor()!.dispatch({ changes: { from: 0, insert: "unsaved " } }));
  await createFile("other.txt");
  assert.equal(editor()!.state.doc.toString(), "unsaved saved\n");
});

it("unsaved edits follow a renamed file, and a rename that opens another view waits for a save", async () => {
  await open("table.csv");
  await act(async () => sourceSwitch()!.click());
  await act(async () => editor()!.dispatch({ changes: { from: 0, insert: "x" } }));
  await rename("table.csv", "renamed.csv");
  assert.ok(byText("button", "renamed.csv"));
  assert.equal(editor()!.state.doc.toString(), "xa,b\n1,2\n");

  await rename("renamed.csv", "renamed.txt");
  assert.match(document.querySelector("[role=alert]")!.textContent!, /unsaved/);
  assert.ok(byText("button", "renamed.csv"), "the file keeps its name");
  assert.equal(editor()!.state.doc.toString(), "xa,b\n1,2\n");
});

it("unsaved edits of a drawing's text follow its renamed file", async (t) => {
  const { plugins } = useAppStore.getState();
  t.after(() => act(async () => useAppStore.setState({ plugins })));
  await act(async () => useAppStore.setState({ plugins: [{ id: EXCALIDRAW_PLUGIN_ID, scope: "global", enabled: true } as PluginInfo] }));
  await createFile("board.excalidraw");
  await act(async () => byText("button", "Edit as text")!.click());
  await act(async () => editor()!.dispatch({ changes: { from: 0, insert: "x" } }));
  await rename("board.excalidraw", "renamed.excalidraw");
  assert.ok(byText("button", "renamed.excalidraw"));
  assert.equal(editor()!.state.doc.toString(), "x");
});

it("a table taller than a browser's element limit scrolls to its last row", async () => {
  entries.push(file("rows.parquet"));
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Refresh"]')!.click());
  await open("rows.parquet");
  const body = document.querySelector<HTMLElement>(".tabular-nums .relative")!;
  const height = Number.parseFloat(body.style.height);
  assert.ok(height < 17_000_000);

  const scroller = body.closest<HTMLElement>(".overflow-auto")!;
  Object.defineProperty(scroller, "clientHeight", { value: 500 });
  const header = Number.parseFloat((body.previousElementSibling as HTMLElement).style.height);
  scroller.scrollTop = header + height - 500;
  await act(async () => void scroller.dispatchEvent(new dom.window.Event("scroll")));
  const last = body.lastElementChild as HTMLElement;
  assert.equal(last.firstElementChild!.textContent, (3_000_000).toLocaleString());
  assert.equal(Number.parseFloat(last.style.top) + Number.parseFloat(last.style.height), height);
});

it("a CSV that is not UTF-8 text is never offered for editing", async () => {
  contents["table.csv"] = "a\u0000,\u0000b\u0000\n\u0000";
  await open("table.csv");
  assert.ok(byText("button", "Download"));
  assert.ok(sourceSwitch() === null, "the switch to its source is absent");
});
