// Updating a copy from a newer graph file: the preview the daemon computed from one upload, for
// the copy here the file's graph is. Two choices ("Keep their own", marked, and "Mirror"), what
// each leaves, what changed in the file and here, with titles and the changed paragraphs; then
// the update, or a cancel that drops the preview. Nothing changes until the primary button is
// pressed; while it applies, it cannot be dismissed.

import React, { useEffect, useRef, useState } from "react";
import { AlertTriangle, ChevronRight, Info, Loader2 } from "lucide-react";
import {
  knowledgeGraphFileName,
  type ApplyKnowledgeGraphUpdateResponse,
  type KnowledgeGraphUpdateChangedDoc,
  type KnowledgeGraphUpdateCollection,
  type KnowledgeGraphUpdateDoc,
  type KnowledgeGraphUpdateList,
  type KnowledgeGraphUpdateMode,
  type KnowledgeGraphUpdateOutcome,
  type KnowledgeGraphUpdatePreview,
  type KnowledgeTextDiff
} from "@orquester/api";

import { Button, Modal } from "../ui";
import { cn } from "../../lib/cn";
import { applyKnowledgeGraphUpdate, cancelKnowledgeGraphUpdate, type KnowledgeGraphFilesApi } from "../../lib/knowledge/store";
import { ErrorLine } from "./parts";
import { changedDocText, collectionGoes, collectionProfilesWarning, knowledgeErrorText, plural, updateDateText } from "./knowledge.logic";

/** An update offer: the preview, and the name of the file the user picked (the file's own name for its graph is in the preview). */
export interface KnowledgeGraphUpdateOfferView {
  preview: KnowledgeGraphUpdatePreview;
  fileName: string;
}

export interface KnowledgeGraphUpdateDialogProps {
  /** The whole client (the graph routes), not a graph's facade. */
  api: KnowledgeGraphFilesApi | null;
  offer: KnowledgeGraphUpdateOfferView | null;
  /** Closed without updating (the preview is dropped here). */
  onClose: () => void;
  /** The copy was updated (and is shown). */
  onApplied: (done: ApplyKnowledgeGraphUpdateResponse) => void;
}

/** Titles a list shows before "…and N more" (the rest the preview carries open on request). */
const LIST_SHOWN = 8;

const fmt = (n: number) => n.toLocaleString("en-US");
const quoted = (name: string) => `“${name}”`;

export const KnowledgeGraphUpdateDialog: React.FC<KnowledgeGraphUpdateDialogProps> = ({ api, offer, onClose, onApplied }) => {
  if (!offer) return null;
  // One dialog per preview: its choice, busy state and refusal start over with the next one.
  return <UpdateDialog key={offer.preview.previewId} api={api} offer={offer} onClose={onClose} onApplied={onApplied} />;
};

