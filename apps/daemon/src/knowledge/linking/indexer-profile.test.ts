import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { resolveForAgent } from "../../session-profiles/resolve.ts";
import { SessionProfileService } from "../../session-profiles/service.ts";
import { SessionProfileStore } from "../../session-profiles/store.ts";
import { scratch } from "../../workflows/testing/scratch.ts";
import {
  KNOWLEDGE_INDEXER_PROFILE_ID,
  ensureKnowledgeIndexerProfile
} from "./indexer-profile.ts";

describe("the Knowledge indexer profile", () => {
  it("is ensured idempotently, hidden from users, empty, and launches Claude without built-in tools", async () => {
    const appdir = await scratch("orq-indexer-profile-");
    const store = new SessionProfileStore({ appdir });
    await store.init();
    const service = new SessionProfileService({ store });
    const changed: unknown[] = [];
    service.events.on("changed", (payload) => changed.push(payload));
    assert.equal(await ensureKnowledgeIndexerProfile(service), KNOWLEDGE_INDEXER_PROFILE_ID);
    assert.equal(await ensureKnowledgeIndexerProfile(service), KNOWLEDGE_INDEXER_PROFILE_ID);
    assert.equal(changed.length, 1, "prepared once, not on every ensure");
    assert.deepEqual((await service.list()).profiles, [], "never in a user-facing list");

    const source = await store.readSource(KNOWLEDGE_INDEXER_PROFILE_ID);
    assert.deepEqual(source.items, []);
    const claude = resolveForAgent(source, "claude");
    assert.deepEqual(claude.settings, { hideBuiltinSkills: true, claudeWorkflowTool: false, claudeBuiltinTools: false });
    assert.deepEqual([claude.skills, claude.commands, claude.mcpServers, claude.hooks, claude.plugins], [[], [], [], [], []]);
    for (const agent of ["codex", "grok", "opencode"] as const) assert.equal(resolveForAgent(source, agent).settings.hideBuiltinSkills, true);
  });

});
