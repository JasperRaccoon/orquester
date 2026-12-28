// The Knowledge view's reader: one entry (its text set to be read, as Markdown or
// plain; its source, concepts, disagreements, similar entries and possible
// duplicates; open the post, edit, delete, merge a duplicate, "More like this") or
// one concept (what it is, what each entry says of it, the entries behind it, the
// concepts it links to). Shared by the graph, list and insights views. It lays out
// by its own width: one column, or the text with everything about it beside.

import React, { useCallback, useEffect, useRef, useState } from "react";
import { ArrowLeft, ArrowUpRight, Loader2, Maximize2, Minimize2, Pencil, RefreshCw, Sparkles, Trash2, X } from "lucide-react";
import type {
  KnowledgeCollectionView,
  KnowledgeConceptDetail,
  KnowledgeEntryDetail,
  KnowledgeEntrySummary,
  KnowledgeItemResponse
} from "@orquester/api";

import { Button, IconButton, Skeleton } from "../ui";
// Directly, not through `../ui`: that index and confirm-dialog import each other, which a lazy chunk cannot split.
import { ConfirmDialog } from "../ui/confirm-dialog";
import { ActivityPulse } from "../ui/activity-pulse";
import { cn } from "../../lib/cn";
import { deleteKnowledgeEntry, knowledgeStore, mergeKnowledgeEntries, type KnowledgeApi } from "../../lib/knowledge/store";
import { CollectionChip, ConceptTag, EntrySource, ErrorLine, KNOWLEDGE_CONTAINER, QUIET_ROW, SectionLabel } from "./parts";
import { KnowledgeEntryEditor } from "./KnowledgeEntryEditor";
import { entryDate, entryPostUrl, formatKnowledgeDate, knowledgeErrorCode, knowledgeErrorText } from "./knowledge.logic";
import { Disagreements, DuplicatesBanner, EntryBody, NoveltyLine, PlainTextToggle, SimilarEntries } from "./KnowledgeEntrySections";
import { ConceptFamilySection, ConceptPositions, MergedFrom, SimilarConcepts, type KnowledgeConceptSectionsApi } from "./KnowledgeConceptSections";
import { entryPanelIds, type KnowledgeMergePlan } from "./panel.logic";
import { conceptMarksOf, type ConceptMarks } from "./graph.logic";

/** What the panel shows; `edit` opens an entry straight in its editor. */
export interface KnowledgeSelection {
  kind: "entry" | "concept";
  id: string;
  edit?: boolean;
}

/** How a selection moves: `replace` takes the current item's place instead of leaving it to go Back to. */
export interface KnowledgeSelectOptions {
  replace?: boolean;
}

/** The routes the panel reads, on top of the store's. `ApiClient` satisfies it. */
export interface KnowledgePanelApi extends KnowledgeConceptSectionsApi {
  getKnowledgeItem(id: string, signal?: AbortSignal): Promise<KnowledgeItemResponse>;
}

type Load =
  | { status: "loading"; item: KnowledgeItemResponse | null }
  | { status: "ready"; item: KnowledgeItemResponse }
  | { status: "gone" }
  | { status: "error"; message: string; item: KnowledgeItemResponse | null };

/** Ids whose change makes an item stale: the entry and the entries it shows, or the concept's entries. */
function relevantIds(item: KnowledgeItemResponse | null, id: string): Set<string> {
  const ids = new Set([id]);
  if (item?.kind === "entry") for (const shown of entryPanelIds(item.entry)) ids.add(shown);
  if (item?.kind === "concept") for (const e of item.concept.entries) ids.add(e.id);
  return ids;
}

/** The id of the item an answer holds (a concept asked for by a merged-away id answers as the kept one). */
function itemId(item: KnowledgeItemResponse): string {
  return item.kind === "entry" ? item.entry.entry.id : item.concept.concept.id;
}

