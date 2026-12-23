// The List view's rows: an entry (plain, or a search hit with its highlighted terms, how well and
// by what it matched, and the passage), a concept hit, and the "Rediscover" strip. Rows that are
// results carry `data-knowledge-result` so the list can move between them with ↑/↓.

import React from "react";
import { ThumbsDown, Waypoints, X } from "lucide-react";
import type { KnowledgeCollectionView, KnowledgeEntryMatch, KnowledgeEntrySummary, KnowledgeMatchBand, KnowledgeSearchHit } from "@orquester/api";

import { IconButton } from "../ui";
import { cn } from "../../lib/cn";
import { CollectionChip, EntrySource } from "./parts";
import { BAND_LABEL, entryDate, entryShortDate, formatKnowledgeDate, highlightParts, passageText, plural, viaBadges } from "./knowledge.logic";

/** The attribute ↑/↓ moves between. */
export const RESULT_ATTRIBUTE = "data-knowledge-result";
const RESULT_PROPS = { [RESULT_ATTRIBUTE]: "" };

/** Text with the query's matched terms marked — as elements, never HTML. */
export const Highlighted: React.FC<{ text: string; terms: readonly string[] }> = ({ text, terms }) => (
  <>
    {highlightParts(text, terms).map((part, index) =>
      part.match ? (
        <mark key={index} className="rounded-[2px] bg-warn-soft/60 px-px text-neutral-50">
          {part.text}
        </mark>
      ) : (
        <React.Fragment key={index}>{part.text}</React.Fragment>
      )
    )}
  </>
);

/** A row: a hairline above it (not under a heading), its hover and selection a wash past the text's edges. */
const ROW = "group relative border-t border-neutral-800/60 py-1 first:border-t-0 [[role=presentation]+&]:border-t-0";
const rowButton = (selected: boolean) =>
  cn(
    "-mx-3 block w-[calc(100%+1.5rem)] rounded-lg px-3 py-3 text-left transition-colors duration-150",
    "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
    selected ? "bg-neutral-800" : "active:bg-neutral-800/60 can-hover:hover:bg-neutral-900/70"
  );

const BAND_STYLE: Record<KnowledgeMatchBand, string> = {
  strong: "font-medium text-neutral-100",
  good: "font-medium text-neutral-300",
  weak: "text-neutral-500"
};

/** "Strong match · Keyword, Meaning · passage 3 of 12": why this is a result. */
const MatchLine: React.FC<{ match: KnowledgeEntryMatch }> = ({ match }) => {
  const via = viaBadges(match);
  const passage = passageText(match);
  return (
    <span className="mt-2 flex flex-wrap items-baseline gap-x-1.5 text-xs text-neutral-500">
      <span className={BAND_STYLE[match.band]} title={match.band === "weak" ? "A loose match: check it before relying on it." : undefined}>
        {BAND_LABEL[match.band]}
      </span>
      {via.length > 0 && (
        <span className="min-w-0 [overflow-wrap:anywhere]">
          <span aria-hidden>· </span>
          {via.map((badge) => badge.label).join(", ")}
        </span>
      )}
      {passage && (
        <span className="tabular-nums">
          <span aria-hidden>· </span>
          {passage}
        </span>
      )}
    </span>
  );
};

/** How many concepts tie it to the rest; its linking only while it is not done. */
const LinkState: React.FC<{ entry: KnowledgeEntrySummary }> = ({ entry }) =>
  entry.linkState === "pending" ? (
    <span className="shrink-0">Not linked yet</span>
  ) : entry.linkState === "failed" ? (
    <span className="shrink-0 text-warn">Linking failed</span>
  ) : entry.linkCount > 0 ? (
    <span className="shrink-0 tabular-nums">{plural(entry.linkCount, "link", "links")}</span>
  ) : null;

