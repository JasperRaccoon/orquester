// What the List view searches and filters by: the search box (debounced), the Kind / Author / Year
// filters (multi-select popovers listing facet values with counts; one that is on says what it is
// set to and clears in place), the sort, "Clear", and a "More like this" query's examples as
// removable chips. They edit the view's `KnowledgeQuery` through one `useQueryText`; nothing here
// reads results.

import React, { useEffect, useRef, useState } from "react";
import { Check, ChevronDown, Search, X } from "lucide-react";
import type { KnowledgeFacetCount, KnowledgeFacetsRequest, KnowledgeFacetsResponse, KnowledgeSearchSort } from "@orquester/api";

import { AdaptiveMenu, Button, Input, Skeleton } from "../ui";
import { SegmentedControl } from "../settings/primitives";
import { cn } from "../../lib/cn";
import { useKnowledgeState } from "../../lib/knowledge/store";
import { ErrorLine, TOOLBAR_SEGMENTED } from "./parts";
import {
  KNOWLEDGE_FACET_FIELDS,
  SORT_LABEL,
  clearFilterField,
  facetFieldLabel,
  facetsRequestOf,
  filterChipLabel,
  filterHas,
  knowledgeErrorCode,
  knowledgeErrorText,
  queryIsEmpty,
  shownSort,
  sortOptionsFor,
  toggleFilterValue,
  withoutExample,
  type KnowledgeFacetField
} from "./knowledge.logic";
import { EMPTY_KNOWLEDGE_QUERY, type KnowledgeQuery } from "./query-state";

export const SEARCH_DEBOUNCE_MS = 250;

export interface KnowledgeFacetsApi {
  getKnowledgeFacets(req: KnowledgeFacetsRequest, signal?: AbortSignal): Promise<KnowledgeFacetsResponse>;
}

type FacetLoad = { status: "loading" } | { status: "error"; message: string } | { status: "ready"; values: KnowledgeFacetCount[] };

