import type { AgentAccountsResponse, RegistryEntry, RegistryResponse } from "@orquester/api";
import { agentChatRoutes, defaultRuntimeModeFor, parseGoalSupport, providerPickerView, RUNTIME_MODES, type AdapterCapabilities, type AdapterGoalSupport, type AgentAdapterId, type ModelSelection, type ProviderModel, type ProviderOptionDescriptor, type ProviderSnapshot, type RuntimeMode } from "@orquester/api/agent-chat";
import type { DaemonApi } from "./daemon-api.ts";
import { ToolError } from "./errors.ts";
import { clipText, MAX_ECHO_CHARS, resultBytes } from "./result.ts";

const EFFORT_OPTION_IDS: Record<AgentAdapterId, string> = { claude: "effort", codex: "effort", opencode: "variant", grok: "reasoningEffort", antigravity: "thought_level" };
/** One model option as the composer picker shows it; `default` is the value a launch naming no options gets. */
interface AgentModelOptionView { id: string; label: string; type: "select" | "boolean"; description?: string; values?: { id: string; label: string; description?: string; isDefault?: boolean }[]; default?: string | boolean }
/**
 * One model as the composer picker shows it (`providerPickerView`, `@orquester/api` model-selection.ts): `shortName` is
 * the chip label (listed only when it differs from `name`), `hint` the picker row's hint, `isDefault` the model a launch naming none gets (exactly one per
 * catalogue, never a legacy one while another exists), `contextWindow` its window in tokens where the catalogue states one.
 * `shortName`/`hint` are optional only for hand-built views.
 */
interface AgentModelView { slug: string; name: string; shortName?: string; subProvider?: string; hint?: string; isDefault: boolean; isLegacy?: boolean; contextWindow?: number; options: AgentModelOptionView[] }
interface AgentAccountView { id: string; label: string; email: string | null; plan: string | null; needsReauth: boolean; isDefault: boolean }
/** What an agent supports, as list_agents and get_session both report it (`supportsFrom`). */
export interface AgentSupports { planMode: boolean; rollback: boolean; compaction: boolean; backgroundTasks: boolean; taskStop: boolean; goals: AdapterGoalSupport | null }
/**
 * `enabled` is the registry's: false when the agent's CLI was not found on this host. `defaultModel` is what a launch
 * naming no model gets (`resolveLaunchModel`, the picker's default; null with no models); `catalogueLoading` is true
 * while a ready-or-unknown provider lists no model yet. Both are optional only for hand-built views.
 */
export interface AgentView { id: string; name: string; adapter: AgentAdapterId; enabled: boolean; installed: boolean; version: string | null; status: string; message?: string; auth: { status: string; label?: string; email?: string };
  models: AgentModelView[]; defaultModel?: string | null; catalogueLoading?: boolean; effortOptionId: string; runtimeModes: readonly RuntimeMode[]; defaultRuntimeMode: RuntimeMode; supports: AgentSupports & { contextWindow: boolean }; accounts: AgentAccountView[]; defaultAccountId: string }

/**
 * The capability flags list_agents and get_session both report. No snapshot, or an absent flag, reads false — and so
 * does a mistyped one (an older host's row): a flag counts only when it is really `true`. `goals` is the provider's goal
 * surface — how `/goal` is taken, the chip's actions, whether the provider starts turns by itself — read the same way
 * (`parseGoalSupport`): a block that does not read is `null`, as every flag here reads false.
 */
export function supportsFrom(caps: AdapterCapabilities | undefined): AgentSupports {
  return { planMode: caps?.showPlanModeToggle === true, rollback: caps?.supportsConversationRollback === true, compaction: isRecord(caps?.compaction), backgroundTasks: caps?.supportsBackgroundTasks === true, taskStop: caps?.supportsTaskStop === true, goals: parseGoalSupport(caps?.goals) };
}

type Raw = Record<string, unknown>;
const isRecord = (v: unknown): v is Raw => v !== null && typeof v === "object" && !Array.isArray(v);
const nonEmpty = (v: unknown): v is string => typeof v === "string" && v !== "";

/**
 * One option descriptor of a provider row, re-built from checked fields; null for one nobody could set — no id or
 * label, or a select with no choice (no adapter emits one). An older host's row can mistype anything.
 */
