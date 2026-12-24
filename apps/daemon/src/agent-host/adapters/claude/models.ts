/**
 * Model catalog and option descriptors from the installed CLI's free
 * `supportedModels()` probe (fixtures/claude README observation 15).
 * The CLI supplies model availability and capabilities; static aliases are
 * used when no live catalog is available. The version gate applies to the CLI.
 */

import type {
  ModelCapabilities,
  ModelSelection,
  ProviderModel,
  ProviderOptionDescriptor,
  ProviderOptionSelectionValue
} from "@orquester/api/agent-chat";

/**
 * The CLI version this adapter was validated against, and the floor it
 * refuses below (§3.2, §10 "version gates refuse rather than degrade").
 *
 * 2.1.121 is the release in which `AskUserQuestion` answers are looked up by
 * **question text** (§4.5). Below it the reply shape this adapter sends is
 * silently ignored, which is the difference between a question the user can
 * answer and a turn that hangs — so it is refused with the required version
 * rather than started.
 */
export const MINIMUM_CLAUDE_CLI_VERSION = "2.1.121";

/** `claude --version` prints `2.1.210 (Claude Code)`. */
export function parseClaudeVersion(output: string): string | null {
  const match = /(\d+)\.(\d+)\.(\d+)(?:[-+][0-9A-Za-z.-]+)?/.exec(output);
  return match ? match[0] : null;
}

/**
 * Compare two dotted versions numerically. Returns <0, 0 or >0. Unparsable
 * segments count as 0, which is deliberate: a version that cannot be read must
 * fail a minimum rather than pass it (§10).
 */
function compareVersions(left: string, right: string): number {
  const a = left.split(/[.+-]/);
  const b = right.split(/[.+-]/);
  const length = Math.max(a.length, b.length);
  for (let index = 0; index < length; index += 1) {
    const x = Number.parseInt(a[index] ?? "0", 10);
    const y = Number.parseInt(b[index] ?? "0", 10);
    const xn = Number.isFinite(x) ? x : 0;
    const yn = Number.isFinite(y) ? y : 0;
    if (xn !== yn) {
      return xn < yn ? -1 : 1;
    }
  }
  return 0;
}

export function meetsMinimumClaudeVersion(version: string | null): boolean {
  if (version === null) {
    return false;
  }
  return compareVersions(version, MINIMUM_CLAUDE_CLI_VERSION) >= 0;
}

export function claudeVersionGateMessage(version: string | null): string {
  return version === null
    ? `Could not read the Claude CLI version. Orquester chat needs claude ${MINIMUM_CLAUDE_CLI_VERSION} or newer.`
    : `Claude CLI ${version} is too old for Orquester chat. Install claude ${MINIMUM_CLAUDE_CLI_VERSION} or newer (npm install -g @anthropic-ai/claude-code).`;
}

// ---------------------------------------------------------------------------
// The catalogue
// ---------------------------------------------------------------------------

/** The SDK's `ModelInfo`, read structurally so an added field cannot break it. */
interface ClaudeModelInfo {
  value?: unknown;
  resolvedModel?: unknown;
  displayName?: unknown;
  description?: unknown;
  supportsEffort?: unknown;
  supportedEffortLevels?: unknown;
  supportsAdaptiveThinking?: unknown;
  supportsFastMode?: unknown;
  supportsAutoMode?: unknown;
}

const EFFORT_LABELS: Record<string, string> = {
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "Extra high",
  max: "Max"
};

/**
 * The effort a chat naming none runs at. Marked `isDefault` on the picker's
 * descriptor AND applied by {@link resolveEffortLevel}, so what the chip shows
 * as the default is exactly what the launch sends.
 */
const DEFAULT_EFFORT_CHOICE = "high";

export const CLAUDE_OPTION_IDS = {
  effort: "effort",
  thinking: "thinking",
  fastMode: "fastMode",
  ultracode: "ultracode"
} as const;

