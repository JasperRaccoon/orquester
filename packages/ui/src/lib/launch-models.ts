import { resolveSelectedModel, type ProviderModel, type ProviderSnapshot } from "@orquester/api/agent-chat";

/**
 * Picking a model at launch. A launch must name a model: the host refuses an empty
 * `modelSelection.model`. A catalogue can hold hundreds of models, so the menu shows a short
 * subset plus search. Pure.
 */

/** How many model chips the launcher shows before the rest go behind search. */
const LAUNCH_MODEL_CHIP_LIMIT = 6;

/**
 * The model a launch should use: the user's remembered pick while the catalogue still serves it
 * (a dropped one would fail at the provider), else the catalogue's default as
 * {@link resolveSelectedModel} picks it, never a legacy model while there is another. `null` only
 * without a catalogue: the caller then says so instead of posting a launch that would be refused.
 *
 * A pending snapshot (`status: "unknown"`, the bundled catalogue) resolves like any other, so a
 * cold host is launchable at once; the host checks the model again at thread creation.
 */
export function resolveLaunchModel(input: {
  snapshot: Pick<ProviderSnapshot, "models"> | null;
  preferred?: string | undefined;
}): string | null {
  return resolveSelectedModel(input.snapshot?.models ?? [], input.preferred ? { model: input.preferred } : null)?.slug ?? null;
}

/**
 * The provider a slug belongs to: the segment before the first `/`
 * (`openrouter/anthropic/claude-3-haiku` → `openrouter`), or `null` for a
 * bare slug the adapter serves itself.
 */
function modelProviderOf(slug: string): string | null {
  const cut = slug.indexOf("/");
  return cut > 0 ? slug.slice(0, cut) : null;
}

/**
 * What a model reads as in a list. The catalogue's own `name` where it has one
 * — the composer's chip already uses it, and the two surfaces naming the same
 * model differently is its own bug — else the last meaningful slug segment.
 */
export function modelDisplayName(model: Pick<ProviderModel, "slug" | "name" | "shortName">): string {
  if (model.shortName && model.shortName.length > 0) {
    return model.shortName;
  }
  if (model.name && model.name.length > 0) {
    return model.name;
  }
  const segments = model.slug.split("/").filter((segment) => segment.length > 0);
  return segments.at(-1) ?? model.slug;
}

export interface LaunchModelChoice {
  slug: string;
  label: string;
  /** `null` for a model the adapter serves under its own name. */
  provider: string | null;
  isDefault: boolean;
}

function toChoice(model: ProviderModel): LaunchModelChoice {
  return {
    slug: model.slug,
    label: modelDisplayName(model),
    provider: modelProviderOf(model.slug),
    isDefault: model.isDefault === true
  };
}

export interface LaunchModelList {
  /** The chips to render, always including the selected model. */
  shown: LaunchModelChoice[];
  /** How many the query or the cap left out — the "…and N more" count. */
  hidden: number;
  /** True when the catalogue is big enough to be worth searching. */
  searchable: boolean;
}

/**
 * The models a launcher row actually renders.
 *
 * With no query: the selected model, the catalogue default and the first few
 * entries — never the whole catalogue. With a query: a case-insensitive match
 * on the slug **or** the display name, capped, so typing `haiku` finds
 * `openrouter/anthropic/claude-3-haiku` and typing `openrouter` finds that
 * provider's models.
 *
 * The selected model is always present, even when the query excludes it, so
 * the row can never show a chip set with nothing selected.
 */
export function launchModelList(input: {
  models: readonly ProviderModel[];
  selected: string | null;
  query?: string;
}): LaunchModelList {
  const limit = LAUNCH_MODEL_CHIP_LIMIT;
  const all = input.models.map(toChoice);
  const searchable = all.length > limit;
  const query = (input.query ?? "").trim().toLowerCase();

  const matches = query
    ? all.filter(
        (choice) =>
          choice.slug.toLowerCase().includes(query) || choice.label.toLowerCase().includes(query)
      )
    : all;

  const cap = query ? limit * 4 : limit;
  const shown: LaunchModelChoice[] = [];
  const taken = new Set<string>();

  // The selected model leads, so it is visible whatever the query says.
  const selected = input.selected ? all.find((choice) => choice.slug === input.selected) : undefined;
  if (selected) {
    shown.push(selected);
    taken.add(selected.slug);
  }
  // Then the catalogue's default (when it is not already the selection), so
  // "back to the default" is always one click away.
  if (!query) {
    const fallback = all.find((choice) => choice.isDefault && !taken.has(choice.slug));
    if (fallback) {
      shown.push(fallback);
      taken.add(fallback.slug);
    }
  }
  for (const choice of matches) {
    if (shown.length >= cap) {
      break;
    }
    if (!taken.has(choice.slug)) {
      shown.push(choice);
      taken.add(choice.slug);
    }
  }

  return { shown, hidden: matches.filter((choice) => !taken.has(choice.slug)).length, searchable };
}