/**
 * Read one item, and read it again when the store says it changed: the graph
 * was reloaded, or entries it shows were edited or deleted. `onRead` hears each
 * answer with the id it was read for.
 */
function useKnowledgeItem(
  api: KnowledgePanelApi | null,
  id: string,
  onRead?: (item: KnowledgeItemResponse, id: string) => void
): { load: Load; retry: () => void } {
  const [load, setLoad] = useState<Load>({ status: "loading", item: null });
  const [tick, setTick] = useState(0);
  const relevant = useRef<Set<string>>(new Set([id]));
  const held = useRef<KnowledgeItemResponse | null>(null);
  const onReadRef = useRef(onRead);
  onReadRef.current = onRead;

  useEffect(() => {
    // Moved to the id the held answer already is (a merged-away concept's kept one): keep showing it.
    if (held.current && itemId(held.current) === id) return;
    held.current = null;
    relevant.current = new Set([id]);
    setLoad({ status: "loading", item: null });
  }, [id]);

  useEffect(
    () =>
      knowledgeStore.subscribe((state, previous) => {
        const graph = state.graphRevision !== previous.graphRevision;
        const entries =
          state.entriesRevision !== previous.entriesRevision &&
          (state.changedEntryIds === null || state.changedEntryIds.some((changed) => relevant.current.has(changed)));
        if (graph || entries) setTick((t) => t + 1);
      }),
    []
  );

  useEffect(() => {
    if (!api) return;
    const controller = new AbortController();
    setLoad({ status: "loading", item: held.current });
    api
      .getKnowledgeItem(id, controller.signal)
      .then((item) => {
        if (controller.signal.aborted) return;
        held.current = item;
        relevant.current = relevantIds(item, id);
        setLoad({ status: "ready", item });
        onReadRef.current?.(item, id);
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted) return;
        const status = (error as { status?: unknown } | null)?.status;
        if (knowledgeErrorCode(error) === "KNOWLEDGE_NOT_FOUND" || status === 404) {
          held.current = null;
          setLoad({ status: "gone" });
        } else setLoad({ status: "error", message: knowledgeErrorText(error), item: held.current });
      });
    return () => controller.abort();
  }, [api, id, tick]);

  return { load, retry: useCallback(() => setTick((t) => t + 1), []) };
}

export interface KnowledgePanelProps {
  api: KnowledgePanelApi | null;
  selection: KnowledgeSelection;
  collections: readonly KnowledgeCollectionView[];
  onSelect: (selection: KnowledgeSelection, options?: KnowledgeSelectOptions) => void;
  onClose: () => void;
  /** Shown when there is somewhere to go back to. */
  onBack?: () => void;
  /** The item as last read (null while none is), e.g. for the canvas to mark an entry's concepts. */
  onItem?: (item: KnowledgeItemResponse | null) => void;
  /** "More like this" on an entry: search for entries similar to it (hidden when absent). */
  onFindSimilar?: (entryId: string) => void;
  /** "Show its entries in Similarity" on a concept: mark them on the graph's Similarity layer (hidden when absent). */
  onShowConceptEntries?: (marks: ConceptMarks) => void;
  /** Whether it covers the view, and the switch between that and its place beside (or below) it; hidden when absent. */
  expanded?: boolean;
  onExpanded?: (expanded: boolean) => void;
}

