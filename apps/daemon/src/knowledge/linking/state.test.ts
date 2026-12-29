import assert from "node:assert/strict";
import { mkdir, readdir } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { emptyKnowledgeLinkingState } from "@orquester/config";
import { scratch } from "../../workflows/testing/scratch.ts";
import { LinkingStateFile } from "./state.ts";

test("a state.json that cannot be put in place fails the save and leaves no temp file", async () => {
  const dir = await scratch("kg-linking-state-");
  // A directory in its place: the write works, the rename does not.
  await mkdir(join(dir, "state.json"));
  await assert.rejects(new LinkingStateFile(join(dir, "state.json")).save(emptyKnowledgeLinkingState()));
  assert.deepEqual(await readdir(dir), ["state.json"]);
});
