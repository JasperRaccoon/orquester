// The Knowledge view's list view: the search over everything; collections down the
// left (All, each one with its entry count and the Agent Profiles that see it,
// Unfiled, "New collection"); on the right the chosen collection, its filters on one
// line, and either its entries, newest first under the time they were saved, paged —
// with a "Rediscover" strip above them — or, while searching, the search's hits,
// explained and paged.

import React, { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { Loader2, Pencil, Plus, RefreshCw } from "lucide-react";
import type {
  KnowledgeCollectionView,
  KnowledgeCollectionsResponse,
  KnowledgeEntriesQuery,
  KnowledgeEntriesResponse,
  KnowledgeEntrySummary,
  KnowledgeItemResponse,
  KnowledgeSearchHit,
  KnowledgeSearchRequest,
  KnowledgeSearchResponse
} from "@orquester/api";

import { Button, IconButton, Skeleton } from "../ui";
import { cn } from "../../lib/cn";
import { knowledgeStore } from "../../lib/knowledge/store";
import { CollectionChip, CollectionDot, ErrorLine, FirstEntry, KNOWLEDGE_CONTAINER, PHONE_CHIP, PHONE_CHIP_ROW } from "./parts";
import {
  appendPage,
  collectionProfilesText,
  entriesKeyOf,
  entriesQueryOf,
  knowledgeErrorText,
  missingExamplesOf,
  rediscoverEntries,
  rediscoverRequestOf,
  rediscoverSeeds,
  resultsCountText,
  savedGroup,
  searchHitKey,
  searchKeyOf,
  searchPageOf,
  searchRequestOf,
  type PageAnswer,
  type Pages
} from "./knowledge.logic";
import { EMPTY_KNOWLEDGE_QUERY, hasFilters, isSearching, withUnlike, type KnowledgeQuery } from "./query-state";
import { KnowledgeExamples, KnowledgeFilters, KnowledgeSearchField, useQueryText, type KnowledgeFacetsApi } from "./KnowledgeQueryBar";
import { ConceptHitCard, EntryCard, RESULT_ATTRIBUTE, RediscoverStrip } from "./KnowledgeResultCards";
import type { KnowledgeSelection } from "./KnowledgePanel";

/** "all", "unfiled" or a collection id. */
export type ListCollection = string;

/** The routes the list reads. `ApiClient` satisfies it. */
export interface KnowledgeListApi extends KnowledgeFacetsApi {
  listKnowledgeEntries(query?: KnowledgeEntriesQuery, signal?: AbortSignal): Promise<KnowledgeEntriesResponse>;
  searchKnowledge(req: KnowledgeSearchRequest, signal?: AbortSignal): Promise<KnowledgeSearchResponse>;
  getKnowledgeItem(id: string, signal?: AbortSignal): Promise<KnowledgeItemResponse>;
}

type Paged<T> = { status: "loading" } | { status: "error"; message: string } | ({ status: "ready" } & Pages<T>);

/** Bumps whenever entries change (the store's `entriesRevision`): what shows them reads again. */
function useEntriesRevision(): number {
  const [tick, setTick] = useState(0);
  useEffect(
    () =>
      knowledgeStore.subscribe((state, previous) => {
        if (state.entriesRevision !== previous.entriesRevision) setTick((t) => t + 1);
      }),
    []
  );
  return tick;
}

/**
 * Pages of a list (entries, or a search's hits) identified by `key` (null: not shown — nothing is
 * read and what was read is kept). Whenever entries change it is read again as deep as the user had
 * paged ("Load more"), so loaded cards never drop away; a different key starts from a spinner.
 * "Load more" waits while such a refetch is in flight (`refetching`): its answer replaces the list,
 * so a page loaded meanwhile would drop away again.
 */
function usePaged<T>(
  key: string | null,
  read: ((cursor: string | null, signal?: AbortSignal) => Promise<PageAnswer<T>>) | null,
  idOf: (item: T) => string,
  /** A failure the caller mends by changing what is read (so `key` moves): true when it did, and no error shows. */
  recover?: (error: unknown) => boolean
) {
  const [page, setPage] = useState<Paged<T>>({ status: "loading" });
  const [more, setMore] = useState<{ busy: boolean; error: string | null }>({ busy: false, error: null });
  const [refetching, setRefetching] = useState(false);
  const revision = useEntriesRevision();
  const [retries, setRetries] = useState(0);
  const seq = useRef(0);
  const shown = useRef<string | null>(null);
  /** Pages shown (the first one plus each "Load more"); a refetch reads as many. */
  const depth = useRef(1);
  /** A "Load more" in flight: a refetch starting meanwhile drops its answer, so it reads that page too. */
  const loadingMore = useRef(false);
  const readRef = useRef(read);
  readRef.current = read;
  const idOfRef = useRef(idOf);
  idOfRef.current = idOf;
  const recoverRef = useRef(recover);
  recoverRef.current = recover;
  const ready = read !== null;

  useEffect(() => {
    const reader = readRef.current;
    if (key === null || !reader) return;
    const mine = ++seq.current;
    const controller = new AbortController();
    // A refetch keeps the cards up; something else to show starts from a spinner.
    if (shown.current !== key) {
      shown.current = key;
      depth.current = 1;
      setPage({ status: "loading" });
    } else setPage((p) => (p.status === "ready" ? p : { status: "loading" }));
    setMore({ busy: false, error: null });
    setRefetching(true);
    const wanted = depth.current + (loadingMore.current ? 1 : 0);
    loadingMore.current = false;
    void (async () => {
      let pages: Pages<T> | null = null;
      let count = 0;
      do {
        const answer = await reader(pages?.nextCursor ?? null, controller.signal);
        pages = appendPage(pages, answer, idOfRef.current);
        count += 1;
      } while (pages.nextCursor && count < wanted && mine === seq.current && !controller.signal.aborted);
      if (mine !== seq.current || controller.signal.aborted) return;
      depth.current = Math.max(1, count);
      setPage({ status: "ready", ...pages });
      setRefetching(false);
    })().catch((error: unknown) => {
      if (mine !== seq.current || controller.signal.aborted) return;
      if (recoverRef.current?.(error)) return;
      setPage({ status: "error", message: knowledgeErrorText(error) });
      setRefetching(false);
    });
    return () => controller.abort();
  }, [key, ready, revision, retries]);

  const loadMore = useCallback(async () => {
    const reader = readRef.current;
    if (!reader || page.status !== "ready" || !page.nextCursor || more.busy || refetching) return;
    const mine = seq.current;
    setMore({ busy: true, error: null });
    loadingMore.current = true;
    try {
      const answer = await reader(page.nextCursor);
      if (mine !== seq.current) return;
      depth.current += 1;
      setPage((p) => (p.status === "ready" ? { status: "ready", ...appendPage(p, answer, idOfRef.current) } : p));
      setMore({ busy: false, error: null });
    } catch (error) {
      if (mine === seq.current && !recoverRef.current?.(error)) setMore({ busy: false, error: knowledgeErrorText(error) });
    } finally {
      if (mine === seq.current) loadingMore.current = false;
    }
  }, [page, more.busy, refetching]);

  return { page, more, refetching, loadMore, retry: () => setRetries((r) => r + 1) };
}

/** Rediscover is dismissed for the rest of the app session (all Knowledge views). */
let rediscoverDismissed = false;

/** "Rediscover": older entries like the ones saved this week; null while hidden. */
function useRediscover(api: KnowledgeListApi | null, seeds: readonly string[], collection: ListCollection, enabled: boolean): KnowledgeEntrySummary[] | null {
  const [entries, setEntries] = useState<KnowledgeEntrySummary[] | null>(null);
  const revision = useEntriesRevision();
  const request = enabled ? rediscoverRequestOf(seeds, collection, Date.now()) : null;
  const key = request ? JSON.stringify(request) : null;
  useEffect(() => {
    if (!api || !request) {
      setEntries(null);
      return;
    }
    const controller = new AbortController();
    const seedList = request.similarTo ?? [];
    api
      .searchKnowledge(request, controller.signal)
      .then((answer) => {
        if (!controller.signal.aborted) setEntries(rediscoverEntries(answer, seedList));
      })
      // An older daemon (no example search), or anything else: the strip stays hidden.
      .catch(() => {
        if (!controller.signal.aborted) setEntries(null);
      });
    return () => controller.abort();
    // `key` stands for `request`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [api, key, revision]);
  return key === null ? null : entries;
}

/**
 * Titles for the "More like this" examples: those of cards already read, else read once each
 * (undefined while unknown, null when the entry cannot be read).
 */
function useExampleTitles(api: KnowledgeListApi | null, ids: readonly string[], known: ReadonlyMap<string, string>) {
  const [read, setRead] = useState<Record<string, string | null>>({});
  const asked = useRef(new Set<string>());
  const idsKey = ids.join(",");
  // Entries changed: their titles are read again (an edit renames the chip).
  const revision = useEntriesRevision();
  useEffect(() => {
    const changed = knowledgeStore.getState().changedEntryIds;
    for (const id of [...asked.current]) if (changed === null || changed.includes(id)) asked.current.delete(id);
  }, [revision]);
  useEffect(() => {
    if (!api) return;
    for (const id of ids) {
      if (known.has(id) || asked.current.has(id)) continue;
      asked.current.add(id);
      api
        .getKnowledgeItem(id)
        .then((item) => setRead((r) => ({ ...r, [id]: item.kind === "entry" ? item.entry.entry.title : item.concept.concept.name })))
        .catch(() => setRead((r) => ({ ...r, [id]: null })));
    }
    // `idsKey` stands for `ids`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [api, idsKey, known, revision]);
  const remember = useCallback((id: string, title: string) => setRead((r) => ({ ...r, [id]: title })), []);
  const titleOf = useCallback((id: string): string | null | undefined => known.get(id) ?? read[id], [known, read]);
  return { titleOf, remember };
}

const CollectionRow: React.FC<{
  name: string;
  count: number;
  /** The dot's colour (null: neutral); absent: no dot. */
  color?: KnowledgeCollectionView["color"] | null;
  profiles?: string | null;
  active: boolean;
  onClick: () => void;
  onEdit?: () => void;
}> = ({ name, count, color, profiles, active, onClick, onEdit }) => (
  <li className="group relative flex items-start">
    <button
      type="button"
      aria-current={active ? "true" : undefined}
      onClick={onClick}
      title={name}
      className={cn(
        "flex min-w-0 flex-1 items-start gap-2.5 rounded-md px-2.5 py-1.5 text-left transition-colors duration-150 coarse:py-2.5",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
        active ? "bg-neutral-800 text-neutral-50" : "text-neutral-300 active:bg-neutral-800/60 can-hover:hover:bg-neutral-900 can-hover:hover:text-neutral-100"
      )}
    >
      {/* The place of the dot stays without one, so every name starts on one line. */}
      <span aria-hidden className="flex h-5 w-2 shrink-0 items-center">
        {color !== undefined && <CollectionDot color={color} />}
      </span>
      <span className="min-w-0 flex-1">
        <span className="block truncate text-ui font-medium leading-5">{name}</span>
        {profiles && (
          <span className="block truncate text-micro text-neutral-500" title={profiles}>
            {profiles}
          </span>
        )}
      </span>
      {/* With a mouse the edit button takes the count's place on hover; without one both stay. */}
      <span
        className={cn(
          "shrink-0 text-xs leading-5 tabular-nums text-neutral-500",
          onEdit ? "can-hover:group-focus-within:invisible can-hover:group-hover:invisible" : null
        )}
      >
        {count.toLocaleString("en-US")}
      </span>
    </button>
    {/* Faded, not `invisible`: a hidden button could never take keyboard focus. Without hover
        (a touch screen) it is always shown, beside the row. */}
    {onEdit && (
      <IconButton
        label={`Edit ${name}`}
        onClick={onEdit}
        className="h-6 w-6 can-hover:absolute can-hover:right-1 can-hover:top-1 can-hover:opacity-0 can-hover:focus-visible:opacity-100 can-hover:group-focus-within:opacity-100 can-hover:group-hover:opacity-100 no-hover:ml-0.5"
      >
        <Pencil size={12} />
      </IconButton>
    )}
  </li>
);

/** The rows on their way, in the shape of the rows they stand for. */
const RowSkeletons: React.FC<{ label: string }> = ({ label }) => (
  <div role="status" aria-label={label} className="animate-pulse space-y-9 pt-5 motion-reduce:animate-none">
    {["w-3/5", "w-2/5", "w-1/2", "w-2/3"].map((width) => (
      <div key={width} className="space-y-3">
        <Skeleton className={cn("h-4", width)} />
        <Skeleton className="w-1/4 opacity-70" />
        <Skeleton className="opacity-50" />
        <Skeleton className="w-5/6 opacity-50" />
      </div>
    ))}
  </div>
);

const EmptyResults: React.FC<{ title: string; hint: string; action?: React.ReactNode }> = ({ title, hint, action }) => (
  <div className="flex flex-col items-center gap-1.5 py-16 text-center animate-rise motion-reduce:animate-none">
    <p className="text-read font-medium text-neutral-100">{title}</p>
    <p className="max-w-sm text-pretty text-ui text-neutral-400">{hint}</p>
    {action && <div className="mt-3">{action}</div>}
  </div>
);

const MoreButton: React.FC<{
  nextCursor: string | null;
  more: { busy: boolean; error: string | null };
  /** A refetch of the list is in flight: its answer replaces the list, so no page is added meanwhile. */
  waiting: boolean;
  onMore: () => void;
}> = ({ nextCursor, more, waiting, onMore }) =>
  nextCursor || more.error ? (
    <div className="flex flex-col items-center gap-2 py-4">
      {more.error && <ErrorLine>{more.error}</ErrorLine>}
      {nextCursor && (
        <Button size="sm" variant="secondary" onClick={onMore} disabled={more.busy || waiting}>
          {more.busy && <Loader2 size={12} className="motion-safe:animate-spin" />} Load more
        </Button>
      )}
    </div>
  ) : null;

const entryId = (entry: KnowledgeEntrySummary) => entry.id;

export interface KnowledgeListViewProps {
  api: KnowledgeListApi | null;
  collections: KnowledgeCollectionsResponse | null;
  collection: ListCollection;
  onCollection: (collection: ListCollection) => void;
  /** What the list searches for (owned by KnowledgeView, shared with the Graph view and the panel). */
  query: KnowledgeQuery;
  onQueryChange: (query: KnowledgeQuery) => void;
  /**
   * The search was refused because example entries are gone (deleted): let go of them (the query
   * moves on). Absent: the refusal shows as an error.
   */
  onExamplesGone?: (ids: string[]) => void;
  selection: KnowledgeSelection | null;
  onSelect: (selection: KnowledgeSelection) => void;
  onNewCollection: () => void;
  onEditCollection: (collection: KnowledgeCollectionView) => void;
  /** The Graph / List toggle, at the end of the top bar. */
  toolbarEnd: React.ReactNode;
  /** What leads the header (the Knowledge view's graph selector). */
  toolbarStart?: React.ReactNode;
}

export const KnowledgeListView: React.FC<KnowledgeListViewProps> = ({
  api,
  collections,
  collection,
  onCollection,
  query,
  onQueryChange,
  onExamplesGone,
  selection,
  onSelect,
  onNewCollection,
  onEditCollection,
  toolbarEnd,
  toolbarStart
}) => {
  const searching = isSearching(query);
  const filtered = hasFilters(query);

  const entries = usePaged<KnowledgeEntrySummary>(
    searching ? null : entriesKeyOf(collection, query.filters),
    api ? (cursor, signal) => api.listKnowledgeEntries(entriesQueryOf(collection, query.filters, { cursor }), signal).then((a) => ({ items: a.entries, nextCursor: a.nextCursor })) : null,
    entryId
  );
  const search = usePaged<KnowledgeSearchHit>(
    searching ? searchKeyOf(query, collection) : null,
    api ? (cursor, signal) => api.searchKnowledge(searchRequestOf(query, collection, { cursor }), signal).then(searchPageOf) : null,
    searchHitKey,
    // An example entry deleted: let go of it (nothing left to search: the plain list) rather than
    // asking again, forever, for a search the daemon must refuse.
    (error) => {
      const missing = onExamplesGone ? missingExamplesOf(error, query) : null;
      if (!missing || !onExamplesGone) return false;
      onExamplesGone(missing);
      return true;
    }
  );

  // Rediscover: seeded by this week's entries at the top of the plain, unfiltered list.
  const firstEntries = !searching && !filtered && entries.page.status === "ready" ? entries.page.items : null;
  const seeds = useMemo(() => (firstEntries ? rediscoverSeeds(firstEntries, Date.now()) : []), [firstEntries]);
  const [dismissed, setDismissed] = useState(rediscoverDismissed);
  const rediscover = useRediscover(api, seeds, collection, !searching && !filtered && !dismissed);

  // Titles of every card read so far, for the "Like: …" chips.
  const known = useMemo(() => {
    const titles = new Map<string, string>();
    if (entries.page.status === "ready") for (const e of entries.page.items) titles.set(e.id, e.title);
    if (search.page.status === "ready") {
      for (const hit of search.page.items) {
        if (hit.kind === "entry") titles.set(hit.entry.id, hit.entry.title);
        else for (const e of hit.entries ?? []) titles.set(e.id, e.title);
      }
    }
    for (const e of rediscover ?? []) titles.set(e.id, e.title);
    return titles;
  }, [entries.page, search.page, rediscover]);
  const exampleIds = useMemo(() => [...query.similarTo, ...query.unlike], [query.similarTo, query.unlike]);
  const { titleOf, remember } = useExampleTitles(api, exampleIds, known);

  const list = collections?.collections ?? [];
  const current = list.find((c) => c.id === collection);
  const heading = collection === "all" ? "All entries" : collection === "unfiled" ? "Unfiled" : (current?.name ?? "Collection");
  const selectedEntry = selection?.kind === "entry" ? selection.id : null;

  // Keyboard: ↓ from the search box to the first result, ↑/↓ between results (↑ from the first back
  // to the box), Enter opens (the card is a button), Esc in the box clears it.
  const inputRef = useRef<HTMLInputElement>(null);
  const resultsRef = useRef<HTMLUListElement>(null);
  const resultsId = useId();
  const results = () => [...(resultsRef.current?.querySelectorAll<HTMLElement>(`[${RESULT_ATTRIBUTE}]`) ?? [])];
  const focusFirstResult = () => results()[0]?.focus();
  const onResultsKeyDown = (event: React.KeyboardEvent) => {
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    const all = results();
    const index = all.indexOf(event.target as HTMLElement);
    if (index < 0) return;
    event.preventDefault();
    if (event.key === "ArrowDown") all[Math.min(index + 1, all.length - 1)]?.focus();
    else if (index === 0) inputRef.current?.focus();
    else all[index - 1]?.focus();
  };

  const page = searching ? search.page : entries.page;
  const retry = searching ? search.retry : entries.retry;

  const words = useQueryText(query, onQueryChange);
  const counted = collection === "all" ? collections?.totalEntries : collection === "unfiled" ? collections?.unfiledCount : current?.entryCount;
  const openEntry = (id: string) => onSelect({ kind: "entry", id });

  let body: React.ReactNode;
  let firstRun = false;
  if (page.status === "loading") {
    body = <RowSkeletons label={searching ? "Searching…" : "Loading entries…"} />;
  } else if (page.status === "error") {
    body = (
      <div className="flex flex-col items-start gap-3 py-8">
        <ErrorLine className="text-ui">{page.message}</ErrorLine>
        <Button size="sm" variant="secondary" onClick={retry}>
          <RefreshCw size={13} /> Retry
        </Button>
      </div>
    );
  } else if (searching && search.page.status === "ready") {
    const hits = search.page.items;
    body = (
      <>
        {hits.length === 0 ? (
          <EmptyResults
            title="No results"
            hint={collection === "all" ? "Try other words, or fewer filters." : `Nothing in ${heading}. Try other words, or look in every collection.`}
            action={
              collection === "all" ? null : (
                <Button size="sm" variant="secondary" onClick={() => onCollection("all")}>
                  Search all entries
                </Button>
              )
            }
          />
        ) : (
          <ul id={resultsId} ref={resultsRef} aria-label="Search results" onKeyDown={onResultsKeyDown}>
            {hits.map((hit) =>
              hit.kind === "entry" ? (
                <EntryCard
                  key={searchHitKey(hit)}
                  entry={hit.entry}
                  collections={list}
                  selected={selectedEntry === hit.entry.id}
                  onSelect={() => openEntry(hit.entry.id)}
                  match={hit.match}
                  onLessLike={
                    query.similarTo.length > 0
                      ? () => {
                          remember(hit.entry.id, hit.entry.title);
                          onQueryChange(withUnlike(query, hit.entry.id));
                        }
                      : undefined
                  }
                />
              ) : (
                <ConceptHitCard
                  key={searchHitKey(hit)}
                  hit={hit}
                  selected={selection?.kind === "concept" && selection.id === hit.concept.id}
                  onSelect={() => onSelect({ kind: "concept", id: hit.concept.id })}
                />
              )
            )}
          </ul>
        )}
        <MoreButton nextCursor={search.page.nextCursor} more={search.more} waiting={search.refetching} onMore={() => void search.loadMore()} />
      </>
    );
  } else if (entries.page.status === "ready") {
    const items = entries.page.items;
    firstRun = items.length === 0 && !filtered && collection === "all";
    const now = Date.now();
    let group: string | null = null;
    body = (
      <>
        {rediscover && !filtered && (
          <RediscoverStrip
            entries={rediscover}
            selectedId={selectedEntry}
            onSelect={openEntry}
            onDismiss={() => {
              rediscoverDismissed = true;
              setDismissed(true);
            }}
          />
        )}
        {items.length === 0 ? (
          filtered ? (
            <EmptyResults
              title="No entries match these filters"
              hint="Choose other values, or clear the filters."
              action={
                <Button size="sm" variant="secondary" onClick={() => onQueryChange(EMPTY_KNOWLEDGE_QUERY)}>
                  Clear filters
                </Button>
              }
            />
          ) : (
            <EmptyResults
              title="No entries here"
              hint={
                collection === "unfiled"
                  ? "Entries saved without a collection are listed here."
                  : "Ask an agent to add a post to this collection, or put an entry in it with Edit."
              }
            />
          )
        ) : (
          <ul id={resultsId} ref={resultsRef} aria-label="Entries" onKeyDown={onResultsKeyDown}>
            {items.map((entry) => {
              const saved = savedGroup(entry.savedAt, now);
              const heads = saved !== null && saved !== group;
              if (saved !== null) group = saved;
              return (
                <React.Fragment key={entry.id}>
                  {heads && (
                    <li role="presentation" className="pb-1 pt-7 text-xs font-medium text-neutral-400 first:pt-2">
                      {saved}
                    </li>
                  )}
                  <EntryCard entry={entry} collections={list} selected={selectedEntry === entry.id} onSelect={() => openEntry(entry.id)} />
                </React.Fragment>
              );
            })}
          </ul>
        )}
        <MoreButton nextCursor={entries.page.nextCursor} more={entries.more} waiting={entries.refetching} onMore={() => void entries.loadMore()} />
      </>
    );
  }

  return (
    <div className="flex h-full min-h-0 w-full flex-col">
      {/* The view's own line, the same in Graph and Insights: the graph, the search, the views. Where
          narrow the search takes a line of its own, except on a short screen (a phone held sideways). */}
      <div className="flex shrink-0 flex-wrap items-center gap-2 px-3 pb-2 pt-3 short:pb-1 short:pt-1.5">
        {toolbarStart && <div className="flex min-w-0 max-w-[45%] shrink-0">{toolbarStart}</div>}
        <KnowledgeSearchField
          words={words}
          onFocusResults={focusFirstResult}
          inputRef={inputRef}
          resultsId={resultsId}
          className="w-72 [@container(width>=56rem)]:w-96 [@container(width<40rem)]:order-last [@container(width<40rem)]:w-full [@container(width<40rem)]:short:order-none [@container(width<40rem)]:short:w-auto [@container(width<40rem)]:short:flex-1"
        />
        <div className="ml-auto flex shrink-0 items-center">{toolbarEnd}</div>
      </div>
      <div
        role="group"
        aria-label="Choose a collection"
        className={cn(
          "flex shrink-0 items-center gap-0.5 pb-1 pl-2 [@container(width>=40rem)]:hidden",
          PHONE_CHIP_ROW
        )}
      >
        <CollectionChip name="All" color={null} dot={false} active={collection === "all"} onClick={() => onCollection("all")} className={PHONE_CHIP} />
        {list.map((c) => (
          <CollectionChip key={c.id} name={c.name} color={c.color} active={collection === c.id} onClick={() => onCollection(c.id)} className={PHONE_CHIP} />
        ))}
        <CollectionChip name="Unfiled" color={null} active={collection === "unfiled"} onClick={() => onCollection("unfiled")} className={PHONE_CHIP} />
        <Button size="sm" variant="ghost" className="shrink-0 text-neutral-400" onClick={onNewCollection}>
          <Plus size={13} /> New collection
        </Button>
      </div>
      <div className="flex min-h-0 flex-1">
        <nav
          aria-label="Collections"
          className="flex w-60 shrink-0 flex-col [@container(width<40rem)]:hidden [@container(40rem<=width<52rem)]:w-52"
        >
          <ul className="min-h-0 flex-1 space-y-0.5 overflow-y-auto overscroll-contain px-2 pb-4 pt-2">
            <CollectionRow name="All" count={collections?.totalEntries ?? 0} active={collection === "all"} onClick={() => onCollection("all")} />
            {list.map((c) => (
              <CollectionRow
                key={c.id}
                name={c.name}
                count={c.entryCount}
                color={c.color}
                profiles={collectionProfilesText(c)}
                active={collection === c.id}
                onClick={() => onCollection(c.id)}
                onEdit={() => onEditCollection(c)}
              />
            ))}
            <CollectionRow
              name="Unfiled"
              count={collections?.unfiledCount ?? 0}
              color={null}
              profiles="Global chats only"
              active={collection === "unfiled"}
              onClick={() => onCollection("unfiled")}
            />
            <li className="pt-1">
              <Button size="sm" variant="ghost" className="w-full justify-start gap-2 px-2 text-neutral-400" onClick={onNewCollection}>
                <Plus size={13} /> New collection
              </Button>
            </li>
          </ul>
        </nav>

        {/* Its own container: beside an open item it is as narrow as a phone, and lays out as one. */}
        <div className={cn("min-w-0 flex-1 overflow-y-auto overscroll-contain", KNOWLEDGE_CONTAINER)}>
          {firstRun ? (
            <FirstEntry />
          ) : (
            <div className="mx-auto max-w-3xl px-6 pb-10 pt-2 [@container(width<40rem)]:px-4 [@container(width<40rem)]:pb-6">
              <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
                <div className="flex min-w-0 items-center gap-2 [@container(width<40rem)]:flex-1">
                  <h2 className="min-w-0 truncate text-title font-semibold text-neutral-50" title={heading}>
                    {heading}
                  </h2>
                  <span aria-live="polite" className="shrink-0 text-ui tabular-nums text-neutral-500">
                    {searching ? (search.page.status === "ready" ? resultsCountText(search.page.total, search.page.items.length) : null) : counted?.toLocaleString("en-US")}
                  </span>
                  {/* The sidebar's edit button, where the sidebar is hidden. */}
                  {current && (
                    <IconButton label={`Edit ${current.name}`} onClick={() => onEditCollection(current)} className="hidden shrink-0 [@container(width<40rem)]:inline-flex">
                      <Pencil size={13} />
                    </IconButton>
                  )}
                </div>
                <span className="flex-1 [@container(width<40rem)]:hidden" />
                <KnowledgeFilters api={api} collection={collection} query={query} onQueryChange={onQueryChange} words={words} />
              </div>
              {current?.description && <p className="mt-0.5 line-clamp-2 max-w-xl text-pretty text-ui text-neutral-400">{current.description}</p>}
              <KnowledgeExamples query={query} onQueryChange={onQueryChange} titleOf={titleOf} className="mt-2" />
              <div className="mt-2">{body}</div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