/** One filter's values with their counts (read when its popover opens, and again when entries change). */
const FacetOptions: React.FC<{
  api: KnowledgeFacetsApi | null;
  collection: string;
  query: KnowledgeQuery;
  field: KnowledgeFacetField;
  onQueryChange: (query: KnowledgeQuery) => void;
}> = ({ api, collection, query, field, onQueryChange }) => {
  const [load, setLoad] = useState<FacetLoad>({ status: "loading" });
  const revision = useKnowledgeState((s) => s.entriesRevision);
  const request = facetsRequestOf(collection, query.filters, field);
  const key = JSON.stringify(request);
  useEffect(() => {
    if (!api) return;
    const controller = new AbortController();
    setLoad((l) => (l.status === "ready" ? l : { status: "loading" }));
    api
      .getKnowledgeFacets(request, controller.signal)
      .then((answer) => {
        if (!controller.signal.aborted) setLoad({ status: "ready", values: answer.facets[field] });
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted) return;
        // An older daemon has no facets route.
        const status = (error as { status?: unknown } | null)?.status;
        const message = status === 404 && knowledgeErrorCode(error) === null ? "Filters need a newer Orquester server." : knowledgeErrorText(error);
        setLoad({ status: "error", message });
      });
    return () => controller.abort();
    // `key` stands for `request`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [api, key, field, revision]);

  const chosen = query.filters[field] ?? [];
  const listed = load.status === "ready" ? load.values : [];
  // A chosen value the counts no longer list (nothing left with it) stays, so it can be let go of.
  const missing = chosen.filter((value) => !listed.some((c) => filterHas({ [field]: [value] }, field, c.value)));
  const options: KnowledgeFacetCount[] = [...missing.map((value) => ({ value, label: value, count: 0 })), ...listed];

  return (
    <div className="space-y-1">
      {load.status === "loading" && options.length === 0 ? (
        <div role="status" aria-label="Counting" className="animate-pulse motion-reduce:animate-none">
          {["w-1/2", "w-1/3", "w-2/5"].map((width) => (
            <div key={width} className="flex h-8 items-center gap-2 px-2">
              <Skeleton className="h-3.5 w-3.5 rounded-sm" />
              <Skeleton className={width} />
            </div>
          ))}
        </div>
      ) : load.status === "error" && options.length === 0 ? (
        <ErrorLine className="px-2 py-1.5">{load.message}</ErrorLine>
      ) : options.length === 0 ? (
        <p className="px-2 py-1.5 text-ui text-neutral-500">Nothing to filter by here.</p>
      ) : (
        <ul className="max-h-72 overflow-y-auto overscroll-contain short:max-h-[50dvh]">
          {options.map((option) => {
            const on = filterHas(query.filters, field, option.value);
            return (
              <li key={option.value}>
                <button
                  type="button"
                  aria-pressed={on}
                  onClick={() => onQueryChange(toggleFilterValue(query, field, option.value))}
                  className={cn(
                    "flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-ui transition-colors coarse:py-2.5",
                    "focus:outline-none focus-visible:bg-neutral-800",
                    on ? "text-neutral-100" : "text-neutral-300 hover:bg-neutral-800 hover:text-neutral-100"
                  )}
                >
                  <span
                    aria-hidden
                    className={cn("flex h-4 w-4 shrink-0 items-center justify-center rounded-sm border transition-colors", on ? "border-accent-solid bg-accent-solid text-accent-ink" : "border-neutral-600")}
                  >
                    {on && <Check size={10} strokeWidth={3} />}
                  </span>
                  <span className="min-w-0 flex-1 truncate" title={option.label}>
                    {option.label}
                  </span>
                  <span className="shrink-0 text-micro tabular-nums text-neutral-500">{option.count}</span>
                </button>
              </li>
            );
          })}
        </ul>
      )}
      {load.status === "error" && options.length > 0 && <ErrorLine className="px-2 py-1">{load.message}</ErrorLine>}
      {chosen.length > 0 && (
        <div className="border-t border-neutral-800/70 pt-1">
          <button
            type="button"
            onClick={() => onQueryChange(clearFilterField(query, field))}
            className="w-full rounded-md px-2 py-1.5 text-left text-ui text-neutral-400 transition-colors hover:bg-neutral-800 hover:text-neutral-100 focus:outline-none focus-visible:bg-neutral-800 coarse:py-2.5"
          >
            Any {facetFieldLabel(field).toLowerCase()}
          </button>
        </div>
      )}
    </div>
  );
};

const FilterChip: React.FC<{
  api: KnowledgeFacetsApi | null;
  collection: string;
  query: KnowledgeQuery;
  field: KnowledgeFacetField;
  onQueryChange: (query: KnowledgeQuery) => void;
}> = ({ api, collection, query, field, onQueryChange }) => {
  const active = (query.filters[field]?.length ?? 0) > 0;
  const name = facetFieldLabel(field).toLowerCase();
  return (
    <span
      className={cn(
        "inline-flex shrink-0 items-center rounded-md transition-colors duration-150",
        active ? "bg-neutral-800 text-neutral-50" : "text-neutral-400 can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-100"
      )}
    >
      {/* A bottom sheet on a phone, where a 16rem popover's rows are small to hit. */}
      <AdaptiveMenu
        role="dialog"
        ariaLabel={`Filter by ${name}`}
        title={`Filter by ${name}`}
        focusOnOpen
        width="w-64"
        trigger={
          <span className={cn("inline-flex h-7 max-w-[13rem] items-center gap-1 text-xs font-medium coarse:h-9", active ? "pl-2.5 pr-1" : "px-2")}>
            <span className="truncate">{filterChipLabel(field, query.filters)}</span>
            {!active && <ChevronDown size={12} aria-hidden className="shrink-0 text-neutral-500" />}
          </span>
        }
      >
        <FacetOptions api={api} collection={collection} query={query} field={field} onQueryChange={onQueryChange} />
      </AdaptiveMenu>
      {active && (
        <button
          type="button"
          aria-label={`Clear the ${name} filter`}
          title={`Clear the ${name} filter`}
          onClick={() => onQueryChange(clearFilterField(query, field))}
          className="flex h-7 w-6 items-center justify-center rounded-md text-neutral-400 transition-colors can-hover:hover:text-neutral-50 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent coarse:h-9 coarse:w-9"
        >
          <X size={12} />
        </button>
      )}
    </span>
  );
};

const ExampleChip: React.FC<{ label: string; title: string | null | undefined; onRemove: () => void }> = ({ label, title, onRemove }) => {
  const name = title === undefined ? "…" : title === null ? "an entry that cannot be read" : title || "Untitled";
  return (
    <span className="inline-flex h-7 min-w-0 max-w-full items-center rounded-md bg-neutral-800 pl-2.5 text-xs text-neutral-100 coarse:h-9 sm:max-w-[22rem]">
      <span className="min-w-0 truncate" title={`${label} ${name}`}>
        <span className="text-neutral-400">{label}</span> {name}
      </span>
      <button
        type="button"
        aria-label={`Remove “${label} ${name}”`}
        onClick={onRemove}
        className="flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-neutral-400 transition-colors hover:text-neutral-50 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent coarse:h-9 coarse:w-9"
      >
        <X size={12} />
      </button>
    </span>
  );
};

/** What identifies a query's examples ("More like" / "less like" ids). */
const examplesKey = (query: KnowledgeQuery) => `${query.similarTo.join(",")}|${query.unlike.join(",")}`;

/** The words in the search box and the query they belong to. */
export interface QueryText {
  text: string;
  setText: (text: string) => void;
  /** Send `next` now. */
  commit: (next: string) => void;
  /** The query with the words sent so far: what a filter or sort change edits. */
  current: () => KnowledgeQuery;
  /** Start over: no words, filters, sort or examples. */
  clear: () => void;
}

/** One search box over the shared query: it answers every keystroke, and the query follows 250 ms after the last. */
export function useQueryText(query: KnowledgeQuery, onQueryChange: (query: KnowledgeQuery) => void): QueryText {
  const [text, setText] = useState(query.text);
  const textRef = useRef(text);
  textRef.current = text;
  const sent = useRef(query.text);
  const queryRef = useRef(query);
  queryRef.current = query;
  const onChangeRef = useRef(onQueryChange);
  onChangeRef.current = onQueryChange;
  /** The examples the box's words were typed against: words still pending never join other examples. */
  const typedFor = useRef(examplesKey(query));

  // The query changed from elsewhere ("More like this", "Clear", another view): the box follows,
  // dropping words not sent yet when the examples changed (they were typed for another search).
  const examplesNow = examplesKey(query);
  useEffect(() => {
    const moved = examplesNow !== typedFor.current;
    typedFor.current = examplesNow;
    if (query.text !== sent.current || (moved && textRef.current !== sent.current)) {
      sent.current = query.text;
      setText(query.text);
    }
  }, [query.text, examplesNow]);

  /** Send the words not sent yet, unless the query moved on meanwhile (other words or examples). */
  const flush = useRef(() => {
    const pending = textRef.current;
    if (pending === sent.current) return;
    const current = queryRef.current;
    if (current.text !== sent.current || examplesKey(current) !== typedFor.current) return;
    sent.current = pending;
    onChangeRef.current({ ...current, text: pending });
  }).current;

  useEffect(() => {
    if (text === sent.current) return;
    const timer = setTimeout(flush, SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [text, flush]);

  // Leaving (to the Graph view) within the wait keeps the words typed.
  useEffect(() => flush, [flush]);

  const commit = (next: string) => {
    setText(next);
    if (next === sent.current) return;
    sent.current = next;
    onQueryChange({ ...query, text: next });
  };

  return {
    text,
    setText,
    commit,
    current: () => ({ ...queryRef.current, text: sent.current }),
    clear: () => {
      setText("");
      sent.current = "";
      onQueryChange(EMPTY_KNOWLEDGE_QUERY);
    }
  };
}

export const KnowledgeSearchField: React.FC<{
  words: QueryText;
  /** ↓ in the search box: move to the first result. */
  onFocusResults: () => void;
  inputRef: React.RefObject<HTMLInputElement>;
  /** The results list the search box controls. */
  resultsId: string;
  /** Its width and place in the toolbar. */
  className?: string;
}> = ({ words: { text, setText, commit }, onFocusResults, inputRef, resultsId, className }) => (
  <div className={cn("relative min-w-0", className)}>
    <Search size={14} aria-hidden className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-neutral-500" />
    <Input
      ref={inputRef}
      type="text"
      role="searchbox"
      aria-label="Search entries"
      aria-controls={resultsId}
      placeholder="Search by meaning or words…"
      autoComplete="off"
      spellCheck={false}
      value={text}
      onChange={(e) => setText(e.target.value)}
      onKeyDown={(e) => {
        if (e.key === "Escape" && text !== "") {
          e.preventDefault();
          e.stopPropagation();
          commit("");
        } else if (e.key === "Enter") {
          e.preventDefault();
          commit(text);
        } else if (e.key === "ArrowDown") {
          e.preventDefault();
          commit(text);
          onFocusResults();
        }
      }}
      className="text-ellipsis pl-8 pr-8 coarse:pr-10"
    />
    {text && (
      <button
        type="button"
        aria-label="Clear the search"
        onClick={() => {
          commit("");
          inputRef.current?.focus();
        }}
        className="absolute right-1.5 top-1/2 flex h-5 w-5 -translate-y-1/2 items-center justify-center rounded text-neutral-500 transition-colors hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:right-0.5 coarse:h-9 coarse:w-9"
      >
        <X size={12} />
      </button>
    )}
  </div>
);

export interface KnowledgeFiltersProps {
  api: KnowledgeFacetsApi | null;
  /** "all", "unfiled" or a collection id: the facets' narrowing. */
  collection: string;
  query: KnowledgeQuery;
  onQueryChange: (query: KnowledgeQuery) => void;
  words: QueryText;
}

/** The filters, the sort (once there is a choice of one) and "Clear", on one line that scrolls sideways where it does not fit. */
export const KnowledgeFilters: React.FC<KnowledgeFiltersProps> = ({ api, collection, query, onQueryChange, words }) => {
  // What the line shows goes by the box's text, even before it reaches the query.
  const shown: KnowledgeQuery = { ...query, text: words.text };
  const sorts = sortOptionsFor(shown);
  const sortOptions = sorts.map((value) => ({ value, label: SORT_LABEL[value] }));
  return (
    <div
      className={cn(
        "flex min-w-0 items-center gap-1 overflow-x-auto overscroll-x-contain [scrollbar-width:none]",
        // A finger's scroll: the row runs under the edge instead of being cut by it.
        "[@container(width<40rem)]:-mx-4 [@container(width<40rem)]:basis-[calc(100%+2rem)] [@container(width<40rem)]:px-2"
      )}
    >
      <div role="group" aria-label="Filters" className="flex shrink-0 items-center gap-0.5">
        {KNOWLEDGE_FACET_FIELDS.map((field) => (
          <FilterChip key={field} api={api} collection={collection} query={query} field={field} onQueryChange={onQueryChange} />
        ))}
      </div>
      {sortOptions.length > 1 && (
        <SegmentedControl<KnowledgeSearchSort>
          value={shownSort(shown)}
          options={sortOptions}
          onChange={(sort) => onQueryChange({ ...words.current(), sort })}
          size="xs"
          ariaLabel="Sort"
          className={cn("ml-1", TOOLBAR_SEGMENTED)}
        />
      )}
      {!queryIsEmpty(shown) && (
        <Button size="sm" variant="ghost" className="shrink-0" onClick={words.clear}>
          Clear
        </Button>
      )}
    </div>
  );
};

/** A "More like this" search's examples, each removable. Nothing without any. */
export const KnowledgeExamples: React.FC<{
  query: KnowledgeQuery;
  onQueryChange: (query: KnowledgeQuery) => void;
  /** An example entry's title: undefined while unknown, null when it cannot be read. */
  titleOf: (entryId: string) => string | null | undefined;
  className?: string;
}> = ({ query, onQueryChange, titleOf, className }) =>
  query.similarTo.length + query.unlike.length === 0 ? null : (
    <div role="group" aria-label="More like this" className={cn("flex min-w-0 flex-wrap items-center gap-1.5", className)}>
      {query.similarTo.map((id) => (
        <ExampleChip key={`like:${id}`} label="Like:" title={titleOf(id)} onRemove={() => onQueryChange(withoutExample(query, id))} />
      ))}
      {query.unlike.map((id) => (
        <ExampleChip key={`unlike:${id}`} label="Not like:" title={titleOf(id)} onRemove={() => onQueryChange(withoutExample(query, id))} />
      ))}
    </div>
  );
