/**
 * A profile's settings (agent profiles spec §4.3): name, icon, description,
 * and per agent "Hide built-in skills" (default on) plus Claude's Workflow
 * tool (default on). The header's gear opens it on a profile; "+ New" opens
 * it empty to create one (`mode: "create"`): a name is enough there, so what
 * its chats leave out is folded under "More options". Rename in the "⋯" menu opens it
 * with the name focused.
 *
 * While the Knowledge Graph plugin is on, a "Knowledge" section ticks the
 * collections this profile's chats may search (`knowledgeCollections`, ids),
 * grouped by graph when the server has several, and the graphs they see whole
 * (`knowledgeGraphs`: every collection, later ones included, and Unfiled).
 * Ids of collections and graphs deleted since are kept as they are (the daemon
 * ignores them, and the contract keeps them): they are not shown, and only
 * leave the list when it would otherwise exceed its cap.
 *
 * Saving sends only what changed (`UpdateSessionProfileRequest`) from the
 * profile as the dialog opened on it — not as it reads now, so a change made
 * elsewhere meanwhile is not undone; a cleared icon is `icon: null`. The daemon's refusal — a taken name, a stale
 * revision — is shown in the dialog, which stays open.
 */

import React, { useEffect, useId, useRef, useState } from "react";
import { Loader2 } from "lucide-react";

import {
  KNOWLEDGE_GRAPH_PLUGIN_ID,
  SESSION_PROFILE_AGENTS,
  SESSION_PROFILE_DEFAULT_SETTINGS,
  SESSION_PROFILE_DESCRIPTION_MAX,
  SESSION_PROFILE_ICON_MAX,
  SESSION_PROFILE_KNOWLEDGE_COLLECTIONS_MAX,
  SESSION_PROFILE_KNOWLEDGE_GRAPHS_MAX,
  SESSION_PROFILE_NAME_MAX,
  type CreateSessionProfileRequest,
  type KnowledgeCollectionView,
  type KnowledgeGraphView,
  type SessionProfileAgentId,
  type SessionProfileDetail,
  type SessionProfileSettings,
  type UpdateSessionProfileRequest
} from "@orquester/api";

import { cn } from "../../../lib/cn";
import { loadKnowledgeCollections, useKnowledgeCollections, useKnowledgeState } from "../../../lib/knowledge/store";
import { knowledgeErrorText } from "../../knowledge/knowledge.logic";
import { isGlobalPluginEnabled } from "../../../lib/plugins-state";
import { agentLabel } from "../../../lib/session-profiles/logic";
import { Button } from "../../ui/button";
import { Modal, ModalCloseButton } from "../../ui/modal";
import { useAppStore } from "../../../store/app";
import { CollectionDot } from "../../knowledge/parts";
import { Switch } from "../../ui/switch";
import { agentIcon } from "../agent-profile/AgentPicker";
import { describedBy, Disclosure, Field, FieldError, FOCUS_RING, Hint, SwitchRow, TextArea, TextInput } from "../agent-profile/editor/fields";
import { PROFILE_ICON_PRESETS, ProfileIcon } from "./ProfileIcon";

export interface ProfileSettingsForm {
  name: string;
  icon: string;
  description: string;
  settings: SessionProfileSettings;
}

/** Why a save was refused; `field`: the one to fix (a name another profile has), else it is about the whole form. */
export interface ProfileSettingsRefusal {
  text: string;
  field?: "name";
}

export function profileSettingsForm(profile: SessionProfileDetail | null): ProfileSettingsForm {
  return {
    name: profile?.name ?? "",
    icon: profile?.icon ?? "",
    description: profile?.description ?? "",
    settings: profile?.settings ?? {
      hideBuiltinSkills: { ...SESSION_PROFILE_DEFAULT_SETTINGS.hideBuiltinSkills },
      claudeWorkflowTool: SESSION_PROFILE_DEFAULT_SETTINGS.claudeWorkflowTool
    }
  };
}

export function profileSettingsProblem(form: ProfileSettingsForm): string | null {
  const name = form.name.trim();
  if (name === "") return "Name the profile";
  if (name.length > SESSION_PROFILE_NAME_MAX) return `At most ${SESSION_PROFILE_NAME_MAX} characters`;
  if (form.icon.trim().length > SESSION_PROFILE_ICON_MAX) return `The icon is at most ${SESSION_PROFILE_ICON_MAX} characters`;
  if (form.description.length > SESSION_PROFILE_DESCRIPTION_MAX) {
    return `The description is at most ${SESSION_PROFILE_DESCRIPTION_MAX} characters`;
  }
  return null;
}