const UpdateDialog: React.FC<KnowledgeGraphUpdateDialogProps & { offer: KnowledgeGraphUpdateOfferView }> = ({ api, offer, onClose, onApplied }) => {
  const { preview, fileName } = offer;
  const [mode, setMode] = useState<KnowledgeGraphUpdateMode>("keep-own");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const outcome = preview.outcomes[mode];
  const mirror = mode === "mirror";
  const copyName = preview.graph.name;

  // Applied or cancelled: the preview is the daemon's no more. Otherwise leaving (the view goes away
  // with the dialog open) cancels it, so its upload is not kept until it expires.
  const settled = useRef(false);
  const live = useRef({ api, graphId: preview.graph.id, previewId: preview.previewId });
  live.current = { api, graphId: preview.graph.id, previewId: preview.previewId };
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      // Once the unmount stands: StrictMode's rehearsal mounts the dialog again right away.
      queueMicrotask(() => {
        const { api: client, graphId, previewId } = live.current;
        if (!mounted.current && !settled.current && client) cancelKnowledgeGraphUpdate(client, graphId, previewId);
      });
    };
  }, []);

  const close = (): void => {
    if (busy) return;
    settled.current = true;
    if (api) cancelKnowledgeGraphUpdate(api, preview.graph.id, preview.previewId);
    onClose();
  };
  const apply = async (): Promise<void> => {
    if (!api || busy) return;
    setBusy(true);
    setError(null);
    try {
      const done = await applyKnowledgeGraphUpdate(api, preview.graph.id, { previewId: preview.previewId, mode });
      settled.current = true;
      onApplied(done);
    } catch (failure) {
      setError(knowledgeErrorText(failure));
      setBusy(false);
    }
  };

  const title = `Update ${quoted(copyName)}`;
  return (
    <Modal open onClose={close} className="max-w-[560px]" ariaLabel={title}>
      <div className="flex w-full min-w-0 flex-col">
        <div className="shrink-0 space-y-1 px-5 pb-3 pt-5 short:pb-2 short:pt-3">
          <h2 className="text-read font-semibold text-neutral-50 [overflow-wrap:anywhere]">{title}</h2>
          <p className="text-pretty text-ui text-neutral-400 [overflow-wrap:anywhere]">{subtitle(preview, fileName)}</p>
        </div>
        <div className="min-h-0 flex-1 space-y-5 overflow-y-auto px-5 pb-5">
          <Notices preview={preview} />
          <div role="radiogroup" aria-label="How to update" className="grid gap-2 sm:grid-cols-2">
            <ModeCard
              selected={!mirror}
              disabled={busy}
              title="Keep mine"
              description="The file’s documents are brought up to date; documents saved here stay and are linked on top."
              onSelect={() => setMode("keep-own")}
            />
            <ModeCard
              selected={mirror}
              disabled={busy}
              danger
              title="Mirror"
              description="This graph becomes exactly the file. What was saved or changed here is lost."
              onSelect={() => setMode("mirror")}
            />
          </div>
          <Figures outcome={outcome} />
          <FileChanges preview={preview} outcome={outcome} />
          <LocalChanges preview={preview} outcome={outcome} mirror={mirror} />
          <p className="text-pretty text-xs leading-relaxed text-neutral-500">
            Stays as it is here: the name {quoted(copyName)}, who can see it, and the Agent Profiles that select it.
          </p>
        </div>
        <div className="shrink-0 space-y-3 border-t border-neutral-800/70 px-5 py-3">
          {error && <ErrorLine>{error}</ErrorLine>}
          <div className="flex flex-wrap justify-end gap-2">
            <Button type="button" variant="ghost" disabled={busy} onClick={close}>
              Cancel
            </Button>
            <Button
              type="button"
              variant={mirror ? "danger" : undefined}
              disabled={busy || !api}
              aria-busy={busy || undefined}
              onClick={() => void apply()}
            >
              {busy && <Loader2 size={14} aria-hidden className="motion-safe:animate-spin" />}
              {mirror ? "Mirror the file" : "Update"}
            </Button>
          </div>
        </div>
      </div>
    </Modal>
  );
};

/** "From Main.orquester-graph.zip, exported Dec 12 at 10:42. Last updated from it Dec 3." */
function subtitle(preview: KnowledgeGraphUpdatePreview, fileName: string): string {
  const graphName = preview.file.graphName;
  // The file's own name for its graph, when the file's name does not already say it.
  const named = graphName && knowledgeGraphFileName(graphName) !== fileName ? ` (the graph ${quoted(graphName)})` : "";
  const exported = updateDateText(preview.file.exportedAt);
  const parts = [`From ${fileName}${named}${exported ? `, exported ${exported}` : ""}.`];
  const last = preview.lastReceived ? updateDateText(preview.lastReceived.at, { time: false }) : null;
  if (last) parts.push(`Last updated from it ${last}.`);
  return parts.join(" ");
}

const Notices: React.FC<{ preview: KnowledgeGraphUpdatePreview }> = ({ preview }) => {
  const notices: { key: string; tone: "warn" | "info"; text: string }[] = [];
  if (preview.older) notices.push({ key: "older", tone: "warn", text: "This file was exported before the version you have: updating goes back to it." });
  if (preview.nothingToUpdate) notices.push({ key: "nothing", tone: "info", text: "Nothing to update: the file holds nothing new, and nothing was changed here." });
  if (!preview.exact)
    notices.push({
      key: "inexact",
      tone: "info",
      text: "This copy was imported before updates existed: this once, who changed a document cannot be told, and documents deleted here show as new."
    });
  if (notices.length === 0) return null;
  return (
    <div className="space-y-1.5">
      {notices.map((notice) => (
        <p
          key={notice.key}
          role="note"
          data-notice={notice.key}
          className={cn(
            "flex items-start gap-2 rounded-lg px-3 py-2 text-xs leading-relaxed",
            notice.tone === "warn" ? "bg-warn-soft/35 text-neutral-200" : "bg-neutral-800/50 text-neutral-300"
          )}
        >
          {notice.tone === "warn" ? <AlertTriangle size={13} aria-hidden className="mt-0.5 shrink-0 text-warn" /> : <Info size={13} aria-hidden className="mt-0.5 shrink-0 text-neutral-400" />}
          <span className="min-w-0">{notice.text}</span>
        </p>
      ))}
    </div>
  );
};