function cleanDescriptor(d: unknown): ProviderOptionDescriptor | null {
  if (!isRecord(d) || !nonEmpty(d.id) || typeof d.label !== "string" || (d.type !== "select" && d.type !== "boolean")) return null;
  const description = nonEmpty(d.description) ? { description: d.description } : {};
  if (d.type === "boolean") return { id: d.id, label: d.label, type: "boolean", ...description, ...(typeof d.currentValue === "boolean" ? { currentValue: d.currentValue } : {}) };
  const options = (Array.isArray(d.options) ? d.options : []).filter((c): c is Raw => isRecord(c) && nonEmpty(c.id) && typeof c.label === "string")
    .map((c) => ({ id: c.id as string, label: c.label as string, ...(nonEmpty(c.description) ? { description: c.description } : {}), ...(c.isDefault === true ? { isDefault: true } : {}) }));
  if (!options.length) return null;
  const current = nonEmpty(d.currentValue) && options.some((c) => c.id === d.currentValue) ? { currentValue: d.currentValue } : {};
  return { id: d.id, label: d.label, type: "select", ...description, options, ...current };
}

/** A provider model re-built from checked fields (its descriptors through {@link cleanDescriptor}). */
function cleanModel(m: Raw & { slug: string; name: string }): ProviderModel {
  const descriptors: unknown = isRecord(m.capabilities) ? m.capabilities.optionDescriptors : undefined;
  const optionDescriptors = (Array.isArray(descriptors) ? descriptors : []).map(cleanDescriptor).filter((d): d is ProviderOptionDescriptor => d !== null);
  return {
    slug: m.slug, name: m.name,
    ...(nonEmpty(m.shortName) ? { shortName: m.shortName } : {}),
    ...(nonEmpty(m.subProvider) ? { subProvider: m.subProvider } : {}),
    ...(m.isDefault === true ? { isDefault: true } : {}),
    ...(m.isLegacy === true ? { isLegacy: true } : {}),
    ...(typeof m.contextWindow === "number" && Number.isFinite(m.contextWindow) && m.contextWindow > 0 ? { contextWindow: Math.floor(m.contextWindow) } : {}),
    capabilities: { optionDescriptors }
  };
}

const PROVIDER_STATUSES: ReadonlySet<string> = new Set(["ready", "degraded", "error", "unknown"]);

/**
 * The composer picker's view of one provider's catalogue (`providerPickerView`, the one source the GUI's model chip
 * reads): models in catalogue order (legacy ones only with `includeLegacy`, marked), chip labels, hints, the launch
 * default and each option's default value.
 */
export function pickerModels(row: { status: string; models: readonly ProviderModel[] } | undefined, includeLegacy: boolean): { models: AgentModelView[]; defaultModel: string | null; catalogueLoading: boolean } {
  const status = (row && PROVIDER_STATUSES.has(row.status) ? row.status : "unknown") as ProviderSnapshot["status"];
  const view = providerPickerView({ status, models: [...(row?.models ?? [])] }, { includeLegacy });
  return {
    // The chip label is listed only where it differs from the name (most catalogues: never): a big catalogue's rows stay
    // as small as before the picker view.
    models: view.models.map(({ shortName, ...m }) => ({ ...m, ...(shortName !== m.name ? { shortName } : {}), options: m.options.map((o) => ({ ...o })) })),
    defaultModel: view.defaultModel,
    catalogueLoading: view.catalogueLoading
  };
}

/** What loadAgents reads of a provider snapshot. */
interface ProviderRow { installed: boolean; version: string | null; status: string; message?: string; auth: AgentView["auth"]; models: ProviderModel[]; capabilities?: AdapterCapabilities }

/**
 * The provider rows of a `GET /api/agent/providers` body, keyed by adapter id. The snapshot type is the contract, but an
 * older host (or a cache it hydrated) can miss or mistype a field: each is checked, one that fails reads as absent or
 * unknown, and a row without an id is skipped — a catalogue read never throws on a degraded row. Both readers of that
 * body go through it, so they cannot drift apart: list_agents (`loadAgents`, below) and the view context behind every
 * session detail (`buildViewContext`, views.ts).
 */