/** What a create sends. */
export function createRequestFromForm(form: ProfileSettingsForm): CreateSessionProfileRequest {
  const icon = form.icon.trim();
  return {
    name: form.name.trim(),
    ...(icon !== "" ? { icon } : {}),
    ...(form.description.trim() !== "" ? { description: form.description.trim() } : {}),
    settings: {
      hideBuiltinSkills: { ...form.settings.hideBuiltinSkills },
      claudeWorkflowTool: form.settings.claudeWorkflowTool,
      ...(form.settings.knowledgeCollections?.length ? { knowledgeCollections: [...form.settings.knowledgeCollections] } : {}),
      ...(form.settings.knowledgeGraphs?.length ? { knowledgeGraphs: [...form.settings.knowledgeGraphs] } : {})
    }
  };
}

/** Whether two collection-id lists tick the same collections (order does not matter). */
function sameCollections(a: readonly string[], b: readonly string[]): boolean {
  const left = new Set(a);
  const right = new Set(b);
  return left.size === right.size && [...left].every((id) => right.has(id));
}

/**
 * Tick or untick collection `id`. Every other id is kept, including those of
 * deleted collections (not in `known`) — unless the list would exceed the cap,
 * when those go first.
 */
export function toggleKnowledgeCollection(ids: readonly string[], id: string, on: boolean, known: readonly string[]): string[] {
  const rest = ids.filter((other) => other !== id);
  if (!on) return rest;
  const next = [...rest, id];
  if (next.length <= SESSION_PROFILE_KNOWLEDGE_COLLECTIONS_MAX) return next;
  const live = new Set(known);
  return next.filter((other) => live.has(other)).slice(0, SESSION_PROFILE_KNOWLEDGE_COLLECTIONS_MAX);
}

/**
 * Select or unselect graph `id` whole (every collection, later ones included, and Unfiled). Every
 * other id is kept, including those of deleted graphs — unless the list would exceed the cap, when
 * those go first.
 */
export function toggleKnowledgeGraph(ids: readonly string[], id: string, on: boolean, known: readonly string[]): string[] {
  const rest = ids.filter((other) => other !== id);
  if (!on) return rest;
  const next = [...rest, id];
  if (next.length <= SESSION_PROFILE_KNOWLEDGE_GRAPHS_MAX) return next;
  const live = new Set(known);
  return next.filter((other) => live.has(other)).slice(0, SESSION_PROFILE_KNOWLEDGE_GRAPHS_MAX);
}

/** What an edit sends: only the fields that changed (the revision is the store's). */
export function updatePatchFromForm(
  profile: SessionProfileDetail,
  form: ProfileSettingsForm
): Omit<UpdateSessionProfileRequest, "revision"> {
  const patch: Omit<UpdateSessionProfileRequest, "revision"> = {};
  const name = form.name.trim();
  if (name !== profile.name) patch.name = name;
  const icon = form.icon.trim();
  if (icon !== (profile.icon ?? "")) patch.icon = icon === "" ? null : icon;
  const description = form.description.trim();
  if (description !== profile.description) patch.description = description;
  const hide: Partial<Record<SessionProfileAgentId, boolean>> = {};
  for (const agent of SESSION_PROFILE_AGENTS) {
    if (form.settings.hideBuiltinSkills[agent] !== profile.settings.hideBuiltinSkills[agent]) {
      hide[agent] = form.settings.hideBuiltinSkills[agent];
    }
  }
  const settings: NonNullable<UpdateSessionProfileRequest["settings"]> = {};
  if (Object.keys(hide).length > 0) settings.hideBuiltinSkills = hide;
  if (form.settings.claudeWorkflowTool !== profile.settings.claudeWorkflowTool) {
    settings.claudeWorkflowTool = form.settings.claudeWorkflowTool;
  }
  const knowledge = form.settings.knowledgeCollections ?? [];
  if (!sameCollections(knowledge, profile.settings.knowledgeCollections ?? [])) settings.knowledgeCollections = [...knowledge];
  const graphs = form.settings.knowledgeGraphs ?? [];
  if (!sameCollections(graphs, profile.settings.knowledgeGraphs ?? [])) settings.knowledgeGraphs = [...graphs];
  if (Object.keys(settings).length > 0) patch.settings = settings;
  return patch;
}