export const EntryCard: React.FC<{
  entry: KnowledgeEntrySummary;
  collections: readonly KnowledgeCollectionView[];
  selected: boolean;
  onSelect: () => void;
  /** A search hit's explanation (absent from the plain list and from an older daemon). */
  match?: KnowledgeEntryMatch;
  /** "Less like this" (a "More like this" search only). */
  onLessLike?: () => void;
}> = ({ entry, collections, selected, onSelect, match, onLessLike }) => {
  const known = entry.collections.map((id) => collections.find((c) => c.id === id)).filter((c): c is KnowledgeCollectionView => !!c);
  const terms = match?.terms ?? [];
  const title = entry.title || "Untitled";
  const date = entryShortDate(entry);
  const posted = formatKnowledgeDate(entry.postedAt);
  return (
    <li className={ROW}>
      <button type="button" aria-pressed={selected} onClick={onSelect} {...RESULT_PROPS} className={rowButton(selected)}>
        <span className="flex items-baseline gap-4">
          <span className="min-w-0 flex-1 text-read font-medium leading-snug text-neutral-50 text-pretty [overflow-wrap:anywhere]">
            <Highlighted text={title} terms={terms} />
          </span>
          {date && (
            <span
              className={cn(
                "shrink-0 text-xs tabular-nums text-neutral-500 transition-opacity",
                onLessLike ? "coarse:mr-9 can-hover:group-focus-within:opacity-0 can-hover:group-hover:opacity-0" : null
              )}
              title={[posted && `Posted ${posted}`, `Saved ${formatKnowledgeDate(entry.savedAt)}`].filter(Boolean).join(" · ")}
            >
              {date}
            </span>
          )}
        </span>
        <EntrySource entry={entry} className="mt-1" />
        {entry.snippet && (
          <span className="mt-1.5 line-clamp-2 text-ui leading-relaxed text-neutral-400">
            <Highlighted text={entry.snippet} terms={terms} />
          </span>
        )}
        {match && <MatchLine match={match} />}
        <span className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-neutral-500">
          {known.length === 0 ? <CollectionChip name="Unfiled" color={null} /> : known.map((c) => <CollectionChip key={c.id} name={c.name} color={c.color} />)}
          <LinkState entry={entry} />
        </span>
      </button>
      {/* Faded, not `invisible`: a hidden button could never take keyboard focus. Always shown where nothing can hover. */}
      {onLessLike && (
        <IconButton
          label={`Less like “${title}”`}
          onClick={onLessLike}
          className="absolute -right-1.5 top-2.5 can-hover:opacity-0 can-hover:focus-visible:opacity-100 can-hover:group-hover:opacity-100"
        >
          <ThumbsDown size={14} />
        </IconButton>
      )}
    </li>
  );
};

export const ConceptHitCard: React.FC<{
  hit: Extract<KnowledgeSearchHit, { kind: "concept" }>;
  selected: boolean;
  onSelect: () => void;
}> = ({ hit, selected, onSelect }) => {
  const from = hit.entries?.map((e) => e.title || "Untitled") ?? [];
  const count = hit.entries?.length ?? hit.entryIds.length;
  return (
    <li className={ROW}>
      <button type="button" aria-pressed={selected} onClick={onSelect} {...RESULT_PROPS} className={rowButton(selected)}>
        <span className="flex items-center gap-1.5 text-xs text-neutral-500">
          <Waypoints size={12} aria-hidden /> Concept · {hit.concept.type}
        </span>
        <span className="mt-1 block text-read font-medium leading-snug text-neutral-50 [overflow-wrap:anywhere]">{hit.concept.name}</span>
        {hit.concept.description && <span className="mt-1.5 line-clamp-2 text-ui leading-relaxed text-neutral-400">{hit.concept.description}</span>}
        {count > 0 && (
          <span className="mt-2 line-clamp-2 text-xs text-neutral-500 [overflow-wrap:anywhere]">
            {from.length > 0 ? `From ${from.join(", ")}` : `From ${plural(count, "entry", "entries")}`}
          </span>
        )}
      </button>
    </li>
  );
};

/** Older entries close to what was saved this week; dismissible for the session. */
export const RediscoverStrip: React.FC<{
  entries: readonly KnowledgeEntrySummary[];
  selectedId: string | null;
  onSelect: (id: string) => void;
  onDismiss: () => void;
}> = ({ entries, selectedId, onSelect, onDismiss }) => (
  <section aria-label="Rediscover" className="mb-6 mt-2">
    <div className="mb-2 flex min-h-7 items-center gap-2">
      <h3 className="shrink-0 text-xs font-medium text-neutral-400">Rediscover</h3>
      <span className="min-w-0 flex-1 truncate text-xs text-neutral-500">Older entries close to what you saved this week</span>
      <IconButton label="Dismiss Rediscover" onClick={onDismiss} className="-mr-1.5 coarse:-my-2">
        <X size={13} />
      </IconButton>
    </div>
    <ul className={cn(
        "flex snap-x gap-2 overflow-x-auto overscroll-x-contain rounded-lg [scrollbar-width:none]",
        // A finger's scroll: the row runs under the screen's edges.
        "[@container(width<40rem)]:-mx-4 [@container(width<40rem)]:scroll-px-4 [@container(width<40rem)]:rounded-none [@container(width<40rem)]:px-4"
      )}>
      {entries.map((entry) => {
        const selected = selectedId === entry.id;
        const meta = [entry.author ?? (entry.handle ? `@${entry.handle}` : null), entryDate(entry)].filter(Boolean).join(" · ");
        return (
          <li key={entry.id} className="min-w-52 max-w-72 flex-1 shrink-0 snap-start">
            <button
              type="button"
              aria-pressed={selected}
              onClick={() => onSelect(entry.id)}
              className={cn(
                "flex h-full w-full flex-col justify-between gap-2 rounded-lg px-3 py-2.5 text-left transition-colors duration-150",
                "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
                selected ? "bg-neutral-800" : "bg-neutral-900 active:bg-neutral-800 can-hover:hover:bg-neutral-800/80"
              )}
            >
              <span className="line-clamp-2 text-ui font-medium leading-snug text-neutral-100">{entry.title || "Untitled"}</span>
              {meta && <span className="block max-w-full truncate text-xs text-neutral-500">{meta}</span>}
            </button>
          </li>
        );
      })}
    </ul>
  </section>
);
