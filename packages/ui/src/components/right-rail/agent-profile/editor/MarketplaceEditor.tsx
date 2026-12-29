/**
 * "Add a marketplace": a GitHub `owner/repo`, a git
 * URL or a local path, an optional ref and name. Marketplaces are added and
 * removed, never edited. Rules: `marketplace.logic.ts`.
 */

import React, { useCallback, useId, useState } from "react";

import { useEditorEnv, useEditorWide, useReportDirty, useTouch } from "./env";
import { EditorShell } from "./EditorShell";
import { Field, Segmented, TextInput, describedBy } from "./fields";
import { kindTitle } from "./layout.logic";
import {
  initialMarketplaceForm,
  marketplaceDraftFromForm,
  validateMarketplaceForm,
  type MarketplaceForm,
  type MarketplaceSourceType,
  type MarketplaceValidation
} from "./marketplace.logic";
import { SubmitStatus, useProfileSubmit } from "./use-submit";

export const MarketplaceEditor: React.FC = () => {
  const { agent, api } = useEditorEnv();
  const [initial] = useState(initialMarketplaceForm);
  const [form, setForm] = useState<MarketplaceForm>(initial);
  const [showErrors, setShowErrors] = useState(false);
  const submit = useProfileSubmit();
  const validation = validateMarketplaceForm(form);
  useReportDirty(JSON.stringify(form) !== JSON.stringify(initial));

  const change = useCallback(
    (patch: Partial<MarketplaceForm>) => {
      setForm((current) => ({ ...current, ...patch }));
      submit.clear();
    },
    [submit]
  );

  const save = () => {
    if (!validation.valid) {
      setShowErrors(true);
      return;
    }
    const marketplace = marketplaceDraftFromForm(form);
    void submit.run((onConflict) => api.createAgentProfileItem(agent, { draft: { kind: "marketplace", marketplace }, onConflict }));
  };

  return (
    <EditorShell
      title={kindTitle("create", "marketplace")}
      status={<SubmitStatus state={submit} onResolveConflict={submit.resolveConflict} onDismiss={submit.clear} nameShown keepBoth={false} />}
      primary={{ label: "Add marketplace", busyLabel: "Adding…", busy: submit.busy, onClick: save }}
    >
      <MarketplaceFormView form={form} onChange={change} validation={validation} showErrors={showErrors} nameError={submit.nameError} />
    </EditorShell>
  );
};

const SOURCE_OPTIONS: { value: MarketplaceSourceType; label: string; shortLabel?: string }[] = [
  { value: "github", label: "GitHub" },
  { value: "git", label: "Git URL", shortLabel: "Git" },
  { value: "path", label: "Local path", shortLabel: "Path" }
];

/** Where the marketplace comes from: the one field each source type asks for. */
const SOURCE_FIELDS: Record<
  MarketplaceSourceType,
  { key: "repo" | "url" | "path"; label: string; placeholder: string; hint?: string; inputMode?: "url" }
> = {
  github: {
    key: "repo",
    label: "Repository",
    placeholder: "anthropics/claude-plugins-official",
    hint: "owner/repo, or a github.com URL."
  },
  git: { key: "url", label: "Git URL", placeholder: "https://git.example.com/team/plugins.git", inputMode: "url" },
  path: { key: "path", label: "Folder", placeholder: "~/plugins/my-marketplace", hint: "A path on the server." }
};

const MarketplaceFormView: React.FC<{
  form: MarketplaceForm;
  onChange: (patch: Partial<MarketplaceForm>) => void;
  validation: MarketplaceValidation;
  showErrors: boolean;
  nameError?: string;
}> = ({ form, onChange, validation, showErrors, nameError }) => {
  const ids = useId();
  const touch = useTouch();
  const wide = useEditorWide();
  const errors = showErrors ? validation.errors : {};
  const sourceId = `${ids}-source`;
  const source = SOURCE_FIELDS[form.type];
  const nameMessage = nameError ?? errors.name;

  return (
    <>
      <div className="space-y-1.5">
        <div className="text-xs font-medium text-neutral-300">Source</div>
        <Segmented label="Source" options={SOURCE_OPTIONS} value={form.type} onChange={(type) => onChange({ type })} />
      </div>
      <Field id={sourceId} label={source.label} required error={errors.source} hint={source.hint}>
        <TextInput
          id={sourceId}
          mono
          inputMode={source.inputMode}
          value={form[source.key]}
          placeholder={source.placeholder}
          autoFocus={!touch}
          invalid={Boolean(errors.source)}
          aria-required
          aria-describedby={describedBy(sourceId, errors.source, source.hint)}
          onChange={(event) => onChange({ [source.key]: event.target.value })}
        />
      </Field>
      <div className={wide ? "grid grid-cols-2 gap-4" : "space-y-5"}>
        {form.type !== "path" ? (
          <Field id={`${ids}-ref`} label="Branch, tag or commit" optional error={errors.ref}>
            <TextInput
              id={`${ids}-ref`}
              mono
              value={form.ref}
              placeholder="main"
              invalid={Boolean(errors.ref)}
              aria-describedby={describedBy(`${ids}-ref`, errors.ref)}
              onChange={(event) => onChange({ ref: event.target.value })}
            />
          </Field>
        ) : null}
        <Field id={`${ids}-name`} label="Name" optional error={nameMessage} hint="Empty: the marketplace's own name.">
          <TextInput
            id={`${ids}-name`}
            mono
            value={form.name}
            placeholder="my-plugins"
            invalid={Boolean(nameMessage)}
            aria-describedby={describedBy(`${ids}-name`, nameMessage, true)}
            onChange={(event) => onChange({ name: event.target.value })}
          />
        </Field>
      </div>
    </>
  );
};
