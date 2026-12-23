// The entry panel's retrieval sections (retrieval spec, "Entry panel and citations (U2)"): the
// body as Markdown or plain text, the possible-duplicates banner with its merge, and the similar
// entries with their reasons. Logic in `panel.logic.ts`.

import React, { useState, useSyncExternalStore } from "react";
import { Copy, Gem, Loader2, Sparkles, Swords } from "lucide-react";
import type { KnowledgeEntry, KnowledgeEntryDetail, KnowledgeNovelty, KnowledgeSimilarEntry } from "@orquester/api";

import { Button } from "../ui";
// Directly, not through `../ui`: that index and confirm-dialog import each other, which a lazy chunk cannot split.
import { ConfirmDialog } from "../ui/confirm-dialog";
import { cn } from "../../lib/cn";
import { ChatMarkdown } from "../agent-chat/timeline/markdown/ChatMarkdown";
import { ConceptTag, ErrorLine, QUIET_ROW, SectionLabel } from "./parts";
import { entryByline } from "./knowledge.logic";
import {
  clusterText,
  contradictionSourceText,
  disagreements,
  distinctiveChips,
  duplicateText,
  isPlainTextBody,
  keepDuplicatePair,
  knowledgeMergePlan,
  markdownBodyPreview,
  moreDisagreements,
  mergeConfirmMessage,
  mergeErrorText,
  panelSessionVersion,
  reasonLabel,
  reasonTitle,
  setPlainTextBody,
  similarSection,
  subscribePanelSession,
  visibleDuplicates,
  type KnowledgeMergePlan
} from "./panel.logic";

function usePanelSession(): number {
  return useSyncExternalStore(subscribePanelSession, panelSessionVersion, panelSessionVersion);
}

// ---------------------------------------------------------------------------
// The body
// ---------------------------------------------------------------------------

/** The switch between the text as Markdown and as it was saved (remembered for the session). */
export const PlainTextToggle: React.FC = () => {
  usePanelSession();
  const plain = isPlainTextBody();
  return (
    <button
      type="button"
      aria-pressed={plain}
      title={plain ? "Show it formatted" : "Show the text as it was saved"}
      onClick={() => setPlainTextBody(!plain)}
      className={cn(
        "-mr-2 h-6 shrink-0 rounded-md px-2 text-xs transition-colors duration-150 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-9 coarse:px-3",
        plain ? "bg-neutral-800 text-neutral-50" : "text-neutral-500 can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-200"
      )}
    >
      Plain text
    </button>
  );
};

/**
 * The entry's text through the chat's Markdown renderer (no raw HTML, filtered links), or as it
 * was saved with "Plain text". A long body renders its first part as Markdown until "Show the rest".
 */
export const EntryBody: React.FC<{ body: string }> = ({ body }) => {
  usePanelSession();
  const [full, setFull] = useState(false);
  const preview = full ? { text: body, rest: 0 } : markdownBodyPreview(body);
  return isPlainTextBody() ? (
    <div data-knowledge-body="plain" className="mt-6 whitespace-pre-wrap break-words text-read leading-relaxed text-neutral-200">
      {body}
    </div>
  ) : (
    <div data-knowledge-body="markdown" className="mt-6">
      {/* Saved posts are third-party text: their remote images wait for a click (no tracking pixel fires on open). */}
      <ChatMarkdown text={preview.text} remoteImages="click" className="text-read leading-relaxed text-neutral-200" />
      {preview.rest > 0 && (
        <Button size="sm" variant="secondary" className="mt-4" onClick={() => setFull(true)}>
          Show the rest ({preview.rest.toLocaleString("en-US")} more characters)
        </Button>
      )}
    </div>
  );
};

const Byline: React.FC<{ entry: KnowledgeSimilarEntry["entry"] }> = ({ entry }) => {
  const byline = entryByline(entry);
  return byline ? <span className="mt-0.5 block truncate text-xs text-neutral-500">{byline}</span> : null;
};

// ---------------------------------------------------------------------------
// Possible duplicates
// ---------------------------------------------------------------------------

