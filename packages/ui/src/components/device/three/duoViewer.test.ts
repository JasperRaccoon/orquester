// Adapted from T3 Code (MIT, Copyright 2026 T3 Tools Inc.): packages/client-runtime/src/device/duoViewer.test.ts
import assert from "node:assert/strict";
import { afterEach, it, mock } from "node:test";
import {
  Group,
  Mesh,
  MeshBasicMaterial,
  PlaneGeometry,
  Texture,
} from "three";
import { createDuoViewer, type DuoViewer } from "./duoViewer.ts";
import type { DeviceRenderer, DeviceScreenSize } from "./types.ts";

const gpu = { instances: [] as { frames: number }[] };

/** Only substitutes WebGL; the viewer owns scheduling and model lifetime. */
class FakeRenderer {
  outputColorSpace = "";
  state = { frames: 0 };
  constructor() { gpu.instances.push(this.state); }
  setDrawingBufferSize() {}
  render() { this.state.frames++; }
  dispose() {}
  forceContextLoss() {}
}

type LoadedModel = { asset: Group; dispose: () => void };
const models = {
  resolve: (_model: LoadedModel) => {},
  signal: null as AbortSignal | null,
};
const loadModel = (_source: unknown, signal: AbortSignal) => {
  models.signal = signal;
  return new Promise<LoadedModel>((resolve) => {
    models.resolve = resolve;
  });
};

const stubbedGlobals = [
  "requestAnimationFrame",
  "cancelAnimationFrame",
  "matchMedia",
  "document",
] as const;
afterEach(() => {
  for (const name of stubbedGlobals) delete (globalThis as Record<string, unknown>)[name];
  gpu.instances.length = 0;
});

function fixture(options: Partial<Parameters<typeof createDuoViewer>[0]> = {}) {
  const pending = new Map<number, FrameRequestCallback>();
  let id = 0;
  const drawImage = mock.fn((_source: unknown, ..._rest: unknown[]) => {});
  Object.assign(globalThis, {
    requestAnimationFrame: (callback: FrameRequestCallback) => {
      pending.set(++id, callback);
      return id;
    },
    cancelAnimationFrame: (id: number) => pending.delete(id),
    matchMedia: () => ({ matches: true }),
    document: {
      createElement: () => ({
        width: 0,
        height: 0,
        getContext: () => ({
          fillRect() {},
          save() {},
          restore() {},
          translate() {},
          rotate() {},
          drawImage,
        }),
      }),
    },
  });
  const canvas = new EventTarget() as HTMLCanvasElement;
  const viewer = createDuoViewer({
    canvas,
    model: { id: "iphone-duo", url: "/duo.glb" },
    onUnavailable: mock.fn(),
    createRenderer: () => new FakeRenderer() as unknown as DeviceRenderer,
    createEnvironment: () => ({ texture: new Texture(), dispose() {} }),
    loadModel,
    ...options,
  });
  const draw = () => {
    const callbacks = [...pending.values()];
    pending.clear();
    callbacks.forEach((callback) => callback(0));
  };
  return { viewer, draw, state: gpu.instances[0]!, drawImage };
}

function asset() {
  const group = new Group();
  for (const [name, names] of [
    ["left-half", ["cover-display", "inner-display-left"]],
    ["right-half", ["inner-display-right"]],
  ] as const) {
    const leaf = new Group();
    leaf.name = name;
    for (const name of names) {
      const mesh = new Mesh(new PlaneGeometry(1, 2), new MeshBasicMaterial());
      if (name === "cover-display") mesh.geometry.rotateY(Math.PI);
      mesh.geometry.translate(
        name === "inner-display-right" ? 0.5 : -0.5,
        0,
        name === "cover-display" ? -0.05 : 0.05,
      );
      mesh.name = name;
      leaf.add(mesh);
    }
    group.add(leaf);
  }
  return group;
}

it("cancels loading and disposes a late model after unmount without installing or rendering it", async () => {
  const { viewer, draw, state } = fixture();
  viewer.resize(400, 700, 2);
  viewer.dispose();
  assert.equal(models.signal?.aborted, true);
  const dispose = mock.fn();
  models.resolve({ asset: asset(), dispose });
  await Promise.resolve();
  draw();
  assert.equal(dispose.mock.callCount(), 1);
  assert.equal(state.frames, 0);
});