export const KnowledgePanel: React.FC<KnowledgePanelProps> = ({
  api,
  selection,
  collections,
  onSelect,
  onClose,
  onBack,
  onItem,
  onFindSimilar,
  onShowConceptEntries,
  expanded = false,
  onExpanded
}) => {
  const selectionRef = useRef(selection);
  selectionRef.current = selection;
  const onSelectRef = useRef(onSelect);
  onSelectRef.current = onSelect;
  // The daemon answers a merged-away concept id with the concept kept in its place: the selection
  // takes the kept id (the graph selects, centres and marks by it), leaving no way Back to the old one.
  const resolved = useCallback((item: KnowledgeItemResponse, id: string) => {
    const current = selectionRef.current;
    if (item.kind !== "concept" || current.kind !== "concept" || current.id !== id) return;
    const kept = item.concept.concept.id;
    if (kept !== id) onSelectRef.current({ kind: "concept", id: kept }, { replace: true });
  }, []);
  const { load, retry } = useKnowledgeItem(api, selection.id, resolved);
  const item = load.status === "gone" ? null : load.item;
  const onItemRef = useRef(onItem);
  onItemRef.current = onItem;
  useEffect(() => onItemRef.current?.(item), [item]);
  const label = selection.kind === "entry" ? "Entry" : "Concept";

  // The entry being edited, until another item is shown.
  const [editingId, setEditingId] = useState(selection.edit ? selection.id : null);
  useEffect(() => {
    setEditingId((editing) => (selection.edit ? selection.id : editing === selection.id ? editing : null));
  }, [selection.id, selection.edit]);

  // A merge that deletes the open entry moves to the kept one once done; until then its
  // "deleted" read is no news.
  const [merging, setMerging] = useState(false);
  /** The item shown; null once the panel closed (another opening is another panel). */
  const selectedId = useRef<string | null>(null);
  useEffect(() => {
    selectedId.current = selection.id;
    return () => {
      selectedId.current = null;
    };
  }, [selection.id]);
  const merge = useCallback(
    async (plan: KnowledgeMergePlan) => {
      if (!api) throw new Error("Not connected.");
      const from = selectedId.current;
      setMerging(true);
      try {
        await mergeKnowledgeEntries(api, { ids: [plan.keep.id, plan.remove.id], keep: plan.keep.id });
        const kept = plan.keep.id;
        // Unless the user moved on meanwhile. The open entry is gone: Back must not lead to it.
        if (kept !== from && selectedId.current === from) onSelectRef.current({ kind: "entry", id: kept }, { replace: true });
      } finally {
        setMerging(false);
      }
    },
    [api]
  );

  const openEntry = item?.kind === "entry" ? item.entry.entry : null;
  return (
    <aside aria-label={`${label} details`} className={cn("flex h-full w-full min-w-0 flex-col bg-neutral-950", KNOWLEDGE_CONTAINER)}>
      <div className="flex min-h-12 shrink-0 items-center gap-0.5 px-2.5 short:min-h-10">
        {onBack ? (
          <IconButton label="Back" onClick={onBack}>
            <ArrowLeft size={16} />
          </IconButton>
        ) : null}
        <span className={cn("min-w-0 flex-1 truncate text-xs font-medium text-neutral-500", onBack ? "pl-1" : "pl-3.5 [@container(width<30rem)]:pl-1.5")}>{label}</span>
        {load.status === "loading" && load.item && <ActivityPulse className="mr-2 text-neutral-500" />}
        {openEntry && editingId !== openEntry.id && (
          <EntryActions
            key={openEntry.id}
            api={api}
            entry={openEntry}
            onEdit={() => setEditingId(openEntry.id)}
            // Unless the user moved on meanwhile.
            onDeleted={() => selectedId.current === openEntry.id && onClose()}
          />
        )}
        {onExpanded && (
          <IconButton label={expanded ? "Show beside the view" : "Expand"} aria-pressed={expanded} onClick={() => onExpanded(!expanded)}>
            {expanded ? <Minimize2 size={14} /> : <Maximize2 size={14} />}
          </IconButton>
        )}
        <IconButton label="Close panel" onClick={onClose}>
          <X size={16} />
        </IconButton>
      </div>
      {/* A new item starts at its top. */}
      <div key={selection.id} className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-6 pb-[max(3rem,env(safe-area-inset-bottom))] pt-1 [@container(width<30rem)]:px-4">
        {load.status === "gone" && merging ? (
          <div role="status" className="flex items-center justify-center gap-2.5 py-16 text-ui text-neutral-400">
            <ActivityPulse size={12} /> Merging…
          </div>
        ) : load.status === "gone" ? (
          <p className="py-16 text-center text-ui text-neutral-400">
            {selection.kind === "entry" ? "This entry was deleted." : "This concept is no longer in the graph."}
          </p>
        ) : !item ? (
          load.status === "error" ? (
            <div className="mx-auto flex max-w-2xl flex-col items-start gap-3 py-6">
              <ErrorLine className="text-ui">{load.message}</ErrorLine>
              <Button size="sm" variant="secondary" onClick={retry}>
                <RefreshCw size={13} /> Retry
              </Button>
            </div>
          ) : (
            <ArticleSkeleton label={`Loading the ${label.toLowerCase()}`} />
          )
        ) : (
          <div className="animate-fade-in motion-reduce:animate-none">
            {load.status === "error" && <ErrorLine className="mx-auto mb-3 max-w-2xl">{load.message}</ErrorLine>}
            {item.kind === "entry" ? (
              <EntryDetailView
                key={item.entry.entry.id}
                api={api}
                detail={item.entry}
                collections={collections}
                editing={editingId === item.entry.entry.id}
                onEdited={() => setEditingId(null)}
                onSelect={onSelect}
                onMerge={merge}
                onFindSimilar={onFindSimilar}
              />
            ) : (
              <ConceptDetailView
                key={item.concept.concept.id}
                api={api}
                detail={item.concept}
                collections={collections}
                onSelect={onSelect}
                onRefresh={retry}
                onShowEntries={onShowConceptEntries}
              />
            )}
          </div>
        )}
      </div>
    </aside>
  );
};

