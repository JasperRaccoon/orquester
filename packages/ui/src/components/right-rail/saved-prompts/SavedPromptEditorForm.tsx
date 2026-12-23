/**
 * The saved-prompt editor's form: the title, the prompt itself with its
 * variables under it (each inserts `{name}` at the caret, and those the body
 * uses are lit), then how it is found: description, scope, tags, pinned.
 *
 * Presentational — `SavedPromptEditor` owns the draft and the save and wraps
 * this in the modal — so a static render check draws it from plain props.
 */

import React, { useId, useMemo, useRef } from "react";
import { Loader2 } from "lucide-react";

import {
  PROMPT_VARIABLES,
  promptVariablesUsed,
  SAVED_PROMPT_BODY_MAX,
  SAVED_PROMPT_DESCRIPTION_MAX,
  SAVED_PROMPT_TITLE_MAX,
  type PromptVariableName
} from "@orquester/api";

import { cn } from "../../../lib/cn";
import { KEYBOARD_SURFACE_PROPS } from "../../../lib/keyboard-surfaces";
import { Kbd } from "../../agent-chat/primitives/Kbd";
import { Button } from "../../ui/button";
import { Input } from "../../ui/input";
import { ModalCloseButton } from "../../ui/modal";
import { Field, FieldCount, FieldError, FIELD_LABEL, SwitchRow, TOUCH_FIELD } from "../form";
import { RailSegmented, type RailSegmentOption } from "../primitives";
import {
  insertAtSelection,
  normalizeDescription,
  validateSavedPromptDraft,
  type SavedPromptDraft,
  type SavedPromptEditorScope
} from "./editor.logic";
import { useIsomorphicLayoutEffect } from "./layout-effect";

interface SavedPromptEditorFormProps {
  mode: "create" | "edit";
  draft: SavedPromptDraft;
  onChange: (patch: Partial<SavedPromptDraft>) => void;
  /** "This project" can be chosen. */
  projectScopeAvailable: boolean;
  saving: boolean;
  /** The daemon refused the save. */
  error: string | null;
  onSave: () => void;
  onCancel: () => void;
}

const BODY_PLACEHOLDER = "Review the uncommitted changes on {branch} for bugs and missing tests.\n\n{diff}";
const VARIABLES_HINT = "Filled in when you insert or send. Write {{name}} to keep {name} as text.";

