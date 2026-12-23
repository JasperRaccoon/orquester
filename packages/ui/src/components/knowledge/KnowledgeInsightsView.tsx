// The Knowledge view's Insights view (phase 2 spec, "Insights"): what crossing the concept graph
// with the similarity graph shows — entries that disagree, entries that bridge clusters, claims one
// entry alone backs, and entries close in meaning that share no concept. Each finding is said first
// and its evidence (the entries and concepts behind it, each opening in the side panel) follows; the
// collection chips narrow it like the other views. A daemon that predates the route answers 404, and
// the Knowledge view then does not offer this view.

import React, { useCallback, useEffect, useRef, useState } from "react";
import { RefreshCw } from "lucide-react";
import type {
  KnowledgeBridge,
  KnowledgeCollectionView,
  KnowledgeConceptRef,
  KnowledgeContradiction,
  KnowledgeEntrySummary,
  KnowledgeInsightsQuery,
  KnowledgeInsightsResponse,
  KnowledgeLinkGap,
  KnowledgeSingleSource
} from "@orquester/api";

import { Button } from "../ui";
import { ActivityPulse } from "../ui/activity-pulse";
import { EmptyState } from "../main/EmptyState";
import { cn } from "../../lib/cn";
import { knowledgeStore } from "../../lib/knowledge/store";
import { CollectionChip, Centered, ConceptTag, ErrorLine, KNOWLEDGE_CONTAINER, MIDDLE_CHIP_ROW, PHONE_CHIP, PHONE_CHIP_ROW, Waiting } from "./parts";
import { isMissingRoute } from "./graph.logic";
import { entryByline, knowledgeErrorText } from "./knowledge.logic";
import { clusterText, contradictionSourceText, similarityPercent } from "./panel.logic";
import { INSIGHTS_SECTIONS, alsoRows, insightsAreEmpty, insightsCountText, insightsQueryOf, type InsightsSectionKey } from "./insights.logic";
import type { KnowledgeSelection } from "./KnowledgePanel";

export interface KnowledgeInsightsApi {
  /** Absent from a client without it: the Insights view is not offered. */
  getKnowledgeInsights?(query?: KnowledgeInsightsQuery, signal?: AbortSignal): Promise<KnowledgeInsightsResponse>;
}

/** Per client: whether its daemon serves insights (one that predates them answers 404). */
const insightsSupport = new WeakMap<object, boolean>();

/**
 * Whether the daemon serves insights: null until known. While `enabled`, a one-item read asks,
 * unless the view's own read will (`viewReads`); the answer is remembered per client.
 */
