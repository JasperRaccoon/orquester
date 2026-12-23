import test from "node:test";
import assert from "node:assert/strict";

import { activityClick, parseSidebarView, type SidebarPanelState } from "./sidebar-view.ts";

test("only a known panel id is a sidebar view; anything else is the projects tree", () => {
  assert.equal(parseSidebarView("workflows"), "workflows");
  assert.equal(parseSidebarView("projects"), "projects");
  // "profile" is Agent Profiles now (the old per-agent editor is Settings → Agent config): a stored pick opens it.
  assert.equal(parseSidebarView("profile"), "profile");
  for (const bad of [null, undefined, "", "Workflows", "prompts", 1, {}]) {
    assert.equal(parseSidebarView(bad), "projects");
  }
});

test("clicking the showing view hides the panel, and clicking it again (or another view) shows it", () => {
  const open: SidebarPanelState = { view: "projects", collapsed: false, overlayOpen: false };
  const hidden = activityClick(open, "projects", false);
  assert.equal(hidden.collapsed, true);
  assert.equal(activityClick(hidden, "projects", false).collapsed, false);
  assert.deepEqual(activityClick(hidden, "workflows", false), { view: "workflows", collapsed: false, overlayOpen: false });
  assert.deepEqual(activityClick(open, "workflows", false), { view: "workflows", collapsed: false, overlayOpen: false });
});

test("in overlay mode a click opens the view over the main area, and the showing view's button closes it", () => {
  const closed: SidebarPanelState = { view: "projects", collapsed: false, overlayOpen: false };
  const shown = activityClick(closed, "projects", true);
  assert.equal(shown.overlayOpen, true);
  assert.equal(activityClick(shown, "projects", true).overlayOpen, false);
  assert.deepEqual(activityClick(shown, "workflows", true), { view: "workflows", collapsed: false, overlayOpen: true });
});
