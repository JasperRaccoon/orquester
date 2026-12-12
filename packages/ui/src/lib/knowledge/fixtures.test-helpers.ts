// Shared fixtures for the knowledge store, wiring and Knowledge view tests.

import type {
  KnowledgeCollectionView,
  KnowledgeCollectionsResponse,
  KnowledgeEntry,
  KnowledgeEntrySummary,
  KnowledgeGraphNode,
  KnowledgeGraphUpdatePreview,
  KnowledgeGraphView,
  KnowledgeGraphsResponse,
  KnowledgeStatus,
  PluginInfo
} from "@orquester/api";

export function status(overrides: Partial<KnowledgeStatus> = {}): KnowledgeStatus {
  return {
    enabled: true,
    installed: true,
    entries: 2,
    concepts: 3,
    edges: 2,
    collections: 2,
    failedEntries: 0,
    linking: { state: "idle" },
    lastRun: null,
    recentRuns: [],
    workers: [],
    tokens: { week: { in: 0, out: 0 }, total: { in: 0, out: 0 } },
    lastError: null,
    ...overrides
  };
}

export function collection(overrides: Partial<KnowledgeCollectionView> = {}): KnowledgeCollectionView {
  return {
    id: "kc_seo",
    name: "SEO",
    description: "Ranking in search engines",
    color: "chart-1",
    createdAt: "2026-10-20T10:00:00.000Z",
    updatedAt: "2026-10-20T10:00:00.000Z",
    entryCount: 1,
    profiles: [],
    ...overrides
  };
}

export function collections(list: KnowledgeCollectionView[] = [collection(), collection({ id: "kc_ads", name: "Ads", color: "chart-2" })]): KnowledgeCollectionsResponse {
  return { collections: list, unfiledCount: 0, totalEntries: list.reduce((sum, c) => sum + c.entryCount, 0) };
}

/** A graph of the graphs list: the root graph ("Main", open) unless overridden. */
export function graph(overrides: Partial<KnowledgeGraphView> = {}): KnowledgeGraphView {
  return {
    id: "kg_root000000",
    name: "Main",
    description: "",
    globalChats: true,
    subject: "",
    root: true,
    createdAt: "2026-10-20T10:00:00.000Z",
    updatedAt: "2026-10-20T10:00:00.000Z",
    entries: 2,
    concepts: 3,
    collections: 2,
    failedEntries: 0,
    linking: { state: "idle" },
    tokens: { week: { in: 0, out: 0 }, total: { in: 0, out: 0 } },
    profiles: [],
    searchable: true,
    error: null,
    ...overrides
  };
}

/** A private second graph. */
export const legalGraph = (overrides: Partial<KnowledgeGraphView> = {}): KnowledgeGraphView =>
  graph({ id: "kg_legal00000", name: "Legal", description: "Company documents", globalChats: false, root: false, subject: "Contracts.", entries: 1, concepts: 0, collections: 1, ...overrides });

export function graphs(list: KnowledgeGraphView[] = [graph(), legalGraph()]): KnowledgeGraphsResponse {
  return { graphs: list, defaultGraphId: list[0]?.id ?? null };
}

export function entry(overrides: Partial<KnowledgeEntry> = {}): KnowledgeEntry {
  return {
    id: "ke_aaaaaaaaaaaa",
    title: "Alternatives pages",
    kind: "post",
    author: "Hridoy",
    handle: "hridoyreh",
    url: "https://x.com/hridoyreh/status/1",
    postedAt: "2026-10-11",
    savedAt: "2026-10-20T10:00:00.000Z",
    updatedAt: "2026-10-20T10:00:00.000Z",
    savedFrom: { by: "agent", sessionId: "s1" },
    collections: ["kc_seo"],
    contentHash: "abc",
    linkState: "linked",
    body: "Make a page for every competitor: [competitor] vs [you].",
    ...overrides
  };
}

export function summary(overrides: Partial<KnowledgeEntrySummary> = {}): KnowledgeEntrySummary {
  const { body: _body, ...meta } = entry();
  return { ...meta, snippet: "Make a page for every competitor", linkCount: 2, citation: "[c](orquester-knowledge:entry/ke_aaaaaaaaaaaa)", ...overrides };
}

export function node(overrides: Partial<KnowledgeGraphNode> = {}): KnowledgeGraphNode {
  return { id: "tactic-alternatives", name: "Alternatives pages", type: "Tactic", confidence: 0.9, collections: ["kc_seo"], entryCount: 1, degree: 1, ...overrides };
}

export function knowledgePlugin(enabled: boolean, overrides: Partial<PluginInfo> = {}): PluginInfo {
  return {
    id: "knowledge-graph",
    name: "Knowledge Graph",
    description: "",
    source: { label: "SenolIsci/mykg", url: "https://github.com/SenolIsci/mykg" },
    provider: "Community",
    scope: "global",
    updates: true,
    platform: "supported",
    enabled,
    enabledWorkspaces: [],
    current: null,
    previous: null,
    skippedVersion: null,
    lastCheckAt: null,
    lastError: null,
    job: "idle",
    ...overrides
  };
}

