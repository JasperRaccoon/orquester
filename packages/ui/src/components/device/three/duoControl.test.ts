// Adapted from T3 Code (MIT, Copyright 2026 T3 Tools Inc.): packages/client-runtime/src/device/duoControl.test.ts
import assert from "node:assert/strict";
import { it, mock, type Mock } from "node:test";
import { createDuoPinch, duoDeviceOrientation, duoPose, duoView } from "./duoControl.ts";

const lastArgs = (fn: Mock<(...args: any[]) => unknown>) => fn.mock.calls.at(-1)?.arguments;

it("pinches only a hit device, accumulates independently of native readback, clamps and cancels", () => {
  let confirmed = 90;
  const change = mock.fn((_angle: number | null) => {});
  const pinch = createDuoPinch({
    angle: () => confirmed,
    contains: (x, y) => x > 0.2 && y > 0.2,
    change,
  });
  assert.equal(pinch.begin(0.1, 0.5), false);
  pinch.move(1);
  assert.equal(change.mock.callCount(), 0);
  assert.equal(pinch.begin(0.5, 0.5), true);
  pinch.move(0.25);
  const first = lastArgs(change)![0] as number;
  assert.ok(first > 90 && first < 180);
  confirmed = 0;
  pinch.move(0.25);
  assert.ok((lastArgs(change)![0] as number) > first, "native readback cannot rewind an ongoing pinch");
  pinch.move(2);
  assert.deepEqual(lastArgs(change), [180]);
  pinch.move(-3);
  assert.deepEqual(lastArgs(change), [0]);
  pinch.move(NaN);
  assert.ok(change.mock.calls.every(({ arguments: [angle] }) => angle === null || Number.isFinite(angle)), "non-finite pinch input must not reach native angle control");
  pinch.end();
  assert.deepEqual(lastArgs(change), [null]);
  const count = change.mock.callCount();
  pinch.move(1);
  pinch.end();
  assert.equal(change.mock.callCount(), count);
  assert.equal(pinch.active, false);
});

const inner = { width: 2007, height: 2853, orientation: "landscape_left" as const };

it("shows a simulator that reports its hinge as it is, whatever the 3D model was folded to", () => {
  const screen = { ...inner, screenId: 3, supportsHingeAngle: true, hingeAngle: 90, hingePose: "laptop" as const };
  assert.deepEqual(duoView(screen, 0), { panel: 3, screen });
  assert.equal(duoPose(screen, null), "laptop");
  assert.equal(duoPose(screen, { control: "angle", value: 0 }), "closed");
});

it("folds the 3D model alone without a reported hinge: the picture stays on its display", () => {
  // No display is named: the picture's shape tells it.
  assert.deepEqual(duoView(inner, null), { panel: 3, screen: { ...inner, screenId: 3, hingeAngle: 180 } });
  assert.deepEqual(duoView({ ...inner, width: 1398, height: 2034 }, null).screen.hingeAngle, 0);
  assert.deepEqual(duoView(inner, 90), { panel: 3, screen: { ...inner, screenId: 3, hingeAngle: 90 } });
  const closed = duoView(inner, 0);
  assert.deepEqual(closed, { panel: 3, screen: { ...inner, screenId: 1, hingeAngle: 0, orientation: "portrait" } });
  assert.equal(duoPose(closed.screen, null), "closed");
  // Turned while closed: the cover's upright is the inner display's landscape.
  assert.equal(duoDeviceOrientation(closed, "portrait"), "landscape_left");
  assert.equal(duoDeviceOrientation(duoView(inner, 90), "portrait"), "portrait");
});