export function providerRows(body: unknown): Map<string, ProviderRow> {
  const rows = new Map<string, ProviderRow>();
  const list: unknown = isRecord(body) ? body.providers : undefined;
  for (const p of Array.isArray(list) ? list : []) {
    if (!isRecord(p) || !nonEmpty(p.id)) continue;
    const auth = isRecord(p.auth) ? p.auth : {};
    rows.set(p.id, {
      installed: p.installed === true, version: nonEmpty(p.version) ? p.version : null, status: nonEmpty(p.status) ? p.status : "unknown",
      ...(nonEmpty(p.message) ? { message: p.message } : {}),
      auth: { status: nonEmpty(auth.status) ? auth.status : "unknown", ...(nonEmpty(auth.label) ? { label: auth.label } : {}), ...(nonEmpty(auth.email) ? { email: auth.email } : {}) },
      models: (Array.isArray(p.models) ? p.models : []).filter((m): m is Raw & { slug: string; name: string } => isRecord(m) && nonEmpty(m.slug) && typeof m.name === "string").map(cleanModel),
      ...(isRecord(p.capabilities) ? { capabilities: p.capabilities as unknown as AdapterCapabilities } : {})
    });
  }
  return rows;
}

export async function loadAgents(api: DaemonApi, opts?: { includeLegacyModels?: boolean }): Promise<AgentView[]> {
  const registryRes = await api.request("GET", "/api/registry");
  if (registryRes.status >= 400) throw new ToolError("INTERNAL", "Could not read the agent registry.");
  const entries = ((registryRes.body as RegistryResponse).agents ?? []).filter((e): e is RegistryEntry & { chat: { adapter: AgentAdapterId } } => Boolean(e.chat?.adapter));
  const providersRes = await api.request("GET", agentChatRoutes.providers);
  const providers = providersRes.status < 400 ? providerRows(providersRes.body) : new Map<string, ProviderRow>();
  const accountsRes = await api.request("GET", "/api/agent-accounts");
  const accounts = accountsRes.status < 400 ? (accountsRes.body as AgentAccountsResponse) : { accounts: [], defaults: { claude: null, codex: null, grok: null } };
  return entries.map((entry) => {
    const adapter = entry.chat.adapter;
    const snapshot = providers.get(adapter);
    // An entry draws its managed accounts from its own id's family (claude, codex, grok); OpenCode has none.
    const family = entry.id as keyof AgentAccountsResponse["defaults"];
    const familyAccounts = accounts.accounts.filter((a) => a.agent === family);
    const defaultAccountId = familyAccounts.some((a) => a.id === accounts.defaults[family]) ? (accounts.defaults[family] as string) : "system";
    // The picker's own view: its default (`resolveLaunchModel`) is judged over the whole catalogue, legacy included.
    const { models, defaultModel, catalogueLoading } = pickerModels(snapshot, opts?.includeLegacyModels === true);
    const caps = snapshot?.capabilities;
    const view: AgentView = {
      id: entry.id, name: entry.name, adapter, enabled: entry.enabled,
      installed: snapshot?.installed ?? false, version: entry.version ?? snapshot?.version ?? null,
      status: snapshot?.status ?? "unknown", auth: snapshot?.auth ?? { status: "unknown" },
      models, defaultModel, catalogueLoading, effortOptionId: EFFORT_OPTION_IDS[adapter], runtimeModes: RUNTIME_MODES, defaultRuntimeMode: defaultRuntimeModeFor(entry.id),
      supports: { ...supportsFrom(caps), contextWindow: caps?.reportsContextWindow === true },
      accounts: [{ id: "system", label: "System", email: null, plan: null, needsReauth: false, isDefault: defaultAccountId === "system" }, ...familyAccounts.map((a) => ({ id: a.id, label: a.label, email: a.email, plan: a.plan, needsReauth: a.needsReauth, isDefault: a.id === defaultAccountId }))],
      defaultAccountId
    };
    if (snapshot?.message) view.message = snapshot.message;
    return view;
  });
}

/** A model as list_agents lists it: whole, or — shed to fit the result — without its options, marked `optionsOmitted`. */
type ListedModelView = AgentModelView | (Omit<AgentModelView, "options"> & { optionsOmitted: true });
/** An agent as list_agents lists it: when models were left out to fit, `modelsTruncated` and the catalogue's `modelCount`. */
type ListedAgentView = Omit<AgentView, "models"> & { models: ListedModelView[]; modelsTruncated?: true; modelCount?: number };

const withoutOptions = ({ options: _options, ...model }: AgentModelView): ListedModelView => ({ ...model, optionsOmitted: true });

