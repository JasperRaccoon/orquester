// Create or edit a knowledge graph: its name, one-line description, the subject
// its entries are indexed for, and the switch "Visible to chats without a
// profile" — and delete one after a confirmation that names what goes with it
// and says it cannot be undone.

import React, { useEffect, useId, useRef, useState } from "react";
import { Loader2, Trash2 } from "lucide-react";
import {
  KNOWLEDGE_GRAPH_DESCRIPTION_MAX,
  KNOWLEDGE_GRAPH_NAME_MAX,
  KNOWLEDGE_GRAPH_SUBJECT_MAX,
  knowledgeGraphHasNoSubject,
  type KnowledgeGraphView,
  type UpdateKnowledgeGraphRequest
} from "@orquester/api";

import { Button, Input, Modal, ModalCloseButton, Textarea } from "../ui";
// Directly, not through `../ui`: that index and confirm-dialog import each other, which a lazy chunk cannot split.
import { ConfirmDialog } from "../ui/confirm-dialog";
import { createKnowledgeGraph, deleteKnowledgeGraph, updateKnowledgeGraph, type KnowledgeGraphsApi } from "../../lib/knowledge/store";
import { describedBy, Field, FieldCount, FieldError, SwitchRow } from "../right-rail/form";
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
  const nameRef = useRef<HTMLInputElement>(null);
  const [form, setForm] = useState<GraphForm>(EMPTY);
  const [touched, setTouched] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  /** Bumped per opening: a request an earlier one sent neither closes nor marks this one. */
  const opening = useRef(0);

  useEffect(() => {
    if (!open) return;
    opening.current += 1;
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

  // Said once Save was pressed, at the field it is about (its other fields cannot go over their limits).
  const nameError = touched && invalid ? invalid : undefined;

  const submit = async () => {
    setTouched(true);
    if (invalid) nameRef.current?.focus();
    if (invalid || !api) return;
    const mine = opening.current;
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
      if (opening.current === mine) onClose();
    } catch (err) {
      if (opening.current !== mine) return;
      setError(knowledgeErrorText(err));
      setBusy(false);
    }
  };

  const remove = async () => {
    if (!api || !graph) return;
    setConfirmDelete(false);
    const mine = opening.current;
    setBusy(true);
    setError(null);
    try {
      await deleteKnowledgeGraph(api, graph.id);
      if (opening.current === mine) onClose();
    } catch (err) {
      if (opening.current !== mine) return;
      setError(knowledgeErrorText(err));
      setBusy(false);
    }
  };

  const title = graph ? "Edit graph" : "New graph";
  const subjectHint = graph
    ? "What the material is and what to model in it. A change applies to entries linked from now on; Rebuild graph (Settings → Plugins) applies it to all."
    : "What the material is and what to model in it: entries are indexed for this subject.";
  return (
    <>
      <Modal open={open && !confirmDelete} onClose={onClose} className="max-w-md">
        <form
          aria-label={title}
          // Scrolls inside the dialog where the screen is short (the dialog clips what overflows it).
          className="w-full space-y-5 overflow-y-auto overscroll-contain p-5 short:space-y-3 short:p-4"
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          <div className="flex items-center justify-between gap-3">
            <h2 className="min-w-0 truncate text-read font-semibold text-neutral-50">{title}</h2>
            <ModalCloseButton onClose={onClose} />
          </div>
          {!graph && (
            <p className="!mt-1.5 text-pretty text-ui text-neutral-400">
              A knowledge base of its own: its entries, collections and insights never mix with another graph's.
            </p>
          )}
          <Field id={`${id}-name`} label="Name" error={nameError}>
            <Input
              id={`${id}-name`}
              ref={nameRef}
              autoFocus
              aria-invalid={nameError !== undefined || undefined}
              aria-describedby={describedBy(`${id}-name`, nameError)}
              className="coarse:text-base"
              maxLength={KNOWLEDGE_GRAPH_NAME_MAX}
              placeholder="Legal"
              value={form.name}
              onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))}
            />
          </Field>
          <Field
            id={`${id}-description`}
            label="Description"
            optional
            aside={<FieldCount length={form.description.trim().length} max={KNOWLEDGE_GRAPH_DESCRIPTION_MAX} />}
          >
            <Input
              id={`${id}-description`}
              className="coarse:text-base"
              maxLength={KNOWLEDGE_GRAPH_DESCRIPTION_MAX}
              placeholder="What this graph is for, in one line"
              value={form.description}
              onChange={(e) => setForm((f) => ({ ...f, description: e.target.value }))}
            />
          </Field>
          {hasSubject && (
            <Field
              id={`${id}-subject`}
              label="Subject"
              optional
              aside={<FieldCount length={form.subject.trim().length} max={KNOWLEDGE_GRAPH_SUBJECT_MAX} />}
              hint={subjectHint}
            >
              <Textarea
                id={`${id}-subject`}
                rows={3}
                maxLength={KNOWLEDGE_GRAPH_SUBJECT_MAX}
                placeholder="Contracts, bylaws and powers of attorney: parties, obligations, dates, amounts."
                aria-describedby={describedBy(`${id}-subject`, undefined, subjectHint)}
                value={form.subject}
                onChange={(e) => setForm((f) => ({ ...f, subject: e.target.value }))}
                className="leading-relaxed coarse:text-base"
              />
            </Field>
          )}
          <SwitchRow
            label="Visible to chats without a profile"
            help={
              form.globalChats
                ? "Every chat without an Agent Profile searches it, and any chat may save into it."
                : "Private: only chats whose Agent Profile selects this graph know it exists."
            }
            checked={form.globalChats}
            onChange={(globalChats) => setForm((f) => ({ ...f, globalChats }))}
          />
          {error && <FieldError announce>{error}</FieldError>}
          <div className="flex flex-wrap items-center gap-2 pt-1">
            {graph && (
              <Button
                type="button"
                variant="ghost"
                className="-ml-3 text-danger can-hover:hover:bg-danger-500/10 can-hover:hover:text-danger"
                disabled={busy || graphs.length <= 1}
                title={graphs.length <= 1 ? "The last graph cannot be deleted." : undefined}
                onClick={() => setConfirmDelete(true)}
              >
                <Trash2 size={14} /> Delete graph
              </Button>
            )}
            {/* The disabled button's reason, where no tooltip can be hovered. */}
            {graph && graphs.length <= 1 && <span className="text-xs text-neutral-500 can-hover:hidden">The last graph cannot be deleted.</span>}
            <span className="flex-1" />
            <Button type="button" variant="ghost" onClick={onClose} disabled={busy}>
              Cancel
            </Button>
            <Button type="submit" disabled={busy || !api}>
              {busy && <Loader2 size={14} className="motion-safe:animate-spin" />} {graph ? "Save" : "Create"}
            </Button>
          </div>
        </form>
      </Modal>
      {graph && (
        <ConfirmDialog
          open={open && confirmDelete}
          title={`Delete the graph “${graph.name}”?`}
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