const ModeCard: React.FC<{ selected: boolean; disabled: boolean; danger?: boolean; title: string; description: string; onSelect: () => void }> = ({
  selected,
  disabled,
  danger,
  title,
  description,
  onSelect
}) => (
  <button
    type="button"
    role="radio"
    aria-checked={selected}
    disabled={disabled}
    onClick={onSelect}
    className={cn(
      "flex flex-col items-start gap-1 rounded-lg border px-3 py-2.5 text-left transition-colors duration-200 disabled:opacity-60",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
      selected
        ? danger
          ? "border-danger/60 bg-danger-soft/40"
          : "border-accent bg-accent-solid/10"
        : "border-neutral-800 can-hover:enabled:hover:border-neutral-700 can-hover:enabled:hover:bg-neutral-800/40"
    )}
  >
    <span className="flex items-center gap-2 text-ui font-medium text-neutral-50">
      <span
        aria-hidden
        className={cn(
          "flex h-3.5 w-3.5 shrink-0 items-center justify-center rounded-full border",
          selected ? (danger ? "border-danger" : "border-accent") : "border-neutral-600"
        )}
      >
        {selected && <span className={cn("h-1.5 w-1.5 rounded-full", danger ? "bg-danger" : "bg-accent")} />}
      </span>
      {title}
    </span>
    <span className={cn("text-pretty text-xs", selected && danger ? "text-danger" : "text-neutral-400")}>{description}</span>
  </button>
);

/** The three figures of the choice: documents and concepts before → after, and what will be linked here. */
const Figures: React.FC<{ outcome: KnowledgeGraphUpdateOutcome }> = ({ outcome }) => (
  // On a phone: one compact line per figure (label, then value), so the lists stay in view.
  <dl className="grid grid-cols-1 gap-1 sm:grid-cols-[auto_auto_1fr] sm:gap-x-8">
    <Figure label="Documents" value={`${fmt(outcome.entries.before)} → ${fmt(outcome.entries.after)}`} />
    <Figure label="Concepts" value={`${fmt(outcome.concepts.before)} → ${fmt(outcome.concepts.after)}`} />
    <Figure
      label="Linking here"
      value={outcome.linking.entries > 0 ? `${plural(outcome.linking.entries, "document", "documents")} · ~${plural(outcome.linking.tasks, "task", "tasks")}` : "nothing · 0 tokens"}
    />
  </dl>
);

const Figure: React.FC<{ label: string; value: string }> = ({ label, value }) => (
  <div className="min-w-0 max-sm:flex max-sm:items-baseline max-sm:justify-between max-sm:gap-3">
    <dt className="text-xs text-neutral-400">{label}</dt>
    <dd className="text-ui font-medium tabular-nums text-neutral-50 max-sm:text-right">{value}</dd>
  </div>
);

const Section: React.FC<{ title: string; children: React.ReactNode }> = ({ title, children }) => (
  <section aria-label={title} className="space-y-1">
    <h3 className="text-xs font-medium text-neutral-400">{title}</h3>
    <div className="-mx-2">{children}</div>
  </section>
);

/** A line of a section: what changed and its fate under the choice; it opens on what it is about. */
const Row: React.FC<{ label: string; fate: string; danger?: boolean; children?: React.ReactNode }> = ({ label, fate, danger, children }) => {
  const [open, setOpen] = useState(false);
  return (
    <div data-update-row>
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
        className="flex w-full items-start gap-1.5 rounded-md px-2 py-1.5 text-left text-ui transition-colors duration-150 can-hover:hover:bg-neutral-800/60 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:py-2.5"
      >
        <ChevronRight size={14} aria-hidden className={cn("mt-[3px] shrink-0 text-neutral-500 transition-transform duration-200 motion-reduce:transition-none", open && "rotate-90")} />
        <span className="min-w-0 flex-1 text-neutral-200 [overflow-wrap:anywhere]">{label}</span>
        <span data-fate className={cn("shrink-0 text-right text-xs leading-5 max-sm:max-w-[45%]", danger ? "text-danger" : "text-neutral-400")}>
          {fate}
        </span>
      </button>
      {open && <div className="animate-rise space-y-1.5 pb-2.5 pl-7 pr-2 text-xs leading-relaxed motion-reduce:animate-none">{children}</div>}
    </div>
  );
};