/**
 * The agents within `budget` bytes of `{agents}` JSON — list_agents' result, as ok() measures it. Every agent is listed,
 * its header (everything but `models`) whole. Its default model stays whole too: the one flagged default (OpenCode can
 * flag two: both), else the first — what a launch that names none gets (`resolveModelSelection`, the GUI's
 * `resolveLaunchModel`). Over budget,
 * the rest is shed in two passes, each walking the catalogues largest first (by bytes) and each catalogue from its END,
 * so the oldest-listed models go last: (a) the options of every other model, which is then marked `optionsOmitted` — a
 * model with no options has nothing to shed and is never marked; (b) only once no catalogue has any options left to
 * shed, whole models, the agent then carrying `modelsTruncated` and `modelCount`. Each stops the moment the result
 * fits. Pure, and linear: every model is measured once in each of its two forms, and the rest is arithmetic —
 * `JSON.stringify` is compositional, so an agent's bytes are its header's plus its models' plus the commas between.
 * Never applied by loadAgents: create_session and update_session always read the whole catalogue.
 */
export function fitAgentViews(agents: readonly AgentView[], budget: number): ListedAgentView[] {
  const commas = (count: number): number => Math.max(0, count - 1);
  const plans = agents.map((agent) => {
    const flagged = agent.models.some((m) => m.isDefault);
    const whole = agent.models.map((m) => resultBytes(m));
    return {
      agent, whole, bare: agent.models.map((m) => resultBytes(withoutOptions(m))),
      spared: agent.models.map((m, i) => (flagged ? m.isDefault : i === 0)),
      /** Each model's form, and its bytes in that form (0 once dropped). */
      form: agent.models.map((): "whole" | "bare" | "dropped" => "whole"), size: [...whole],
      header: resultBytes({ ...agent, models: [] }), truncated: false
    };
  });
  const catalogue = (p: (typeof plans)[number]): number => p.size.reduce((sum, n) => sum + n, 0);
  let total = resultBytes({ agents: [] }) + commas(plans.length) + plans.reduce((sum, p) => sum + p.header + catalogue(p) + commas(p.agent.models.length), 0);
  if (total <= budget) return [...agents];
  const largestFirst = (): typeof plans => plans.map((p) => ({ p, bytes: catalogue(p) })).sort((a, b) => b.bytes - a.bytes).map(({ p }) => p);
  // (a) Options, largest catalogue first, each from its end.
  for (const p of largestFirst()) {
    for (let i = p.agent.models.length - 1; i >= 0 && total > budget; i -= 1) {
      if (p.spared[i] || !p.agent.models[i]!.options.length) continue;
      total -= p.whole[i]! - p.bare[i]!;
      p.form[i] = "bare";
      p.size[i] = p.bare[i]!;
    }
  }
  // (b) Whole models, the same way. The spared model always stays, so a dropped one always takes a comma with it.
  for (const p of total > budget ? largestFirst() : []) {
    for (let i = p.agent.models.length - 1; i >= 0 && total > budget; i -= 1) {
      if (p.spared[i]) continue;
      if (!p.truncated) {
        p.truncated = true;
        total += resultBytes({ ...p.agent, models: [], modelsTruncated: true, modelCount: p.agent.models.length }) - p.header;
      }
      total -= p.size[i]! + 1;
      p.form[i] = "dropped";
      p.size[i] = 0;
    }
  }
  return plans.map((p) => {
    if (p.form.every((f) => f === "whole")) return p.agent;
    const models = p.agent.models.flatMap((m, i): ListedModelView[] => (p.form[i] === "dropped" ? [] : [p.form[i] === "bare" ? withoutOptions(m) : m]));
    return { ...p.agent, models, ...(p.truncated ? { modelsTruncated: true as const, modelCount: p.agent.models.length } : {}) };
  });
}

/** Valid values as every refusal lists them: up to 40, then "…"; "none" when there are none. */
export function nameList(names: readonly string[]): string {
  return names.length ? `${names.slice(0, 40).join(", ")}${names.length > 40 ? ", …" : ""}` : "none";
}

export function findAgent(agents: readonly AgentView[], refId: string): AgentView {
  const agent = agents.find((a) => a.id === refId);
  if (!agent) throw new ToolError("INVALID_ARGUMENT", `Unknown agent "${refId}". Valid agents: ${nameList(agents.map((a) => a.id))}.`);
  return agent;
}

