import assert from "node:assert/strict";
import test from "node:test";

import { isTailnetHost } from "./tailnet-address.ts";

test("isTailnetHost: MagicDNS names and Tailscale IPv6 literals", () => {
  assert.equal(isTailnetHost("ryzen7700.taila64f1b.ts.net"), true);
  assert.equal(isTailnetHost("RYZEN7700.taila64f1b.ts.net."), true);
  assert.equal(isTailnetHost("[fd7a:115c:a1e0::1]"), true);
  assert.equal(isTailnetHost("[FD7A:115C:A1E0:ab12::1%utun4]"), true);
  assert.equal(isTailnetHost("fd7a:115c:a1e1::1"), false, "a ULA outside Tailscale's /48");
  assert.equal(isTailnetHost("fd7a:115c::1"), false, "the /48's first groups compressed away");
  assert.equal(isTailnetHost("100.80.44.62"), false);
  assert.equal(isTailnetHost("orq.example.com"), false);
  assert.equal(isTailnetHost("ts.net.example.com"), false);
});
