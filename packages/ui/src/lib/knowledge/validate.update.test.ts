import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS, KNOWLEDGE_GRAPH_UPDATE_LIST_MAX } from "@orquester/api";

import { legalGraph, updatePreview } from "./fixtures.test-helpers.ts";
import { parseApplyKnowledgeGraphUpdateResponse, parseKnowledgeGraphUpdatePreview } from "./validate.ts";
import { ApiClient } from "../api-client.ts";
import type { TransportRequest, Transporter } from "../transporter.ts";

/** The preview as JSON, with `edit` applied to a copy of it. */
const wire = (edit: (raw: Record<string, any>) => void = () => undefined): Record<string, any> => {
  const raw = JSON.parse(JSON.stringify(updatePreview())) as Record<string, any>;
  edit(raw);
  return raw;
};

describe("an update preview", () => {
  it("reads as the daemon sent it", () => {
    assert.deepEqual(parseKnowledgeGraphUpdatePreview(wire()), updatePreview());
  });

  it("is unreadable as a whole when a part the dialog shows is missing or not of its shape", () => {
    const broken: Array<(raw: Record<string, any>) => void> = [
      (raw) => delete raw.previewId,
      (raw) => (raw.graph = { name: "no id" }),
      (raw) => delete raw.outcomes.mirror,
      (raw) => (raw.outcomes["keep-own"].entries = { before: 144 }),
      (raw) => (raw.fileChanges.added = [{ id: "ke_x", title: "a bare array" }]),
      (raw) => delete raw.fileChanges.collections,
      (raw) => (raw.localChanges.own.items = "12"),
      (raw) => (raw.localChanges.collections = null)
    ];
    for (const edit of broken) assert.equal(parseKnowledgeGraphUpdatePreview(wire(edit)), null, String(edit));
  });

  it("leaves out the items it cannot read, keeps at most the contract's many, and never counts fewer than it keeps", () => {
    const many = Array.from({ length: KNOWLEDGE_GRAPH_UPDATE_LIST_MAX + 5 }, (_, i) => ({ id: `ke_${String(i).padStart(12, "0")}`, title: `Doc ${i}` }));
    const preview = parseKnowledgeGraphUpdatePreview(
      wire((raw) => {
        raw.fileChanges.added = { count: 1, items: many };
        raw.fileChanges.removed.items.push({ title: "no id" }, "junk");
        raw.fileChanges.updated.items[0].changedIn = "elsewhere";
        raw.fileChanges.updated.items[0].fields = ["body", "colour", "body"];
        raw.fileChanges.collections.removed.push({ id: "kc_x" });
      })
    )!;
    assert.equal(preview.fileChanges.added.items.length, KNOWLEDGE_GRAPH_UPDATE_LIST_MAX);
    assert.equal(preview.fileChanges.added.count, many.length);
    assert.deepEqual(preview.fileChanges.removed, updatePreview().fileChanges.removed);
    assert.equal(preview.fileChanges.updated.items[0]!.changedIn, "unknown", "a source this build does not know cannot be told");
    assert.deepEqual(preview.fileChanges.updated.items[0]!.fields, ["body"]);
    assert.deepEqual(preview.fileChanges.collections.removed, updatePreview().fileChanges.collections.removed);
  });

  it("cuts a body diff at the contract's length and says so", () => {
    const long = "x".repeat(KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS - 10);
    const preview = parseKnowledgeGraphUpdatePreview(
      wire((raw) => {
        raw.fileChanges.updated.items[0].body = {
          parts: [{ kind: "removed", text: long }, { kind: "same", paragraphs: 3 }, { kind: "added", text: "y".repeat(50) }, { kind: "added", text: "never shown" }],
          truncated: false
        };
      })
    )!;
    assert.deepEqual(preview.fileChanges.updated.items[0]!.body, {
      parts: [{ kind: "removed", text: long }, { kind: "same", paragraphs: 3 }, { kind: "added", text: "y".repeat(10) }],
      truncated: true
    });
  });

  it("reads anything but an explicit `true` as an inexact comparison, and a newer file", () => {
    const preview = parseKnowledgeGraphUpdatePreview(wire((raw) => ((raw.exact = "yes"), (raw.older = 1), (raw.lastReceived = { exportedAt: null }))))!;
    assert.equal(preview.exact, false);
    assert.equal(preview.older, false);
    assert.equal(preview.lastReceived, null);
  });
});

