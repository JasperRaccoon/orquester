import assert from "node:assert/strict";
import { it } from "node:test";
import { resolveDeviceModelId, type DeviceModelId } from "./model.ts";

it("matches simulator device names exactly and case-insensitively", () => {
  const cases: [string, DeviceModelId | null][] = [
    ["iphone 18 pro max", "iphone-18-pro-max"],
    ["iPhone 17 Pro", "iphone-18-pro"],
    ["iPad Air 11-inch (M4)", "ipad-a16"],
    ["iPad (A16)", "ipad-a16"],
    // Not prefixes or near names: those keep the procedural body.
    ["iPhone 17 Plus", null],
    ["iPhone 18 Pro (2nd generation)", null],
    [" iPhone 17", null],
    ["", null],
  ];
  for (const [name, id] of cases) assert.equal(resolveDeviceModelId("ios", name), id, name);
});

it("takes the profile's model when the device's own name has none", () => {
  assert.equal(resolveDeviceModelId("ios", "iPad Pro 13-inch", "ipad-pro-13"), "ipad-pro-13-m5");
  assert.equal(resolveDeviceModelId("ios", "my foldable", "iphone-duo"), "iphone-duo");
  assert.equal(resolveDeviceModelId("ios", "iPhone 17", "iphone-duo"), "iphone-17");
});

it("never gives an Android device an Apple model", () => {
  assert.equal(resolveDeviceModelId("android", "iPhone 17"), null);
  assert.equal(resolveDeviceModelId("android", "Pixel 9"), null);
});

it("matches Samsung emulator names and AVD profiles exactly and case-insensitively", () => {
  const cases: [string, DeviceModelId | null][] = [
    ["galaxy s26+", "galaxy-s26-plus"],
    ["GALAXY S26 ULTRA", "galaxy-s26-ultra"],
    ["galaxy-s26-plus", "galaxy-s26-plus"],
    ["orq-galaxy-z-fold8", "galaxy-z-fold8"],
    // Pixels and near names keep the procedural body.
    ["orq-pixel-9", null],
    ["Galaxy S26 Plus", null],
    ["Galaxy S26 FE", null],
    ["Galaxy Z Fold8 ", null],
    ["Samsung Galaxy S26", null],
  ];
  for (const [name, id] of cases) assert.equal(resolveDeviceModelId("android", name), id, name);
  assert.equal(resolveDeviceModelId("ios", "Galaxy S26"), null);
});