/** The titles of a list, the first few and then "…and N more" (opening the rest the preview carries). */
function Titles<T extends KnowledgeGraphUpdateDoc>({ list, render }: { list: KnowledgeGraphUpdateList<T>; render?: (item: T) => React.ReactNode }) {
  const [all, setAll] = useState(false);
  const shown = all ? list.items : list.items.slice(0, LIST_SHOWN);
  const more = list.count - shown.length;
  return (
    <>
      <ul className="space-y-1">
        {shown.map((item) => (
          <li key={item.id} className="min-w-0 text-neutral-300 [overflow-wrap:anywhere]">
            {render ? render(item) : docTitle(item)}
          </li>
        ))}
      </ul>
      {more > 0 &&
        (shown.length < list.items.length ? (
          <button
            type="button"
            className="rounded text-neutral-400 underline-offset-2 can-hover:hover:text-neutral-100 can-hover:hover:underline focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:py-1.5"
            onClick={() => setAll(true)}
          >
            …and {fmt(more)} more
          </button>
        ) : (
          <p className="text-neutral-500">…and {fmt(more)} more</p>
        ))}
    </>
  );
}

const docTitle = (doc: KnowledgeGraphUpdateDoc): string => doc.title.trim() || "Untitled";

/** A changed document: its title, what changed, and the body's paragraphs removed and added. */
const ChangedDoc: React.FC<{ doc: KnowledgeGraphUpdateChangedDoc; note?: string }> = ({ doc, note }) => (
  <div className="space-y-1">
    <p>
      <span className="text-neutral-200">{docTitle(doc)}</span>
      <span className="text-neutral-500"> · {note ?? changedDocText(doc)}</span>
    </p>
    {doc.titleHere && <p className="text-neutral-500">Titled {quoted(doc.titleHere)} here.</p>}
    {doc.body && <BodyDiff diff={doc.body} />}
  </div>
);

const BodyDiff: React.FC<{ diff: KnowledgeTextDiff }> = ({ diff }) => (
  <div data-diff className="max-h-56 space-y-1 overflow-y-auto rounded-md bg-neutral-950/60 p-2 font-mono text-micro leading-relaxed">
    {diff.parts.map((part, i) =>
      part.kind === "same" ? (
        <p key={i} className="text-neutral-600">
          {part.paragraphs === 1 ? "…" : `… ${fmt(part.paragraphs)} unchanged paragraphs`}
        </p>
      ) : part.kind === "removed" ? (
        <del key={i} className="block whitespace-pre-wrap rounded-sm bg-danger-soft/40 px-1 text-danger [overflow-wrap:anywhere]">
          {part.text}
        </del>
      ) : (
        <ins key={i} className="block whitespace-pre-wrap rounded-sm bg-ok-soft/40 px-1 text-ok no-underline [overflow-wrap:anywhere]">
          {part.text}
        </ins>
      )
    )}
    {diff.truncated && <p className="font-sans text-neutral-500">The rest of the changes is not shown.</p>}
  </div>
);

/** A collection that will go under the choice names the Agent Profiles that select it. */
const CollectionLine: React.FC<{ text: string; collection: KnowledgeGraphUpdateCollection; goes: boolean; staysNote?: string }> = ({ text, collection, goes, staysNote }) => {
  const warning = goes ? collectionProfilesWarning(collection) : null;
  return (
    <li className="min-w-0 [overflow-wrap:anywhere]">
      <span className="text-neutral-300">{text}</span>
      {goes && <span className="text-neutral-500"> · removed</span>}
      {!goes && staysNote && <span className="text-neutral-500"> · {staysNote}</span>}
      {warning && <span className="text-danger"> · {warning}</span>}
    </li>
  );
};

