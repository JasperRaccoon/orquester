import assert from "node:assert/strict";
import { it } from "node:test";
import { processIconKind } from "./process-icons";

it("a Node process whose comm name is MainThread shows the tool it runs, else Node", () => {
  assert.deepEqual(processIconKind({ name: "MainThread", cmdline: "node node_modules/.bin/vite --host 127.0.0.1" }), { brand: "vite" });
  assert.deepEqual(processIconKind({ name: "MainThread", cmdline: "node server.js" }), { brand: "nodedotjs" });
});
