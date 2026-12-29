import { afterEach, beforeEach } from "node:test";
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { installDom } from "../../../../testing/dom.ts";
import { useDeviceStream, type DeviceStreamHandle, type UseDeviceStreamOptions } from "../useDeviceStream.ts";
import { settle } from "./fakes.ts";

/** A mounted hook in an isolated browser, using the platform APIs installed by its test. */
export function streamDom() {
  let frameQueue: FrameRequestCallback[] = [];
  const dom = installDom({}, {
    requestAnimationFrame: (callback: FrameRequestCallback) => frameQueue.push(callback),
    cancelAnimationFrame: () => {}
  });
  // jsdom has no 2D canvas; a recording context is enough for painting.
  dom.window.HTMLCanvasElement.prototype.getContext = (() => ({ drawImage() {} })) as never;

  const runFrames = () =>
    act(() => {
      const queued = frameQueue;
      frameQueue = [];
      for (const callback of queued) callback(0);
    });

  let root: Root;
  let host: HTMLElement;
  let handle: DeviceStreamHandle;
  const Probe = (props: UseDeviceStreamOptions) => {
    handle = useDeviceStream(props);
    return null;
  };
  beforeEach(() => {
    frameQueue = [];
    host = document.createElement("div");
    document.body.appendChild(host);
    root = createRoot(host);
  });
  afterEach(() => {
    act(() => root.unmount());
    host.remove();
  });
  return {
    get handle() { return handle; },
    runFrames,
    async render(props: UseDeviceStreamOptions) {
      await act(async () => {
        root.render(createElement(Probe, props));
        await settle();
      });
    }
  };
}
