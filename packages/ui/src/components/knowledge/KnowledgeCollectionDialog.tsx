// Create or edit a collection (name, one-line description, colour), and delete
// one after a confirmation that says what happens to its entries.

import React, { useEffect, useId, useRef, useState } from "react";
import { Loader2, Trash2 } from "lucide-react";
import {
  KNOWLEDGE_COLLECTION_DESCRIPTION_MAX,
  KNOWLEDGE_COLLECTION_NAME_MAX,
  KNOWLEDGE_COLORS,
  type KnowledgeCollectionView
} from "@orquester/api";

import { Button, Input, Modal, ModalCloseButton } from "../ui";
// Directly, not through `../ui`: that index and confirm-dialog import each other, which a lazy chunk cannot split.
import { ConfirmDialog } from "../ui/confirm-dialog";
import { cn } from "../../lib/cn";
import {
  createKnowledgeCollection,
  deleteKnowledgeCollection,
  updateKnowledgeCollection,
  type KnowledgeApi
} from "../../lib/knowledge/store";
import { describedBy, Field, FieldCount, FieldError, FIELD_LABEL } from "../right-rail/form";
import {
  collectionFormError,
  deleteCollectionMessage,
  knowledgeColorCss,
  knowledgeErrorText,
  nextKnowledgeColor,
  type CollectionForm
} from "./knowledge.logic";

export interface KnowledgeCollectionDialogProps {
  api: KnowledgeApi | null;
  open: boolean;
  /** The collection to edit; null creates one. */
  collection: KnowledgeCollectionView | null;
  collections: readonly KnowledgeCollectionView[];
  onClose: () => void;
  /** A collection was deleted: called before the lists refetch, so a filter naming it falls back first. */
  onDeleted?: (id: string) => void;
}

