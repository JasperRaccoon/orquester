import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, it } from "node:test";
import { growSchemaResume, mykgSessionPaths } from "./mykg-files.ts";

const roots: string[] = [];
after(async () => {
  await Promise.all(roots.map((root) => rm(root, { recursive: true, force: true })));
});

const STARTED = "2026-10-23T09:30:00.000Z";
const GROW = "09:44:00 [INFO] mykg.cli — Command: /venv/bin/mykg extract-graph /in --session s --update --append-with-grow-schema";
const PICKED = "09:45:00 [INFO] mykg.steps.pass2 — Step 6 — grow_schema back-fill: re-extracting 1 old file(s), chunks {'ke_old000000001.md': [1]}";

async function session(log: Record<string, string[]>) {
  const dir = await mkdtemp(join(tmpdir(), "orq-mykg-files-"));
  roots.push(dir);
  const paths = mykgSessionPaths(dir, "s");
  await mkdir(paths.intermediate, { recursive: true });
  const flattened = { status: "done", completed_at: "2026-10-23T09:45:00.000000+00:00" };
  await writeFile(join(paths.intermediate, "pipeline_state.json"), JSON.stringify({ status: "running", steps: { schema_flatten: flattened } }));
  for (const [name, lines] of Object.entries(log)) await writeFile(join(paths.root, name), `${lines.join("\n")}\n`);
  return paths;
}

describe("growSchemaResume", () => {
  it("redoes nothing once Pass 2 began after the back-fill, grows again when the attempt never reached it, and reads a rotated log", async () => {
    const finished = await session({ "run.log": [GROW, PICKED, "09:50:00 [INFO] mykg.pass2 — Pass 2 batched — 3 file(s), 3 chunk(s) → 3 batch(es)"] });
    assert.deepEqual(await growSchemaResume(finished, STARTED), { kind: "update", backfill: [] });

    const undecided = await session({ "run.log": [GROW, "09:45:00 [INFO] mykg.orchestrator — DONE schema_flatten"] });
    assert.deepEqual(await growSchemaResume(undecided, STARTED), { kind: "grow" });

    // The attempt's start rotated out to run.log.1; the back-fill it picked is in run.log.
    const rotated = await session({ "run.log.1": ["09:00:00 [INFO] mykg.cli — Command: /venv/bin/mykg extract-graph /in --session s --update", "…", GROW], "run.log": [PICKED] });
    assert.deepEqual(await growSchemaResume(rotated, STARTED), { kind: "update", backfill: ["ke_old000000001"] });
  });
});