export const ProfileSettingsDialog: React.FC<{
  open: boolean;
  mode: "create" | "edit";
  profile: SessionProfileDetail | null;
  /** Focus the name (Rename). */
  focusName?: boolean;
  sheet: boolean;
  onCancel: () => void;
  /**
   * Resolves to the refusal, or `null` once saved (the dialog then closes). `base` is the
   * profile the form was filled from (null when creating): diff against it, not the profile now.
   */
  onSubmit: (form: ProfileSettingsForm, base: SessionProfileDetail | null) => Promise<ProfileSettingsRefusal | null>;
}> = ({ open, ...props }) => (
  <Modal open={open} onClose={props.onCancel} className="max-h-[calc(100dvh-1.5rem)] max-w-lg sm:max-h-[90dvh]">
    {open ? <SettingsBody {...props} /> : null}
  </Modal>
);

const SettingsBody: React.FC<{
  mode: "create" | "edit";
  profile: SessionProfileDetail | null;
  focusName?: boolean;
  sheet: boolean;
  onCancel: () => void;
  onSubmit: (form: ProfileSettingsForm, base: SessionProfileDetail | null) => Promise<ProfileSettingsRefusal | null>;
}> = ({ mode, profile, focusName = false, sheet, onCancel, onSubmit }) => {
  const ids = useId();
  // What the form was filled from: the profile may move on while the dialog is open.
  const [base] = useState(profile);
  const [form, setForm] = useState<ProfileSettingsForm>(() => profileSettingsForm(profile));
  const [error, setError] = useState<ProfileSettingsRefusal | null>(null);
  const [busy, setBusy] = useState(false);
  // What is missing is said once Save was pressed, not while the form is still being filled in.
  const [showErrors, setShowErrors] = useState(false);
  const [more, setMore] = useState(false);
  const nameRef = useRef<HTMLInputElement>(null);
  const problem = profileSettingsProblem(form);
  const nameless = form.name.trim() === "";
  const nameError = showErrors && nameless ? "Name the profile" : error?.field === "name" ? error.text : undefined;
  const change = (patch: Partial<ProfileSettingsForm>) => {
    setForm((current) => ({ ...current, ...patch }));
    setError(null);
  };
  const setHide = (agent: SessionProfileAgentId, value: boolean) =>
    change({ settings: { ...form.settings, hideBuiltinSkills: { ...form.settings.hideBuiltinSkills, [agent]: value } } });

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (busy) return;
    if (problem !== null) {
      setShowErrors(true);
      if (nameless) nameRef.current?.focus();
      else setError({ text: problem });
      return;
    }
    setBusy(true);
    const refusal = await onSubmit(form, base);
    setBusy(false);
    if (refusal === null) return;
    setError(refusal);
    if (refusal.field === "name") nameRef.current?.select();
  };

  const options = (
    <div className="space-y-6">
      <fieldset className="space-y-1">
        <legend className="text-xs font-medium text-neutral-300">Hide built-in skills</legend>
        <Hint className="pb-1">The skills each agent ships with take up context in every chat. On, this profile's chats leave them out.</Hint>
        {SESSION_PROFILE_AGENTS.map((agent) => (
          <div key={agent} className="flex min-h-8 items-center gap-2.5 coarse:min-h-10">
            <span aria-hidden className="inline-flex w-4 shrink-0 justify-center text-neutral-400">
              {agentIcon(agent, 14)}
            </span>
            <span className="min-w-0 flex-1 truncate text-ui text-neutral-200">{agentLabel(agent)}</span>
            <Switch
              checked={form.settings.hideBuiltinSkills[agent]}
              label={`Hide ${agentLabel(agent)}'s built-in skills`}
              onChange={(value) => setHide(agent, value)}
            />
          </div>
        ))}
      </fieldset>
      <SwitchRow
        id={`${ids}-workflow`}
        label="Claude Workflow tool"
        help="Off saves about 1.5k tokens in every Claude chat."
        checked={form.settings.claudeWorkflowTool}
        onChange={(value) => change({ settings: { ...form.settings, claudeWorkflowTool: value } })}
      />
      <KnowledgeSection
        ids={form.settings.knowledgeCollections ?? []}
        onChange={(next) => change({ settings: { ...form.settings, knowledgeCollections: next } })}
        graphIds={form.settings.knowledgeGraphs ?? []}
        onGraphsChange={(next) => change({ settings: { ...form.settings, knowledgeGraphs: next } })}
      />
    </div>
  );

  return (
    <form
      noValidate
      onSubmit={(event) => void submit(event)}
      className="flex max-h-[calc(100dvh-1.5rem)] w-full min-w-0 flex-col sm:max-h-[90dvh]"
      aria-label="Profile settings"
    >
      <header className="flex shrink-0 items-start gap-3 px-5 pb-2 pt-4 short:pt-3">
        <div className="min-w-0 flex-1">
          <h2 className="truncate text-read font-semibold text-neutral-50">
            {mode === "create" ? "New Agent Profile" : "Profile settings"}
          </h2>
          {mode === "create" ? (
            <p className="text-pretty text-xs leading-4 text-neutral-400">A kit for one kind of work. You add its skills and servers next.</p>
          ) : null}
        </div>
        <ModalCloseButton onClose={onCancel} />
      </header>
      <div className="min-h-0 flex-1 space-y-5 overflow-y-auto overscroll-contain px-5 pb-5 pt-2 short:pb-3">
        <Field id={`${ids}-name`} label="Name" error={nameError}>
          <div className="flex items-center gap-2">
            <ProfileIcon icon={form.icon.trim() || undefined} className="coarse:h-10 coarse:w-10" />
            <TextInput
              ref={nameRef}
              id={`${ids}-name`}
              value={form.name}
              maxLength={SESSION_PROFILE_NAME_MAX}
              placeholder="Developer, Editor, Research…"
              autoCapitalize="sentences"
              autoFocus={mode === "create" || focusName}
              invalid={nameError !== undefined}
              aria-describedby={describedBy(`${ids}-name`, nameError)}
              onFocus={(event) => {
                if (focusName) event.currentTarget.select();
              }}
              onChange={(event) => change({ name: event.target.value })}
              className="text-ellipsis"
            />
          </div>
        </Field>
        <Field id={`${ids}-icon`} label="Icon" optional>
          <div className="flex flex-wrap items-center gap-1">
            {PROFILE_ICON_PRESETS.map((preset) => {
              const picked = form.icon.trim() === preset;
              return (
                <button
                  key={preset}
                  type="button"
                  aria-label={`Use ${preset}`}
                  aria-pressed={picked}
                  // Pressed again it lets go: the profile goes back to the plain glyph.
                  onClick={() => change({ icon: picked ? "" : preset })}
                  className={cn(
                    "flex h-8 w-8 items-center justify-center rounded-md text-read transition-colors duration-150 coarse:h-10 coarse:w-10",
                    FOCUS_RING,
                    picked ? "bg-accent-solid/15 ring-1 ring-accent-solid/60" : "can-hover:hover:bg-neutral-800 active:bg-neutral-800"
                  )}
                >
                  {preset}
                </button>
              );
            })}
            <TextInput
              id={`${ids}-icon`}
              value={form.icon}
              maxLength={SESSION_PROFILE_ICON_MAX}
              placeholder="Other"
              aria-label="Icon: an emoji"
              onChange={(event) => change({ icon: event.target.value })}
              className="w-20"
            />
          </div>
        </Field>
        <Field id={`${ids}-description`} label="Description" optional>
          <TextArea
            id={`${ids}-description`}
            rows={3}
            value={form.description}
            maxLength={SESSION_PROFILE_DESCRIPTION_MAX}
            placeholder="What kind of work this profile is for"
            onChange={(event) => change({ description: event.target.value })}
          />
        </Field>
        {mode === "create" ? (
          <Disclosure label="More options" summary="What its chats leave out" open={more} onToggle={() => setMore((open) => !open)}>
            {options}
          </Disclosure>
        ) : (
          options
        )}
      </div>
      <footer className="shrink-0 space-y-2.5 border-t border-neutral-800 px-5 py-3 short:py-2">
        {error !== null && error.field === undefined ? <FieldError announce>{error.text}</FieldError> : null}
        <div className="flex justify-end gap-2">
          <Button type="button" variant="ghost" onClick={onCancel} className={cn(sheet && "h-10 flex-1")}>
            Cancel
          </Button>
          <Button type="submit" disabled={busy} className={cn(sheet && "h-10 flex-1")}>
            {busy ? <Loader2 size={14} aria-hidden className="animate-spin motion-reduce:animate-none" /> : null}
            {busy ? "Saving…" : mode === "create" ? "Create profile" : "Save"}
          </Button>
        </div>
      </footer>
    </form>
  );
};

