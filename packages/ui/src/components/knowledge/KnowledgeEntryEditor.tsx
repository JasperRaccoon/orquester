// Editing one entry: its text, metadata and collections, saved with one PATCH
// of the fields that changed. Nothing is applied before the daemon answers;
// the panel then reads the entry again.

import React, { useEffect, useId, useRef, useState } from "react";
import { Loader2 } from "lucide-react";
import type { KnowledgeCollectionView, KnowledgeEntry } from "@orquester/api";

import { Button, Input } from "../ui";
import { Textarea } from "../ui/input";
import { Field, FieldError, FIELD_LABEL, Hint, TOUCH_FIELD } from "../right-rail/form";
import { updateKnowledgeEntry, type KnowledgeApi } from "../../lib/knowledge/store";
import { CollectionChip, PHONE_CHIP } from "./parts";
import {
  KNOWLEDGE_KIND_SUGGESTIONS,
  entryFormOf,
  entryFormPatch,
  knowledgeErrorText,
  patchNeedsLinking,
  type EntryForm
} from "./knowledge.logic";

export const KnowledgeEntryEditor: React.FC<{
  api: KnowledgeApi | null;
  entry: KnowledgeEntry;
  collections: readonly KnowledgeCollectionView[];
  onDone: () => void;
}> = ({ api, entry, collections, onDone }) => {
  // The entry as the form opened with it: the panel may read a newer one meanwhile, whose changes a save must not undo.
  const [original] = useState(entry);
  const [form, setForm] = useState<EntryForm>(() => entryFormOf(original));
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** False once left: a save finishing then must not close the editor opened next. */
  const shown = useRef(false);
  useEffect(() => {
    shown.current = true;
    return () => {
      shown.current = false;
    };
  }, []);
  const id = useId();
  const set = <K extends keyof EntryForm>(key: K, value: EntryForm[K]) => setForm((f) => ({ ...f, [key]: value }));
  const toggle = (collectionId: string) =>
    set("collections", form.collections.includes(collectionId) ? form.collections.filter((c) => c !== collectionId) : [...form.collections, collectionId]);

  const result = entryFormPatch(original, form);
  const patch = "patch" in result ? result.patch : null;
  const changed = patch !== null && Object.keys(patch).length > 0;

  const save = async () => {
    if (!api || !patch || !changed) return;
    setSaving(true);
    setError(null);
    try {
      await updateKnowledgeEntry(api, entry.id, patch);
      if (shown.current) onDone();
    } catch (err) {
      setError(knowledgeErrorText(err));
      setSaving(false);
    }
  };

  return (
    <form
      aria-label="Edit entry"
      className="space-y-4"
      onSubmit={(event) => {
        event.preventDefault();
        void save();
      }}
    >
      <Field label="Title" id={`${id}-title`}>
        <Input className={TOUCH_FIELD} id={`${id}-title`} value={form.title} onChange={(e) => set("title", e.target.value)} />
      </Field>
      <Field label="Text" note="kept as written" id={`${id}-body`}>
        <Textarea
          id={`${id}-body`}
          value={form.body}
          onChange={(e) => set("body", e.target.value)}
          rows={14}
          className="px-3 py-2.5 text-sm leading-relaxed coarse:text-base"
        />
      </Field>
      <div className="grid grid-cols-2 gap-x-3 gap-y-4 [@container(width>=36rem)]:grid-cols-4">
        <Field label="Kind" id={`${id}-kind`}>
          <Input className={TOUCH_FIELD} id={`${id}-kind`} list={`${id}-kinds`} value={form.kind} onChange={(e) => set("kind", e.target.value)} />
          <datalist id={`${id}-kinds`}>
            {KNOWLEDGE_KIND_SUGGESTIONS.map((k) => (
              <option key={k} value={k} />
            ))}
          </datalist>
        </Field>
        <Field label="Posted" id={`${id}-posted`}>
          <Input className={TOUCH_FIELD} id={`${id}-posted`} placeholder="YYYY-MM-DD" value={form.postedAt} onChange={(e) => set("postedAt", e.target.value)} />
        </Field>
        <Field label="Author" id={`${id}-author`}>
          <Input className={TOUCH_FIELD} id={`${id}-author`} value={form.author} onChange={(e) => set("author", e.target.value)} />
        </Field>
        <Field label="Handle" id={`${id}-handle`}>
          <Input className={TOUCH_FIELD} id={`${id}-handle`} placeholder="@handle" value={form.handle} onChange={(e) => set("handle", e.target.value)} />
        </Field>
      </div>
      <Field label="URL" id={`${id}-url`}>
        <Input className={TOUCH_FIELD} id={`${id}-url`} placeholder="https://" value={form.url} onChange={(e) => set("url", e.target.value)} />
      </Field>
      <fieldset className="space-y-1.5">
        <legend className={FIELD_LABEL}>Collections</legend>
        {collections.length === 0 ? (
          <p className="text-ui text-neutral-500">No collections yet.</p>
        ) : (
          <div className="-ml-2 flex flex-wrap gap-1">
            {collections.map((c) => (
              <CollectionChip key={c.id} name={c.name} color={c.color} active={form.collections.includes(c.id)} onClick={() => toggle(c.id)} className={PHONE_CHIP} />
            ))}
          </div>
        )}
        {form.collections.length === 0 && <Hint>With none it is Unfiled: only Global chats see it.</Hint>}
      </fieldset>

      {"error" in result && <FieldError announce>{result.error}</FieldError>}
      {error && <FieldError announce>{error}</FieldError>}
      {patch && changed && patchNeedsLinking(patch) && (
        <Hint>Saving re-links this entry in the background.</Hint>
      )}
      <div className="flex flex-wrap justify-end gap-2 pt-1">
        <Button type="button" variant="ghost" onClick={onDone} disabled={saving}>
          Cancel
        </Button>
        <Button type="submit" disabled={!changed || saving || !api}>
          {saving && <Loader2 size={13} className="motion-safe:animate-spin" />} Save
        </Button>
      </div>
    </form>
  );
};