export const KnowledgeCollectionDialog: React.FC<KnowledgeCollectionDialogProps> = ({ api, open, collection, collections, onClose, onDeleted }) => {
  const id = useId();
  const nameRef = useRef<HTMLInputElement>(null);
  const [form, setForm] = useState<CollectionForm>({ name: "", description: "", color: KNOWLEDGE_COLORS[0]! });
  const [touched, setTouched] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  /** Bumped per opening: a request an earlier one sent neither closes nor marks this one. */
  const opening = useRef(0);

  useEffect(() => {
    if (!open) return;
    opening.current += 1;
    setForm(
      collection
        ? { name: collection.name, description: collection.description, color: collection.color }
        : { name: "", description: "", color: nextKnowledgeColor(collections, KNOWLEDGE_COLORS) }
    );
    setTouched(false);
    setBusy(false);
    setError(null);
    setConfirmDelete(false);
    // The form starts over each time the dialog opens, not when the list refetches.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, collection?.id]);

  const invalid = collectionFormError(form, collections, collection?.id ?? null);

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
    try {
      if (collection) {
        const patch: { name?: string; description?: string; color?: typeof form.color } = {};
        if (name !== collection.name) patch.name = name;
        if (description !== collection.description) patch.description = description;
        if (form.color !== collection.color) patch.color = form.color;
        if (Object.keys(patch).length > 0) await updateKnowledgeCollection(api, collection.id, patch);
      } else {
        await createKnowledgeCollection(api, { name, description, color: form.color });
      }
      if (opening.current === mine) onClose();
    } catch (err) {
      if (opening.current !== mine) return;
      setError(knowledgeErrorText(err));
      setBusy(false);
    }
  };

  const remove = async () => {
    if (!api || !collection) return;
    setConfirmDelete(false);
    const mine = opening.current;
    setBusy(true);
    setError(null);
    try {
      await deleteKnowledgeCollection(api, collection.id, onDeleted);
      if (opening.current === mine) onClose();
    } catch (err) {
      if (opening.current !== mine) return;
      setError(knowledgeErrorText(err));
      setBusy(false);
    }
  };

  return (
    <>
      <Modal open={open && !confirmDelete} onClose={onClose} className="max-w-md">
        <form
          aria-label={collection ? "Edit collection" : "New collection"}
          // Scrolls inside the dialog where the screen is short (the dialog clips what overflows it).
          className="w-full space-y-5 overflow-y-auto overscroll-contain p-5 short:space-y-3 short:p-4"
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          <div className="flex items-center justify-between gap-3">
            <h2 className="min-w-0 truncate text-read font-semibold text-neutral-50">{collection ? "Edit collection" : "New collection"}</h2>
            <ModalCloseButton onClose={onClose} />
          </div>
          <Field id={`${id}-name`} label="Name" error={nameError}>
            <Input
              id={`${id}-name`}
              ref={nameRef}
              autoFocus
              aria-invalid={nameError !== undefined || undefined}
              aria-describedby={describedBy(`${id}-name`, nameError)}
              className="coarse:text-base"
              maxLength={KNOWLEDGE_COLLECTION_NAME_MAX}
              placeholder="SEO"
              value={form.name}
              onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))}
            />
          </Field>
          <Field
            id={`${id}-description`}
            label="Description"
            optional
            hint="Agents read it to choose where an entry belongs."
            aside={<FieldCount length={form.description.trim().length} max={KNOWLEDGE_COLLECTION_DESCRIPTION_MAX} />}
          >
            <Input
              id={`${id}-description`}
              className="coarse:text-base"
              maxLength={KNOWLEDGE_COLLECTION_DESCRIPTION_MAX}
              aria-describedby={`${id}-description-hint`}
              placeholder="What belongs here, in one line"
              value={form.description}
              onChange={(e) => setForm((f) => ({ ...f, description: e.target.value }))}
            />
          </Field>
          <div role="radiogroup" aria-label="Colour" className="flex flex-wrap items-center gap-2.5">
            <span className={cn("mb-0.5 basis-full", FIELD_LABEL)}>Colour</span>
            {KNOWLEDGE_COLORS.map((color, i) => (
              <button
                key={color}
                type="button"
                role="radio"
                aria-checked={form.color === color}
                aria-label={`Colour ${i + 1}`}
                onClick={() => setForm((f) => ({ ...f, color }))}
                className={cn(
                  "h-6 w-6 rounded-full ring-offset-2 ring-offset-neutral-900 transition-[box-shadow,transform] duration-150 active:scale-90 motion-reduce:active:scale-100 coarse:h-9 coarse:w-9",
                  "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
                  form.color === color ? "ring-2 ring-neutral-100" : "can-hover:hover:ring-2 can-hover:hover:ring-neutral-700"
                )}
                style={{ backgroundColor: knowledgeColorCss(color) }}
              />
            ))}
          </div>
          {error && <FieldError announce>{error}</FieldError>}
          <div className="flex flex-wrap items-center gap-2 pt-1">
            {collection && (
              <Button type="button" variant="ghost" className="-ml-3 text-danger can-hover:hover:bg-danger-500/10 can-hover:hover:text-danger" disabled={busy} onClick={() => setConfirmDelete(true)}>
                <Trash2 size={14} /> Delete
              </Button>
            )}
            <span className="flex-1" />
            <Button type="button" variant="ghost" onClick={onClose} disabled={busy}>
              Cancel
            </Button>
            <Button type="submit" disabled={busy || !api}>
              {busy && <Loader2 size={14} className="motion-safe:animate-spin" />} {collection ? "Save" : "Create"}
            </Button>
          </div>
        </form>
      </Modal>
      {collection && (
        <ConfirmDialog
          open={open && confirmDelete}
          title={`Delete the collection “${collection.name}”?`}
          message={deleteCollectionMessage(collection)}
          onConfirm={() => void remove()}
          onCancel={() => setConfirmDelete(false)}
        />
      )}
    </>
  );
};
