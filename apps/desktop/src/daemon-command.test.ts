import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, test } from "node:test";

import { daemonCommand } from "./daemon-command";

let root = "";
beforeEach(() => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), "orq-daemon-command-"));
});
afterEach(() => fs.rmSync(root, { recursive: true, force: true }));

function ship(id: string): void {
  const dir = path.join(root, "resources", "daemon");
  fs.mkdirSync(path.join(dir, "assets"), { recursive: true });
  fs.writeFileSync(path.join(dir, "build-id"), `${id}\n`);
  fs.writeFileSync(path.join(dir, "orquester-daemon"), id);
  fs.writeFileSync(path.join(dir, "node"), "shipped");
}

function command(env: NodeJS.ProcessEnv, electron = "/mount/orquester"): string {
  const input = { packaged: true, resourcesPath: path.join(root, "resources"), repoRoot: root, installDir: path.join(root, "builds"), electron, env };
  return daemonCommand(input).command;
}

test("an AppImage's daemon runs from a copy that outlives the mount, with this run's Electron as its node", () => {
  ship("one");
  assert.equal(command({}), path.join(root, "resources/daemon/orquester-daemon"), "any other package runs it in place");

  // A copy cut short by a crash, under the name it would get and under a temporary one.
  fs.mkdirSync(path.join(root, "builds/one"), { recursive: true });
  fs.mkdirSync(path.join(root, "builds/.one.x"));
  const installed = path.join(root, "builds/one/orquester-daemon");
  assert.equal(command({ APPIMAGE: "/x.AppImage" }), installed);
  assert.equal(fs.readFileSync(installed, "utf8"), "one");
  assert.deepEqual(fs.readdirSync(path.join(root, "builds")), ["one"]);

  const electron = path.join(root, "it's electron");
  fs.writeFileSync(electron, '#!/bin/sh\necho "$ELECTRON_RUN_AS_NODE $*"\n', { mode: 0o755 });
  command({ APPIMAGE: "/x.AppImage" }, electron);
  assert.equal(execFileSync(path.join(root, "builds/one/node"), ["a b", "c"], { encoding: "utf8" }), "1 a b c\n");
});

test("the build used before the current one stays, for an agent host still running from it; older ones go", () => {
  for (const [index, id] of ["one", "two", "three"].entries()) {
    ship(id);
    command({ APPIMAGE: "/x.AppImage" });
    const at = new Date(1_700_000_000_000 + index * 1000);
    fs.utimesSync(path.join(root, "builds", id), at, at);
  }
  assert.deepEqual(fs.readdirSync(path.join(root, "builds")).sort(), ["three", "two"]);
});
