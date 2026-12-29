/**
 * The Knowledge view in a DOM: the plugin's states, the graph view's node →
 * side panel, the List toggle, editing a collection and an entry, and a focus
 * request (a citation) selecting its entry. The graph canvas is a stand-in
 * that draws one button per concept.
 */

import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, describe, it, mock } from "node:test";
import { createElement, StrictMode } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";
import type {
  KnowledgeConceptDetail,
  KnowledgeEntriesQuery,
  KnowledgeEntryDetail,
  ApplyKnowledgeGraphUpdateRequest,
  KnowledgeGraphQuery,
  KnowledgeGraphResponse,
  KnowledgeGraphUpdatePreview,
  KnowledgeInsightsQuery,
  KnowledgeInsightsResponse,
  KnowledgeItemResponse,
  KnowledgeMergeRequest,
  KnowledgeSimilarityGraphResponse,
  UpdateKnowledgeCollectionRequest,
  UpdateKnowledgeEntryRequest
} from "@orquester/api";

import type { KnowledgeFocus } from "../../store/app";
import { collection, collections, entry, graph, graphs, knowledgePlugin, legalGraph, node, status, summary, updatePreview } from "../../lib/knowledge/fixtures.test-helpers";
import type { KnowledgeGraphCanvasProps } from "./KnowledgeGraphCanvas";

// Loaded once the DOM globals exist: react-dom decides at load time which DOM events it can use
// (a text field's `onChange` needs the `input` event).
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let useAppStore: typeof import("../../store/app").useAppStore;
let knowledgeStore: typeof import("../../lib/knowledge/store").knowledgeStore;
let resetKnowledge: typeof import("../../lib/knowledge/store").resetKnowledge;
let KnowledgeView: typeof import("./KnowledgeView").KnowledgeView;
let KnowledgeGraphUpdateDialog: typeof import("./KnowledgeGraphUpdateDialog").KnowledgeGraphUpdateDialog;

let dom: JSDOM;
const globals = [
  "window",
  "document",
  "HTMLElement",
  "HTMLInputElement",
  "HTMLTextAreaElement",
  "Node",
  "navigator",
  "KeyboardEvent",
  "MouseEvent",
  "FocusEvent",
  "Event"
] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/" });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, {
      value: (dom.window as unknown as Record<string, unknown>)[name],
      configurable: true,
      writable: true
    });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ useAppStore } = await import("../../store/app"));
  ({ knowledgeStore, resetKnowledge } = await import("../../lib/knowledge/store"));
  ({ KnowledgeView } = await import("./KnowledgeView"));
  ({ KnowledgeGraphUpdateDialog } = await import("./KnowledgeGraphUpdateDialog"));
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

/** The canvas stand-in: a button per node, marking the selected and the highlighted ones. */
const StubCanvas = ({ nodes, selectedId, highlightIds, layer, onSelect }: KnowledgeGraphCanvasProps) =>
  createElement(
    "div",
    { "data-testid": "canvas", "data-layer": layer ?? "concepts" },
    nodes.map((n) =>
      createElement(
        "button",
        { key: n.id, type: "button", "data-node": n.id, "data-selected": String(n.id === selectedId), "data-hit": String(highlightIds.has(n.id)), onClick: () => onSelect(n.id) },
        n.label
      )
    )
  );

const GRAPH: KnowledgeGraphResponse = {
  nodes: [
    node({ id: "tactic-alternatives", name: "Alternatives pages", degree: 1 }),
    node({ id: "tactic-vs", name: "Competitor vs you", collections: ["kc_seo", "kc_ads"], degree: 1 })
  ],
  edges: [{ id: "e1", type: "RELATED_TO", from: "tactic-alternatives", to: "tactic-vs", confidence: 0.8 }],
  truncated: false,
  totals: { nodes: 2, edges: 1 }
};

const CONCEPT: KnowledgeItemResponse = {
  kind: "concept",
  concept: {
    concept: { id: "tactic-alternatives", name: "Alternatives pages", type: "Tactic", confidence: 0.86, description: "A page per competitor.", aliases: [], attributes: {} },
    collections: ["kc_seo"],
    entries: [summary()],
    neighbors: [{ edge: GRAPH.edges[0]!, concept: { id: "tactic-vs", name: "Competitor vs you", type: "Tactic" } }]
  }
};

/** The concept answer for `id` (as the daemon answers it: under the id asked for). */
const conceptItem = (id: string): KnowledgeItemResponse =>
  CONCEPT.kind === "concept" && id !== CONCEPT.concept.concept.id ? { kind: "concept", concept: { ...CONCEPT.concept, concept: { ...CONCEPT.concept.concept, id } } } : CONCEPT;

const ENTRY: KnowledgeItemResponse = {
  kind: "entry",
  entry: { entry: entry(), concepts: [{ id: "tactic-alternatives", name: "Alternatives pages", type: "Tactic" }], related: [], citation: "" }
};