function optionDescriptorsFor(info: ClaudeModelInfo): ProviderOptionDescriptor[] {
  const descriptors: ProviderOptionDescriptor[] = [];
  const levels = Array.isArray(info.supportedEffortLevels)
    ? info.supportedEffortLevels.filter((level): level is string => typeof level === "string")
    : [];
  if (info.supportsEffort === true && levels.length > 0) {
    descriptors.push({
      id: CLAUDE_OPTION_IDS.effort,
      label: "Effort",
      description: "How much reasoning the model spends on a turn.",
      type: "select",
      options: levels.map((level) => ({
        id: level,
        label: EFFORT_LABELS[level] ?? level,
        ...(level === DEFAULT_EFFORT_CHOICE ? { isDefault: true } : {})
      }))
    });
  }
  // Absence means "not supported", not "unknown": the haiku row omits every
  // capability flag (fixtures README observation 15).
  if (info.supportsAdaptiveThinking === true) {
    descriptors.push({
      id: CLAUDE_OPTION_IDS.thinking,
      label: "Thinking",
      description: "Show the model's summarised reasoning.",
      type: "boolean"
    });
  }
  if (info.supportsFastMode === true) {
    descriptors.push({
      id: CLAUDE_OPTION_IDS.fastMode,
      label: "Fast mode",
      description: "Trade some quality for latency where the plan allows it.",
      type: "boolean"
    });
  }
  // T3 carried `ultracode` as an effort choice in its bundled manifest; the
  // CLI's own level list never names it, so it is its own boolean, gated on the
  // `xhigh` support the SDK requires for it.
  if (levels.includes("xhigh")) {
    descriptors.push({
      id: CLAUDE_OPTION_IDS.ultracode,
      label: "Ultracode",
      description: "Extra-high effort plus standing dynamic-workflow orchestration.",
      type: "boolean"
    });
  }
  return descriptors;
}

/**
 * The largest context window Claude Code runs the model with. The CLI does not say it; it holds a
 * model with less to what it has, so an unknown one is offered the most there is.
 */
function claudeMaxContextTokens(model: string): number {
  return /haiku-4/.test(model) ? 200_000 : 1_000_000;
}

function toProviderModel(info: ClaudeModelInfo): ProviderModel | undefined {
  const slug = typeof info.value === "string" ? info.value.trim() : "";
  if (slug.length === 0) {
    return undefined;
  }
  const displayName = typeof info.displayName === "string" ? info.displayName.trim() : "";
  const descriptors = optionDescriptorsFor(info);
  const capabilities: ModelCapabilities | null =
    descriptors.length > 0 ? { optionDescriptors: descriptors } : null;
  const resolved = typeof info.resolvedModel === "string" ? info.resolvedModel.trim() : "";
  return {
    slug,
    name: displayName.length > 0 ? displayName : slug,
    ...(displayName.length > 0 ? { shortName: displayName } : {}),
    ...(slug === "default" ? { isDefault: true } : {}),
    capabilities,
    // `description` has no home on ProviderModel; the resolved id does, as the
    // sub-provider line the picker shows under the name.
    // `modelSettings` is keyed by that same id, whatever alias the chat names the model by.
    ...(resolved.length > 0
      ? {
          subProvider: resolved,
          autoCompact: { key: resolved.replace(/\[1m\]$/i, ""), maxTokens: claudeMaxContextTokens(resolved) }
        }
      : {})
  };
}

export function toProviderModels(models: unknown): ProviderModel[] {
  if (!Array.isArray(models)) {
    return [];
  }
  const out: ProviderModel[] = [];
  const seen = new Set<string>();
  for (const entry of models) {
    if (entry === null || typeof entry !== "object") {
      continue;
    }
    const model = toProviderModel(entry as ClaudeModelInfo);
    if (model && !seen.has(model.slug)) {
      seen.add(model.slug);
      out.push(model);
    }
  }
  return out.map((model) => nameDefaultAfterItsModel(model, out));
}

/**
 * Keep the CLI's `default` slug while naming the model it resolves to.
 * Prefer a sibling's display name, falling back to the resolved id.
 */
function nameDefaultAfterItsModel(model: ProviderModel, all: readonly ProviderModel[]): ProviderModel {
  if (model.slug !== "default" || !model.subProvider) return model;
  const resolved = model.subProvider;
  const sibling = all.find(
    (candidate) =>
      candidate.slug !== "default" &&
      (candidate.slug === resolved || candidate.subProvider === resolved)
  );
  const label = `Default · ${sibling?.shortName ?? sibling?.name ?? resolved}`;
  return { ...model, name: label, shortName: label };
}

/**
 * Fallback aliases used before the probe or when it returns no models.
 * The live catalog replaces these and supplies the capability descriptors.
 *
 * Ported from T3 Code (MIT): `apps/server/src/provider/model-manifest.json`
 * (`providers.claudeAgent.models`) and
 * `apps/server/src/provider/Layers/ClaudeProvider.ts:595-640`.
 * Keep family aliases rather than dated model IDs so the CLI resolves them.
 */
export const FALLBACK_CLAUDE_MODELS: readonly ProviderModel[] = [
  { slug: "default", name: "Default (recommended)", isDefault: true, capabilities: null },
  { slug: "opus", name: "Opus", capabilities: null },
  { slug: "sonnet", name: "Sonnet", capabilities: null },
  { slug: "haiku", name: "Haiku", capabilities: null },
  { slug: "fable", name: "Fable", capabilities: null }
];

