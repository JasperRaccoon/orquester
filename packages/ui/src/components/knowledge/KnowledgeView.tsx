// The Knowledge view (the Knowledge Graph plugin): the server's knowledge graphs,
// shown over the main area whatever project (or none) is open. One graph at a
// time, picked in the toolbar's graph selector;
// everything else — the concept graph first, with List and (where the
// daemon serves them) Insights toggles, a side panel for the selected entry or
// concept, the status bar at the bottom — is that graph's.
// MainView lazy-loads this module, and the graph canvas (Cytoscape) loads with
// the first graph shown, so neither is in the app's main bundle.

import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Lightbulb, List, RefreshCw, Settings, Share2 } from "lucide-react";
import {
  KNOWLEDGE_GRAPH_PLUGIN_ID,
  knowledgeGraphFileName,
  type KnowledgeCollectionView,
  type KnowledgeGraphView as KnowledgeGraphInfoView,
  type KnowledgeItemResponse
} from "@orquester/api";

import { Button, Segmented } from "../ui";
import { ActivityPulse } from "../ui/activity-pulse";
import { EmptyState } from "../main/EmptyState";
import { cn } from "../../lib/cn";
import { KEYBOARD_SURFACE_PROPS } from "../../lib/keyboard-surfaces";
import { useIsDesktop } from "../../hooks/use-media-query";
import { useElementWidth } from "../../hooks/use-element-width";
import { useBackClose } from "../../hooks/use-back-close";
import { knowledgeGraphApi, type KnowledgeGraphApi } from "../../lib/knowledge/graph-api";
import { errorStatus } from "../../lib/error-text";
import { downloadBlob } from "../../lib/files";
import { importKnowledgeGraph, knowledgeStore, loadKnowledge, loadKnowledgeGraphs, selectKnowledgeGraph, useKnowledgeState } from "../../lib/knowledge/store";
import type { ApiClient } from "../../lib/api-client";
import { useAppStore, type KnowledgeFocus } from "../../store/app";
import { ErrorLine, KNOWLEDGE_CONTAINER, LoadFailed, TOOLBAR_SEGMENTED, Waiting } from "./parts";
import { graphFileError, knowledgeErrorCode, knowledgeErrorText, pruneSelectionHistory } from "./knowledge.logic";
import { KnowledgeGraphView, type ConceptMarksRequest } from "./KnowledgeGraphView";
import type { ConceptMarks } from "./graph.logic";
import { KnowledgeInsightsView, useInsightsSupport } from "./KnowledgeInsightsView";
import { KnowledgeListView, type ListCollection } from "./KnowledgeListView";
import { KnowledgePanel, type KnowledgeSelectOptions, type KnowledgeSelection } from "./KnowledgePanel";
import { KnowledgeStatusBar } from "./KnowledgeStatusBar";
import { KnowledgeCollectionDialog } from "./KnowledgeCollectionDialog";
import { KnowledgeGraphDialog } from "./KnowledgeGraphDialog";
import { KnowledgeGraphMenu } from "./KnowledgeGraphMenu";
import { KnowledgeGraphTransferDialog, type KnowledgeGraphTransfer } from "./KnowledgeGraphTransferDialog";
import { KnowledgeGraphUpdateDialog, type KnowledgeGraphUpdateOfferView } from "./KnowledgeGraphUpdateDialog";
import { EMPTY_KNOWLEDGE_QUERY, type KnowledgeQuery, findSimilarQuery, withoutExamples } from "./query-state";
import type { KnowledgeGraphCanvasProps } from "./KnowledgeGraphCanvas";

const LazyCanvas = React.lazy(() => import("./KnowledgeGraphCanvas"));

type ViewMode = "graph" | "list" | "insights";

