/**
 * Settings → Server's tailnet address in a DOM: a refused setup shows the problem's fix, a served
 * address shows with its QR code, and the operator grant is offered only while serve needs sudo.
 */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import type { TailnetHttpsStatus } from "@orquester/api";
import { buttonNamed, installDom, key, q, type } from "../../testing/dom";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let TailnetSettings: typeof import("./TailnetSettings").TailnetSettings;
let resetTailnet: typeof import("../../lib/tailnet/store").resetTailnet;
let useAppStore: typeof import("../../store/app").useAppStore;
let ApiError: typeof import("../../lib/api-client").ApiError;

const dom = installDom({ pretendToBeVisual: true });

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ TailnetSettings } = await import("./TailnetSettings"));
  ({ resetTailnet } = await import("../../lib/tailnet/store"));
  ({ useAppStore } = await import("../../store/app"));
  ({ ApiError } = await import("../../lib/api-client"));
});

const status = (patch: Partial<TailnetHttpsStatus> = {}): TailnetHttpsStatus => ({
  available: true,
  url: null,
  operatorOk: false,
  serveState: "off",
  port: 10000,
  checkedAt: "2026-11-22T10:00:00.000Z",
  ...patch
});

describe("TailnetSettings", () => {
  let root: Root;
  let initial: ReturnType<typeof useAppStore.getState>;

  beforeEach(() => {
    const mount = dom.window.document.createElement("div");
    dom.window.document.body.replaceChildren(mount);
    root = createRoot(mount);
    initial = { ...useAppStore.getState() };
    resetTailnet();
  });

  afterEach(() => {
    act(() => root.unmount());
    useAppStore.setState(initial, true);
    resetTailnet();
  });

  const text = () => dom.window.document.body.textContent ?? "";

  it("a failed first load shows the server's own message", async () => {
    const api = {
      getTailnetHttps: async () => {
        throw new ApiError(500, "GET", "/api/tailnet/https", {}, { error: "tailscale did not answer in time" });
      },
      listTailnetPreviews: async () => []
    };
    useAppStore.setState({ api: api as never, connectionStatus: "connected" } as never);
    await act(async () => root.render(createElement(TailnetSettings)));
    assert.match(text(), /tailscale did not answer in time/);
    assert.doesNotMatch(text(), /\/api\/tailnet/, "not the route it asked");
  });

  it("a refused setup names the fix; a served address shows with its QR code; the operator grant goes once allowed", async () => {
    let enableAnswers = 0;
    const api = {
      getTailnetHttps: async () => status(),
      listTailnetPreviews: async () => [],
      enableTailnetHttps: async () => {
        enableAnswers += 1;
        if (enableAnswers === 1) {
          throw new ApiError(409, "POST", "/api/tailnet/https", {}, {
            code: "TAILNET_PROBLEM",
            message: "HTTPS certificates are off for this tailnet.",
            problem: { code: "tailscale-https-disabled", message: "HTTPS certificates are off for this tailnet.", fix: "Turn on HTTPS Certificates on the DNS page of the Tailscale admin console." }
          });
        }
        return status({ serveState: "serving", url: "https://pc.tail1.ts.net:10000" });
      },
      setTailnetOperator: async () => status({ serveState: "serving", url: "https://pc.tail1.ts.net:10000", operatorOk: true })
    };
    useAppStore.setState({ api: api as never, connectionStatus: "connected" } as never);
    await act(async () => root.render(createElement(TailnetSettings)));
    assert.ok(buttonNamed("Allow without sudo"), "serve needs sudo: the grant is offered");

    await act(async () => buttonNamed("Set up")!.click());
    assert.match(text(), /Turn on HTTPS Certificates on the DNS page/);

    await act(async () => buttonNamed("Set up")!.click());
    assert.match(text(), /https:\/\/pc\.tail1\.ts\.net:10000/);
    assert.ok(dom.window.document.querySelector('svg[aria-label="QR code for https://pc.tail1.ts.net:10000"]'));
    assert.doesNotMatch(text(), /Turn on HTTPS Certificates/);

    await act(async () => buttonNamed("Allow without sudo")!.click());
    assert.equal(buttonNamed("Allow without sudo"), undefined);
  });

  it("the Enter that confirms an input-method candidate shares no port", async () => {
    const shared: number[] = [];
    const api = {
      getTailnetHttps: async () => status(),
      listTailnetPreviews: async () => [],
      shareTailnetPreview: async (port: number) => {
        shared.push(port);
        throw new Error("not in this test");
      }
    };
    useAppStore.setState({ api: api as never, connectionStatus: "connected" } as never);
    await act(async () => root.render(createElement(TailnetSettings)));
    const port = q<HTMLInputElement>("#tailnet-share-port");
    await type(port, "5173");
    await act(async () => void key(port, { key: "Enter", keyCode: 229 }));
    assert.deepEqual(shared, []);
    await act(async () => void key(port, { key: "Enter", keyCode: 13 }));
    assert.deepEqual(shared, [5173]);
  });
});