/**
 * An update preview for the copy "Main (2)" (the approved mockup's figures): the file adds 18
 * documents, updates 6 and removes 2, adds, renames and removes a collection (the removed one
 * selected by the Agent Profile "Sales", kept under Keep their own: a document of the copy's is
 * in it); here, 12 documents were saved, one of the file's edited, one deleted, and the
 * collection "Mine" (selected by "Partner") created.
 */
export function updatePreview(overrides: Partial<KnowledgeGraphUpdatePreview> = {}): KnowledgeGraphUpdatePreview {
  return {
    previewId: "kgu_preview01",
    expiresAt: "2026-12-12T11:12:00.000Z",
    graph: legalGraph({ id: "kg_imp0000000", name: "Main (2)", prompts: "original", subject: "", entries: 144, concepts: 3314, collections: 6 }),
    // Midday UTC: the same calendar day in every time zone a test machine has.
    file: { graphName: "Main", exportedAt: "2026-12-12T12:42:00.000Z" },
    lastReceived: { exportedAt: "2026-12-03T11:00:00.000Z", at: "2026-12-03T12:00:00.000Z" },
    exact: true,
    older: false,
    nothingToUpdate: false,
    fileChanges: {
      added: { count: 18, items: [{ id: "ke_add000000001", title: "Comparison pages that rank" }, { id: "ke_add000000002", title: "Programmatic SEO at scale" }] },
      updated: {
        count: 6,
        items: [
          {
            id: "ke_upd000000001",
            title: "Pricing page teardown",
            changedIn: "file",
            fields: ["body"],
            body: {
              parts: [
                { kind: "same", paragraphs: 2 },
                { kind: "removed", text: "Three tiers, monthly only." },
                { kind: "added", text: "Three tiers, monthly or yearly." },
                { kind: "same", paragraphs: 1 },
                { kind: "added", text: "A free tier for students." }
              ],
              truncated: false
            }
          },
          {
            id: "ke_upd000000002",
            title: "Alternatives pages",
            changedIn: "both",
            fields: ["title", "body"],
            titleHere: "Alternative pages",
            body: { parts: [{ kind: "removed", text: "One page per rival." }, { kind: "added", text: "One page per competitor." }], truncated: true }
          }
        ]
      },
      removed: { count: 2, items: [{ id: "ke_rem000000001", title: "Old ads playbook" }, { id: "ke_rem000000002", title: "Retired pricing test" }] },
      collections: {
        added: [{ id: null, name: "Legal ops", profiles: [] }],
        renamed: [{ id: "kc_seo", name: "SEO & AI Search", nameHere: "SEO", profiles: [] }],
        removed: [{ id: "kc_oldads", name: "Old ads", profiles: [{ id: "p_sales", name: "Sales" }] }]
      }
    },
    localChanges: {
      own: { count: 12, items: [{ id: "ke_own000000001", title: "Partner call notes" }] },
      edited: {
        count: 1,
        items: [
          {
            id: "ke_edt000000001",
            title: "Onboarding checklist",
            changedIn: "here",
            fields: ["body"],
            body: { parts: [{ kind: "removed", text: "Our own step." }, { kind: "same", paragraphs: 4 }], truncated: false }
          }
        ]
      },
      deleted: { count: 1, items: [{ id: "ke_del000000001", title: "Churn study" }] },
      collections: [{ id: "kc_mine", name: "Mine", profiles: [{ id: "p_partner", name: "Partner" }] }]
    },
    outcomes: {
      "keep-own": {
        entries: { before: 144, after: 166 },
        concepts: { before: 3314, after: 3402 },
        linking: { entries: 12, tasks: 14 },
        collectionsRemoved: [],
        entriesRemoved: 2
      },
      mirror: {
        entries: { before: 144, after: 154 },
        concepts: { before: 3314, after: 3402 },
        linking: { entries: 0, tasks: 0 },
        collectionsRemoved: [
          { id: "kc_oldads", name: "Old ads", profiles: [{ id: "p_sales", name: "Sales" }] },
          { id: "kc_mine", name: "Mine", profiles: [{ id: "p_partner", name: "Partner" }] }
        ],
        entriesRemoved: 14
      }
    },
    ...overrides
  };
}

export const event = (channel: string, type: string, payload: unknown) => ({
  id: `${channel}:1`,
  channel,
  type,
  createdAt: "2026-10-20T10:00:00.000Z",
  payload
});

/** Settles every promise already queued (no timers). */
export const flush = async () => {
  for (let i = 0; i < 20; i += 1) await Promise.resolve();
};