// Where the view is narrow the options show their icons only (their names stay for screen readers
// and tests, and as the tooltip), so the toggle shares a toolbar line with the layer switch at ~360 px.
const viewLabel = (label: string) => <span className="[@container(width<40rem)]:sr-only">{label}</span>;
const GRAPH_LIST_OPTIONS = [
  { value: "graph" as const, label: viewLabel("Graph"), icon: <Share2 size={12} />, title: "Graph" },
  { value: "list" as const, label: viewLabel("List"), icon: <List size={12} />, title: "List" }
];
const VIEW_OPTIONS: { value: ViewMode; label: React.ReactNode; icon: React.ReactNode; title: string }[] = [
  ...GRAPH_LIST_OPTIONS,
  { value: "insights" as const, label: viewLabel("Insights"), icon: <Lightbulb size={12} />, title: "Insights" }
];

const HISTORY_MAX = 20;
const NO_IDS: readonly string[] = [];

/** Below this width (the `[@container(width<50rem)]:` variant) the side panel covers the content instead of sitting beside it. */
const PANEL_BESIDE_MIN = 800;
/** Below this width (the `[@container(width<40rem)]:` variant) it takes the whole width: a phone. */
const PANEL_DRAWER_MIN = 640;
type PanelPlace = "beside" | "drawer" | "full";
/** Null for an element not laid out (no width yet, or a test DOM): the caller falls back to the screen. */
const panelPlace = (width: number): PanelPlace | null => (width === 0 ? null : width >= PANEL_BESIDE_MIN ? "beside" : width >= PANEL_DRAWER_MIN ? "drawer" : "full");

/** The part of a phone's screen an open item takes over the graph, as a sheet from below (its class, `h-[58%]`). */
const SHEET_COVERS = 0.58;
/** The drawer's width over the graph (its class, `w-[26rem]`), in pixels. */
const DRAWER_WIDTH = 416;

export interface KnowledgeViewProps {
  /** What the view was asked to show (a citation, `openKnowledgeEntry`); applied each time its nonce moves. */
  focus: KnowledgeFocus | null;
  active: boolean;
  /** The graph canvas; tests pass a stand-in (the default is Cytoscape, loaded on first use). */
  Canvas?: React.ComponentType<KnowledgeGraphCanvasProps>;
}

/**
 * The graph shown, its selector and dialog, and where a focus request lands: a cited entry may be
 * in any graph, so its graph is shown first. The body below is one graph's and starts over (its
 * selection, filters and search) when another graph is shown.
 */