const FileChanges: React.FC<{ preview: KnowledgeGraphUpdatePreview; outcome: KnowledgeGraphUpdateOutcome }> = ({ preview, outcome }) => {
  const { added, updated, removed, collections } = preview.fileChanges;
  const collectionCount = collections.added.length + collections.renamed.length + collections.removed.length;
  const losing = collections.removed.filter((c) => collectionGoes(c, outcome) && c.profiles.length > 0);
  const collectionParts = [
    collections.added.length === 1 ? `+1 ${quoted(collections.added[0]!.name)}` : collections.added.length > 0 ? `+${fmt(collections.added.length)} new` : null,
    collections.renamed.length > 0 ? `${fmt(collections.renamed.length)} renamed` : null,
    collections.removed.length > 0 ? `−${fmt(collections.removed.length)} removed` : null
  ].filter((p): p is string => p !== null);
  const empty = added.count + updated.count + removed.count + collectionCount === 0;
  return (
    <Section title="What changed in the file">
      {empty && <p className="px-2 py-1 text-ui text-neutral-500">Nothing.</p>}
      {added.count > 0 && (
        <Row label={`+${plural(added.count, "new document", "new documents")}`} fate="added">
          <Titles list={added} />
        </Row>
      )}
      {updated.count > 0 && (
        <Row
          label={preview.exact ? `${plural(updated.count, "document", "documents")} updated` : `${plural(updated.count, "document differs", "documents differ")} from the file`}
          fate="replaced by the file’s version"
        >
          <Titles list={updated} render={(doc) => <ChangedDoc doc={doc} note={doc.changedIn === "both" ? `${changedDocText(doc)}; also edited here, that edit is lost` : undefined} />} />
        </Row>
      )}
      {removed.count > 0 && (
        <Row label={`−${plural(removed.count, "document", "documents")} removed`} fate="removed">
          <Titles list={removed} />
        </Row>
      )}
      {collectionCount > 0 && (
        <Row
          label={`Collections: ${collectionParts.join(", ")}`}
          fate={losingFate(losing)}
          danger={losing.length > 0}
        >
          <ul className="space-y-1">
            {collections.added.map((c) => (
              <CollectionLine key={`a:${c.name}`} text={`+ ${quoted(c.name)}`} collection={c} goes={false} staysNote="added" />
            ))}
            {collections.renamed.map((c) => (
              <CollectionLine key={`r:${c.id ?? c.name}`} text={`${quoted(c.nameHere ?? c.name)} → ${quoted(c.name)}`} collection={c} goes={false} />
            ))}
            {collections.removed.map((c) => (
              <CollectionLine key={`x:${c.id ?? c.name}`} text={`− ${quoted(c.name)}`} collection={c} goes={collectionGoes(c, outcome)} staysNote="stays: documents saved here are in it" />
            ))}
          </ul>
        </Row>
      )}
    </Section>
  );
};

/** The collections row's fate: which Agent Profiles lose a collection the file removes, or that they keep theirs. */
function losingFate(losing: readonly KnowledgeGraphUpdateCollection[]): string {
  const profiles = new Map(losing.flatMap((c) => c.profiles.map((p) => [p.id, p.name] as const)));
  if (profiles.size === 0) return "Agent Profiles keep theirs";
  if (profiles.size === 1) return `Agent Profile ${quoted([...profiles.values()][0]!)} loses one`;
  return `${fmt(profiles.size)} Agent Profiles lose one`;
}

const LocalChanges: React.FC<{ preview: KnowledgeGraphUpdatePreview; outcome: KnowledgeGraphUpdateOutcome; mirror: boolean }> = ({ preview, outcome, mirror }) => {
  const { own, edited, deleted, collections } = preview.localChanges;
  const empty = own.count + edited.count + deleted.count + collections.length === 0;
  const collectionsGo = collections.some((c) => collectionGoes(c, outcome));
  return (
    <Section title={preview.exact ? "What changed here since the last update" : "What is only here"}>
      {empty && <p className="px-2 py-1 text-ui text-neutral-500">Nothing.</p>}
      {own.count > 0 && (
        <Row
          label={preview.exact ? `${plural(own.count, "document", "documents")} saved here` : `${plural(own.count, "document", "documents")} only here`}
          fate={mirror ? "deleted" : "stay · linked again"}
          danger={mirror}
        >
          <Titles list={own} />
        </Row>
      )}
      {edited.count > 0 && (
        <Row label={`${fmt(edited.count)} of the file’s documents edited here`} fate="the file’s version wins" danger>
          <Titles list={edited} render={(doc) => <ChangedDoc doc={doc} note="the edit made here is lost" />} />
        </Row>
      )}
      {deleted.count > 0 && (
        <Row label={`${fmt(deleted.count)} of the file’s documents deleted here`} fate="comes back">
          <Titles list={deleted} />
        </Row>
      )}
      {collections.length > 0 && (
        <Row label={`${plural(collections.length, "collection", "collections")} created here`} fate={collectionsGo ? "deleted" : "stay"} danger={collectionsGo}>
          <ul className="space-y-1">
            {collections.map((c) => (
              <CollectionLine key={c.id ?? c.name} text={quoted(c.name)} collection={c} goes={collectionGoes(c, outcome)} />
            ))}
          </ul>
        </Row>
      )}
    </Section>
  );
};