/** "Looks like the same content as <Title> (95%)", with Open, Merge and Keep both. */
export const DuplicatesBanner: React.FC<{
  entry: KnowledgeEntry;
  detail: Pick<KnowledgeEntryDetail, "entry" | "possibleDuplicates">;
  canMerge: boolean;
  onOpen: (id: string) => void;
  /** Runs the merge (resolves once done, rejects with what failed). */
  onMerge: (plan: KnowledgeMergePlan) => Promise<void>;
}> = ({ entry, detail, canMerge, onOpen, onMerge }) => {
  usePanelSession();
  const [confirming, setConfirming] = useState<KnowledgeMergePlan | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const duplicates = visibleDuplicates(detail);
  if (duplicates.length === 0) return null;

  const merge = async (plan: KnowledgeMergePlan) => {
    setConfirming(null);
    setBusy(plan.keep.id === entry.id ? plan.remove.id : plan.keep.id);
    setError(null);
    try {
      await onMerge(plan);
    } catch (err) {
      setError(mergeErrorText(err));
    } finally {
      setBusy(null);
    }
  };

  return (
    <section aria-label="Possible duplicates" className="mt-5 space-y-4 rounded-lg bg-warn-soft/25 px-4 py-3.5">
      {duplicates.map((item) => (
        <DuplicateRow
          key={item.entry.id}
          item={item}
          busy={busy !== null}
          merging={busy === item.entry.id}
          canMerge={canMerge}
          onOpen={() => onOpen(item.entry.id)}
          onMerge={() => setConfirming(knowledgeMergePlan(entry, item.entry))}
          onKeepBoth={() => keepDuplicatePair(entry.id, item.entry.id)}
        />
      ))}
      {error && <ErrorLine>{error}</ErrorLine>}
      <ConfirmDialog
        open={confirming !== null}
        title="Merge these entries?"
        message={confirming ? mergeConfirmMessage(confirming) : ""}
        confirmLabel="Merge"
        onConfirm={() => {
          if (confirming) void merge(confirming);
        }}
        onCancel={() => setConfirming(null)}
      />
    </section>
  );
};

const DuplicateRow: React.FC<{
  item: KnowledgeSimilarEntry;
  busy: boolean;
  merging: boolean;
  canMerge: boolean;
  onOpen: () => void;
  onMerge: () => void;
  onKeepBoth: () => void;
}> = ({ item, busy, merging, canMerge, onOpen, onMerge, onKeepBoth }) => {
  const { title, percent } = duplicateText(item);
  return (
    <div className="space-y-2.5">
      <p className="flex items-start gap-2 text-ui text-neutral-200">
        <Copy size={14} aria-hidden className="mt-[3px] shrink-0 text-warn" />
        <span className="min-w-0 [overflow-wrap:anywhere]">
          Looks like the same content as <span className="font-medium text-neutral-100">{title}</span>
          {percent !== null && <span className="text-neutral-400"> ({percent}%)</span>}
        </span>
      </p>
      <div className="flex flex-wrap gap-1.5 pl-[1.375rem]">
        <Button size="sm" variant="secondary" onClick={onOpen} disabled={busy}>
          Open
        </Button>
        <Button size="sm" variant="secondary" onClick={onMerge} disabled={busy || !canMerge}>
          {merging && <Loader2 size={12} className="motion-safe:animate-spin" />} Merge
        </Button>
        <Button size="sm" variant="ghost" onClick={onKeepBoth} disabled={busy}>
          Keep both
        </Button>
      </div>
    </div>
  );
};

// ---------------------------------------------------------------------------
// Disagreements and novelty (phase 2 spec)
// ---------------------------------------------------------------------------

/** "Disagrees with": entries that contradict this one, each with the note and the concepts that clash. */
export const Disagreements: React.FC<{
  detail: Pick<KnowledgeEntryDetail, "entry" | "similar" | "disagreements" | "disagreementsTotal">;
  onOpen: (id: string) => void;
  onOpenConcept: (id: string) => void;
}> = ({ detail, onOpen, onOpenConcept }) => {
  const items = disagreements(detail);
  const more = moreDisagreements(detail);
  if (items.length === 0) return null;
  return (
    <section aria-label="Disagrees with">
      <SectionLabel>Disagrees with</SectionLabel>
      <ul className="space-y-5">
        {items.map((item) => (
          <li key={item.entry.id} data-knowledge-disagrees={item.entry.id}>
            <button
              type="button"
              onClick={() => onOpen(item.entry.id)}
              title={item.entry.title || undefined}
              className={cn(QUIET_ROW, "-mx-2 flex w-[calc(100%+1rem)] items-start gap-2")}
            >
              <Swords size={14} aria-hidden className="mt-0.5 shrink-0 text-danger" />
              <span className="min-w-0 flex-1">
                <span className="line-clamp-2 text-ui font-medium leading-snug text-neutral-100">{item.entry.title || "Untitled"}</span>
                <Byline entry={item.entry} />
              </span>
            </button>
            <div className="mt-1 space-y-2 pl-[1.375rem]">
              {item.note && <p className="text-pretty text-ui leading-relaxed text-neutral-300">{item.note}</p>}
              {item.pairs.length > 0 && (
                <ul aria-label="Clashing concepts" className="space-y-1.5">
                  {item.pairs.map((pair) => (
                    <li key={`${pair.from.id}|${pair.to.id}`} className="flex min-w-0 flex-wrap items-center gap-1.5">
                      <ConceptTag name={pair.from.name} type={pair.from.type} onClick={() => onOpenConcept(pair.from.id)} />
                      <span aria-label="contradicts" className="text-ui text-danger">
                        ≠
                      </span>
                      <ConceptTag name={pair.to.name} type={pair.to.type} onClick={() => onOpenConcept(pair.to.id)} />
                    </li>
                  ))}
                </ul>
              )}
              <p className="text-xs text-neutral-500">{contradictionSourceText(item.source)}</p>
            </div>
          </li>
        ))}
      </ul>
      {more > 0 && <p className="mt-2 text-xs text-neutral-500">+{more.toLocaleString("en-US")} more (Insights lists every contradiction)</p>}
    </section>
  );
};