export const SavedPromptEditorForm: React.FC<SavedPromptEditorFormProps> = (props) => {
  const { draft, onChange } = props;
  const ids = useId();
  const bodyRef = useRef<HTMLTextAreaElement>(null);
  // Where the caret goes once the body a chip changed has rendered.
  const pendingCaret = useRef<number | null>(null);
  // A body never focused has no caret the user chose: a chip appends there.
  const bodyFocused = useRef(false);
  const validation = validateSavedPromptDraft(draft);
  const used = useMemo(() => promptVariablesUsed(draft.body), [draft.body]);

  // Before paint: the caret never shows at the end of the new text first.
  useIsomorphicLayoutEffect(() => {
    const caret = pendingCaret.current;
    pendingCaret.current = null;
    const textarea = bodyRef.current;
    if (caret === null || textarea === null) return;
    textarea.focus();
    textarea.setSelectionRange(caret, caret);
  }, [draft.body]);

  const insertVariable = (name: PromptVariableName) => {
    const textarea = bodyFocused.current ? bodyRef.current : null;
    const start = textarea?.selectionStart ?? draft.body.length;
    const end = textarea?.selectionEnd ?? draft.body.length;
    const next = insertAtSelection(draft.body, start, end, `{${name}}`);
    pendingCaret.current = next.caret;
    onChange({ body: next.text });
  };

  const canSave = validation.valid && !props.saving;
  const scopeOptions: RailSegmentOption<SavedPromptEditorScope>[] = [
    { id: "global", label: "Global", title: "Available in every project" },
    {
      id: "project",
      label: "This project",
      title: props.projectScopeAvailable
        ? "Shared with checkouts of the same Git repository; otherwise only this folder"
        : "Open a project to save a prompt to it",
      disabled: !props.projectScopeAvailable
    }
  ];
  const missingHint =
    validation.missing.length === 0
      ? undefined
      : validation.missing.length === 2
        ? "Give the prompt a title and a body"
        : validation.missing[0] === "title"
          ? "Give the prompt a title"
          : "Give the prompt a body";

  return (
    <div
      // The chat's chords stand down for keys typed in here (`lib/keyboard-surfaces.ts`):
      // a Ctrl+/ in the body must not open the chat's model menu behind the modal.
      {...KEYBOARD_SURFACE_PROPS}
      className="flex min-h-0 w-full flex-col"
      onKeyDown={(event) => {
        if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
          event.preventDefault();
          if (canSave) props.onSave();
        }
      }}
    >
      <div className="flex h-14 shrink-0 items-center justify-between pl-5 pr-4 short:h-11">
        <h2 className="text-read font-semibold text-neutral-50">{props.mode === "create" ? "New prompt" : "Edit prompt"}</h2>
        <ModalCloseButton onClose={props.onCancel} />
      </div>

      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto overscroll-contain px-5 pb-5">
        <Field
          id={`${ids}-title`}
          label="Title"
          aside={<FieldCount length={draft.title.trim().length} max={SAVED_PROMPT_TITLE_MAX} />}
          error={validation.errors.title}
        >
          <Input
            id={`${ids}-title`}
            autoFocus
            className={cn("h-9 text-sm", TOUCH_FIELD)}
            value={draft.title}
            placeholder="Review current changes"
            aria-invalid={validation.errors.title !== undefined || undefined}
            onChange={(event) => onChange({ title: event.target.value })}
          />
        </Field>

        <Field
          id={`${ids}-body`}
          label="Prompt"
          aside={<FieldCount length={draft.body.length} max={SAVED_PROMPT_BODY_MAX} />}
          error={validation.errors.body}
        >
          {/* One field: the text, and what it can fill in along its bottom edge. */}
          <div
            className={cn(
              "overflow-hidden rounded-lg border border-neutral-700/80 bg-neutral-950/40 transition-[border-color,box-shadow] duration-150",
              "can-hover:hover:border-neutral-600 focus-within:!border-accent focus-within:ring-[3px] focus-within:ring-accent-solid/25",
              validation.errors.body !== undefined && "border-danger-500/70"
            )}
          >
            <textarea
              ref={bodyRef}
              id={`${ids}-body`}
              rows={10}
              spellCheck
              value={draft.body}
              placeholder={BODY_PLACEHOLDER}
              onFocus={() => {
                bodyFocused.current = true;
              }}
              onChange={(event) => onChange({ body: event.target.value })}
              className={cn(
                "block w-full resize-y bg-transparent px-3 py-2.5 coarse:resize-none",
                // 16px on touch screens (iOS zooms into smaller fields); shorter
                // on a landscape phone, where ten rows would hide the rest.
                "text-sm leading-6 text-neutral-100 placeholder:text-neutral-500 coarse:text-base short:h-28",
                "focus:outline-none"
              )}
            />
            <div className="space-y-1.5 px-2 pb-2">
              <div role="group" aria-label="Variables" className="flex flex-wrap gap-1 coarse:gap-1.5">
                {PROMPT_VARIABLES.map((spec) => {
                  const inUse = used.includes(spec.name);
                  return (
                    <button
                      key={spec.name}
                      type="button"
                      title={inUse ? `${spec.description} (in use)` : spec.description}
                      // Keep the caret where it is: the chip inserts there.
                      onMouseDown={(event) => event.preventDefault()}
                      onClick={() => insertVariable(spec.name)}
                      className={cn(
                        "h-6 rounded px-1.5 font-mono text-micro transition-colors duration-150 coarse:h-9 coarse:px-2.5 coarse:text-xs",
                        "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
                        inUse
                          ? "bg-neutral-700/70 text-neutral-50 can-hover:hover:bg-neutral-700"
                          : "bg-neutral-800/60 text-neutral-400 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100"
                      )}
                    >
                      {`{${spec.name}}`}
                    </button>
                  );
                })}
              </div>
              <p className="px-1 text-micro text-neutral-500">{VARIABLES_HINT}</p>
            </div>
          </div>
        </Field>

        <Field
          id={`${ids}-description`}
          label="Description"
          optional
          aside={<FieldCount length={normalizeDescription(draft.description).length} max={SAVED_PROMPT_DESCRIPTION_MAX} />}
          error={validation.errors.description}
        >
          <Input
            id={`${ids}-description`}
            className={TOUCH_FIELD}
            value={draft.description}
            placeholder="One line under the title"
            aria-invalid={validation.errors.description !== undefined || undefined}
            onChange={(event) => onChange({ description: event.target.value })}
          />
        </Field>

        <div className="grid items-start gap-4 sm:grid-cols-2">
          <div className="space-y-1.5">
            <p className={FIELD_LABEL}>Available in</p>
            <RailSegmented
              label="Scope"
              options={scopeOptions}
              value={draft.scope}
              onChange={(scope) => onChange({ scope })}
            />
          </div>
          <Field id={`${ids}-tags`} label="Tags" optional error={validation.errors.tags}>
            <Input
              id={`${ids}-tags`}
              className={TOUCH_FIELD}
              value={draft.tagsText}
              placeholder="review, testing"
              aria-invalid={validation.errors.tags !== undefined || undefined}
              onChange={(event) => onChange({ tagsText: event.target.value })}
            />
          </Field>
        </div>

        <SwitchRow label="Pinned" help="Listed first, in every list of prompts." checked={draft.pinned} onChange={(pinned) => onChange({ pinned })} />
      </div>

      <div className="flex shrink-0 flex-wrap items-center justify-end gap-2 border-t border-neutral-800 px-5 py-3 short:py-2">
        {props.error !== null ? (
          <FieldError announce className="min-w-0 basis-full">
            {props.error}
          </FieldError>
        ) : null}
        <span className="mr-auto hidden items-center gap-1.5 text-micro text-neutral-500 sm:inline-flex coarse:!hidden">
          <Kbd combo="mod+enter" /> to save
        </span>
        {/* Never disabled: closing mid-save is allowed — the save still lands. */}
        <Button type="button" variant="ghost" onClick={props.onCancel}>
          Cancel
        </Button>
        <Button
          type="button"
          disabled={!canSave}
          title={missingHint}
          onClick={props.onSave}
          className="disabled:pointer-events-auto disabled:cursor-not-allowed"
        >
          {props.saving ? (
            <>
              <Loader2 size={13} aria-hidden className="animate-spin motion-reduce:animate-none" /> Saving…
            </>
          ) : (
            "Save"
          )}
        </Button>
      </div>
    </div>
  );
};