export function useInsightsSupport(api: KnowledgeInsightsApi | null, enabled: boolean, viewReads: boolean): [boolean | null, (supported: boolean) => void] {
  const known = (): boolean | null => (api ? (api.getKnowledgeInsights ? (insightsSupport.get(api) ?? null) : false) : null);
  const [supported, setSupported] = useState<boolean | null>(known);
  const record = useCallback(
    (value: boolean) => {
      if (api) insightsSupport.set(api, value);
      setSupported(value);
    },
    [api]
  );
  useEffect(() => {
    setSupported(known());
    if (!api || !api.getKnowledgeInsights || insightsSupport.has(api) || !enabled || viewReads) return;
    const controller = new AbortController();
    api
      .getKnowledgeInsights({ limit: 1 }, controller.signal)
      .then(() => {
        if (!controller.signal.aborted) record(true);
      })
      .catch((error: unknown) => {
        // Any answer but "no such route" means the daemon has it (a refusal shows when it is used).
        if (!controller.signal.aborted) record(!isMissingRoute(error));
      });
    return () => controller.abort();
    // `known` reads `api`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [api, enabled, viewReads, record]);
  return [supported, record];
}

type Load =
  | { status: "loading"; insights: KnowledgeInsightsResponse | null }
  | { status: "ready"; insights: KnowledgeInsightsResponse }
  | { status: "error"; message: string; insights: KnowledgeInsightsResponse | null };

export interface KnowledgeInsightsViewProps {
  api: KnowledgeInsightsApi | null;
  collections: readonly KnowledgeCollectionView[];
  /** Collection ids it is narrowed to; empty = all. */
  filter: readonly string[];
  onFilter: (filter: string[]) => void;
  selection: KnowledgeSelection | null;
  onSelect: (selection: KnowledgeSelection) => void;
  /** The daemon has no insights route (it predates them). */
  onUnsupported: () => void;
  /** The daemon answered with insights. */
  onSupported?: () => void;
  toolbarEnd: React.ReactNode;
  /** What leads the toolbar (the Knowledge view's graph selector). */
  toolbarStart?: React.ReactNode;
}

export const KnowledgeInsightsView: React.FC<KnowledgeInsightsViewProps> = ({
  api,
  collections,
  filter,
  onFilter,
  selection,
  onSelect,
  onUnsupported,
  onSupported,
  toolbarEnd,
  toolbarStart
}) => {
  const [load, setLoad] = useState<Load>({ status: "loading", insights: null });
  const [tick, setTick] = useState(0);
  const retry = useCallback(() => setTick((t) => t + 1), []);
  // `knowledge.changed` (through the store's revisions): entries or the graph moved.
  useEffect(
    () =>
      knowledgeStore.subscribe((state, previous) => {
        if (state.graphRevision !== previous.graphRevision || state.entriesRevision !== previous.entriesRevision) setTick((t) => t + 1);
      }),
    []
  );
  const callbacks = useRef({ onUnsupported, onSupported });
  callbacks.current = { onUnsupported, onSupported };
  const filterKey = [...filter].sort().join(",");
  useEffect(() => {
    const read = api?.getKnowledgeInsights;
    if (!api || !read) return;
    const controller = new AbortController();
    setLoad((l) => ({ status: "loading", insights: l.insights }));
    read
      .call(api, insightsQueryOf(filterKey === "" ? [] : filterKey.split(",")), controller.signal)
      .then((insights) => {
        if (controller.signal.aborted) return;
        setLoad({ status: "ready", insights });
        callbacks.current.onSupported?.();
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted) return;
        if (isMissingRoute(error)) {
          callbacks.current.onUnsupported();
          return;
        }
        setLoad((l) => ({ status: "error", message: knowledgeErrorText(error), insights: l.insights }));
      });
    return () => controller.abort();
  }, [api, filterKey, tick]);

  const toggleFilter = (id: string) => onFilter(filter.includes(id) ? filter.filter((f) => f !== id) : [...filter, id]);
  const openEntry = (id: string) => onSelect({ kind: "entry", id });
  const openConcept = (id: string) => onSelect({ kind: "concept", id });
  const selected = selection ? `${selection.kind}:${selection.id}` : null;
  const insights = load.insights;

  let body: React.ReactNode;
  if (!insights) {
    body =
      load.status === "error" ? (
        <Centered>
          <ErrorLine className="text-ui">{load.message}</ErrorLine>
          <Button size="sm" variant="secondary" onClick={retry}>
            <RefreshCw size={13} /> Retry
          </Button>
        </Centered>
      ) : (
        <Waiting>Looking for insights…</Waiting>
      );
  } else if (insightsAreEmpty(insights)) {
    body = (
      <EmptyState
        title="Nothing to point out yet"
        description="As entries are linked, this is where you see which disagree, which connect separate topics, which claims rest on one source, and which should share a concept."
        action={load.status === "error" ? <ErrorLine className="max-w-md">{load.message}</ErrorLine> : undefined}
      />
    );
  } else {
    const link = { selected, openEntry, openConcept };
    body = (
      // Its own container: beside an open item it is as narrow as a phone, and lays out as one.
      <div className={cn("min-h-0 flex-1 overflow-y-auto overscroll-contain", KNOWLEDGE_CONTAINER)}>
        <div className="mx-auto max-w-5xl px-6 pb-12 pt-2 [@container(width<40rem)]:px-4">
          <h2 className="text-title font-semibold text-neutral-50">Insights</h2>
          {load.status === "error" && (
            <div className="mt-2 flex items-center gap-3">
              <ErrorLine className="min-w-0 flex-1">{load.message}</ErrorLine>
              <Button size="sm" variant="ghost" onClick={retry}>
                <RefreshCw size={13} /> Retry
              </Button>
            </div>
          )}
          {INSIGHTS_SECTIONS.map((section) => {
            const items = itemsOf(insights, section.key);
            const none = items.length === 0;
            return (
              // What it is on the left (it stays while its findings scroll by), the findings on the right.
              <section
                key={section.key}
                aria-label={section.title}
                data-insights-section={section.key}
                className="grid gap-x-10 border-t border-neutral-800/60 py-7 [&:nth-of-type(1)]:border-t-0 [@container(width>=48rem)]:grid-cols-[13rem_minmax(0,1fr)] [@container(width<48rem)]:gap-y-4 [@container(width<48rem)]:py-6"
              >
                <div className="self-start [@container(width>=48rem)]:sticky [@container(width>=48rem)]:top-5">
                  <div className="flex items-baseline gap-2">
                    <h3 className="text-sm font-medium text-neutral-100">{section.title}</h3>
                    <span data-insights-count className="text-xs tabular-nums text-neutral-500">
                      {insightsCountText(insights.totals[section.key], items.length)}
                    </span>
                  </div>
                  {!none && <p className="mt-1 text-pretty text-xs leading-relaxed text-neutral-500">{section.hint}</p>}
                </div>
                {none ? (
                  <p className="text-ui leading-5 text-neutral-500">{section.none}</p>
                ) : (
                  <ul className="min-w-0">
                    {section.key === "contradictions" &&
                      insights.contradictions.map((item) => <ContradictionItem key={`${item.a.id}|${item.b.id}`} item={item} {...link} />)}
                    {section.key === "bridges" && insights.bridges.map((item) => <BridgeItem key={item.entry.id} item={item} {...link} />)}
                    {section.key === "singleSource" &&
                      insights.singleSource.map((item) => <SingleSourceItem key={`${item.concept.id}|${item.entry.id}`} item={item} {...link} />)}
                    {section.key === "gaps" && insights.gaps.map((item) => <GapItem key={`${item.a.id}|${item.b.id}`} item={item} {...link} />)}
                  </ul>
                )}
              </section>
            );
          })}
        </div>
      </div>
    );
  }

  return (
    <div className="flex h-full min-h-0 w-full flex-col">
      {/* Where the view is narrow: the graph and the view toggle, then one sideways-scrolling row of chips. */}
      <div className="flex shrink-0 flex-wrap items-center gap-2 px-3 pb-2 pt-3 short:gap-1.5 short:pb-1 short:pt-1.5">
        {toolbarStart && <div className="flex min-w-0 max-w-[45%] shrink-0">{toolbarStart}</div>}
        <div
          role="group"
          aria-label="Filter by collection"
          className={cn(
            "flex min-w-[12rem] flex-1 flex-wrap items-center gap-0.5",
            "[@container(width<40rem)]:order-last [@container(width<40rem)]:min-w-0 [@container(width<40rem)]:basis-full",
            PHONE_CHIP_ROW,
            MIDDLE_CHIP_ROW
          )}
        >
          <CollectionChip name="All" color={null} active={filter.length === 0} onClick={() => onFilter([])} dot={false} className={PHONE_CHIP} />
          {collections.map((c) => (
            <CollectionChip
              key={c.id}
              name={c.name}
              color={c.color}
              active={filter.includes(c.id)}
              onClick={() => toggleFilter(c.id)}
              title={c.description || undefined}
              className={PHONE_CHIP}
            />
          ))}
        </div>
        {load.status === "loading" && insights && <ActivityPulse label="Looking again" />}
        {toolbarEnd && <div className="ml-auto flex shrink-0 items-center">{toolbarEnd}</div>}
      </div>
      {body}
    </div>
  );
};

function itemsOf(insights: KnowledgeInsightsResponse, key: InsightsSectionKey): readonly unknown[] {
  return key === "contradictions" ? insights.contradictions : key === "bridges" ? insights.bridges : key === "singleSource" ? insights.singleSource : insights.gaps;
}

// ---------------------------------------------------------------------------
// Items (daemon text is rendered as text, never as HTML)
// ---------------------------------------------------------------------------

interface LinkProps {
  /** `kind:id` of the panel's item, marked where it appears. */
  selected: string | null;
  openEntry: (id: string) => void;
  openConcept: (id: string) => void;
}

/** One finding: a hairline from the one before. */
const ITEM = "space-y-2.5 border-t border-neutral-800/60 py-5 first:border-t-0 first:pt-0 last:pb-0";
const META = "text-xs text-neutral-500";
/** What the finding says, in the size of something to read. */
const CLAIM = "text-pretty text-read leading-relaxed text-neutral-100";

const EntryLink: React.FC<{ entry: KnowledgeEntrySummary; selected: string | null; onOpen: (id: string) => void; className?: string }> = ({
  entry,
  selected,
  onOpen,
  className
}) => {
  const byline = entryByline(entry);
  const current = selected === `entry:${entry.id}`;
  return (
    <button
      type="button"
      data-insight-entry={entry.id}
      aria-current={current || undefined}
      onClick={() => onOpen(entry.id)}
      title={entry.title || undefined}
      className={cn(
        "-mx-2 block min-w-0 max-w-[calc(100%+1rem)] rounded-md px-2 py-1 text-left transition-colors duration-150 coarse:py-2",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
        current ? "bg-neutral-800" : "active:bg-neutral-800/60 can-hover:hover:bg-neutral-900",
        className
      )}
    >
      <span className="line-clamp-2 text-ui font-medium leading-snug text-neutral-100">{entry.title || "Untitled"}</span>
      {byline && <span className="mt-0.5 block truncate text-xs text-neutral-500">{byline}</span>}
    </button>
  );
};

const ConceptLink: React.FC<{ concept: KnowledgeConceptRef; selected: string | null; onOpen: (id: string) => void }> = ({ concept, selected, onOpen }) => (
  <ConceptTag
    data-insight-concept={concept.id}
    name={concept.name}
    type={concept.type}
    current={selected === `concept:${concept.id}`}
    onClick={() => onOpen(concept.id)}
  />
);

/** Two entries side by side where there is room, one above the other where narrow. */
const EntryPair: React.FC<{ a: KnowledgeEntrySummary; b: KnowledgeEntrySummary; between: React.ReactNode } & LinkProps> = ({
  a,
  b,
  between,
  selected,
  openEntry
}) => (
  <div className="grid grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] items-start gap-x-5 [@container(width<40rem)]:grid-cols-1">
    <EntryLink entry={a} selected={selected} onOpen={openEntry} />
    <span className="pt-[5px] text-xs tabular-nums text-neutral-500 [@container(width<40rem)]:py-0.5">{between}</span>
    <EntryLink entry={b} selected={selected} onOpen={openEntry} />
  </div>
);

const ContradictionItem: React.FC<{ item: KnowledgeContradiction } & LinkProps> = ({ item, ...link }) => (
  <li data-insight="contradiction" className={ITEM}>
    {item.note && <p className={CLAIM}>{item.note}</p>}
    <EntryPair a={item.a} b={item.b} between={<span className="text-danger">disagrees with</span>} {...link} />
    {alsoRows(item).map((row) => (
      <p key={row.key} data-insight-also={row.key} className="flex min-w-0 flex-wrap items-baseline gap-x-4 gap-y-1 text-xs text-neutral-400">
        <span>{row.label}</span>
        {row.entries.map((entry) => (
          <EntryLink key={entry.id} entry={entry} selected={link.selected} onOpen={link.openEntry} />
        ))}
      </p>
    ))}
    {item.pairs.length > 0 && (
      <ul aria-label="Clashing concepts" className="flex flex-wrap gap-x-5 gap-y-1.5">
        {item.pairs.map((pair) => (
          <li key={`${pair.from.id}|${pair.to.id}`} className="flex min-w-0 max-w-full flex-wrap items-center gap-1.5">
            <ConceptLink concept={pair.from} selected={link.selected} onOpen={link.openConcept} />
            <span aria-label="contradicts" className="text-ui text-danger">
              ≠
            </span>
            <ConceptLink concept={pair.to} selected={link.selected} onOpen={link.openConcept} />
          </li>
        ))}
      </ul>
    )}
    <p className={cn(META, "tabular-nums")}>
      {contradictionSourceText(item.source)}
      {item.similarity !== null && ` · ${similarityPercent(item.similarity)}% similar`}
    </p>
  </li>
);

const BridgeItem: React.FC<{ item: KnowledgeBridge } & LinkProps> = ({ item, ...link }) => (
  <li data-insight="bridge" className={ITEM}>
    <EntryLink entry={item.entry} selected={link.selected} onOpen={link.openEntry} className="w-[calc(100%+1rem)]" />
    {item.clusters.length > 0 && (
      <p className="text-pretty text-ui leading-relaxed text-neutral-300">
        Links {item.clusters.length.toLocaleString("en-US")} {item.clusters.length === 1 ? "cluster" : "clusters"}:{" "}
        {item.clusters.map((cluster) => clusterText(cluster)).join(", ")}
      </p>
    )}
    {item.concepts.length > 0 && (
      <div className="flex flex-wrap gap-1.5">
        {item.concepts.map((concept) => (
          <ConceptLink key={concept.id} concept={concept} selected={link.selected} onOpen={link.openConcept} />
        ))}
      </div>
    )}
  </li>
);

const SingleSourceItem: React.FC<{ item: KnowledgeSingleSource } & LinkProps> = ({ item, ...link }) => (
  <li data-insight="single-source" className={cn(ITEM, "space-y-1")}>
    <p className="flex min-w-0 flex-wrap items-baseline gap-x-2.5">
      <button
        type="button"
        data-insight-concept={item.concept.id}
        aria-current={link.selected === `concept:${item.concept.id}` || undefined}
        onClick={() => link.openConcept(item.concept.id)}
        className="-mx-2 max-w-[calc(100%+1rem)] rounded-md px-2 py-0.5 text-left text-read font-medium text-neutral-100 transition-colors duration-150 [overflow-wrap:anywhere] aria-[current]:bg-neutral-800 can-hover:hover:bg-neutral-900 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent coarse:py-2"
      >
        {item.concept.name}
      </button>
      <span className={META}>{item.concept.type}</span>
    </p>
    <div className="flex min-w-0 items-baseline gap-4">
      <span className={cn(META, "shrink-0")}>only in</span>
      <EntryLink entry={item.entry} selected={link.selected} onOpen={link.openEntry} className="mr-0 flex-1" />
    </div>
    {item.cluster && <p className={META}>In {clusterText(item.cluster)}</p>}
  </li>
);

const GapItem: React.FC<{ item: KnowledgeLinkGap } & LinkProps> = ({ item, ...link }) => (
  <li data-insight="gap" className={cn(ITEM, "space-y-1.5")}>
    <EntryPair a={item.a} b={item.b} between={`${similarityPercent(item.similarity)}% similar`} {...link} />
    <p className={META}>
      Share no concept yet
      {item.queued && (
        <>
          {" · "}
          <span data-insight-queued className="text-neutral-300">
            Queued for re-linking
          </span>
        </>
      )}
    </p>
  </li>
);