// ---------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------

function selectionOptionValue(
  selection: ModelSelection | undefined,
  id: string
): ProviderOptionSelectionValue | undefined {
  return selection?.options?.find((option) => option.id === id)?.value;
}

export function selectionStringOption(
  selection: ModelSelection | undefined,
  id: string
): string | undefined {
  const value = selectionOptionValue(selection, id);
  return typeof value === "string" && value.trim().length > 0 ? value.trim() : undefined;
}

function selectionBooleanOption(
  selection: ModelSelection | undefined,
  id: string
): boolean | undefined {
  const value = selectionOptionValue(selection, id);
  return typeof value === "boolean" ? value : undefined;
}

/**
 * Whether `model` came from the live catalogue, so a missing descriptor means
 * "not supported". A fallback alias carries no capabilities at all: its
 * `null` means "unknown", and the selection is passed through to the CLI.
 */
export function hasKnownCapabilities(model: ProviderModel | undefined): model is ProviderModel {
  return model !== undefined && !FALLBACK_CLAUDE_MODELS.includes(model);
}

/** The SDK's `EffortLevel` union — anything else is dropped, never passed on. */
const EFFORT_LEVELS = new Set(["low", "medium", "high", "xhigh", "max"]);

export function resolveEffortLevel(
  selection: ModelSelection | undefined,
  model: ProviderModel | undefined
): "low" | "medium" | "high" | "xhigh" | "max" | undefined {
  const requested = selectionStringOption(selection, CLAUDE_OPTION_IDS.effort);
  if (requested === undefined) {
    // No choice made: apply the catalogue default the picker marks, but only
    // where a live catalogue entry says the model supports it. An invalid or
    // unsupported *request* below stays `undefined` so the session's warning
    // ("the model's default is used") keeps firing.
    return defaultEffortLevel(model);
  }
  if (!EFFORT_LEVELS.has(requested)) {
    return undefined;
  }
  if (!hasKnownCapabilities(model)) {
    // No catalogue entry to check against (a probe that failed, or a session
    // started on the fallback aliases): pass the level through and let the CLI
    // reject it rather than silently dropping the user's choice.
    return requested as "low" | "medium" | "high" | "xhigh" | "max";
  }
  const descriptor = model.capabilities?.optionDescriptors?.find(
    (entry) => entry.id === CLAUDE_OPTION_IDS.effort
  );
  // Absence means "not supported", not "unknown": the haiku row omits every
  // capability flag (fixtures/claude README observation 15).
  if (descriptor === undefined || descriptor.type !== "select") {
    return undefined;
  }
  if (!descriptor.options.some((option) => option.id === requested)) {
    return undefined;
  }
  return requested as "low" | "medium" | "high" | "xhigh" | "max";
}

/**
 * The effort a chat naming none gets: the descriptor choice marked
 * `isDefault` ({@link DEFAULT_EFFORT_CHOICE}). A fallback alias (capabilities
 * unknown) or a model without effort support gets none — the CLI keeps its
 * own default rather than being sent a level nothing validated.
 */
function defaultEffortLevel(
  model: ProviderModel | undefined
): "low" | "medium" | "high" | "xhigh" | "max" | undefined {
  if (!hasKnownCapabilities(model)) {
    return undefined;
  }
  const descriptor = model.capabilities?.optionDescriptors?.find(
    (entry) => entry.id === CLAUDE_OPTION_IDS.effort
  );
  if (descriptor === undefined || descriptor.type !== "select") {
    return undefined;
  }
  const choice = descriptor.options.find((option) => option.isDefault)?.id;
  return choice !== undefined && EFFORT_LEVELS.has(choice)
    ? (choice as "low" | "medium" | "high" | "xhigh" | "max")
    : undefined;
}

/** A boolean option only applies where the selected model advertises it. */
export function resolveBooleanOption(
  selection: ModelSelection | undefined,
  model: ProviderModel | undefined,
  id: string
): boolean | undefined {
  const requested = selectionBooleanOption(selection, id);
  if (requested === undefined) {
    return undefined;
  }
  if (!hasKnownCapabilities(model)) {
    return requested;
  }
  const descriptor = model.capabilities?.optionDescriptors?.find((entry) => entry.id === id);
  if (descriptor === undefined || descriptor.type !== "boolean") {
    return undefined;
  }
  return requested;
}

export function findModel(
  models: readonly ProviderModel[],
  slug: string | undefined
): ProviderModel | undefined {
  if (slug === undefined || slug.trim().length === 0) {
    return undefined;
  }
  const needle = slug.trim();
  return (
    models.find((model) => model.slug === needle) ??
    models.find((model) => model.subProvider === needle)
  );
}
