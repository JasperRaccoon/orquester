import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";
import type { FsEntry } from "@orquester/api";
import { OrquesterProvider } from "../../context/orquester-context";
import type { ApiClient } from "../../lib/api-client";

let act: typeof import("react").act;
let createRoot: typeof import("react-dom/client").createRoot;
let FileBrowser: typeof import("./FileBrowser").FileBrowser;
let dom: JSDOM;
const globals = ["window", "document", "HTMLElement", "Element", "Node", "navigator", "Event", "MouseEvent", "localStorage"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/" });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, {
      value: (dom.window as unknown as Record<string, unknown>)[name], configurable: true, writable: true
    });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  ({ act } = await import("react"));
  ({ createRoot } = await import("react-dom/client"));
  ({ FileBrowser } = await import("./FileBrowser"));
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

const ROOT = "/workspace/project";
const file = (name: string): FsEntry => ({ name, path: `${ROOT}/${name}`, kind: "file", size: 1024 });

describe("file-tree refreshes", () => {
  let root: Root;
  let entries: FsEntry[];
  let requestedPaths: string[];
  let downloaded: string[];
  let uploaded: string[];

  const button = (name: string) => [...document.querySelectorAll("button")]
    .find((node) => node.textContent?.trim() === name);
  const back = () => document.querySelector<HTMLButtonElement>('[aria-label="Back to files"]');
  const rowNames = () => [...document.querySelectorAll("button")]
    .map((node) => node.textContent?.trim()).filter((name) => name?.endsWith(".bin")).sort();
  const refresh = async () => {
    await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Refresh"]')!.click());
  };
  const openPreview = async () => {
    await act(async () => {
      button("first.pdf")!.click();
      await import("./FilePreview");
    });
  };

  beforeEach(async () => {
    entries = [file("first.bin"), file("second.bin")];
    requestedPaths = [];
    downloaded = [];
    uploaded = [];
    document.body.innerHTML = "<div id='root'></div>";
    root = createRoot(document.getElementById("root")!);
    const api = {
      listFiles: async (path: string) => {
        requestedPaths.push(path);
        const listing = path === ROOT ? entries : [{ ...file("child.bin"), path: `${path}/child.bin` }];
        return { path, parent: "/workspace", entries: listing.map((entry) => ({ ...entry })) };
      },
      buildDownloadUrl: () => null,
      downloadBytes: async (path: string) => {
        downloaded.push(path);
        throw new Error("Download unavailable in this fixture");
      },
      uploadFsEntry: async ({ relativePath }: { relativePath: string }) => {
        uploaded.push(relativePath);
        return { path: `${ROOT}/${relativePath}`, name: relativePath, size: 0 };
      },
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

  it("refreshes renamed, added and removed files, including an empty directory", async () => {
    assert.deepEqual(rowNames(), ["first.bin", "second.bin"]);
    entries = [file("renamed.bin"), file("second.bin")];
    await refresh();
    assert.deepEqual(rowNames(), ["renamed.bin", "second.bin"]);
    entries.push(file("third.bin"));
    await refresh();
    assert.deepEqual(rowNames(), ["renamed.bin", "second.bin", "third.bin"]);
    entries = entries.filter((entry) => entry.name !== "second.bin");
    await refresh();
    assert.deepEqual(rowNames(), ["renamed.bin", "third.bin"]);
    entries = [];
    await refresh();
    assert.deepEqual(rowNames(), []);
  });

  it("opens the selected file, returns with Back and downloads one too large to preview", async () => {
    entries = [{ ...file("first.pdf"), size: 300 * 1024 * 1024 }];
    await refresh();
    assert.ok(back() === null, "the element is absent");
    await openPreview();
    assert.ok(back());
    await act(async () => button("Download")!.click());
    assert.deepEqual(downloaded, [`${ROOT}/first.pdf`]);
    assert.ok(document.querySelector("[role=alert]"), "a failed download says so");
    await act(async () => back()!.click());
    assert.ok(back() === null, "the element is absent");
    await openPreview();
    assert.ok(back(), "the same file can be opened again after Back");
    await act(async () => back()!.click());

    entries = [{ ...file("first.pdf"), size: 400 * 1024 * 1024 }];
    await refresh();
    await openPreview();
    assert.match(document.body.textContent!, /400 MB/, "a refreshed size reaches the preview");
  });

  it("uploads empty files with the rest", async () => {
    const input = document.querySelector<HTMLInputElement>("input[type=file]")!;
    Object.defineProperty(input, "files", { value: [new File([], "__init__.py"), new File(["x"], "main.py")] });
    await act(async () => void input.dispatchEvent(new dom.window.Event("change", { bubbles: true })));
    assert.deepEqual(uploaded, ["__init__.py", "main.py"]);
  });

  it("refreshes a file replaced by a directory and opens its listing", async () => {
    entries = [{ ...file("first.bin"), kind: "dir" }, file("second.bin")];
    await refresh();
    await act(async () => button("first.bin")!.click());
    assert.equal(requestedPaths.at(-1), `${ROOT}/first.bin`);
    assert.ok(button("child.bin"), "a refreshed directory opens its children rather than a file preview");
  });
});
