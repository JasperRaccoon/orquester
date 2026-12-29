/**
 * Settings → Git hosting in a DOM: when an account says its token expires.
 */

import assert from "node:assert/strict";
import { afterEach, before, it, mock } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import type { AccountSummary } from "@orquester/api";
import { installDom } from "../../testing/dom";

// Loaded once the DOM globals exist: React DOM reads them when it loads.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let GitHostingSettings: typeof import("./GitHostingSettings").GitHostingSettings;
let useAppStore: typeof import("../../store/app").useAppStore;

let root: Root | null = null;

installDom({ pretendToBeVisual: true });

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ GitHostingSettings } = await import("./GitHostingSettings"));
  ({ useAppStore } = await import("../../store/app"));
});

afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  document.body.replaceChildren();
});

it("a token's expiry date is that day where the user is, not the day before", async () => {
  const zone = process.env.TZ;
  process.env.TZ = "America/New_York";
  mock.timers.enable({ apis: ["Date"], now: new Date(2027, 0, 14, 20) });
  try {
    const account: AccountSummary = {
      id: "a1",
      label: "Work",
      provider: "bitbucket-cloud",
      login: "ana",
      githubLogin: "ana",
      host: "bitbucket.org",
      gitName: "Ana",
      gitEmail: "ana@example.com",
      publicKey: "ssh-ed25519 AAAA",
      repoAccess: true,
      tokenExpiresAt: "2027-01-15",
      createdAt: "2026-01-15T00:00:00.000Z"
    };
    useAppStore.setState({ accounts: [account], loadAccounts: async () => undefined } as never);
    root = createRoot(document.body.appendChild(document.createElement("div")));
    await act(async () => root!.render(createElement(GitHostingSettings)));
    const badge = document.querySelector('[title^="Token expires"]');
    assert.equal(badge?.textContent, "Expires in 1d");
    assert.equal(badge?.getAttribute("title"), `Token expires ${new Date(2027, 0, 15).toLocaleDateString()}`);
  } finally {
    mock.timers.reset();
    if (zone === undefined) delete process.env.TZ;
    else process.env.TZ = zone;
  }
});