describe("an applied update's answer", () => {
  it("is the copy, the choice and what was done; unreadable without the copy or a known choice", () => {
    const graph = legalGraph({ id: "kg_imp0000000", name: "Main (2)" });
    const done = { graph, mode: "keep-own", applied: { added: 18, updated: 6, removed: 2, linking: 12 } };
    assert.deepEqual(parseApplyKnowledgeGraphUpdateResponse(done), done);
    assert.deepEqual(parseApplyKnowledgeGraphUpdateResponse({ ...done, applied: { added: "18" } })?.applied, { added: 0, updated: 0, removed: 0, linking: 0 });
    assert.equal(parseApplyKnowledgeGraphUpdateResponse({ ...done, mode: "merge" }), null);
    assert.equal(parseApplyKnowledgeGraphUpdateResponse({ ...done, graph: null }), null);
  });
});

describe("the client's graph file calls", () => {
  const fake = () => {
    const sent: TransportRequest[] = [];
    let answer: { status: number; data: unknown } = { status: 200, data: null };
    const transporter = {
      kind: "fake",
      request: async (req: TransportRequest) => (sent.push(req), { status: answer.status, ok: answer.status < 400, data: answer.data }),
      openStream: () => ({ close: () => undefined })
    } as unknown as Transporter;
    return { client: new ApiClient({ id: "c1" } as never, transporter), sent, answer: (next: { status: number; data: unknown }) => (answer = next) };
  };

  it("an import asks to be offered an update, and answers a new graph or the offer", async () => {
    const { client, sent, answer } = fake();
    const graph = legalGraph({ id: "kg_imp0000000", name: "Main (2)" });
    answer({ status: 201, data: { graph, imported: { entries: 144, collections: 6, concepts: 3314 } } });
    assert.deepEqual(await client.importKnowledgeGraph(new Uint8Array(4).buffer), { kind: "imported", graph, imported: { entries: 144, collections: 6, concepts: 3314 } });
    assert.deepEqual(sent[0]!.query, { offerUpdate: "1" });

    answer({ status: 200, data: { update: wire() } });
    assert.deepEqual(await client.importKnowledgeGraph(new Uint8Array(4).buffer), { kind: "update", preview: updatePreview() });

    // An offer this build cannot read is not taken for a new graph.
    answer({ status: 200, data: { update: wire((raw) => delete raw.outcomes) } });
    await assert.rejects(client.importKnowledgeGraph(new Uint8Array(4).buffer), /cannot read/);

    // A daemon from before updates ignores the flag and still refuses a graph already here.
    answer({ status: 409, data: { code: "KNOWLEDGE_GRAPH_EXISTS", message: "This graph is already on this server." } });
    await assert.rejects(client.importKnowledgeGraph(new Uint8Array(4).buffer), (error: { status?: number; body?: { code?: string } }) => error.status === 409 && error.body?.code === "KNOWLEDGE_GRAPH_EXISTS");
  });

  it("applies a preview to its copy, and cancels one", async () => {
    const { client, sent, answer } = fake();
    const graph = legalGraph({ id: "kg_imp0000000", name: "Main (2)" });
    answer({ status: 200, data: { graph, mode: "mirror", applied: { added: 1, updated: 0, removed: 0, linking: 0 } } });
    const done = await client.applyKnowledgeGraphUpdate("kg_imp0000000", { previewId: "kgu_preview01", mode: "mirror" });
    assert.equal(done.mode, "mirror");
    assert.deepEqual([sent[0]!.method, sent[0]!.path, sent[0]!.body], ["POST", "/api/knowledge/graphs/kg_imp0000000/update", { previewId: "kgu_preview01", mode: "mirror" }]);

    answer({ status: 200, data: { graph } });
    await assert.rejects(client.applyKnowledgeGraphUpdate("kg_imp0000000", { previewId: "kgu_preview01", mode: "keep-own" }), /cannot read/);

    answer({ status: 204, data: undefined });
    await client.cancelKnowledgeGraphUpdate("kg_imp0000000", "kgu_preview01");
    assert.deepEqual([sent[2]!.method, sent[2]!.path], ["DELETE", "/api/knowledge/graphs/kg_imp0000000/update/kgu_preview01"]);
  });
});