const ArticleSkeleton: React.FC<{ label: string }> = ({ label }) => (
  <div role="status" aria-label={label} className="mx-auto max-w-2xl animate-pulse space-y-3 pt-2 motion-reduce:animate-none">
    <Skeleton className="h-5 w-3/4" />
    <Skeleton className="w-2/5 opacity-70" />
    <div className="space-y-3 pt-6">
      {["w-full", "w-11/12", "w-full", "w-4/5", "w-full", "w-2/3"].map((width, i) => (
        <Skeleton key={i} className={cn("opacity-50", width)} />
      ))}
    </div>
  </div>
);

/** What is read, and what is around it: one under the other, or side by side once the panel is wide. */
const Reading: React.FC<{ children: React.ReactNode; around: React.ReactNode }> = ({ children, around }) => (
  <div className="mx-auto grid max-w-2xl gap-x-14 gap-y-9 [@container(width>=56rem)]:max-w-none [@container(width>=56rem)]:grid-cols-[minmax(0,42rem)_17rem] [@container(width>=56rem)]:justify-center">
    <div className="min-w-0">{children}</div>
    <div className="min-w-0 space-y-8 [@container(width>=56rem)]:pt-2">{around}</div>
  </div>
);

const TITLE = "text-title font-semibold leading-snug tracking-tight text-neutral-50 text-balance [overflow-wrap:anywhere] [@container(width>=44rem)]:text-display";

// ---------------------------------------------------------------------------
// Entry
// ---------------------------------------------------------------------------

function CollectionChips({ ids, collections }: { ids: readonly string[]; collections: readonly KnowledgeCollectionView[] }) {
  const known = ids.map((id) => collections.find((c) => c.id === id)).filter((c): c is KnowledgeCollectionView => !!c);
  if (known.length === 0) return <CollectionChip name="Unfiled" color={null} />;
  return (
    <>
      {known.map((c) => (
        <CollectionChip key={c.id} name={c.name} color={c.color} title={c.description || undefined} />
      ))}
    </>
  );
}

