// Create or edit a knowledge graph (multiple graphs spec, "Knowledge tab"): its
// name, one-line description, the subject its entries are indexed for, and the
// switch "Visible to chats without a profile" — and delete one after a
// confirmation that names what goes with it and says it cannot be undone.

import React, { useEffect, useId, useState } from "react";
import { Loader2, Trash2 } from "lucide-react";
import {
  KNOWLEDGE_GRAPH_DESCRIPTION_MAX,
  KNOWLEDGE_GRAPH_NAME_MAX,
  KNOWLEDGE_GRAPH_SUBJECT_MAX,
  knowledgeGraphHasNoSubject,
  type KnowledgeGraphView,
  type UpdateKnowledgeGraphRequest
} from "@orquester/api";

import { Button, Input, Modal, ModalCloseButton, Switch } from "../ui";
// Directly, not through `../ui`: that index and confirm-dialog import each other, which a lazy chunk cannot split.
import { ConfirmDialog } from "../ui/confirm-dialog";
import { createKnowledgeGraph, deleteKnowledgeGraph, updateKnowledgeGraph, type KnowledgeGraphsApi } from "../../lib/knowledge/store";
import { ErrorLine } from "./parts";
import { deleteGraphMessage, graphFormError, knowledgeErrorText, type GraphForm } from "./knowledge.logic";

export interface KnowledgeGraphDialogProps {
  /** The whole client (the graph routes), not a graph's facade. */
  api: KnowledgeGraphsApi | null;
  open: boolean;
  /** The graph to edit; null creates one. */
  graph: KnowledgeGraphView | null;
  graphs: readonly KnowledgeGraphView[];
  onClose: () => void;
}

const EMPTY: GraphForm = { name: "", description: "", subject: "", globalChats: false };

