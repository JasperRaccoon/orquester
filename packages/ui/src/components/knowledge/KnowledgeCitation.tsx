import React from "react";
import { createPortal } from "react-dom";
import { Waypoints } from "lucide-react";
import { KNOWLEDGE_GRAPH_PLUGIN_ID, type KnowledgeCollectionView } from "@orquester/api";

import { useOptionalApi } from "../../context/orquester-context";
import { Skeleton } from "../ui/skeleton";
import { useHoverCard } from "../ui/use-hover-card";
import { cn } from "../../lib/cn";
import {
  checkKnowledgeCitation,
  useKnowledgeCitation,
  type KnowledgeCitationAnswer,
  type KnowledgeCitationSummary
} from "../../lib/knowledge/citations";
import { useKnowledgeCollections } from "../../lib/knowledge/store";
import { isGlobalPluginEnabled } from "../../lib/plugins-state";
import { usePortalContainer } from "../../lib/portal-container";
import { useAppStore } from "../../store/app";
import { CollectionChip } from "./parts";
import { entryByline, entryDate } from "./knowledge.logic";

/**
 * A knowledge citation in an agent's answer:
 * `[Title · @handle](orquester-knowledge:entry/<id>)` renders as
 * a small chip that opens the entry in the server-level Knowledge view.
 *
 * It is a `<button>`, never a link: there is no href to follow, so neither the
 * browser nor the desktop shell can treat it as an external URL. Whether the
 * entry still exists is asked when the chip is hovered, focused or clicked
 * (`lib/knowledge/citations.ts`); a deleted one is struck through. Hover, or
 * keyboard focus, opens a card with the entry's title, byline, date,
 * collections and opening lines, from that same answer;
 * Escape or leaving closes it. While the plugin
 * is off it is the link's plain text.
 *
 * The app's chat host provides it (`ChatHost.KnowledgeCitation`), so the chat's
 * markdown renders it without importing the app; with no such host the
 * markdown renders the link's plain text, as here with the plugin off.
 */

function SummaryDetails({
  summary,
  collections
}: {
  summary: KnowledgeCitationSummary;
  collections: readonly KnowledgeCollectionView[] | null;
}): React.ReactElement {
  const meta = [entryByline(summary), entryDate(summary)].filter(Boolean).join(" · ");
  const labels = summary.collections
    .map((id) => collections?.find((c) => c.id === id))
    .filter((c): c is KnowledgeCollectionView => !!c);
  return (
    <>
      <p className="text-sm font-medium leading-snug text-neutral-100 [overflow-wrap:anywhere] line-clamp-3">
        {summary.title || "Untitled"}
      </p>
      {meta && <p className="mt-0.5 truncate text-xs text-neutral-400">{meta}</p>}
      {labels.length > 0 && (
        <div className="mt-1.5 flex flex-wrap gap-x-3 gap-y-1">
          {labels.map((c) => (
            <CollectionChip key={c.id} name={c.name} color={c.color} />
          ))}
        </div>
      )}
      {summary.snippet && (
        <p className="mt-1.5 text-xs leading-snug text-neutral-400 [overflow-wrap:anywhere] line-clamp-2">
          {summary.snippet}
        </p>
      )}
    </>
  );
}

function CardBody({
  answer,
  pending,
  label,
  collections
}: {
  answer: KnowledgeCitationAnswer | undefined;
  pending: boolean;
  label: React.ReactNode;
  collections: readonly KnowledgeCollectionView[] | null;
}): React.ReactElement {
  if (answer?.state === "deleted") {
    return (
      <>
        <p className="text-sm text-neutral-500 line-through [overflow-wrap:anywhere] line-clamp-3">{label}</p>
        <p className="mt-1 text-xs text-neutral-500">This knowledge entry was deleted.</p>
      </>
    );
  }
  if (answer?.state === "exists" && answer.summary) return <SummaryDetails summary={answer.summary} collections={collections} />;
  return (
    <>
      <p className="text-sm font-medium leading-snug text-neutral-100 [overflow-wrap:anywhere]">{label}</p>
      {pending ? (
        <div role="status" className="mt-2 animate-pulse space-y-2 motion-reduce:animate-none">
          <span className="sr-only">Loading…</span>
          <Skeleton className="w-1/2" />
          <Skeleton className="opacity-60" />
        </div>
      ) : answer === undefined ? (
        <p className="mt-1.5 text-xs text-neutral-500">Details are unavailable right now.</p>
      ) : null}
    </>
  );
}

export function KnowledgeCitation({ entryId, children }: { entryId: string; children?: React.ReactNode }): React.ReactElement {
  const on = useAppStore((state) => isGlobalPluginEnabled(state.plugins, KNOWLEDGE_GRAPH_PLUGIN_ID));
  const contextApi = useOptionalApi();
  const storeApi = useAppStore((state) => state.api);
  const api = contextApi ?? storeApi;
  const { answer, pending } = useKnowledgeCitation(entryId);
  const collections = useKnowledgeCollections()?.collections ?? null;
  const portalContainer = usePortalContainer();
  const { open, close, anchorProps, cardProps } = useHoverCard<HTMLButtonElement>(200);

  // The plugin turning off while the card is open.
  React.useEffect(() => {
    if (!on) close();
  }, [on, close]);

  if (!on) return <span data-knowledge-citation-text={entryId}>{children}</span>;

  const check = () => {
    if (api) void checkKnowledgeCitation(api, entryId);
  };
  const state = answer?.state ?? "unknown";
  const deleted = state === "deleted";
  return (
    <>
      <button
        {...anchorProps}
        type="button"
        data-knowledge-citation={entryId}
        data-state={state}
        onPointerEnter={(event) => {
          check();
          anchorProps.onPointerEnter(event);
        }}
        onFocus={(event) => {
          check();
          anchorProps.onFocus(event);
        }}
        onClick={(event) => {
          event.preventDefault();
          close();
          check();
          useAppStore.getState().openKnowledgeEntry(entryId);
        }}
        className={cn(
          "mx-0.5 inline-flex max-w-full items-baseline gap-1 rounded-md border px-1.5 py-px align-baseline text-ui leading-[1.35]",
          "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
          deleted
            ? "border-neutral-800 text-neutral-500"
            : "border-transparent bg-neutral-800 text-neutral-100 transition-colors duration-150 active:bg-neutral-700 can-hover:hover:bg-neutral-700 can-hover:hover:text-neutral-50"
        )}
      >
        <Waypoints size={11} aria-hidden className="shrink-0 self-center text-neutral-400" />
        <span className={cn("min-w-0 truncate", deleted && "line-through")}>{children}</span>
        {deleted && <span className="shrink-0 text-micro text-neutral-500">deleted</span>}
      </button>
      {open && typeof document !== "undefined"
        ? createPortal(
            <div
              {...cardProps}
              data-knowledge-citation-card={entryId}
              className="z-[120] max-h-[min(24rem,calc(100dvh-1rem))] w-80 overflow-y-auto overscroll-contain rounded-lg border border-neutral-800 bg-neutral-900 p-3.5 text-left shadow-xl animate-fade-in motion-reduce:animate-none"
            >
              <p className="mb-1 flex items-center gap-1 text-micro text-neutral-500">
                <Waypoints size={11} aria-hidden className="text-neutral-400" /> Knowledge
              </p>
              <CardBody answer={answer} pending={pending} label={children} collections={collections} />
              {!deleted && <p className="mt-2.5 text-micro text-neutral-500">Click to open in Knowledge</p>}
            </div>,
            portalContainer
          )
        : null}
    </>
  );
}
