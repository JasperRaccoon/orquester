/** The Grok catalogue: models, defaults and windows as `initialize._meta.modelState` states them, and `grok inspect --json`. */

import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import type { InitializeResponse } from "./acp/_generated/schema.ts";
import { modelsFromInitialize, probeSkills } from "./probe.ts";

test("each model carries its `totalContextTokens` as its context window, when it states one", () => {
  const initialize = {
    protocolVersion: 1,
    _meta: {
      modelState: {
        currentModelId: "grok-code",
        availableModels: [
          { modelId: "grok-code", name: "Grok Code", _meta: { totalContextTokens: 500_000 } },
          { modelId: "grok-mini", name: "Grok Mini", _meta: { totalContextTokens: "lots" } },
          { modelId: "grok-old", name: "Grok Old", _meta: { totalContextTokens: 0 } },
          { modelId: "grok-bare", name: "Grok Bare" }
        ]
      }
    }
  } as unknown as InitializeResponse;
  const models = modelsFromInitialize(initialize);
  assert.deepEqual(
    models.map((model) => [model.slug, model.contextWindow, model.isDefault === true, model.autoCompact]),
    [
      ["grok-code", 500_000, true, { key: "grok-code", maxTokens: 475_000, defaultTokens: 425_000 }],
      ["grok-mini", undefined, false, undefined],
      ["grok-old", undefined, false, undefined],
      ["grok-bare", undefined, false, undefined]
    ]
  );
});

test("a skill's text survives a character split between two reads of `grok inspect --json`", async () => {
  const dir = await mkdtemp(join(tmpdir(), "orq-grok-probe-"));
  try {
    // `sh inspect --json`, in a directory that has an `inspect` script. More than one pipe read of three-byte characters.
    const description = "\u2014".repeat(200_000);
    await writeFile(join(dir, "inspect"), "cat skills.json\n");
    await writeFile(join(dir, "skills.json"), JSON.stringify({ skills: [{ name: "pdf", source: { path: "/skills/pdf" }, description }] }));
    const skills = await probeSkills("/bin/sh", { PATH: process.env.PATH ?? "" }, dir, undefined);
    assert.equal(skills?.length, 1);
    assert.ok(skills[0].description === description, "no replacement character");
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("a `grok inspect` that gives no skills to read is logged with why", async () => {
  const dir = await mkdtemp(join(tmpdir(), "orq-grok-probe-"));
  try {
    const failures: [script: string, error: string][] = [
      ["echo 'bad config, Bearer abc.def' >&2\nexit 3\n", "grok inspect --json exited with code 3: bad config, Bearer [redacted]"],
      ["echo nonsense\n", "grok inspect --json printed no report that reads"]
    ];
    for (const [script, error] of failures) {
      await writeFile(join(dir, "inspect"), script);
      const warnings: unknown[] = [];
      const logger = { warn: (message: string, detail?: unknown) => warnings.push([message, detail]) };
      assert.equal(await probeSkills("/bin/sh", { PATH: process.env.PATH ?? "" }, dir, logger), null);
      assert.deepEqual(warnings, [["grok: could not list the skills", { error }]]);
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});