export const KnowledgeGraphDialog: React.FC<KnowledgeGraphDialogProps> = ({ api, open, graph, graphs, onClose }) => {
  const id = useId();
  const [form, setForm] = useState<GraphForm>(EMPTY);
  const [touched, setTouched] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);

  useEffect(() => {
    if (!open) return;
    setForm(graph ? { name: graph.name, description: graph.description, subject: graph.subject, globalChats: graph.globalChats } : EMPTY);
    setTouched(false);
    setBusy(false);
    setError(null);
    setConfirmDelete(false);
    // The form starts over each time the dialog opens, not when the list refetches.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, graph?.id]);

  const invalid = graphFormError(form, graphs, graph?.id ?? null);
  // A graph indexed with the original prompts (the root graph, and an imported graph that was
  // built with them) has no subject to set.
  const hasSubject = !(graph && knowledgeGraphHasNoSubject(graph));

  const submit = async () => {
    setTouched(true);
    if (invalid || !api) return;
    setBusy(true);
    setError(null);
    const name = form.name.trim();
    const description = form.description.trim();
    const subject = form.subject.trim();
    try {
      if (graph) {
        const patch: UpdateKnowledgeGraphRequest = {};
        if (name !== graph.name) patch.name = name;
        if (description !== graph.description) patch.description = description;
        if (hasSubject && subject !== graph.subject) patch.subject = subject;
        if (form.globalChats !== graph.globalChats) patch.globalChats = form.globalChats;
        if (Object.keys(patch).length > 0) await updateKnowledgeGraph(api, graph.id, patch);
      } else {
        await createKnowledgeGraph(api, { name, description, subject, globalChats: form.globalChats });
      }
      onClose();
    } catch (err) {
      setError(knowledgeErrorText(err));
      setBusy(false);
    }
  };

  const remove = async () => {
    if (!api || !graph) return;
    setConfirmDelete(false);
    setBusy(true);
    setError(null);
    try {
      await deleteKnowledgeGraph(api, graph.id);
      onClose();
    } catch (err) {
      setError(knowledgeErrorText(err));
      setBusy(false);
    }
  };

  const title = graph ? "Edit graph" : "New graph";
  return (
    <>
      <Modal open={open && !confirmDelete} onClose={onClose} className="max-w-md">
        <form
          aria-label={title}
          // Scrolls inside the dialog where the screen is short (the dialog clips what overflows it).
          className="w-full space-y-4 overflow-y-auto overscroll-contain p-5 short:space-y-3 short:p-4"
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          <div className="flex items-center justify-between gap-3">
            <h2 className="min-w-0 truncate text-sm font-medium text-neutral-100">{title}</h2>
            <ModalCloseButton onClose={onClose} />
          </div>
          {!graph && (
            <p className="text-xs leading-relaxed text-neutral-500">
              A graph is a knowledge base of its own: its entries, collections, concepts and insights never mix with another graph's.
            </p>
          )}
          <div className="space-y-1.5">
            <label htmlFor={`${id}-name`} className="block text-xs font-medium text-neutral-300">
              Name
            </label>
            <Input
              id={`${id}-name`}
              autoFocus
              maxLength={KNOWLEDGE_GRAPH_NAME_MAX}
              placeholder="Legal"
              value={form.name}
              onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))}
            />
          </div>
          <div className="space-y-1.5">
            <label htmlFor={`${id}-description`} className="block text-xs font-medium text-neutral-300">
              Description
            </label>
            <Input
              id={`${id}-description`}
              maxLength={KNOWLEDGE_GRAPH_DESCRIPTION_MAX}
              placeholder="What this graph is for, in one line"
              value={form.description}
              onChange={(e) => setForm((f) => ({ ...f, description: e.target.value }))}
            />
          </div>
          {hasSubject && (
            <div className="space-y-1.5">
              <label htmlFor={`${id}-subject`} className="block text-xs font-medium text-neutral-300">
                Subject
              </label>
              <textarea
                id={`${id}-subject`}
                rows={3}
                maxLength={KNOWLEDGE_GRAPH_SUBJECT_MAX}
                placeholder="Legal documents of my company: contracts, bylaws, powers of attorney. Parties, obligations, dates, amounts, governing law."
                value={form.subject}
                onChange={(e) => setForm((f) => ({ ...f, subject: e.target.value }))}
                className="w-full resize-y rounded-md border border-neutral-700 bg-neutral-900 px-2.5 py-2 text-[13px] leading-relaxed text-neutral-100 transition-colors placeholder:text-neutral-500 hover:border-neutral-600 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 max-sm:text-base"
              />
              <p className="text-[11px] leading-relaxed text-neutral-500">
                What the material is and what is worth modelling in it. Its entries are indexed for this subject.
                {graph ? " A change applies to entries linked from now on; Rebuild graph in Settings → Plugins applies it to all." : ""} {form.subject.trim().length}/
                {KNOWLEDGE_GRAPH_SUBJECT_MAX}
              </p>
            </div>
          )}
          <div className="flex items-start gap-3">
            <Switch checked={form.globalChats} onChange={(globalChats) => setForm((f) => ({ ...f, globalChats }))} label="Visible to chats without a profile" />
            <div className="min-w-0 space-y-0.5">
              <p className="text-xs font-medium text-neutral-300">Visible to chats without a profile</p>
              <p className="text-[11px] leading-relaxed text-neutral-500">
                {form.globalChats
                  ? "Every chat without an Agent Profile searches it, and any chat may save into it."
                  : "Private: only chats whose Agent Profile selects this graph know it exists."}
              </p>
            </div>
          </div>
          {touched && invalid && <ErrorLine>{invalid}</ErrorLine>}
          {error && <ErrorLine>{error}</ErrorLine>}
          <div className="flex flex-wrap items-center gap-2 pt-1">
            {graph && (
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="text-danger hover:text-danger"
                disabled={busy || graphs.length <= 1}
                title={graphs.length <= 1 ? "The last graph cannot be deleted." : undefined}
                onClick={() => setConfirmDelete(true)}
              >
                <Trash2 size={12} /> Delete graph
              </Button>
            )}
            {/* The disabled button's reason, where no tooltip can be hovered. */}
            {graph && graphs.length <= 1 && <span className="text-[11px] text-neutral-500 can-hover:hidden">The last graph cannot be deleted.</span>}
            <span className="flex-1" />
            <Button type="button" size="sm" variant="ghost" onClick={onClose} disabled={busy}>
              Cancel
            </Button>
            <Button type="submit" size="sm" disabled={busy || !api}>
              {busy && <Loader2 size={12} className="motion-safe:animate-spin" />} {graph ? "Save" : "Create"}
            </Button>
          </div>
        </form>
      </Modal>
      {graph && (
        <ConfirmDialog
          open={open && confirmDelete}
          title="Delete graph?"
          message={deleteGraphMessage(graph)}
          confirmLabel="Delete graph"
          // Deleting a graph cannot be undone: its name is typed to confirm.
          confirmText={graph.name}
          onConfirm={() => void remove()}
          onCancel={() => setConfirmDelete(false)}
        />
      )}
    </>
  );
};