/** The refusal of a model an agent's catalogue does not list, as every tool words it: the caller's slug, capped, and the valid ones. */
const unknownModel = (agent: AgentView, slug: string): ToolError =>
  new ToolError("INVALID_ARGUMENT", `Unknown model "${clipText(slug, MAX_ECHO_CHARS)}" for ${agent.id}. Valid models: ${nameList(agent.models.map((m) => m.slug))}.`);

/** The agent's model `slug` — list_agents {agent, model}; refused when unknown, and while the catalogue is still being probed. */
export function findModel(agent: AgentView, slug: string): AgentModelView {
  const model = agent.models.find((m) => m.slug === slug);
  if (model) return model;
  if (!agent.models.length) throw new ToolError("INVALID_ARGUMENT", `Still loading ${agent.id}'s models — retry in a moment.`);
  throw unknownModel(agent, slug);
}

export interface ResolvedSelection { model: string; options: { id: string; value: string | boolean }[] }

export function resolveModelSelection(agent: AgentView, input: { model?: string; options?: Record<string, string | boolean>; current?: ModelSelection }): ResolvedSelection {
  // `||`, not `??`: an empty model is "none" (the daemon's spelling of "the provider's own default"), so it never wins.
  // The launch default is the picker's (`resolveLaunchModel`): what list_agents reports as `defaultModel`.
  const launchDefault = agent.models.some((m) => m.slug === agent.defaultModel) ? agent.defaultModel : undefined;
  const model = input.model || input.current?.model || launchDefault || agent.models.find((m) => m.isDefault)?.slug || agent.models[0]?.slug;
  if (!model) throw new ToolError("INVALID_ARGUMENT", `Still loading ${agent.id}'s models — retry in a moment (list_agents).`);
  const modelView = agent.models.find((m) => m.slug === model);
  if (agent.models.length && !modelView) throw unknownModel(agent, model);
  const descriptors = modelView?.options ?? [];
  // A listed model without option descriptors takes none: the GUI offers it no chips (Claude's haiku). Only a catalogue
  // still being probed passes options through unchecked, for the host to judge.
  if (modelView && !descriptors.length && Object.keys(input.options ?? {}).length) throw new ToolError("INVALID_ARGUMENT", `${model} takes no options.`);
  const known = new Set(descriptors.map((d) => d.id));
  const merged = new Map<string, string | boolean>();
  for (const o of input.current?.options ?? []) {
    // Same model: everything survives. New model: only an option it advertises, with a value it accepts.
    const d = descriptors.find((x) => x.id === o.id);
    const accepted = d !== undefined && (d.type === "boolean" ? typeof o.value === "boolean" : (d.values ?? []).some((v) => v.id === o.value));
    if (input.current?.model === model || accepted) merged.set(o.id, o.value);
  }
  for (const [rawId, rawValue] of Object.entries(input.options ?? {})) {
    const id = rawId === "effort" && !known.has("effort") ? agent.effortOptionId : rawId;
    const d = descriptors.find((x) => x.id === id);
    if (descriptors.length && !d) throw new ToolError("INVALID_ARGUMENT", `Unknown option "${rawId}" for model ${model}. Valid options: ${descriptors.map((x) => x.id).join(", ")}.`);
    if (!d) { merged.set(id, rawValue); continue; } // nothing to check against: only a catalogue still being probed
    if (d.type === "boolean") {
      if (typeof rawValue !== "boolean") throw new ToolError("INVALID_ARGUMENT", `Option "${rawId}" takes a boolean.`);
      merged.set(id, rawValue);
    } else {
      const wanted = String(rawValue);
      const choice = d.values?.find((v) => v.id === wanted) ?? d.values?.find((v) => v.label.toLowerCase() === wanted.toLowerCase());
      if (!choice) throw new ToolError("INVALID_ARGUMENT", `Option "${rawId}" must be one of: ${(d.values ?? []).map((v) => v.id).join(", ")}.`);
      merged.set(id, choice.id);
    }
  }
  return { model, options: [...merged.entries()].map(([id, value]) => ({ id, value })) };
}

export function validateAccountId(agent: AgentView, accountId: string | undefined): string | undefined {
  if (accountId === undefined) return undefined;
  if (accountId === "system") return "system";
  if (agent.accounts.some((a) => a.id === accountId)) return accountId;
  const valid = agent.accounts.map((a) => a.id).join(", ");
  throw new ToolError("INVALID_ARGUMENT", `Account "${accountId}" is not usable with ${agent.id}. Valid: ${valid}.`);
}