/** One collection's checkbox; `whole`: its graph is selected whole, so it is shown ticked and cannot be unticked alone. */
const CollectionTick: React.FC<{ collection: KnowledgeCollectionView; checked: boolean; whole?: boolean; onChange: (on: boolean) => void }> = ({ collection, checked, whole = false, onChange }) => (
  <li>
    <label className={cn("-mx-2 flex items-start gap-2 rounded-md px-2 py-1 transition-colors coarse:py-2", whole ? "opacity-60" : "cursor-pointer can-hover:hover:bg-neutral-800/50")}>
      <input
        type="checkbox"
        data-knowledge-collection={collection.id}
        checked={checked || whole}
        disabled={whole}
        onChange={(event) => onChange(event.target.checked)}
        className="mt-0.5 h-3.5 w-3.5 shrink-0 accent-accent-solid"
      />
      <CollectionDot color={collection.color} className="mt-[5px]" />
      <span className="min-w-0">
        <span title={collection.name} className="block truncate text-ui text-neutral-200">{collection.name}</span>
        {collection.description ? <span className="block text-xs leading-4 text-neutral-500 [overflow-wrap:anywhere]">{collection.description}</span> : null}
      </span>
    </label>
  </li>
);

/** "Whole graph": every collection of it, the ones created later too, and its Unfiled entries. */
const WholeGraphTick: React.FC<{ graph: KnowledgeGraphView; checked: boolean; onChange: (on: boolean) => void }> = ({ graph, checked, onChange }) => (
  <label className="-mx-2 flex cursor-pointer items-start gap-2 rounded-md px-2 py-1 transition-colors can-hover:hover:bg-neutral-800/50 coarse:py-2">
    <input
      type="checkbox"
      data-knowledge-graph={graph.id}
      checked={checked}
      onChange={(event) => onChange(event.target.checked)}
      className="mt-0.5 h-3.5 w-3.5 shrink-0 accent-accent-solid"
    />
    <span className="min-w-0">
      <span className="block text-ui text-neutral-200">Whole graph</span>
      <span className="block text-xs leading-4 text-neutral-500">Every collection, the ones created later too, and unfiled entries.</span>
    </span>
  </label>
);