/** "New here: A, B", then "Part of “Paywalls” (12 entries)" — what only this entry brings, and its cluster. */
export const NoveltyLine: React.FC<{ novelty: KnowledgeNovelty | undefined; onOpenConcept: (id: string) => void }> = ({ novelty, onOpenConcept }) => {
  if (!novelty || (novelty.newConcepts.length === 0 && !novelty.cluster)) return null;
  return (
    <div data-knowledge-novelty className="mt-3 flex flex-wrap items-center gap-1.5 text-xs text-neutral-400">
      {novelty.newConcepts.length > 0 && (
        <>
          <span className="text-neutral-300">New here:</span>
          {novelty.newConcepts.map((concept) => (
            <ConceptTag key={concept.id} name={concept.name} type={concept.type} onClick={() => onOpenConcept(concept.id)} />
          ))}
        </>
      )}
      {novelty.cluster && (
        <span className="min-w-0 basis-full">
          Part of {clusterText(novelty.cluster)}
        </span>
      )}
    </div>
  );
};

// ---------------------------------------------------------------------------
// Similar entries
// ---------------------------------------------------------------------------

/** Entries related by meaning, concepts or author, each with its reasons, and "More like this". */
export const SimilarEntries: React.FC<{
  detail: Pick<KnowledgeEntryDetail, "entry" | "related" | "similar">;
  onOpen: (id: string) => void;
  onFindSimilar?: ((entryId: string) => void) | undefined;
}> = ({ detail, onOpen, onFindSimilar }) => {
  const { items } = similarSection(detail);
  if (items.length === 0 && !onFindSimilar) return null;
  return (
    <section aria-label="Similar entries">
      <div className="mb-1 flex min-h-7 items-center gap-2">
        <SectionLabel className="mb-0 min-w-0 flex-1">Similar</SectionLabel>
        {onFindSimilar && (
          <Button size="sm" variant="ghost" className="-mr-2.5 shrink-0 text-neutral-400" onClick={() => onFindSimilar(detail.entry.id)}>
            <Sparkles size={13} /> More like this
          </Button>
        )}
      </div>
      {items.length === 0 ? (
        <p className="text-ui text-neutral-500">Nothing similar yet.</p>
      ) : (
        <ul className="-mx-2 space-y-1">
          {items.map((item) => (
            <li key={item.entry.id}>
              <button type="button" data-knowledge-similar={item.entry.id} onClick={() => onOpen(item.entry.id)} title={item.entry.title || undefined} className={QUIET_ROW}>
                <span className="line-clamp-2 text-ui font-medium leading-snug text-neutral-100">{item.entry.title || "Untitled"}</span>
                <Byline entry={item.entry} />
                {item.reasons.length > 0 && (
                  <span className="mt-1 flex flex-wrap items-baseline gap-x-2 gap-y-0.5 text-xs text-neutral-400">
                    {item.reasons.map((reason) => (
                      <React.Fragment key={reason.kind}>
                        <span title={reasonTitle(reason)} className={cn("max-w-full truncate tabular-nums", reason.kind === "contradicts" && "text-danger")}>
                          {reasonLabel(reason)}
                        </span>
                        {distinctiveChips(reason).map(({ concept, label }) => (
                          <span
                            key={`distinctive:${concept.id}`}
                            data-knowledge-distinctive={concept.id}
                            title={`${concept.type}: few entries share it`}
                            className="inline-flex max-w-full items-center gap-1 text-neutral-200"
                          >
                            <Gem size={10} aria-hidden className="shrink-0 text-neutral-500" />
                            <span className="truncate">{label}</span>
                          </span>
                        ))}
                      </React.Fragment>
                    ))}
                  </span>
                )}
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
};
