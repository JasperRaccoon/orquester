import assert from "node:assert/strict";
import test from "node:test";

import { MOBILE_SECTION_ORDER, RIGHT_RAIL_PANEL_ORDER, visibleRailPanels } from "./panels.ts";

test("the Device and Secrets panels are offered on desktop and phone only while their plugin is on", () => {
  for (const panels of [RIGHT_RAIL_PANEL_ORDER, MOBILE_SECTION_ORDER]) {
    assert.equal(visibleRailPanels(panels, { devices: false, secrets: true }).includes("device"), false);
    assert.equal(visibleRailPanels(panels, { devices: true, secrets: false }).includes("device"), true);
    assert.equal(visibleRailPanels(panels, { devices: true, secrets: false }).includes("secrets"), false);
    assert.equal(visibleRailPanels(panels, { devices: false, secrets: true }).includes("secrets"), true);
  }
});