describe("the Knowledge view", () => {
  let root: Root;
  let calls: string[];
  let patches: Array<[string, UpdateKnowledgeCollectionRequest | UpdateKnowledgeEntryRequest]>;
  let initial: ReturnType<typeof useAppStore.getState>;

  const api = (entries: number, overrides: Record<string, unknown> = {}) => ({
    connection: { id: "c1" },
    getKnowledgeStatus: async () => (calls.push("status"), status({ entries })),
    listKnowledgeCollections: async () => (calls.push("collections"), collections([collection({ profiles: [{ id: "p1", name: "SaaS expert" }] }), collection({ id: "kc_ads", name: "Ads", color: "chart-2", entryCount: 0 })])),
    getKnowledgeGraph: async (query: KnowledgeGraphQuery = {}) => (calls.push(`graph:${query.focus ?? ""}`), GRAPH),
    searchKnowledge: async () => ({ hits: [], searched: [] }),
    getKnowledgeItem: async (id: string) => (calls.push(`item:${id}`), id.startsWith("ke_") ? ENTRY : conceptItem(id)),
    listKnowledgeEntries: async (query: KnowledgeEntriesQuery = {}) => (calls.push(`entries:${query.collection ?? "all"}`), { entries: [summary()], nextCursor: null }),
    createKnowledgeCollection: async () => (calls.push("create"), {}),
    updateKnowledgeCollection: async (id: string, req: UpdateKnowledgeCollectionRequest) => (patches.push([id, req]), {}),
    deleteKnowledgeCollection: async (id: string) => (calls.push(`delete-collection:${id}`), {}),
    updateKnowledgeEntry: async (id: string, req: UpdateKnowledgeEntryRequest) => (patches.push([id, req]), {}),
    deleteKnowledgeEntry: async (id: string) => (calls.push(`delete-entry:${id}`), {}),
    ...overrides
  });

  beforeEach(() => {
    initial = { ...useAppStore.getState() };
    const mount = dom.window.document.createElement("div");
    dom.window.document.body.replaceChildren(mount);
    root = createRoot(mount);
    calls = [];
    patches = [];
    resetKnowledge();
  });

  afterEach(() => {
    act(() => root.unmount());
    useAppStore.setState(initial, true);
    resetKnowledge();
  });

  const settle = async () => {
    await act(async () => {
      for (let i = 0; i < 20; i += 1) await Promise.resolve();
    });
  };

  const show = async (opts: { on?: boolean; entries?: number; focus?: KnowledgeFocus | null; api?: Record<string, unknown> } = {}) => {
    useAppStore.setState({ api: api(opts.entries ?? 2, opts.api) as never, plugins: [knowledgePlugin(opts.on ?? true)] });
    if (opts.on !== false) knowledgeStore.setState({ status: status({ entries: opts.entries ?? 2 }) });
    await act(async () => root.render(createElement(KnowledgeView, { focus: opts.focus ?? null, active: true, Canvas: StubCanvas })));
    await settle();
  };

  const doc = () => dom.window.document;
  const text = () => doc().body.textContent ?? "";
  const buttonNamed = (name: string) => {
    const found = [...doc().querySelectorAll("button")].find((b) => b.textContent?.trim() === name || b.getAttribute("aria-label") === name);
    assert.ok(found, `a button "${name}"`);
    return found as HTMLButtonElement;
  };
  const click = async (element: Element) => {
    await act(async () => {
      element.dispatchEvent(new dom.window.MouseEvent("click", { bubbles: true }));
    });
    await settle();
  };
  const type = async (input: HTMLInputElement | HTMLTextAreaElement, value: string) => {
    const proto = input instanceof dom.window.HTMLTextAreaElement ? dom.window.HTMLTextAreaElement.prototype : dom.window.HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, "value")!.set!;
    await act(async () => {
      setter.call(input, value);
      input.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
  };
  const inputLabelled = (label: string) => {
    const element = [...doc().querySelectorAll("label")].find((l) => l.textContent?.trim().replace(/ \(optional\)$/, "") === label);
    assert.ok(element, `a field "${label}"`);
    return doc().getElementById(element.htmlFor) as HTMLInputElement;
  };

  it("says the plugin is off, and offers its settings", async () => {
    await show({ on: false });
    assert.match(text(), /Knowledge Graph is off/);
    await click(buttonNamed("Open Plugins"));
    assert.equal(useAppStore.getState().settingsOpen, true);
    assert.equal(useAppStore.getState().settingsSection, "plugins");
  });

  it("a knowledge base that cannot be opened (its counts read 0) shows the error, not \"No entries yet\"", async () => {
    const refused = () => Object.assign(new Error("500"), { status: 500, body: { code: "KNOWLEDGE_ERROR", message: "The knowledge base could not be opened (EACCES). See the daemon log." } });
    await show({
      entries: 0,
      api: {
        getKnowledgeGraph: async () => {
          throw refused();
        }
      }
    });
    assert.match(text(), /The knowledge base could not be opened \(EACCES\)/);
    assert.doesNotMatch(text(), /No entries yet/);
  });

  it("opens on the graph; a concept opens its panel, and an entry in it opens the entry, with Back", async () => {
    await show();
    assert.ok(doc().querySelector('[data-testid="canvas"]'), "the graph view is first");
    assert.match(text(), /2 entries · 3 concepts · 2 collections/);
    assert.match(text(), /Linking idle/);

    await click(doc().querySelector('[data-node="tactic-alternatives"]')!);
    const panel = () => doc().querySelector('aside[aria-label="Concept details"], aside[aria-label="Entry details"]');
    assert.equal(panel()?.getAttribute("aria-label"), "Concept details");
    assert.match(panel()!.textContent!, /Tactic · 86% confidence/);
    assert.match(panel()!.textContent!, /A page per competitor\./);
    assert.match(panel()!.textContent!, /Make a page for every competitor/, "the entry behind it, quoted");
    assert.match(panel()!.textContent!, /Linked to.*Competitor vs you/);
    assert.equal(doc().querySelector('[data-node="tactic-alternatives"]')?.getAttribute("data-selected"), "true");
    assert.ok(panel()!.querySelector('a[href="https://x.com/hridoyreh/status/1"]'), "Open post");

    const entryTitle = [...panel()!.querySelectorAll("button")].find((b) => b.textContent?.startsWith("Alternatives pages"))!;
    await click(entryTitle);
    assert.equal(panel()?.getAttribute("aria-label"), "Entry details");
    assert.match(panel()!.textContent!, /Make a page for every competitor: \[competitor\] vs \[you\]\./, "the full body");
    await click(buttonNamed("Back"));
    assert.equal(panel()?.getAttribute("aria-label"), "Concept details");
    await click(buttonNamed("Close panel"));
    assert.equal((panel()) === null, true);
  });

  it("toggles to the list: collections with counts and profiles, entry cards that open the entry", async () => {
    await show();
    const listRadio = [...doc().querySelectorAll('[role="radiogroup"][aria-label="View"] button')].find((b) => b.textContent === "List")!;
    await click(listRadio);
    assert.equal((doc().querySelector('[data-testid="canvas"]')) === null, true);
    const nav = doc().querySelector('nav[aria-label="Collections"]')!;
    assert.match(nav.textContent!, /All/);
    assert.match(nav.textContent!, /SEO.*SaaS expert/);
    assert.match(nav.textContent!, /Unfiled/);
    assert.ok(calls.includes("entries:all"));

    await click([...nav.querySelectorAll("button")].find((b) => b.textContent?.startsWith("Ads"))!);
    assert.ok(calls.includes("entries:kc_ads"));

    const card = [...doc().querySelectorAll("button[aria-pressed]")].find((b) => b.textContent?.includes("Alternatives pages"))!;
    await click(card);
    assert.equal(doc().querySelector("aside")?.getAttribute("aria-label"), "Entry details");
  });

  it("edits a collection and refetches the list; a taken name is refused before sending", async () => {
    await show();
    await click([...doc().querySelectorAll('[role="radiogroup"][aria-label="View"] button')].find((b) => b.textContent === "List")!);
    await click(buttonNamed("Edit SEO"));
    assert.ok(doc().querySelector('form[aria-label="Edit collection"]'));

    await type(inputLabelled("Name"), "ads");
    await click(buttonNamed("Save"));
    assert.match(text(), /There is already a collection named “ads”/);
    assert.deepEqual(patches, []);

    await type(inputLabelled("Name"), "Search");
    await click(doc().querySelector('[role="radio"][aria-label="Colour 4"]')!);
    const before = calls.filter((c) => c === "collections").length;
    await click(buttonNamed("Save"));
    assert.deepEqual(patches, [["kc_seo", { name: "Search", color: "chart-4" }]]);
    assert.equal((doc().querySelector('form[aria-label="Edit collection"]')) === null, true, "the dialog closed");
    assert.equal(calls.filter((c) => c === "collections").length, before + 1, "the collections were read again");
  });

  it("deleting a collection asks first and says what happens to its entries", async () => {
    await show();
    await click([...doc().querySelectorAll('[role="radiogroup"][aria-label="View"] button')].find((b) => b.textContent === "List")!);
    await click(buttonNamed("Edit SEO"));
    await click(buttonNamed("Delete"));
    assert.match(text(), /an entry with no other collection becomes Unfiled/);
    assert.ok(!calls.includes("delete-collection:kc_seo"));
    const confirm = [...doc().querySelectorAll("button")].filter((b) => b.textContent?.trim() === "Delete").pop()!;
    await click(confirm);
    assert.ok(calls.includes("delete-collection:kc_seo"));
  });

  it("deleting the collection the list is filtered to falls back to All before anything refetches", async () => {
    let deleted = false;
    // The collections read after the delete is slow, as over a network: whatever the view
    // refetches before it lands must not name the deleted collection.
    let release: (() => void) | null = null;
    const unknown = () =>
      Object.assign(new Error("404"), { status: 404, body: { code: "KNOWLEDGE_UNKNOWN_COLLECTION", message: "No collection kc_seo." } });
    await show({
      api: {
        listKnowledgeCollections: async () => {
          calls.push("collections");
          if (!deleted) return collections([collection(), collection({ id: "kc_ads", name: "Ads", color: "chart-2", entryCount: 0 })]);
          await new Promise<void>((resolve) => (release = resolve));
          return collections([collection({ id: "kc_ads", name: "Ads", color: "chart-2", entryCount: 0 })]);
        },
        listKnowledgeEntries: async (query: KnowledgeEntriesQuery = {}) => {
          calls.push(`entries:${query.collection ?? "all"}`);
          if (deleted && query.collection === "kc_seo") throw unknown();
          return { entries: [summary()], nextCursor: null };
        },
        deleteKnowledgeCollection: async (id: string) => {
          calls.push(`delete-collection:${id}`);
          deleted = true;
          return {};
        }
      }
    });
    await click([...doc().querySelectorAll('[role="radiogroup"][aria-label="View"] button')].find((b) => b.textContent === "List")!);
    const nav = () => doc().querySelector('nav[aria-label="Collections"]')!;
    await click([...nav().querySelectorAll("button")].find((b) => b.textContent?.startsWith("SEO"))!);
    assert.ok(calls.includes("entries:kc_seo"));

    await click(buttonNamed("Edit SEO"));
    await click(buttonNamed("Delete"));
    await click([...doc().querySelectorAll("button")].filter((b) => b.textContent?.trim() === "Delete").pop()!);
    assert.ok(release, "the collections are being read again");
    assert.doesNotMatch(text(), /no longer exists|No collection kc_seo/, "no error while the collections reload");
    await act(async () => release!());
    await settle();
    const after = calls.slice(calls.indexOf("delete-collection:kc_seo") + 1);
    assert.ok(!after.includes("entries:kc_seo"), `no read of the deleted collection (${after.join(", ")})`);
    assert.ok(after.includes("entries:all"), "All is read instead");
    assert.match(text(), /All entries/);
    assert.doesNotMatch(text(), /no longer exists|No collection kc_seo/);
  });

  it("a focus request selects its entry; editing it sends only what changed", async () => {
    await show({ focus: { kind: "entry", id: "ke_aaaaaaaaaaaa", nonce: 1 } });
    const panel = doc().querySelector("aside")!;
    assert.equal(panel.getAttribute("aria-label"), "Entry details");
    assert.ok(calls.includes("item:ke_aaaaaaaaaaaa"));

    await click(buttonNamed("Edit"));
    await type(inputLabelled("Title"), "Alternatives pages, revisited");
    await click([...doc().querySelectorAll('form[aria-label="Edit entry"] button[aria-pressed]')].find((b) => b.textContent === "Ads")!);
    await click(buttonNamed("Save"));
    assert.deepEqual(patches, [["ke_aaaaaaaaaaaa", { title: "Alternatives pages, revisited", collections: ["kc_ads", "kc_seo"] }]]);
    assert.equal((doc().querySelector('form[aria-label="Edit entry"]')) === null, true);
  });

  it("saving an entry sends nothing the user left alone, though it changed while the editor was open", async () => {
    let served = entry();
    await show({
      focus: { kind: "entry", id: served.id, nonce: 1 },
      api: { getKnowledgeItem: async () => ({ ...ENTRY, entry: { ...(ENTRY as { entry: KnowledgeEntryDetail }).entry, entry: served } }) }
    });
    await click(buttonNamed("Edit"));
    served = { ...served, body: "Rewritten by an agent." };
    await act(async () => knowledgeStore.setState((s) => ({ entriesRevision: s.entriesRevision + 1, changedEntryIds: [served.id] })));
    await settle();
    await type(inputLabelled("Title"), "Alternatives pages, revisited");
    await click(buttonNamed("Save"));
    assert.deepEqual(patches, [[served.id, { title: "Alternatives pages, revisited" }]]);
  });

  it("an entry saved after another was opened leaves that one's editor open", async () => {
    let saved: ((value: unknown) => void) | null = null;
    const serve = {
      getKnowledgeItem: async (id: string) => ({ ...ENTRY, entry: { ...(ENTRY as { entry: KnowledgeEntryDetail }).entry, entry: entry({ id }) } }),
      updateKnowledgeEntry: () => new Promise((resolve) => (saved = resolve))
    };
    await show({ focus: { kind: "entry", id: "ke_aaaaaaaaaaaa", nonce: 1 }, api: serve });
    await click(buttonNamed("Edit"));
    await type(inputLabelled("Title"), "First");
    await click(buttonNamed("Save"));
    await show({ focus: { kind: "entry", id: "ke_bbbbbbbbbbbb", nonce: 2 }, api: serve });
    await click(buttonNamed("Edit"));
    await type(inputLabelled("Title"), "Second");
    await act(async () => saved!({}));
    await settle();
    assert.equal(inputLabelled("Title").value, "Second", "still open, with what was typed");
  });

  it("a collection saved after its dialog was dismissed leaves the dialog opened next alone", async () => {
    const pending: Array<{ resolve: (value: unknown) => void; reject: (error: unknown) => void }> = [];
    await show({ api: { createKnowledgeCollection: () => new Promise((resolve, reject) => pending.push({ resolve, reject })) } });
    await click([...doc().querySelectorAll('[role="radiogroup"][aria-label="View"] button')].find((b) => b.textContent === "List")!);
    const createThenReopen = async () => {
      await click(buttonNamed("New collection"));
      await type(inputLabelled("Name"), "First");
      await click(buttonNamed("Create"));
      await act(async () => {
        doc().dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      });
      await settle();
      assert.equal(doc().querySelector('form[aria-label="New collection"]'), null, "dismissed while it saves");
      await click(buttonNamed("New collection"));
      await type(inputLabelled("Name"), "Second");
    };

    await createThenReopen();
    await act(async () => pending[0]!.resolve({}));
    await settle();
    assert.equal(inputLabelled("Name").value, "Second", "still open, with what was typed");
    await click(buttonNamed("Cancel"));

    await createThenReopen();
    await act(async () => pending[1]!.reject(Object.assign(new Error("409"), { status: 409, body: { code: "KNOWLEDGE_ERROR", message: "The first could not be saved." } })));
    await settle();
    assert.equal(inputLabelled("Name").value, "Second");
    assert.doesNotMatch(text(), /The first could not be saved/);
    assert.equal(buttonNamed("Create").disabled, false);
  });

  it("a concept asked for by a merged-away id becomes the kept concept it resolves to, without a Back to the old id", async () => {
    // The daemon answers a merged-away id with the concept it was merged into.
    await show({
      focus: { kind: "concept", id: "tactic-merged-away", nonce: 1 },
      api: { getKnowledgeItem: async (id: string) => (calls.push(`item:${id}`), id.startsWith("ke_") ? ENTRY : CONCEPT) }
    });
    const aside = doc().querySelector('aside[aria-label="Concept details"]');
    assert.ok(aside, "the panel shows the kept concept");
    assert.equal(doc().querySelector('[data-node="tactic-alternatives"]')?.getAttribute("data-selected"), "true", "the canvas selects the kept concept");
    assert.ok(calls.includes("item:tactic-alternatives"), "the selection moved to the kept id");
    assert.equal(([...doc().querySelectorAll("button")].find((b) => b.getAttribute("aria-label") === "Back")) === undefined, true, "the old id is not a place to go back to");
  });

  describe("the concept panel's Show its entries in Similarity", () => {
    const ids = (prefix: string, n: number) => Array.from({ length: n }, (_, i) => `${prefix}${String(i).padStart(2, "0")}`);
    const simNode = (id: string) => ({ id, title: `Entry ${id}`, kind: "post", author: null, handle: null, savedAt: "2026-10-20T10:00:00.000Z", collections: [], cluster: 0, degree: 1 });
    // The Similarity layer draws two of the concept's entries: one of the 50 newest, one past them.
    const SIM: KnowledgeSimilarityGraphResponse = {
      nodes: ["ke_m00", "ke_m55", "ke_other"].map(simNode),
      edges: [{ from: "ke_m00", to: "ke_m55", similarity: 0.9, tree: true }],
      clusters: [{ id: 0, size: 3, label: null }],
      truncated: false,
      totals: { entries: 3, embedded: 3 }
    };
    const conceptWith = (extra: Partial<KnowledgeConceptDetail>): KnowledgeItemResponse =>
      CONCEPT.kind === "concept" ? { kind: "concept", concept: { ...CONCEPT.concept, ...extra } } : CONCEPT;
    const similarityApi = (item: KnowledgeItemResponse) => ({
      getKnowledgeSimilarityGraph: async () => SIM,
      getKnowledgeItem: async (id: string) => (calls.push(`item:${id}`), id.startsWith("ke_") ? ENTRY : item)
    });
    const panelButton = () =>
      [...(doc().querySelector('aside[aria-label="Concept details"]')?.querySelectorAll("button") ?? [])].find((b) => b.textContent?.trim() === "Show its entries in Similarity");
    const canvas = () => doc().querySelector('[data-testid="canvas"]');
    const hits = () => [...doc().querySelectorAll('[data-node][data-hit="true"]')].map((b) => b.getAttribute("data-node")).sort();
    const backToConcepts = async () => {
      // The layer is remembered for the session: leave the next test on Concepts.
      const concepts = [...doc().querySelectorAll('[role="radiogroup"][aria-label="Layer"] button')].find((b) => b.textContent === "Concepts");
      if (concepts) await click(concepts);
    };
    const setDesktop = (desktop: boolean | null) => {
      const target = dom.window as unknown as { matchMedia?: unknown };
      if (desktop === null) delete target.matchMedia;
      else target.matchMedia = () => ({ matches: desktop, addEventListener: () => undefined, removeEventListener: () => undefined });
    };
    afterEach(() => setDesktop(null));

    it("on a phone, closes the panel and shows every entry of the concept marked on the Similarity layer, past the 50 it details", async () => {
      await show({ api: similarityApi(conceptWith({ entries: [summary()], entryIds: ids("ke_m", 60) })) });
      await click(doc().querySelector('[data-node="tactic-alternatives"]')!);
      const offer = panelButton();
      assert.ok(offer, "the concept panel offers it (the graph is out of sight behind it on a phone)");
      await click(offer);
      assert.equal((doc().querySelector("aside")) === null, true, "the panel closed so the graph shows");
      assert.equal(canvas()?.getAttribute("data-layer"), "similarity");
      assert.deepEqual(hits(), ["ke_m00", "ke_m55"], "marked from entryIds: one past the 50 newest too");
      assert.match(text(), /Marked 2 of the 60 entries behind “Alternatives pages” \(the rest are not drawn\)\./);
      await backToConcepts();
    });

    it("on a desktop, keeps the panel open beside the graph", async () => {
      setDesktop(true);
      await show({ api: similarityApi(conceptWith({ entries: [summary()], entryIds: ["ke_m00", "ke_m01"] })) });
      await click(doc().querySelector('[data-node="tactic-alternatives"]')!);
      await click(panelButton()!);
      assert.ok(doc().querySelector('aside[aria-label="Concept details"]'), "still open");
      assert.equal(canvas()?.getAttribute("data-layer"), "similarity");
      assert.deepEqual(hits(), ["ke_m00"]);
      await backToConcepts();
    });

    it("from an older daemon (no entryIds), marks the 50 newest it details and says so", async () => {
      const newest = ids("ke_m", 50).map((id) => summary({ id }));
      await show({ api: similarityApi(conceptWith({ entries: newest })) });
      await click(doc().querySelector('[data-node="tactic-alternatives"]')!);
      await click(panelButton()!);
      assert.deepEqual(hits(), ["ke_m00"], "ke_m55 is not among the 50 it knows of");
      assert.match(text(), /Marked 1 of the 50 newest entries behind “Alternatives pages” \(the rest are not drawn\)\./);
      await backToConcepts();
    });

    it("is not offered where the daemon has no Similarity layer", async () => {
      await show();
      await click(doc().querySelector('[data-node="tactic-alternatives"]')!);
      assert.ok(doc().querySelector('aside[aria-label="Concept details"]'));
      assert.equal((panelButton()) === undefined, true);
    });
  });

  it("deleting an entry asks first, then closes the panel", async () => {
    await show({ focus: { kind: "entry", id: "ke_aaaaaaaaaaaa", nonce: 1 } });
    await click(buttonNamed("Delete"));
    assert.match(text(), /Delete this entry\?/);
    const confirm = [...doc().querySelectorAll("button")].filter((b) => b.textContent?.trim() === "Delete").pop()!;
    await click(confirm);
    assert.ok(calls.includes("delete-entry:ke_aaaaaaaaaaaa"));
    assert.equal((doc().querySelector("aside")) === null, true);
  });

  it("a delete that finishes after another item was opened leaves that item's panel open", async () => {
    for (const closedFirst of [false, true]) {
      let finish: (() => void) | null = null;
      await show({
        focus: { kind: "entry", id: "ke_aaaaaaaaaaaa", nonce: closedFirst ? 2 : 1 },
        api: { deleteKnowledgeEntry: () => new Promise((resolve) => (finish = () => resolve({}))) }
      });
      await click(buttonNamed("Delete"));
      await click([...doc().querySelectorAll("button")].filter((b) => b.textContent?.trim() === "Delete").pop()!);
      if (closedFirst) await click(buttonNamed("Close panel"));
      await click(doc().querySelector('[data-node="tactic-alternatives"]')!);
      await act(async () => finish!());
      await settle();
      assert.equal(doc().querySelector("aside")?.getAttribute("aria-label"), "Concept details", closedFirst ? "opened after closing the entry" : "opened from the entry");
    }
  });

  it("the panel's More like this opens the List view searching for entries like that one", async () => {
    const searches: unknown[] = [];
    await show({
      focus: { kind: "entry", id: "ke_aaaaaaaaaaaa", nonce: 1 },
      api: { searchKnowledge: async (req: unknown) => (searches.push(req), { hits: [], searched: [], total: 0, nextCursor: null }) }
    });
    assert.ok(doc().querySelector('[role="radiogroup"][aria-label="View"] button[aria-checked="true"]')?.textContent !== "List", "starts outside the List view");
    await click(buttonNamed("More like this"));
    await settle();
    assert.equal(doc().querySelector('[role="radiogroup"][aria-label="View"] button[aria-checked="true"]')?.textContent, "List");
    assert.ok(
      searches.some((req) => (req as { similarTo?: string[] }).similarTo?.[0] === "ke_aaaaaaaaaaaa"),
      `a search for entries like it (${JSON.stringify(searches)})`
    );
  });

  const notFound = (message = "No such entry.") => Object.assign(new Error("404"), { status: 404, body: { code: "KNOWLEDGE_NOT_FOUND", message } });
  const entriesChanged = async (ids: string[]) => {
    await act(async () => knowledgeStore.setState((s) => ({ entriesRevision: s.entriesRevision + 1, changedEntryIds: ids })));
    await settle();
  };
  const entryItem = (id: string, title: string, savedAt: string, possibleDuplicates: KnowledgeEntryDetail["possibleDuplicates"] = []): KnowledgeItemResponse => ({
    kind: "entry",
    entry: { entry: entry({ id, title, savedAt }), concepts: [], related: [], similar: [], possibleDuplicates, citation: "" }
  });

  it("a More like this whose example is deleted falls back to the plain list instead of failing forever", async () => {
    const gone = new Set<string>();
    const searches: Array<{ similarTo?: string[] }> = [];
    await show({
      focus: { kind: "entry", id: "ke_aaaaaaaaaaaa", nonce: 1 },
      api: {
        getKnowledgeItem: async (id: string) => {
          calls.push(`item:${id}`);
          if (gone.has(id)) throw notFound();
          return ENTRY;
        },
        // The list holds another entry (Rediscover may search like it).
        listKnowledgeEntries: async (query: KnowledgeEntriesQuery = {}) => (
          calls.push(`entries:${query.collection ?? "all"}`), { entries: [summary({ id: "ke_dddddddddddd", title: "Another" })], nextCursor: null }
        ),
        searchKnowledge: async (req: { similarTo?: string[] }) => {
          searches.push(req);
          const missing = (req.similarTo ?? []).find((id) => gone.has(id));
          if (missing) throw notFound(`No visible entry "${missing}".`);
          return { hits: [], searched: [], total: 0, nextCursor: null };
        }
      }
    });
    await click(buttonNamed("More like this"));
    await settle();
    assert.match(text(), /Like:/);
    assert.equal(searches.at(-1)?.similarTo?.[0], "ke_aaaaaaaaaaaa");

    // Deleted elsewhere: the change names it, the search would be refused.
    gone.add("ke_aaaaaaaaaaaa");
    calls.length = 0;
    await entriesChanged(["ke_aaaaaaaaaaaa"]);
    await settle();
    assert.doesNotMatch(text(), /Like:/, "the example chip is gone");
    assert.doesNotMatch(text(), /No visible entry|It no longer exists/, "no error stays");
    assert.ok(calls.includes("entries:all"), "the plain list again");
    const before = searches.length;
    await entriesChanged(["ke_bbbbbbbbbbbb"]);
    assert.ok(
      searches.slice(before).every((req) => !req.similarTo?.includes("ke_aaaaaaaaaaaa")),
      "it does not ask for that search again"
    );
  });

  it("after a merge deletes the open entry, Back skips it; a deleted entry leaves the history", async () => {
    const OLDER = "ke_aaaaaaaaaaaa";
    const OPEN = "ke_bbbbbbbbbbbb";
    const FIRST = "ke_cccccccccccc";
    const items = new Map<string, KnowledgeItemResponse>([
      [OLDER, entryItem(OLDER, "Original", "2026-10-01T10:00:00.000Z")],
      [OPEN, entryItem(OPEN, "Copy", "2026-10-20T10:00:00.000Z", [{ entry: summary({ id: OLDER, title: "Original", savedAt: "2026-10-01T10:00:00.000Z" }), similarity: 0.97, reasons: [] }])],
      [FIRST, entryItem(FIRST, "Where I started", "2026-10-05T10:00:00.000Z")]
    ]);
    const merges: KnowledgeMergeRequest[] = [];
    const overrides = {
      getKnowledgeItem: async (id: string) => {
        const found = items.get(id);
        if (!found) throw notFound();
        return found;
      },
      mergeKnowledgeEntries: async (req: KnowledgeMergeRequest) => {
        merges.push(req);
        for (const id of req.ids) if (id !== req.keep) items.delete(id);
        return {};
      }
    };
    await show({ focus: { kind: "entry", id: FIRST, nonce: 1 }, api: overrides });
    await act(async () => root.render(createElement(KnowledgeView, { focus: { kind: "entry", id: OPEN, nonce: 2 }, active: true, Canvas: StubCanvas })));
    await settle();
    const panelTitle = () => doc().querySelector("aside")?.textContent ?? "";
    assert.match(panelTitle(), /Copy/);

    await click(buttonNamed("Merge"));
    await click([...doc().querySelectorAll('[role="dialog"] button')].find((b) => b.textContent?.trim() === "Merge")!);
    await settle();
    assert.deepEqual(merges, [{ ids: [OLDER, OPEN], keep: OLDER }]);
    assert.match(panelTitle(), /Original/, "the kept entry is open");

    await click(buttonNamed("Back"));
    assert.match(panelTitle(), /Where I started/, "Back skips the deleted entry");
    assert.equal([...doc().querySelectorAll("button")].some((b) => b.getAttribute("aria-label") === "Back"), false);

    // Back in history, then deleted elsewhere: no Back to it.
    await act(async () => root.render(createElement(KnowledgeView, { focus: { kind: "entry", id: OLDER, nonce: 3 }, active: true, Canvas: StubCanvas })));
    await settle();
    assert.match(panelTitle(), /Original/);
    assert.ok(buttonNamed("Back"));
    items.delete(FIRST);
    await entriesChanged([FIRST]);
    await settle();
    assert.equal([...doc().querySelectorAll("button")].some((b) => b.getAttribute("aria-label") === "Back"), false, "the deleted entry left the history");
  });

  const showList = async () =>
    click([...doc().querySelectorAll('[role="radiogroup"][aria-label="View"] button')].find((b) => b.textContent === "List")!);

  it("keeps the pages loaded with Load more when entries change", async () => {
    const pages: Record<string, { entries: ReturnType<typeof summary>[]; nextCursor: string | null }> = {
      "": { entries: [summary({ id: "ke_aaaaaaaaaaaa", title: "First page entry" })], nextCursor: "p2" },
      p2: { entries: [summary({ id: "ke_bbbbbbbbbbbb", title: "Second page entry" })], nextCursor: "p3" },
      p3: { entries: [summary({ id: "ke_cccccccccccc", title: "Third page entry" })], nextCursor: null }
    };
    await show({
      api: {
        listKnowledgeEntries: async (query: KnowledgeEntriesQuery = {}) => (calls.push(`entries:${query.cursor ?? ""}`), pages[query.cursor ?? ""]!)
      }
    });
    await showList();
    await click(buttonNamed("Load more"));
    assert.match(text(), /First page entry.*Second page entry/);

    calls.length = 0;
    await act(async () => knowledgeStore.setState((s) => ({ entriesRevision: s.entriesRevision + 1, changedEntryIds: null })));
    await settle();
    assert.deepEqual(calls.filter((c) => c.startsWith("entries:")), ["entries:", "entries:p2"], "read again to the same depth");
    assert.match(text(), /First page entry.*Second page entry/);
    assert.doesNotMatch(text(), /Third page entry/);
    assert.ok(buttonNamed("Load more"), "and it can still page on");
  });

  it("keeps a search's entry hits in sight after its results close", async () => {
    mock.timers.enable({ apis: ["setTimeout"] });
    try {
      await show({
        api: { searchKnowledge: async () => ({ hits: [{ kind: "entry", score: 0.9, entry: summary({ title: "Competitor pages" }) }], searched: [] }) }
      });
      const input = doc().querySelector('input[aria-label="Search the knowledge"]') as HTMLInputElement;
      await type(input, "competitors");
      await act(async () => mock.timers.tick(300));
      await settle();
      assert.ok(doc().querySelector('[role="listbox"][aria-label="Search results"]'));

      await act(async () => {
        doc().body.dispatchEvent(new dom.window.MouseEvent("mousedown", { bubbles: true }));
      });
      assert.equal((doc().querySelector('[role="listbox"]')) === null, true, "the results closed");
      assert.match(text(), /Matches: 1 entry\./, "the entry hit, which has no node on the canvas, is still named");
      await click(buttonNamed("Show results"));
      assert.match(doc().querySelector('[role="listbox"]')!.textContent!, /Competitor pages/);
    } finally {
      mock.timers.reset();
    }
  });

  it("a concept asked for before the graph loaded gets its neighbourhood once it does", async () => {
    await show({ focus: { kind: "concept", id: "tactic-far", nonce: 1 } });
    assert.deepEqual(calls.filter((c) => c.startsWith("graph:")), ["graph:", "graph:tactic-far"], "the overview lacks it: its neighbourhood is read");
  });

  it("when the item the canvas centred on is gone, it returns to the overview instead of an error", async () => {
    const truncated = { ...GRAPH, truncated: true, totals: { nodes: 5000, edges: 9000 } };
    await show({
      focus: { kind: "entry", id: "ke_aaaaaaaaaaaa", nonce: 1 },
      api: {
        getKnowledgeGraph: async (query: KnowledgeGraphQuery = {}) => {
          calls.push(`graph:${query.focus ?? ""}`);
          if (query.focus) throw Object.assign(new Error("404"), { status: 404, body: { code: "KNOWLEDGE_NOT_FOUND", message: "Nothing visible has that id." } });
          return truncated;
        }
      }
    });
    assert.deepEqual(calls.filter((c) => c.startsWith("graph:")), ["graph:", "graph:ke_aaaaaaaaaaaa", "graph:"]);
    assert.doesNotMatch(text(), /Nothing visible has that id/);
    assert.match(text(), /Showing the 2 most connected of 5,000 concepts/);
  });

  it("shows the automatic re-linking in the status bar while entries are left to it", async () => {
    await show();
    const bar = () => doc().querySelector('[role="status"][aria-label="Knowledge status"]')!;
    assert.equal((bar().querySelector("[data-knowledge-relink]")) === null, true, "an older daemon says nothing");
    await act(async () => knowledgeStore.setState({ status: status({ entries: 2, relink: { pending: 89, done: 37, total: 126 } }) }));
    const relink = bar().querySelector("[data-knowledge-relink]");
    assert.equal(relink?.textContent, "Re-linking 37/126");
    assert.match(relink?.getAttribute("title") ?? "", /89 entries are still to be linked again/);
    assert.match(bar().textContent!, /Linking idle/, "beside the linking state");
    await act(async () => knowledgeStore.setState({ status: status({ entries: 2, relink: null }) }));
    assert.equal((bar().querySelector("[data-knowledge-relink]")) === null, true, "nothing left");
  });

  describe("the Insights view (phase 2)", () => {
    const INSIGHTS: KnowledgeInsightsResponse = {
      contradictions: [{ a: summary(), b: summary({ id: "ke_bbbbbbbbbbbb", title: "Other" }), similarity: 0.8, source: "graph", pairs: [], note: "They disagree." }],
      bridges: [],
      singleSource: [],
      gaps: [],
      totals: { contradictions: 1, bridges: 0, singleSource: 0, gaps: 0 }
    };
    const missingRoute = () => Object.assign(new Error("404"), { status: 404, body: { message: "Route GET:/api/knowledge/insights not found", error: "Not Found", statusCode: 404 } });
    const viewRadio = (label: string) =>
      ([...doc().querySelectorAll('[role="radiogroup"][aria-label="View"] button')].find((b) => b.textContent === label) as HTMLButtonElement | undefined) ?? null;
    const insightsApi = (read: (query: KnowledgeInsightsQuery) => Promise<KnowledgeInsightsResponse>) => ({
      getKnowledgeInsights: (query: KnowledgeInsightsQuery = {}) => {
        calls.push(`insights:${JSON.stringify(query)}`);
        return read(query);
      }
    });

    it("is not offered by a client without it", async () => {
      await show();
      assert.equal((viewRadio("Insights")) === null, true);
      assert.ok(viewRadio("Graph") && viewRadio("List"));
    });

    it("is not offered by a daemon that predates it (a one-item read asks)", async () => {
      await show({
        api: insightsApi(async () => {
          throw missingRoute();
        })
      });
      assert.deepEqual(
        calls.filter((c) => c.startsWith("insights:")),
        ['insights:{"limit":1}']
      );
      assert.equal((viewRadio("Insights")) === null, true);
    });

    it("is offered where the daemon serves it: its items open in the side panel, narrowed by the graph's chips", async () => {
      await show({ api: insightsApi(async () => INSIGHTS) });
      const insights = viewRadio("Insights");
      assert.ok(insights, "a third view option");
      assert.ok(insights.querySelector("svg"), "with its icon (a phone shows the icons only)");
      await click(insights);
      assert.equal((doc().querySelector('[data-testid="canvas"]')) === null, true);
      const contradictions = doc().querySelector('section[aria-label="Contradictions"]');
      assert.ok(contradictions);
      assert.match(contradictions.textContent!, /They disagree\./);
      assert.deepEqual(calls.filter((c) => c.startsWith("insights:")).slice(1), ["insights:{}"]);

      await click(contradictions.querySelector('[data-insight-entry="ke_bbbbbbbbbbbb"]')!);
      assert.equal(doc().querySelector("aside")?.getAttribute("aria-label"), "Entry details");
      assert.ok(calls.includes("item:ke_bbbbbbbbbbbb"));

      const chips = doc().querySelector('[role="group"][aria-label="Filter by collection"]')!;
      await click([...chips.querySelectorAll("button")].find((b) => b.textContent === "SEO")!);
      assert.equal(calls.filter((c) => c.startsWith("insights:")).at(-1), 'insights:{"collections":"kc_seo"}');
      // The same chips narrow the graph.
      await click(viewRadio("Graph")!);
      assert.equal([...doc().querySelectorAll('[aria-label="Filter by collection"] button')].find((b) => b.textContent === "SEO")?.getAttribute("aria-pressed"), "true");
    });

    it("falls back to the graph, and stops offering it, when the daemon no longer serves it", async () => {
      let served = true;
      await show({
        api: insightsApi(async () => {
          if (served) return INSIGHTS;
          throw missingRoute();
        })
      });
      await click(viewRadio("Insights")!);
      assert.ok(doc().querySelector('section[aria-label="Contradictions"]'));
      served = false;
      await act(async () => knowledgeStore.setState((s) => ({ graphRevision: s.graphRevision + 1 })));
      await settle();
      assert.ok(doc().querySelector('[data-testid="canvas"]'), "back on the graph");
      assert.equal((viewRadio("Insights")) === null, true);
    });
  });

  describe("with several graphs", () => {
    const MAIN = "kg_root000000";
    const LEGAL = "kg_legal00000";
    const LEGAL_ENTRY = "ke_bbbbbbbbbbbb";

    /** A whole client: every knowledge read says which graph it was for (its last argument). */
    const graphsApi = (overrides: Record<string, unknown> = {}) => {
      let list = graphs();
      const of = (graphId?: string | null) => graphId ?? "none";
      return {
        connection: { id: "c1" },
        listKnowledgeGraphs: async () => list,
        createKnowledgeGraph: async (req: { name: string }) => {
          calls.push(`create-graph:${JSON.stringify(req)}`);
          const created = legalGraph({ id: "kg_new0000000", name: req.name, entries: 0, collections: 0 });
          list = graphs([...list.graphs, created]);
          return created;
        },
        getKnowledgeStatus: async (_signal?: AbortSignal, graphId?: string | null) => (calls.push(`status@${of(graphId)}`), status({ graphId: graphId ?? MAIN, entries: graphId === LEGAL ? 1 : 2 })),
        listKnowledgeCollections: async (_signal?: AbortSignal, graphId?: string | null) => (calls.push(`collections@${of(graphId)}`), graphId === LEGAL ? collections([collection({ id: "kc_contracts", name: "Contracts" })]) : collections()),
        getKnowledgeGraph: async (_query?: KnowledgeGraphQuery, _signal?: AbortSignal, graphId?: string | null) => (calls.push(`graph@${of(graphId)}`), GRAPH),
        searchKnowledge: async () => ({ hits: [], searched: [] }),
        // Asked with no graph, the daemon answers which graph holds an entry.
        getKnowledgeItem: async (id: string, _signal?: AbortSignal, graphId?: string | null) => {
          calls.push(`item:${id}@${of(graphId)}`);
          if (id === LEGAL_ENTRY) return { ...ENTRY, entry: { ...(ENTRY as { entry: KnowledgeEntryDetail }).entry, entry: entry({ id, title: "Supplier agreement" }) }, graphId: LEGAL };
          return id.startsWith("ke_") ? { ...ENTRY, graphId: MAIN } : conceptItem(id);
        },
        listKnowledgeEntries: async () => ({ entries: [summary()], nextCursor: null }),
        ...overrides
      };
    };

    const showGraphs = async (opts: { focus?: KnowledgeFocus | null; api?: Record<string, unknown> } = {}) => {
      useAppStore.setState({ api: graphsApi(opts.api) as never, plugins: [knowledgePlugin(true)] });
      knowledgeStore.setState({ status: status({ graphId: MAIN }), collections: collections(), graphs: graphs(), graphId: MAIN });
      await act(async () => root.render(createElement(KnowledgeView, { focus: opts.focus ?? null, active: true, Canvas: StubCanvas })));
      await settle();
    };
    const trigger = () => doc().querySelector("[data-knowledge-graph-trigger]")!.closest("button")!;
    const menuItems = () => [...doc().querySelectorAll('[role="menuitem"]')];
    const menuItem = (start: string) => {
      const found = menuItems().find((item) => item.textContent?.trim().startsWith(start));
      assert.ok(found, `a menu item "${start}"`);
      return found;
    };
    const pick = async (file: File) => {
      const input = doc().querySelector('input[type="file"][aria-label="Graph file to import"]') as HTMLInputElement;
      Object.defineProperty(input, "files", { value: [file], configurable: true });
      await act(async () => {
        input.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
      });
      await settle();
    };
    const panel = () => doc().querySelector('aside[aria-label="Concept details"], aside[aria-label="Entry details"]');

    it("shows one graph, lists them all in its selector, and picking another shows that one: read through its own calls, with nothing of the first left selected", async () => {
      await showGraphs();
      assert.match(trigger().textContent!, /Main/);
      assert.ok(calls.includes(`graph@${MAIN}`), "the graph shown is named on its reads");
      await click(doc().querySelector('[data-node="tactic-alternatives"]')!);
      assert.equal(panel()?.getAttribute("aria-label"), "Concept details");
      assert.ok(calls.includes(`item:tactic-alternatives@${MAIN}`));

      await click(trigger());
      assert.deepEqual(menuItems().map((item) => item.textContent?.replace(/\s+/g, " ").trim()), ["Main2 entries", "Legal1 entry · private", "New graph…", "Import graph…", "Edit “Main”…", "Export “Main”…"]);
      calls = [];
      await click(menuItem("Legal"));

      assert.match(trigger().textContent!, /Legal/);
      assert.equal(knowledgeStore.getState().graphId, LEGAL);
      for (const read of [`status@${LEGAL}`, `collections@${LEGAL}`, `graph@${LEGAL}`]) assert.ok(calls.includes(read), read);
      assert.ok(!calls.some((call) => call.endsWith(`@${MAIN}`)), `nothing more is read of the graph left: ${calls.join(", ")}`);
      assert.equal(panel(), null, "the concept selected in the other graph is not carried over");
      assert.match(text(), /1 entry · 3 concepts · 2 collections/, "the status bar is the shown graph's");
    });

    it("New graph… creates a private graph with its subject and shows it", async () => {
      await showGraphs();
      await click(trigger());
      await click(menuItem("New graph"));
      const form = doc().querySelector('form[aria-label="New graph"]')!;
      assert.ok(form);
      assert.equal(form.querySelector('[role="switch"]')?.getAttribute("aria-checked"), "false", "a new graph is private unless switched");
      await type(inputLabelled("Name"), "  Notes ");
      await type(doc().getElementById(inputLabelled("Subject").id) as unknown as HTMLTextAreaElement, "Meeting notes.");
      await click(buttonNamed("Create"));
      assert.ok(calls.includes('create-graph:{"name":"Notes","description":"","subject":"Meeting notes.","globalChats":false}'), calls.join(", "));
      assert.equal(doc().querySelector('form[aria-label="New graph"]'), null);
      assert.equal(knowledgeStore.getState().graphId, "kg_new0000000");
      assert.match(trigger().textContent!, /Notes/);

      // A name already taken is refused before anything is sent.
      await click(trigger());
      await click(menuItem("New graph"));
      await type(inputLabelled("Name"), "legal");
      const sent = calls.filter((call) => call.startsWith("create-graph")).length;
      await click(buttonNamed("Create"));
      assert.match(text(), /There is already a graph named “legal”/);
      assert.equal(calls.filter((call) => call.startsWith("create-graph")).length, sent);
    });

    it("a graph created after its dialog was dismissed leaves the dialog opened next alone", async () => {
      let created: ((value: unknown) => void) | null = null;
      await showGraphs({ api: { createKnowledgeGraph: () => new Promise((resolve) => (created = resolve)) } });
      await click(trigger());
      await click(menuItem("New graph"));
      await type(inputLabelled("Name"), "First");
      await click(buttonNamed("Create"));
      await act(async () => {
        doc().dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      });
      await settle();
      await click(trigger());
      await click(menuItem("New graph"));
      await type(inputLabelled("Name"), "Second");
      await act(async () => created!(graph({ id: "kg_new0000000", name: "First" })));
      await settle();
      assert.equal(inputLabelled("Name").value, "Second", "still open, with what was typed");
    });

    it("a cited entry of another graph opens in its own graph", async () => {
      await showGraphs({ focus: { kind: "entry", id: LEGAL_ENTRY, nonce: 1 } });
      assert.ok(calls.includes(`item:${LEGAL_ENTRY}@none`), "asked with no graph: the daemon says which graph holds it");
      assert.equal(knowledgeStore.getState().graphId, LEGAL);
      assert.match(trigger().textContent!, /Legal/);
      assert.equal(panel()?.getAttribute("aria-label"), "Entry details");
      assert.match(panel()!.textContent!, /Supplier agreement/);
      assert.ok(calls.includes(`item:${LEGAL_ENTRY}@${LEGAL}`), "the panel reads it in its graph");

      // Showing another graph afterwards does not select the cited entry again.
      await click(trigger());
      await click(menuItem("Main"));
      assert.equal(panel(), null);
    });

    it("a cited entry opens in its graph when the graphs were not read yet (just connected)", async () => {
      useAppStore.setState({ api: graphsApi() as never, plugins: [knowledgePlugin(true)] });
      // Connected, the plugin on, nothing of the knowledge read yet.
      await act(async () => root.render(createElement(KnowledgeView, { focus: { kind: "entry", id: LEGAL_ENTRY, nonce: 1 }, active: true, Canvas: StubCanvas })));
      await settle();
      assert.equal(knowledgeStore.getState().graphId, LEGAL);
      assert.equal(panel()?.getAttribute("aria-label"), "Entry details");
      assert.match(panel()!.textContent!, /Supplier agreement/);
    });

    it("Export downloads the graph shown as its graph file and says what the file is; a refusal says why and downloads nothing", async () => {
      const downloads: string[] = [];
      const anchorClick = mock.method(dom.window.HTMLAnchorElement.prototype, "click", function (this: HTMLAnchorElement) {
        downloads.push(this.download);
      });
      const urls = mock.method(URL, "createObjectURL", () => "blob:x");
      const revoke = mock.method(URL, "revokeObjectURL", () => undefined);
      // The download revokes its URL on a long timer, which would hold the test run open.
      mock.timers.enable({ apis: ["setTimeout"] });
      let linking = false;
      let gone = false;
      let oldDaemon = false;
      try {
        await showGraphs({
          api: {
            exportKnowledgeGraph: async (id: string) => {
              calls.push(`export:${id}`);
              if (linking) throw Object.assign(new Error("409"), { status: 409, body: { code: "KNOWLEDGE_BUSY", message: "This graph is being linked. Export it once linking has finished." } });
              if (gone) throw Object.assign(new Error("404"), { status: 404, body: { code: "KNOWLEDGE_NOT_FOUND", message: "No such graph." } });
              if (oldDaemon) throw Object.assign(new Error("404"), { status: 404, body: { message: "Route GET:/api/knowledge/graphs/x/export not found", error: "Not Found", statusCode: 404 } });
              return new Uint8Array(2048).buffer;
            }
          }
        });
        await click(trigger());
        await click(menuItem("Legal"));
        await click(trigger());
        await click(menuItem("Export “Legal”"));
        assert.ok(calls.includes(`export:${LEGAL}`), "the graph shown is the one exported");
        assert.deepEqual(downloads, ["Legal.orquester-graph.zip"]);
        const done = doc().querySelector('[role="dialog"]')!.textContent!;
        assert.match(done, /Exported “Legal” as Legal\.orquester-graph\.zip/);
        assert.match(done, /documents as plain text/, "the file is not encrypted, and says so");
        await click(buttonNamed("Done"));
        assert.equal(doc().querySelector('[role="dialog"]'), null);

        linking = true;
        await click(trigger());
        await click(menuItem("Export “Legal”"));
        assert.match(doc().querySelector('[role="alert"]')!.textContent!, /being linked\. Export it once linking has finished/);
        await click(buttonNamed("Close"));
        // A graph deleted meanwhile says so; only a daemon without the route is told to update.
        linking = false;
        gone = true;
        await click(trigger());
        await click(menuItem("Export “Legal”"));
        assert.equal(doc().querySelector('[role="alert"]')!.textContent, "No such graph.");
        await click(buttonNamed("Close"));
        gone = false;
        oldDaemon = true;
        await click(trigger());
        await click(menuItem("Export “Legal”"));
        assert.match(doc().querySelector('[role="alert"]')!.textContent!, /does not export or import graphs yet\. Update it first/);
        assert.equal(downloads.length, 1);
      } finally {
        anchorClick.mock.restore();
        urls.mock.restore();
        revoke.mock.restore();
        mock.timers.reset();
      }
    });

    it("Export shows the file being written, then a download bar with its share of the file's size", async () => {
      const anchorClick = mock.method(dom.window.HTMLAnchorElement.prototype, "click", () => undefined);
      const urls = mock.method(URL, "createObjectURL", () => "blob:x");
      const revoke = mock.method(URL, "revokeObjectURL", () => undefined);
      // As above: the download's long timer.
      mock.timers.enable({ apis: ["setTimeout"] });
      let report: ((received: number, total: number | null) => void) | undefined;
      let finish: (() => void) | undefined;
      try {
        await showGraphs({
          api: {
            exportKnowledgeGraph: (_id: string, _signal?: AbortSignal, onProgress?: (received: number, total: number | null) => void) =>
              new Promise<ArrayBuffer>((resolve) => {
                report = onProgress;
                finish = () => resolve(new Uint8Array(4096).buffer);
              })
          }
        });
        await click(trigger());
        await click(menuItem("Legal"));
        await click(trigger());
        await click(menuItem("Export “Legal”"));
        const dialog = () => doc().querySelector('[role="dialog"]')!.textContent!;
        assert.match(dialog(), /Writing “Legal” to a file…/);
        assert.match(dialog(), /Step 1 of 2/);
        await act(async () => report!(1024, 4096));
        assert.match(dialog(), /Downloading/);
        assert.equal(doc().querySelector('[role="progressbar"]')!.getAttribute("aria-valuenow"), "25");
        assert.match(dialog(), /Step 2 of 2/);
        await act(async () => finish!());
        await settle();
        assert.match(dialog(), /Exported “Legal”/);
      } finally {
        anchorClick.mock.restore();
        urls.mock.restore();
        revoke.mock.restore();
        mock.timers.reset();
      }
    });

    it("Import graph… uploads the picked file as it is, shows the new graph and says what arrived; a file that is no graph file is not sent", async () => {
      const uploads: Array<{ name: string; size: number }> = [];
      const imported = legalGraph({ id: "kg_imp0000000", name: "Main (2)", prompts: "original", subject: "", entries: 144, concepts: 3314, collections: 6 });
      let list = graphs();
      await showGraphs({
        api: {
          listKnowledgeGraphs: async () => list,
          importKnowledgeGraph: async (file: File, onProgress?: (sent: number, total: number) => void) => {
            uploads.push({ name: file.name, size: file.size });
            onProgress?.(file.size, file.size);
            list = graphs([...list.graphs, imported]);
            return { kind: "imported", graph: imported, imported: { entries: 144, collections: 6, concepts: 3314 } };
          }
        }
      });
      await click(trigger());
      assert.ok(menuItem("Import graph…"));

      await pick(new dom.window.File(["notes"], "notes.txt") as unknown as File);
      assert.match(doc().querySelector('[role="alert"]')!.textContent!, /Pick a graph file/);
      assert.deepEqual(uploads, []);
      await click(buttonNamed("Close"));

      await pick(new dom.window.File(["zip bytes"], "Main.orquester-graph.zip") as unknown as File);
      assert.deepEqual(uploads, [{ name: "Main.orquester-graph.zip", size: 9 }]);
      const done = doc().querySelector('[role="dialog"]')!.textContent!;
      assert.match(done, /Imported “Main \(2\)”: 144 entries, 6 collections, 3,314 concepts\./);
      assert.match(done, /No chat sees it yet/);
      await click(buttonNamed("Done"));
      // The new graph is the one shown, and it is read through its own calls.
      assert.equal(knowledgeStore.getState().graphId, "kg_imp0000000");
      assert.match(trigger().textContent!, /Main \(2\)/);
      assert.ok(calls.includes("status@kg_imp0000000"), calls.join(", "));

      // It keeps the prompts it was built with: there is no subject to set on it, as on the root graph.
      await click(trigger());
      await click(menuItem("Edit “Main (2)”"));
      const fields = [...doc().querySelectorAll('form[aria-label="Edit graph"] label[for]')].map((label) => label.textContent?.trim());
      assert.equal(fields.some((label) => label?.startsWith("Name")), true);
      assert.equal(fields.some((label) => label?.startsWith("Subject")), false);
    });

    describe("a graph file whose graph is a copy here", () => {
      const COPY = "kg_imp0000000";
      const copy = updatePreview().graph;
      /** The graphs (the copy among them), an import answered with `preview`'s offer, and the update calls recorded. */
      const offering = (preview: KnowledgeGraphUpdatePreview = updatePreview(), apply?: (req: ApplyKnowledgeGraphUpdateRequest) => Promise<unknown>) => ({
        listKnowledgeGraphs: async () => graphs([graph(), legalGraph(), copy]),
        importKnowledgeGraph: async (file: File, onProgress?: (sent: number, total: number) => void) => {
          calls.push(`import:${file.name}`);
          onProgress?.(file.size, file.size);
          return { kind: "update", preview };
        },
        applyKnowledgeGraphUpdate: async (graphId: string, req: ApplyKnowledgeGraphUpdateRequest) => {
          calls.push(`apply:${graphId}:${JSON.stringify(req)}`);
          if (apply) return apply(req);
          return { graph: copy, mode: req.mode, applied: { added: 18, updated: 6, removed: 2, linking: req.mode === "mirror" ? 0 : 12 } };
        },
        cancelKnowledgeGraphUpdate: async (graphId: string, previewId: string) => (calls.push(`cancel:${graphId}:${previewId}`), undefined)
      });
      const showOffer = async (preview?: KnowledgeGraphUpdatePreview, apply?: (req: ApplyKnowledgeGraphUpdateRequest) => Promise<unknown>) => {
        await showGraphs({ api: offering(preview, apply) });
        await pick(new dom.window.File(["zip bytes"], "Main.orquester-graph.zip") as unknown as File);
      };
      const dialog = () => doc().querySelector('[role="dialog"]');
      const updateDialog = () => {
        const found = dialog();
        assert.ok(found && found.getAttribute("aria-label") === "Update “Main (2)”", `the update dialog, not ${found?.getAttribute("aria-label")}`);
        return found;
      };
      const figures = () => Object.fromEntries([...updateDialog().querySelectorAll("dl > div")].map((tile) => [tile.querySelector("dt")!.textContent, tile.querySelector("dd")!.textContent]));
      const choice = (name: string) => [...updateDialog().querySelectorAll('[role="radio"]')].find((radio) => radio.textContent?.startsWith(name)) as HTMLButtonElement;
      const row = (start: string) => {
        const found = [...updateDialog().querySelectorAll("[data-update-row]")].find((r) => r.querySelector("button")!.textContent!.trim().startsWith(start));
        assert.ok(found, `a row "${start}"`);
        return { open: () => click(found.querySelector("button")!), fate: () => found.querySelector("[data-fate]")!.textContent, text: () => found.textContent! };
      };
      const primary = () => [...updateDialog().querySelectorAll("button")].at(-1) as HTMLButtonElement;

      it("opens the update preview instead of a new graph: Keep mine marked, its figures, the file's changes with titles and changed paragraphs", async () => {
        await showOffer();
        assert.ok(calls.includes("import:Main.orquester-graph.zip"));
        assert.match(updateDialog().textContent!, /From Main\.orquester-graph\.zip, exported Dec 12(, 2026)? at \d\d:\d\d\. Last updated from it Dec 3(, 2026)?\./);
        assert.equal(updateDialog().querySelectorAll("[data-notice]").length, 0);
        assert.equal(choice("Keep mine").getAttribute("aria-checked"), "true");
        assert.equal(choice("Mirror").getAttribute("aria-checked"), "false");
        assert.deepEqual(figures(), { Documents: "144 → 166", Concepts: "3,314 → 3,402", "Linking here": "12 documents · ~14 tasks" });
        assert.equal(primary().textContent, "Update");

        const added = row("+18 new documents");
        await added.open();
        assert.match(added.text(), /Comparison pages that rank/);
        assert.match(added.text(), /…and 16 more/, "the count is the whole list, the titles what the preview carries");

        const updated = row("6 documents updated");
        await updated.open();
        assert.match(updated.text(), /Pricing page teardown · 2 paragraphs changed/);
        const diff = updated.text();
        assert.deepEqual([...doc().querySelectorAll("[data-diff] del")].map((d) => d.textContent), ["Three tiers, monthly only.", "One page per rival."]);
        assert.deepEqual([...doc().querySelectorAll("[data-diff] ins")].map((d) => d.textContent), ["Three tiers, monthly or yearly.", "A free tier for students.", "One page per competitor."]);
        assert.match(diff, /2 unchanged paragraphs/);
        assert.match(diff, /Alternatives pages · title and 1 paragraph/);

        const collectionsRow = row("Collections");
        await collectionsRow.open();
        assert.match(collectionsRow.text(), /“SEO” → “SEO & AI Search”/);
        assert.equal(collectionsRow.fate(), "Agent Profiles keep theirs", "the removed collection stays under Keep mine");

        const own = row("12 documents saved here");
        assert.equal(own.fate(), "stay · linked again");
        const edited = row("1 of the file’s documents edited here");
        await edited.open();
        assert.match(edited.text(), /Onboarding checklist · the edit made here is lost/);
        assert.equal(row("1 of the file’s documents deleted here").fate(), "comes back");
      });

      it("Mirror changes the figures, what happens to what changed here, the profiles a collection leaves, and the button", async () => {
        await showOffer();
        await click(choice("Mirror"));
        assert.equal(choice("Mirror").getAttribute("aria-checked"), "true");
        assert.deepEqual(figures(), { Documents: "144 → 154", Concepts: "3,314 → 3,402", "Linking here": "nothing · 0 tokens" });
        assert.equal(primary().textContent, "Mirror the file");
        assert.equal(row("12 documents saved here").fate(), "deleted");
        assert.match(row("Collections").fate()!, /“Sales”/);
        const mine = row("1 collection created here");
        assert.equal(mine.fate(), "deleted");
        await mine.open();
        assert.match(mine.text(), /“Partner” selects it/);

        await click(choice("Keep mine"));
        assert.equal(primary().textContent, "Update");
        assert.equal(row("1 collection created here").fate(), "stay");
      });

      it("Update applies Keep mine, then shows the copy and says what was done", async () => {
        await showOffer();
        calls = [];
        await click(primary());
        assert.deepEqual(calls.filter((c) => c.startsWith("apply") || c.startsWith("cancel")), [`apply:${COPY}:{"previewId":"kgu_preview01","mode":"keep-own"}`]);
        assert.equal(knowledgeStore.getState().graphId, COPY);
        assert.match(trigger().textContent!, /Main \(2\)/);
        assert.ok(calls.includes(`status@${COPY}`), calls.join(", "));
        const done = dialog()!;
        assert.equal(done.getAttribute("aria-label"), "Graph updated");
        assert.match(done.textContent!, /Updated “Main \(2\)”: 18 added, 6 updated, 2 removed; 12 documents of yours are being linked\./);
        await click(buttonNamed("Done"));
        assert.equal(dialog(), null);
      });

      it("Mirror the file applies Mirror; a copy already shown is read again wholesale", async () => {
        await showOffer();
        await act(async () => knowledgeStore.setState({ graphId: COPY }));
        await settle();
        const before = knowledgeStore.getState();
        calls = [];
        await click(choice("Mirror"));
        await click(primary());
        assert.ok(calls.includes(`apply:${COPY}:{"previewId":"kgu_preview01","mode":"mirror"}`), calls.join(", "));
        for (const read of [`status@${COPY}`, `collections@${COPY}`, `graph@${COPY}`]) assert.ok(calls.includes(read), `${read} in ${calls.join(", ")}`);
        assert.ok(knowledgeStore.getState().entriesRevision > before.entriesRevision);
        assert.match(dialog()!.textContent!, /Updated “Main \(2\)”: 18 added, 6 updated, 2 removed\./);
      });

      it("a refusal is said in the dialog, which stays; while applying it cannot be dismissed or sent twice; closing drops the preview", async () => {
        let refuse: ((error: unknown) => void) | undefined;
        await showOffer(undefined, () => new Promise((_resolve, reject) => (refuse = reject)));
        calls = [];
        await click(primary());
        assert.equal(primary().disabled, true);
        await click(primary());
        await act(async () => {
          doc().dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
        });
        assert.ok(updateDialog(), "not dismissed while it applies");
        assert.equal(calls.filter((c) => c.startsWith("apply")).length, 1);

        await act(async () => refuse!(Object.assign(new Error("409"), { status: 409, body: { code: "KNOWLEDGE_BUSY", message: "This graph is being linked. Update it once linking has finished." } })));
        await settle();
        assert.equal(updateDialog().querySelector('[role="alert"]')!.textContent, "This graph is being linked. Update it once linking has finished.");
        assert.equal(primary().disabled, false);
        assert.ok(!calls.some((c) => c.startsWith("cancel")));

        await click(buttonNamed("Cancel"));
        assert.equal(dialog(), null);
        assert.deepEqual(calls.filter((c) => c.startsWith("cancel")), [`cancel:${COPY}:kgu_preview01`]);
        assert.equal(knowledgeStore.getState().graphId, MAIN, "nothing changed: the graph shown stays");
      });

      it("Escape drops the preview too", async () => {
        await showOffer();
        await act(async () => {
          doc().dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
        });
        await settle();
        assert.equal(dialog(), null);
        assert.ok(calls.includes(`cancel:${COPY}:kgu_preview01`));
      });

      it("leaving the Knowledge view with the preview open drops it", async () => {
        await showOffer();
        act(() => root.unmount());
        await settle();
        assert.deepEqual(calls.filter((c) => c.startsWith("cancel")), [`cancel:${COPY}:kgu_preview01`]);
      });

      it("keeps the preview while StrictMode rehearses the dialog's effects", async () => {
        await act(async () =>
          root.render(createElement(StrictMode, null, createElement(KnowledgeGraphUpdateDialog, { api: graphsApi(offering()) as never, offer: { preview: updatePreview(), fileName: "Main.orquester-graph.zip" }, onClose: () => undefined, onApplied: () => undefined })))
        );
        await settle();
        assert.ok(updateDialog());
        assert.deepEqual(calls.filter((c) => c.startsWith("cancel")), []);
      });

      it("says when the file is older, when there is nothing to update, and when the copy predates updates", async () => {
        await showOffer(updatePreview({ older: true, nothingToUpdate: true, exact: false, lastReceived: null }));
        assert.deepEqual([...updateDialog().querySelectorAll("[data-notice]")].map((n) => n.getAttribute("data-notice")), ["older", "nothing", "inexact"]);
        assert.doesNotMatch(updateDialog().textContent!, /Last updated from it/);
        await click(buttonNamed("Cancel"));
      });
    });

    it("a daemon without graphs has no selector", async () => {
      await show();
      assert.equal(doc().querySelector("[data-knowledge-graph-trigger]"), null);
      assert.ok(doc().querySelector('[data-testid="canvas"]'));
    });
  });
});