/**
 * The Knowledge Graph plugin's collections, ticked for this profile, and the
 * graphs it sees whole; nothing while the plugin is off. With one graph (or a
 * daemon that predates graphs) the collections are the knowledge store's
 * (loaded while the plugin is on), read here when that load has not answered,
 * with a retry when it failed. With several graphs each graph's collections
 * are read here, graph by graph.
 */
const KnowledgeSection: React.FC<{
  ids: readonly string[];
  onChange: (ids: string[]) => void;
  graphIds: readonly string[];
  onGraphsChange: (ids: string[]) => void;
}> = ({ ids, onChange, graphIds, onGraphsChange }) => {
  const on = useAppStore((s) => isGlobalPluginEnabled(s.plugins, KNOWLEDGE_GRAPH_PLUGIN_ID));
  const api = useAppStore((s) => s.api);
  const graphs = useKnowledgeState((s) => s.graphs);
  const shownGraphId = useKnowledgeState((s) => s.graphId);
  const collections = useKnowledgeCollections();
  const collectionsError = useKnowledgeState((s) => s.collectionsError);
  const several = graphs !== null && graphs.graphs.length > 1;
  const missing = on && !several && collections === null;
  const read = () => {
    if (api) void loadKnowledgeCollections(api).catch(() => undefined);
  };
  // Once per open (single-flight in the store): a failed or missed load would
  // otherwise leave the section "Loading" until the next connect.
  useEffect(() => {
    if (missing) read();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [missing, api]);

  // Several graphs: every graph's collections, read here (the store only holds the shown graph's).
  const graphKey = several ? graphs.graphs.map((graph) => graph.id).join(",") : "";
  const [lists, setLists] = useState<Record<string, KnowledgeCollectionView[] | { error: unknown }>>({});
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    if (!on || !api || graphKey === "") return;
    let live = true;
    for (const graphId of graphKey.split(",")) {
      api.listKnowledgeCollections(undefined, graphId).then(
        (answer) => live && setLists((current) => ({ ...current, [graphId]: answer.collections })),
        (error: unknown) => live && setLists((current) => ({ ...current, [graphId]: { error } }))
      );
    }
    return () => {
      live = false;
    };
  }, [on, api, graphKey, attempt]);

  if (!on) return null;
  const tickedGraphs = new Set(graphIds);
  const knownGraphs = graphs?.graphs.map((graph) => graph.id) ?? [];
  const toggleGraph = (graphId: string, value: boolean) => onGraphsChange(toggleKnowledgeGraph(graphIds, graphId, value, knownGraphs));
  const ticked = new Set(ids);

  if (several) {
    const known = Object.values(lists).flatMap((list) => (Array.isArray(list) ? list.map((collection) => collection.id) : []));
    return (
      <fieldset className="space-y-2" aria-label="Knowledge">
        <legend className="text-xs font-medium text-neutral-300">Knowledge</legend>
        <Hint>
          Chats with this profile search only what is ticked here. A private graph exists only for profiles that tick something in it; chats without a profile see every graph that
          is not private.
        </Hint>
        {graphs.graphs.map((graph) => {
          const list = lists[graph.id];
          const whole = tickedGraphs.has(graph.id);
          return (
            <section key={graph.id} data-knowledge-graph-group={graph.id} aria-label={graph.name} className="space-y-0.5">
              <h3 className="flex items-baseline gap-1.5 text-xs font-medium text-neutral-300">
                <span title={graph.name} className="min-w-0 truncate">{graph.name}</span>
                {!graph.globalChats && <span className="shrink-0 font-normal text-neutral-500">· private</span>}
              </h3>
              <WholeGraphTick graph={graph} checked={whole} onChange={(value) => toggleGraph(graph.id, value)} />
              {list === undefined ? (
                <p className="text-xs text-neutral-500">Loading collections…</p>
              ) : !Array.isArray(list) ? (
                <div className="flex items-center gap-2 text-xs text-danger">
                  <span className="min-w-0 flex-1 break-words">Could not read the collections: {knowledgeErrorText(list.error)}</span>
                  <Button type="button" size="sm" variant="secondary" onClick={() => setAttempt((n) => n + 1)}>
                    Retry
                  </Button>
                </div>
              ) : list.length === 0 ? (
                <p className="text-xs text-neutral-500">No collections yet.</p>
              ) : (
                <ul className="space-y-0.5">
                  {list.map((collection) => (
                    <CollectionTick
                      key={collection.id}
                      collection={collection}
                      checked={ticked.has(collection.id)}
                      whole={whole}
                      onChange={(value) => onChange(toggleKnowledgeCollection(ids, collection.id, value, known))}
                    />
                  ))}
                </ul>
              )}
            </section>
          );
        })}
      </fieldset>
    );
  }

  const list = collections?.collections ?? null;
  const known = list?.map((c) => c.id) ?? [];
  // One graph: the one the store's collections are of (absent on a daemon that predates graphs).
  const only = graphs?.graphs.find((graph) => graph.id === shownGraphId) ?? graphs?.graphs[0] ?? null;
  const whole = only !== null && tickedGraphs.has(only.id);
  return (
    <fieldset className="space-y-1" aria-label="Knowledge">
      <legend className="text-xs font-medium text-neutral-300">Knowledge</legend>
      <Hint className="pb-1">
        Chats with this profile can only search the ticked collections. Chats without a profile see everything.
      </Hint>
      {only !== null && <WholeGraphTick graph={only} checked={whole} onChange={(value) => toggleGraph(only.id, value)} />}
      {list === null && collectionsError ? (
        <div className="flex items-center gap-2 text-xs text-danger">
          <span className="min-w-0 flex-1 break-words">Could not read the collections: {knowledgeErrorText(collectionsError)}</span>
          <Button type="button" size="sm" variant="secondary" onClick={read}>
            Retry
          </Button>
        </div>
      ) : list === null ? (
        <p className="text-xs text-neutral-500">Loading collections…</p>
      ) : list.length === 0 ? (
        <p className="text-xs text-neutral-500">No collections yet. Create them in Knowledge.</p>
      ) : (
        <ul className="space-y-0.5">
          {list.map((collection) => (
            <CollectionTick
              key={collection.id}
              collection={collection}
              checked={ticked.has(collection.id)}
              whole={whole}
              onChange={(value) => onChange(toggleKnowledgeCollection(ids, collection.id, value, known))}
            />
          ))}
        </ul>
      )}
    </fieldset>
  );
};