it("places the phone by the first screen it learns, also when it was mounted before one", async () => {
  // Where the frame's top left shows, on a phone held upright (the inner display then reads landscape).
  const upright = { width: 2007, height: 2853, orientation: "landscape_left" as const, screenId: 3 };
  const touched = async (...screens: (typeof upright | null)[]) => {
    const { viewer } = fixture();
    viewer.resize(700, 700, 1);
    models.resolve({ asset: asset(), dispose() {} });
    await Promise.resolve();
    for (const screen of screens) viewer.setScreen(screen);
    viewer.frameUpdated(3, { width: 2007, height: 2853 } as HTMLCanvasElement);
    const point = viewer.screenPoint(0.35, 0.4);
    viewer.dispose();
    return point;
  };
  const expected = await touched(upright);
  assert.ok(expected, "the point is on the display");
  assert.deepEqual(await touched(null, upright), expected);
});

/** An open phone whose user pinches it to `angle`, which the simulator then reports as `folded`. */
async function pinched(angle: number, folded: Partial<DeviceScreenSize>, options?: Parameters<typeof fixture>[0]) {
  const open = { width: 2007, height: 2853, orientation: "landscape_left" as const, screenId: 3, hingeAngle: 180 };
  const { viewer, draw } = fixture(options);
  viewer.resize(700, 700, 1);
  models.resolve({ asset: asset(), dispose() {} });
  await Promise.resolve();
  viewer.setScreen(open);
  draw();
  assert.equal(viewer.beginHinge(0.5, 0.45), true);
  viewer.setHingePreview(angle, true);
  const screen: DeviceScreenSize = { ...open, hingeAngle: angle, ...folded };
  viewer.setScreen(screen);
  viewer.setHingePreview(null);
  draw();
  return { viewer, draw, screen };
}

it("turns with the simulator and folds with the toolbar after a pinch as before one", async () => {
  const held = { width: 2007, height: 2853, orientation: "portrait" as const, screenId: 3, hingeAngle: 120 };
  const touched = (viewer: DuoViewer, draw: () => void, screen: DeviceScreenSize) => {
    viewer.setScreen(screen);
    viewer.frameUpdated(3, { width: 2007, height: 2853 } as HTMLCanvasElement);
    draw();
    const point = viewer.screenPoint(0.45, 0.4);
    viewer.dispose();
    assert.ok(point, "the point is on the display");
    return [point.x.toFixed(3), point.y.toFixed(3)];
  };
  const fresh = async (screen: DeviceScreenSize) => {
    const { viewer, draw } = fixture();
    viewer.resize(700, 700, 1);
    models.resolve({ asset: asset(), dispose() {} });
    await Promise.resolve();
    return touched(viewer, draw, screen);
  };
  const turned = await pinched(120, {});
  assert.deepEqual(touched(turned.viewer, turned.draw, held), await fresh(held));
  const folded = await pinched(120, {});
  const half = { ...folded.screen, hingeAngle: 90 };
  assert.deepEqual(touched(folded.viewer, folded.draw, half), await fresh(half));
});

it("does not ask a phone pinched shut for the orientation its cover already has", async () => {
  const onOrientationRequested = mock.fn();
  const { viewer, draw } = await pinched(
    0,
    { width: 1398, height: 2034, screenId: 1, orientation: "portrait" },
    { onOrientationRequested },
  );
  viewer.setInteractionActive(true, "orbit");
  viewer.orbit(0.05, 0);
  viewer.setInteractionActive(false, "orbit");
  draw();
  assert.equal(onOrientationRequested.mock.callCount(), 0);
  viewer.dispose();
});

it("draws only a frame of the display the phone shows, never one left over from the other", async () => {
  const { viewer, drawImage } = fixture();
  const cover = {
    width: 1398,
    height: 2034,
    orientation: "portrait" as const,
    screenId: 1,
    hingeAngle: 90,
  };
  viewer.setScreen(cover);
  const closed = { width: 1398, height: 2034 } as HTMLCanvasElement;
  viewer.frameUpdated(1, closed);
  assert.equal(drawImage.mock.calls.at(-1)?.arguments[0], closed);
  const uploads = drawImage.mock.callCount();
  viewer.frameUpdated(3, closed);
  viewer.setScreen({ ...cover, width: 2007, height: 2853, screenId: 3 });
  viewer.frameUpdated(3, closed);
  assert.equal(drawImage.mock.callCount(), uploads);
  const inner = { width: 2007, height: 2853 } as HTMLCanvasElement;
  viewer.frameUpdated(3, inner);
  assert.equal(drawImage.mock.calls.at(-1)?.arguments[0], inner);
  viewer.dispose();
});