export const KnowledgeView: React.FC<KnowledgeViewProps> = ({ focus, active, Canvas = LazyCanvas }) => {
  const client = useAppStore((s) => s.api);
  const graphId = useKnowledgeState((s) => s.graphId);
  const graphs = useKnowledgeState((s) => s.graphs);
  // Every knowledge call below is for the graph shown (`graph-api.ts`).
  const api = useMemo(() => (client ? knowledgeGraphApi(client, graphId) : null), [client, graphId]);
  const [dialog, setDialog] = useState<{ open: boolean; graph: KnowledgeGraphInfoView | null }>({ open: false, graph: null });

  // A focus request (a citation clicked, `openKnowledgeEntry`), once its graph is known: `graphId`
  // is the graph it is for, null for whichever graph is shown.
  const [routed, setRouted] = useState<{ focus: KnowledgeFocus; graphId: string | null } | null>(null);
  useEffect(() => {
    if (!focus) return;
    let live = true;
    const land = (target: string | null): void => {
      if (live) setRouted({ focus, graphId: target });
    };
    const state = knowledgeStore.getState;
    // A concept is of the graph shown; so is an entry while there is one graph.
    if (focus.kind !== "entry" || !client || state().graphs?.graphs.length === 1) {
      land(null);
      return;
    }
    // An entry names its graph: asked without one, the daemon answers which graph holds it (a
    // daemon without graphs names none). The graphs may not be read yet (just connected).
    void (async () => {
      const target = await client.getKnowledgeItem(focus.id).then(
        (item) => item.graphId ?? null,
        () => null
      );
      if (!live) return;
      if (target === null || target === state().graphId) return land(target);
      if (!state().graphs?.graphs.some((graph) => graph.id === target)) await loadKnowledgeGraphs(client).catch(() => undefined);
      await selectKnowledgeGraph(client, target).catch(() => undefined);
      // Shown now, or not a graph this client can show: the entry is selected where it is, or reads as gone.
      land(state().graphId === target ? target : null);
    })();
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [focus?.nonce]);
  const focusApplied = useCallback(() => setRouted(null), []);

  // A graph's file: the graph shown downloaded as one, or a picked one imported as a new graph (or,
  // when its graph is a copy here, offered as an update of that copy).
  const [transfer, setTransfer] = useState<KnowledgeGraphTransfer | null>(null);
  const [update, setUpdate] = useState<KnowledgeGraphUpdateOfferView | null>(null);
  const fileInput = useRef<HTMLInputElement | null>(null);
  // A daemon with graphs but without graph files has no such route: it answers 404 (or 415, an
  // upload's raw body having no parser there), and never one of the plugin's own refusals.
  const transferError = (error: unknown): string => {
    const status = errorStatus(error);
    return (status === 404 || status === 415) && knowledgeErrorCode(error) === null
      ? "This server's Orquester does not export or import graphs yet. Update it first."
      : knowledgeErrorText(error);
  };
  const exportGraph = (graph: KnowledgeGraphInfoView): void => {
    if (!client || transfer?.step === "working") return;
    setTransfer({ kind: "export", step: "working", graphName: graph.name, received: 0, total: null });
    const progress = (received: number, total: number | null): void =>
      setTransfer((now) => (now?.kind === "export" && now.step === "working" ? { ...now, received, total } : now));
    void client.exportKnowledgeGraph(graph.id, undefined, progress).then(
      (bytes) => {
        const fileName = knowledgeGraphFileName(graph.name);
        downloadBlob(fileName, new Blob([bytes], { type: "application/zip" }));
        setTransfer({ kind: "export", step: "done", graphName: graph.name, fileName, bytes: bytes.byteLength });
      },
      (error: unknown) => setTransfer({ kind: "export", step: "failed", message: transferError(error) })
    );
  };
  const importGraph = (file: File): void => {
    if (!client || transfer?.step === "working" || update !== null) return;
    const refused = graphFileError(file);
    if (refused) {
      setTransfer({ kind: "import", step: "failed", message: refused });
      return;
    }
    setTransfer({ kind: "import", step: "working", fileName: file.name, sent: 0, total: file.size });
    void importKnowledgeGraph(client, file, (sent, total) => setTransfer((now) => (now?.kind === "import" && now.step === "working" ? { ...now, sent, total } : now))).then(
      (result) => {
        if (result.kind === "imported") {
          setTransfer({ kind: "import", step: "done", fileName: file.name, result });
          return;
        }
        // The file's graph is a copy here: the upload gives way to its update preview.
        setTransfer(null);
        setUpdate({ preview: result.preview, fileName: file.name });
      },
      (error: unknown) => setTransfer({ kind: "import", step: "failed", message: transferError(error) })
    );
  };

  const graphList = graphs?.graphs ?? null;
  // Shown with one graph too (so a second one can be made); absent on a daemon that predates graphs.
  const selector =
    graphList !== null && graphList.length > 0 ? (
      <KnowledgeGraphMenu
        graphs={graphList}
        graphId={graphId}
        onSelect={(next) => client && void selectKnowledgeGraph(client, next).catch(() => undefined)}
        onNew={() => setDialog({ open: true, graph: null })}
        onEdit={(graph) => setDialog({ open: true, graph })}
        onImport={() => fileInput.current?.click()}
        onExport={exportGraph}
      />
    ) : null;

  return (
    <>
      <KnowledgeGraphBody
        // One graph's view: another graph starts with nothing selected, filtered or searched.
        key={graphId ?? ""}
        client={client}
        api={api}
        focus={routed !== null && (routed.graphId === null || routed.graphId === graphId) ? routed.focus : null}
        onFocusApplied={focusApplied}
        active={active}
        Canvas={Canvas}
        toolbarStart={selector}
      />
      <KnowledgeGraphDialog api={client} open={dialog.open} graph={dialog.graph} graphs={graphList ?? []} onClose={() => setDialog((d) => ({ ...d, open: false }))} />
      <input
        ref={fileInput}
        type="file"
        accept=".zip,application/zip"
        aria-label="Graph file to import"
        className="hidden"
        onChange={(event) => {
          const file = event.target.files?.[0];
          // Cleared, so picking the same file again asks again.
          event.target.value = "";
          if (file) importGraph(file);
        }}
      />
      <KnowledgeGraphTransferDialog
        transfer={transfer}
        onClose={() => setTransfer(null)}
        onChooseWhoSees={(graph) => {
          setTransfer(null);
          setDialog({ open: true, graph });
        }}
      />
      <KnowledgeGraphUpdateDialog
        api={client}
        offer={update}
        onClose={() => setUpdate(null)}
        onApplied={(result) => {
          setUpdate(null);
          setTransfer({ kind: "update", step: "done", result });
        }}
      />
    </>
  );
};

/** Over the view: a read that failed while the rest can be used, with a retry of everything. */
const ReadFailed: React.FC<{ what: string; error: unknown; client: ApiClient | null }> = ({ what, error, client }) => (
  <div className="flex shrink-0 items-center gap-3 px-4 pt-2">
    <ErrorLine className="min-w-0 flex-1">
      Could not read {what}: {knowledgeErrorText(error)}
    </ErrorLine>
    <Button size="sm" variant="ghost" onClick={() => client && void loadKnowledge(client).catch(() => undefined)}>
      <RefreshCw size={12} /> Retry
    </Button>
  </div>
);

interface KnowledgeGraphBodyProps {
  /** The whole client: the plugin's own reads (a retry reads the graphs too). */
  client: ApiClient | null;
  /** The shown graph's knowledge calls. */
  api: KnowledgeGraphApi | null;
  /** The focus request to apply here (its graph is this one); null: none. */
  focus: KnowledgeFocus | null;
  onFocusApplied: () => void;
  active: boolean;
  Canvas: React.ComponentType<KnowledgeGraphCanvasProps>;
  toolbarStart: React.ReactNode;
}

const KnowledgeGraphBody: React.FC<KnowledgeGraphBodyProps> = ({ client, api, focus, onFocusApplied, active, Canvas, toolbarStart }) => {
  const pluginsLoaded = useAppStore((s) => s.plugins !== null);
  const plugin = useAppStore((s) => s.plugins?.find((p) => p.id === KNOWLEDGE_GRAPH_PLUGIN_ID) ?? null);
  const openSettings = useAppStore((s) => s.openSettings);
  const on = plugin !== null && plugin.scope === "global" && plugin.enabled;
  const status = useKnowledgeState((s) => s.status);
  const statusError = useKnowledgeState((s) => s.statusError);
  const collections = useKnowledgeState((s) => s.collections);
  const collectionsError = useKnowledgeState((s) => s.collectionsError);
  // Without the list there is no selector, and the default graph is shown whichever was open last.
  const graphsError = useKnowledgeState((s) => (s.graphs === null ? s.graphsError : null));

  const [view, setView] = useState<ViewMode>("graph");
  const [selection, setSelection] = useState<KnowledgeSelection | null>(null);
  const [history, setHistory] = useState<KnowledgeSelection[]>([]);
  const [graphFilter, setGraphFilter] = useState<string[]>([]);
  const [listCollection, setListCollection] = useState<ListCollection>("all");
  const [dialog, setDialog] = useState<{ open: boolean; collection: KnowledgeCollectionView | null }>({ open: false, collection: null });
  const [panelItem, setPanelItem] = useState<KnowledgeItemResponse | null>(null);
  /** What the List view searches for; shared with the Graph view's search and the panel's "More like this". */
  const [query, setQuery] = useState<KnowledgeQuery>(EMPTY_KNOWLEDGE_QUERY);

  /**
   * Switch to the List view searching `next` — the panel's "More like this"
   * (`openList(findSimilarQuery(id))`) and the Graph view's "Show all results"
   * (`openList(query)`). `collection`, when given, also narrows the list to it.
   */
  const openList = useCallback((next: KnowledgeQuery, collection?: ListCollection) => {
    setQuery(next);
    if (collection !== undefined) setListCollection(collection);
    setView("list");
  }, []);

  // Through refs, so a select never runs inside another state update.
  const selectionRef = useRef(selection);
  selectionRef.current = selection;
  const historyRef = useRef(history);
  historyRef.current = history;
  const select = useCallback((next: KnowledgeSelection | null, options?: KnowledgeSelectOptions) => {
    const current = selectionRef.current;
    selectionRef.current = next;
    if (!next) {
      setHistory([]);
      setSelection(null);
      return;
    }
    if (current && (current.kind !== next.kind || current.id !== next.id)) {
      // `replace` (a merge moved off the entry it deleted): the current item leaves no way back to it.
      if (options?.replace) setHistory((h) => pruneSelectionHistory(h, new Set(), next));
      else setHistory((h) => [...h.slice(-(HISTORY_MAX - 1)), { kind: current.kind, id: current.id }]);
    }
    setSelection(next);
  }, []);
  const back = useCallback(() => {
    const h = historyRef.current;
    const previous = h[h.length - 1] ?? null;
    selectionRef.current = previous;
    setHistory(h.slice(0, -1));
    setSelection(previous);
  }, []);

  // Entries deleted (here, by a merge, or elsewhere) let go of the shared query's examples (a search
  // naming one would only be refused) and of the Back history. An entries change names what changed
  // (an edit or a delete alike): those of them still in use are asked about, and the gone dropped.
  const queryRef = useRef(query);
  queryRef.current = query;
  const forgetEntries = useCallback((ids: readonly string[]) => {
    if (ids.length === 0) return;
    const gone = new Set(ids);
    setQuery((q) => withoutExamples(q, gone));
    setHistory((h) => {
      const next = pruneSelectionHistory(h, gone, selectionRef.current);
      historyRef.current = next;
      return next;
    });
  }, []);
  // A search refused for a gone example names it (else every example is in doubt): only the query lets go.
  const dropExamples = useCallback((ids: readonly string[]) => setQuery((q) => withoutExamples(q, ids)), []);
  useEffect(() => {
    if (!api) return;
    let live = true;
    const unsubscribe = knowledgeStore.subscribe((state, previous) => {
      if (state.entriesRevision <= previous.entriesRevision) return;
      const named = state.changedEntryIds;
      const q = queryRef.current;
      const inUse = new Set([...q.similarTo, ...q.unlike, ...historyRef.current.filter((s) => s.kind === "entry").map((s) => s.id)]);
      const asked = [...inUse].filter((id) => named === null || named.includes(id));
      if (asked.length === 0) return;
      void Promise.all(
        asked.map((id) =>
          api.getKnowledgeItem(id).then(
            () => null,
            (error: unknown) => (knowledgeErrorCode(error) === "KNOWLEDGE_NOT_FOUND" ? id : null)
          )
        )
      ).then((answers) => {
        if (live) forgetEntries(answers.filter((id): id is string => id !== null));
      });
    });
    return () => {
      live = false;
      unsubscribe();
    };
  }, [api, forgetEntries]);

  // A focus request (a citation clicked, `openKnowledgeEntry`) selects its item, once.
  useEffect(() => {
    if (!focus) return;
    select({ kind: focus.kind, id: focus.id });
    onFocusApplied();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [focus?.nonce]);

  // Filters naming a collection that no longer exists let go of it: at once for one this client
  // deleted (before anything refetches with it), else when the collections are read again.
  const collectionDeleted = useCallback((id: string) => {
    setListCollection((c) => (c === id ? "all" : c));
    setGraphFilter((f) => (f.includes(id) ? f.filter((other) => other !== id) : f));
  }, []);
  const list = collections?.collections;
  useEffect(() => {
    if (!list) return;
    const ids = new Set(list.map((c) => c.id));
    setGraphFilter((f) => (f.every((id) => ids.has(id)) ? f : f.filter((id) => ids.has(id))));
    setListCollection((c) => (c === "all" || c === "unfiled" || ids.has(c) ? c : "all"));
  }, [list]);

  const entryConceptIds = useMemo(
    () => (panelItem?.kind === "entry" && selection?.kind === "entry" && panelItem.entry.entry.id === selection.id ? panelItem.entry.concepts.map((c) => c.id) : NO_IDS),
    [panelItem, selection]
  );

  // The concept panel's "Show its entries in Similarity": the graph's Similarity layer with them
  // marked. Where the panel covers the graph (a phone, or the view too narrow beside the app's
  // sidebar), it closes to show it. The view's own width decides, as its layout does; until it is
  // measured, the viewport.
  const isDesktop = useIsDesktop();
  const [rootRef, place] = useElementWidth<HTMLDivElement, PanelPlace | null>(panelPlace);
  const panelCovers = place === null ? !isDesktop : place !== "beside";
  const [similaritySupported, setSimilaritySupported] = useState<boolean | null>(null);
  const [conceptMarks, setConceptMarks] = useState<ConceptMarksRequest | null>(null);
  const marksNonce = useRef(0);
  const showConceptEntries = useCallback(
    (marks: ConceptMarks) => {
      marksNonce.current += 1;
      setConceptMarks({ marks, nonce: marksNonce.current });
      setView("graph");
      if (panelCovers) select(null);
    },
    [panelCovers, select]
  );
  // Where the panel covers the content, a phone's Back closes it (before it closes the view).
  const closePanel = useCallback(() => select(null), [select]);
  useBackClose(selection !== null && panelCovers, closePanel);
  // Read over the whole view, until it is folded back (its button, or Escape) or closed.
  const [expanded, setExpanded] = useState(false);
  const reading = selection !== null;
  useEffect(() => {
    if (!reading) setExpanded(false);
  }, [reading]);
  useEffect(() => {
    if (!expanded || !active) return;
    const onKeyDown = (event: KeyboardEvent) => {
      const at = event.target instanceof Element ? event.target : null;
      // Escape belongs first to a field, a menu or a dialog.
      if (event.key !== "Escape" || event.defaultPrevented || at?.closest("input, textarea, [role=dialog], [role=menu]")) return;
      event.preventDefault();
      setExpanded(false);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [expanded, active]);
  // On a phone an item opened from the graph leaves the graph in sight above it.
  const sheet = view === "graph" && place === "full";
  const conceptMarksShown = useCallback(() => setConceptMarks(null), []);
  // Known once a graph view asked (it stays known while the List or Insights view is shown).
  const onSimilaritySupport = useCallback((supported: boolean | null) => {
    if (supported !== null) setSimilaritySupported(supported);
  }, []);

  // Insights only where the daemon serves them (one that predates them answers 404).
  const ready = on && status !== null && status.installed;
  const [insightsSupported, recordInsights] = useInsightsSupport(api, ready, view === "insights");
  useEffect(() => {
    if (insightsSupported === false) setView((v) => (v === "insights" ? "graph" : v));
  }, [insightsSupported]);
  const viewOptions = insightsSupported === true || view === "insights" ? VIEW_OPTIONS : GRAPH_LIST_OPTIONS;
  const toggle = <Segmented value={view} options={viewOptions} onChange={setView} size="sm" label="View" className={TOOLBAR_SEGMENTED} />;
  const openPlugins = () => openSettings("plugins");

  let body: React.ReactNode;
  if (!pluginsLoaded) {
    body = (
      <Waiting>Loading…</Waiting>
    );
  } else if (!on) {
    body = (
      <PluginState
        title="Knowledge Graph is off"
        description="Turn the Knowledge Graph plugin on in Settings → Plugins to save posts and notes from chats and browse them here."
        action={
          <Button onClick={openPlugins}>
            <Settings size={14} /> Open Plugins
          </Button>
        }
      />
    );
  } else if (plugin?.job === "installing" || (status !== null && !status.installed)) {
    const installing = plugin?.job === "installing";
    const lastError = plugin?.lastError?.message ?? status?.lastError?.message ?? null;
    body = (
      <PluginState
        busy={installing}
        title={installing ? "Installing Knowledge Graph…" : "Knowledge Graph is not installed yet"}
        description={
          installing
            ? "Downloading myKG and the search model. The knowledge base opens here when it is ready."
            : "The plugin downloads its tools when it is turned on. Check Settings → Plugins for its progress."
        }
        error={installing ? null : lastError}
        action={
          installing ? null : (
            <Button onClick={openPlugins}>
              <Settings size={14} /> Open Plugins
            </Button>
          )
        }
      />
    );
  } else if (status === null) {
    body =
      statusError !== null ? (
        <LoadFailed message={knowledgeErrorText(statusError)} onRetry={() => client && void loadKnowledge(client).catch(() => undefined)} />
      ) : (
        <Waiting>Opening the knowledge…</Waiting>
      );
  } else {
    const collectionList = collections?.collections ?? [];
    body = (
      <>
        {graphsError !== null && <ReadFailed what="the list of graphs" error={graphsError} client={client} />}
        {collectionsError !== null && collections === null && <ReadFailed what="the collections" error={collectionsError} client={client} />}
        {/* Not clipped: the graph search's results may reach past it, over the status bar. */}
        <div className="relative flex min-h-0 flex-1">
          {/* A container of its own, so a view beside an open item lays out by the width it is left. Over the
              item: the graph search's results may reach past the view. */}
          <div className={cn("relative z-10 min-w-0 flex-1", KNOWLEDGE_CONTAINER)}>
            {view === "graph" ? (
              <KnowledgeGraphView
                api={api}
                status={status}
                collections={collectionList}
                filter={graphFilter}
                onFilter={setGraphFilter}
                selection={selection}
                onSelect={select}
                entryConceptIds={entryConceptIds}
                onShowList={() => setView("list")}
                query={query}
                onQueryChange={setQuery}
                // The graph's one collection chip, when exactly one is on, narrows the list the same way.
                onOpenInList={() => openList(query, graphFilter.length === 1 ? graphFilter[0] : "all")}
                conceptMarks={conceptMarks}
                onConceptMarksShown={conceptMarksShown}
                onSimilaritySupport={onSimilaritySupport}
                active={active}
                Canvas={Canvas}
                covered={sheet && reading ? SHEET_COVERS : undefined}
                coveredRight={place === "drawer" && reading ? DRAWER_WIDTH : undefined}
                toolbarEnd={toggle}
                toolbarStart={toolbarStart}
              />
            ) : view === "insights" ? (
              <KnowledgeInsightsView
                api={api}
                collections={collectionList}
                // The graph's collection chips: insights are scoped like the similarity graph.
                filter={graphFilter}
                onFilter={setGraphFilter}
                selection={selection}
                onSelect={select}
                onUnsupported={() => recordInsights(false)}
                onSupported={() => recordInsights(true)}
                toolbarEnd={toggle}
                toolbarStart={toolbarStart}
              />
            ) : (
              <KnowledgeListView
                api={api}
                collections={collections}
                collection={listCollection}
                onCollection={setListCollection}
                query={query}
                onQueryChange={setQuery}
                onExamplesGone={dropExamples}
                selection={selection}
                onSelect={select}
                onNewCollection={() => setDialog({ open: true, collection: null })}
                onEditCollection={(collection) => setDialog({ open: true, collection })}
                toolbarEnd={toggle}
                toolbarStart={toolbarStart}
              />
            )}
          </div>
          {selection && (
            // Beside the content where there is room (half of it for reading from the list, a column
            // beside the graph); else over it: a drawer from the right, the content still peeking past
            // it, or on a phone the whole width — from the graph as a sheet, the graph in sight above.
            // `expanded` covers the view at any width.
            <div
              className={cn(
                "min-w-0 shrink-0 overflow-hidden bg-neutral-950",
                expanded
                  ? "absolute inset-0 z-20"
                  : [
                      "border-l border-neutral-800/70 animate-fade-in motion-reduce:animate-none",
                      view === "list" ? "w-[clamp(25rem,54%,60rem)]" : "w-[26rem] max-w-[45%]",
                      // Exclusive ranges: two container rules on one property would otherwise win by stylesheet order.
                      "[@container(width<50rem)]:absolute [@container(width<50rem)]:z-20 [@container(40rem<=width<50rem)]:inset-y-0 [@container(40rem<=width<50rem)]:right-0 [@container(40rem<=width<50rem)]:w-[26rem] [@container(40rem<=width<50rem)]:max-w-[85%] [@container(40rem<=width<50rem)]:shadow-2xl",
                      "[@container(width<40rem)]:inset-x-0 [@container(width<40rem)]:bottom-0 [@container(width<40rem)]:w-full [@container(width<40rem)]:max-w-none [@container(width<40rem)]:border-l-0",
                      sheet
                        ? "[@container(width<40rem)]:h-[58%] [@container(width<40rem)]:rounded-t-xl [@container(width<40rem)]:border-t [@container(width<40rem)]:shadow-2xl"
                        : "[@container(width<40rem)]:h-full"
                    ]
              )}
            >
              <KnowledgePanel
                api={api}
                selection={selection}
                collections={collectionList}
                onSelect={select}
                onClose={() => select(null)}
                onBack={history.length > 0 ? back : undefined}
                onItem={setPanelItem}
                onFindSimilar={(id) => openList(findSimilarQuery(id), "all")}
                onShowConceptEntries={similaritySupported === true ? showConceptEntries : undefined}
                expanded={expanded}
                // Already the whole width on a phone, but for the sheet over its graph.
                onExpanded={place === "full" && !sheet ? undefined : setExpanded}
              />
            </div>
          )}
        </div>
        <KnowledgeStatusBar status={status} />
        <KnowledgeCollectionDialog
          api={api}
          open={dialog.open}
          collection={dialog.collection}
          collections={collectionList}
          onClose={() => setDialog((d) => ({ ...d, open: false }))}
          onDeleted={collectionDeleted}
        />
      </>
    );
  }

  return (
    <div ref={rootRef} {...KEYBOARD_SURFACE_PROPS} className={cn("flex h-full w-full min-w-0 flex-col bg-neutral-950", KNOWLEDGE_CONTAINER)}>
      {body}
    </div>
  );
};

/** The view while the plugin cannot show anything: what it waits for and the way there. */
const PluginState: React.FC<{
  title: string;
  description: string;
  action?: React.ReactNode;
  error?: string | null;
  busy?: boolean;
}> = ({ title, description, action, error, busy }) => (
  <EmptyState
    {...(busy ? { icon: <ActivityPulse size={24} /> } : { mascot: error ? ("alert" as const) : ("asleep" as const) })}
    title={title}
    description={description}
    action={
      error || action ? (
        <div className="flex max-w-md flex-col items-center gap-4">
          {error && <ErrorLine className="text-left text-ui">{error}</ErrorLine>}
          {action}
        </div>
      ) : undefined
    }
  />
);

export default KnowledgeView;