/** Open post / Edit / Delete for one entry, with the delete confirmation; `quiet` as small icons only. */
const EntryActions: React.FC<{
  api: KnowledgeApi | null;
  entry: Pick<KnowledgeEntrySummary, "id" | "title" | "url">;
  onEdit: () => void;
  onDeleted?: () => void;
  quiet?: boolean;
}> = ({ api, entry, onEdit, onDeleted, quiet }) => {
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const url = entryPostUrl(entry);
  const remove = async () => {
    if (!api) return;
    setConfirming(false);
    setBusy(true);
    setError(null);
    try {
      await deleteKnowledgeEntry(api, entry.id);
      onDeleted?.();
    } catch (err) {
      setError(knowledgeErrorText(err));
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      {url && (
        <a
          href={url}
          target="_blank"
          rel="noopener noreferrer"
          aria-label="Open post"
          title={quiet ? "Open post" : undefined}
          className={cn(
            "inline-flex h-7 shrink-0 items-center justify-center gap-1 rounded-md text-xs font-medium transition-colors duration-150",
            "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent active:bg-neutral-700 coarse:h-10",
            quiet
              ? "w-7 text-neutral-400 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 coarse:w-10"
              : "mr-1 bg-neutral-800 pl-2.5 pr-2 text-neutral-100 can-hover:hover:bg-neutral-700 coarse:px-3.5"
          )}
        >
          {quiet ? null : "Open post"} <ArrowUpRight size={quiet ? 15 : 13} aria-hidden />
        </a>
      )}
      <IconButton label="Edit" onClick={onEdit} disabled={busy}>
        <Pencil size={14} />
      </IconButton>
      <IconButton label="Delete" onClick={() => setConfirming(true)} disabled={busy || !api} className="can-hover:enabled:hover:text-danger">
        {busy ? <Loader2 size={14} className="motion-safe:animate-spin" /> : <Trash2 size={14} />}
      </IconButton>
      {error && <ErrorLine className="mx-1 min-w-0 max-w-60">{error}</ErrorLine>}
      <ConfirmDialog
        open={confirming}
        title="Delete this entry?"
        message={`“${entry.title || "Untitled"}” is removed from the knowledge base, and its concepts from the graph at the next linking run. Chats can no longer find it.`}
        onConfirm={() => void remove()}
        onCancel={() => setConfirming(false)}
      />
    </>
  );
};

const EntryDetailView: React.FC<{
  api: KnowledgePanelApi | null;
  detail: KnowledgeEntryDetail;
  collections: readonly KnowledgeCollectionView[];
  editing: boolean;
  onEdited: () => void;
  onSelect: (selection: KnowledgeSelection) => void;
  onMerge: (plan: KnowledgeMergePlan) => Promise<void>;
  onFindSimilar?: ((entryId: string) => void) | undefined;
}> = ({ api, detail, collections, editing, onEdited, onSelect, onMerge, onFindSimilar }) => {
  const { entry } = detail;
  const openEntry = (id: string) => onSelect({ kind: "entry", id });
  const openConcept = (id: string) => onSelect({ kind: "concept", id });

  if (editing) {
    return (
      <div className="mx-auto max-w-2xl">
        <h2 className="mb-5 text-title font-semibold text-neutral-50">Edit entry</h2>
        <KnowledgeEntryEditor api={api} entry={entry} collections={collections} onDone={onEdited} />
      </div>
    );
  }
  return (
    <Reading
      around={
        <>
          <Disagreements detail={detail} onOpen={openEntry} onOpenConcept={openConcept} />
          <section>
            <SectionLabel>Concepts</SectionLabel>
            {detail.concepts.length === 0 ? (
              <p className="text-ui text-neutral-500">
                {entry.linkState === "linked" ? "No concepts were found in it." : "Its concepts appear once linking finishes."}
              </p>
            ) : (
              <div className="flex flex-wrap gap-1.5">
                {detail.concepts.map((c) => (
                  <ConceptTag key={c.id} name={c.name} type={c.type} onClick={() => openConcept(c.id)} />
                ))}
              </div>
            )}
            <NoveltyLine novelty={detail.novelty} onOpenConcept={openConcept} />
          </section>
          <SimilarEntries detail={detail} onOpen={openEntry} onFindSimilar={onFindSimilar} />
          <section>
            <SectionLabel>Details</SectionLabel>
            <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1.5 text-ui">
              <dt className="text-neutral-500">Saved</dt>
              <dd className="tabular-nums text-neutral-300">
                {formatKnowledgeDate(entry.savedAt) ?? "—"} {entry.savedFrom.by === "agent" ? "by an agent" : "by you"}
              </dd>
              {entry.linkState !== "linked" && (
                <>
                  <dt className="text-neutral-500">Links</dt>
                  <dd className={entry.linkState === "failed" ? "text-warn" : "text-neutral-300"}>{entry.linkState === "failed" ? "Linking failed" : "Not linked yet"}</dd>
                </>
              )}
              {entry.url && (
                <>
                  <dt className="text-neutral-500">URL</dt>
                  {/* Wrapped, not truncated: a finger cannot hover the tooltip. */}
                  <dd className="line-clamp-3 min-w-0 break-all text-neutral-300" title={entry.url}>
                    {entry.url}
                  </dd>
                </>
              )}
            </dl>
          </section>
        </>
      }
    >
      <h2 className={TITLE}>{entry.title || "Untitled"}</h2>
      <EntrySource entry={entry} className="mt-2 text-ui">
        {entryDate(entry)}
      </EntrySource>
      <div className="mt-2.5 flex items-center gap-3">
        <div className="flex min-w-0 flex-1 flex-wrap gap-x-3 gap-y-1">
          <CollectionChips ids={entry.collections} collections={collections} />
        </div>
        <PlainTextToggle />
      </div>
      <DuplicatesBanner entry={entry} detail={detail} canMerge={api !== null} onOpen={openEntry} onMerge={onMerge} />
      <EntryBody body={entry.body} />
    </Reading>
  );
};

// ---------------------------------------------------------------------------
// Concept
// ---------------------------------------------------------------------------

const ConceptDetailView: React.FC<{
  api: KnowledgePanelApi | null;
  detail: KnowledgeConceptDetail;
  collections: readonly KnowledgeCollectionView[];
  onSelect: (selection: KnowledgeSelection) => void;
  /** Read the concept again (a merge it lists is no longer in effect). */
  onRefresh: () => void;
  /** "Show its entries in Similarity" (hidden when absent). */
  onShowEntries?: ((marks: ConceptMarks) => void) | undefined;
}> = ({ api, detail, collections, onSelect, onRefresh, onShowEntries }) => {
  const { concept } = detail;
  const confidence = Math.round(Math.min(1, Math.max(0, concept.confidence)) * 100);
  // Every entry from `entryIds` (an older daemon: the newest 50 it details).
  const marks = conceptMarksOf(detail);
  const openEntry = (id: string) => onSelect({ kind: "entry", id });
  const openConcept = (id: string) => onSelect({ kind: "concept", id });
  return (
    <Reading
      around={
        <>
          <section>
            <SectionLabel count={detail.neighbors.length || undefined}>Linked to</SectionLabel>
            {detail.neighbors.length === 0 ? (
              <p className="text-ui text-neutral-500">No other concept.</p>
            ) : (
              <ul className="-mx-2">
                {detail.neighbors.map(({ edge, concept: other }) => (
                  <li key={edge.id}>
                    <button type="button" onClick={() => openConcept(other.id)} title={other.name} className={cn(QUIET_ROW, "flex items-baseline gap-3")}>
                      <span className="min-w-0 flex-1 truncate text-ui text-neutral-100">{other.name}</span>
                      {edge.type && <span className="shrink-0 text-xs text-neutral-500">{edge.type.replace(/_/g, " ").toLowerCase()}</span>}
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </section>
          <SimilarConcepts detail={detail} onOpen={openConcept} />
          <MergedFrom api={api} detail={detail} onRefresh={onRefresh} />
        </>
      }
    >
      <h2 className={TITLE}>{concept.name}</h2>
      <p className="mt-2 text-ui text-neutral-500">
        {concept.type} · <span className="tabular-nums">{confidence}% confidence</span>
      </p>
      {detail.collections.length > 0 && (
        <div className="mt-2.5 flex flex-wrap gap-x-3 gap-y-1">
          <CollectionChips ids={detail.collections} collections={collections} />
        </div>
      )}
      <div className="mt-5 space-y-3">
        {/* The neutral summary when there is one. myKG's description is then often one entry's claim
            stated as the concept's (that entry's position says it): kept, folded, for checking. */}
        {detail.summary ? (
          <>
            <p data-knowledge-summary className="text-pretty text-read leading-relaxed text-neutral-200">
              {detail.summary.text}
            </p>
            {concept.description && (
              <details data-knowledge-original className="text-ui leading-relaxed text-neutral-400">
                <summary
                  className="w-fit cursor-pointer select-none rounded text-xs text-neutral-500 transition-colors can-hover:hover:text-neutral-200 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:py-2"
                  title="Extracted from the entries; it may be one entry's claim"
                >
                  Original extraction
                </summary>
                <p className="mt-1.5">{concept.description}</p>
                {/* The summary's tooltip, in reach of a finger once unfolded. */}
                <span className="mt-1 block text-xs text-neutral-500">Extracted from the entries; it may be one entry's claim.</span>
              </details>
            )}
          </>
        ) : (
          concept.description && <p className="text-pretty text-read leading-relaxed text-neutral-200">{concept.description}</p>
        )}
        {concept.aliases.length > 0 && <p className="text-ui text-neutral-500 [overflow-wrap:anywhere]">Also: {concept.aliases.join(", ")}</p>}
        {onShowEntries && marks.entryIds.length > 0 && (
          <Button size="sm" variant="secondary" className="max-w-full" onClick={() => onShowEntries(marks)}>
            <Sparkles size={13} className="shrink-0" /> <span className="truncate">Show its entries in Similarity</span>
          </Button>
        )}
      </div>

      <div className="mt-9 space-y-9">
        <ConceptPositions detail={detail} onOpenEntry={openEntry} />
        <ConceptFamilySection detail={detail} onOpen={openConcept} onOpenEntry={openEntry} />
        <section>
          <SectionLabel count={detail.entries.length || undefined}>Entries</SectionLabel>
          {detail.entries.length === 0 ? (
            <p className="text-ui text-neutral-500">No entry you can see is behind it.</p>
          ) : (
            <ul>
              {detail.entries.map((entry) => (
                <li key={entry.id} className="group relative border-t border-neutral-800/60 py-3 first:border-t-0 first:pt-1">
                  <div className="flex items-start gap-2">
                    <button
                      type="button"
                      className="block min-w-0 flex-1 rounded text-left focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
                      onClick={() => openEntry(entry.id)}
                    >
                      <span className="block text-sm font-medium leading-snug text-neutral-100 decoration-neutral-600 underline-offset-[3px] [overflow-wrap:anywhere] can-hover:hover:underline">
                        {entry.title || "Untitled"}
                      </span>
                      <EntrySource entry={entry} className="mt-1">
                        {entryDate(entry)}
                      </EntrySource>
                    </button>
                    {/* Faded, not hidden: the keyboard still reaches them. Always shown where nothing can hover. */}
                    <span className="-mr-1.5 -mt-1 flex shrink-0 items-center transition-opacity duration-150 can-hover:opacity-0 can-hover:group-focus-within:opacity-100 can-hover:group-hover:opacity-100">
                      <EntryActions api={api} entry={entry} quiet onEdit={() => onSelect({ kind: "entry", id: entry.id, edit: true })} />
                    </span>
                  </div>
                  {entry.snippet && <blockquote className="mt-1.5 text-pretty text-ui leading-relaxed text-neutral-400">{entry.snippet}</blockquote>}
                </li>
              ))}
            </ul>
          )}
        </section>
      </div>
    </Reading>
  );
};
