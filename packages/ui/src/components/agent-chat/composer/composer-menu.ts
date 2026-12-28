// Ported from T3 Code (MIT): apps/web/src/components/chat/composerSlashCommandSearch.ts,
// packages/shared/src/searchRanking.ts, packages/client-runtime/src/providerSkills.ts
/**
 * The `/` and `$` menus: what is offered, in what order, and what each row
 * inserts.
 *
 * Everything here is pure — the component feeds it a snapshot and a trigger and
 * renders the rows it gets back. Three rules carry the design:
 *
 *  - **Position gating.** Away from offset 0, provider commands are removed;
 *    host commands and skills stay. A provider expands a command only when it
 *    opens the whole message.
 *  - **Ranking.** A name that contains the query beats a description match,
 *    which beats a fuzzy (subsequence) name match; ties break host commands →
 *    provider commands → skills, through a `0\0` / `1\0` / `2\0` tie-breaker
 *    rather than a second sort pass.
 *  - **A skill the provider also advertises as a command is listed once, as
 *    the skill** — the skill row knows its path, scope and invocability; the
 *    command row knows only a name.
 */

import type { ProviderSnapshot, Skill, SlashCommand } from "@orquester/api/agent-chat";

// ---------------------------------------------------------------------------
// Items
// ---------------------------------------------------------------------------

/**
 * The rows that never leave the browser. Selecting one erases the
 * typed text and performs the action; it is never inserted into the draft.
 *
 * `/compact` is deliberately NOT here: the host synthesises it into every
 * adapter's catalog, so it arrives as an ordinary provider command and is
 * gated by {@link compactCommandAvailable}.
 *
 * **`goal` is the one host row that is TYPED**: where the host
 * parses `/goal` (Codex, `capabilities.goals.command === "host"`) there is no
 * provider catalog row for it, so the host advertises it — but the host acts
 * on the SENT text, in `decide("turn")`, so picking it inserts `/goal ` and
 * the user goes on to type the objective or subcommand. Nothing is sent by the
 * pick.
 */
export type HostComposerCommand = "model" | "effort" | "plan" | "default" | "goal";

export type ComposerMenuItem =
  | {
      id: string;
      type: "path";
      label: string;
      description: string;
      path: string;
      pathKind: "file" | "dir";
    }
  | {
      id: string;
      type: "host-command";
      label: string;
      description: string;
      command: HostComposerCommand;
      /** The argument grammar, shown beside the label (`/goal`). */
      hint?: string;
    }
  | { id: string; type: "provider-command"; label: string; description: string; command: SlashCommand }
  | { id: string; type: "skill"; label: string; description: string; skill: Skill };

/** The three item types the `/` menu ranks together. */
export type SlashMenuItem = Extract<
  ComposerMenuItem,
  { type: "host-command" | "provider-command" | "skill" }
>;

// ---------------------------------------------------------------------------
// Skills
// ---------------------------------------------------------------------------

/**
 * Whether a composer pick can start this skill.
 *
 * A disabled skill will not run, and one the provider reserves for the agent
 * (`userInvocable: false`) rejects a user invocation. Everything else is fair
 * game — including `userInvocationOnly` skills, which are the *reason* to show
 * a menu: the agent cannot start them, so `/` is the only way to run them.
 *
 * *T3: `providerSkills.ts:44-56`.*
 */
function isProviderSkillUserInvocable(skill: Skill): boolean {
  return skill.enabled && skill.userInvocable !== false;
}

function dedupeSkillsByName(skills: readonly Skill[]): Skill[] {
  const seen = new Set<string>();
  return skills.filter((skill) => {
    const key = skill.name.trim().toLowerCase();
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

/**
 * The skills a thread works with: its cwd's overlay where the
 * overlay lists any, else the provider's machine-level catalogue. Per array
 * and only when non-empty — an overlay can carry skills and drop commands
 * (Claude's did), and an empty one is never a blank catalogue. One catalogue,
 * read two ways: the composer's `$` and `/` menus OFFER only its enabled,
 * user-invocable skills, deduped by name ({@link skillsForSkillMenu}); the
 * timeline's re-chipping ({@link timelineSkillNames}) chips a mention of ANY
 * skill in it — an agent's launch prompt may name a skill only agents invoke,
 * and it is still that skill.
 */
export function workspaceSkills(
  provider: Pick<ProviderSnapshot, "skills" | "workspaceSnapshots"> | null | undefined,
  cwd: string | null | undefined
): readonly Skill[] {
  const overlay = cwd ? provider?.workspaceSnapshots?.find((snapshot) => snapshot.cwd === cwd) : undefined;
  return overlay?.skills?.length ? overlay.skills : (provider?.skills ?? []);
}

/**
 * The skill names a sent message's `$mentions` are re-chipped against
 * (`ChatTimelineProps.skills`) — the thread's and a drill-in's alike —
 * each once: every skill in the thread's catalogue ({@link workspaceSkills}),
 * enabled or not, user-invocable or not — wider than what the `$` menu offers.
 */
export function timelineSkillNames(
  provider: Pick<ProviderSnapshot, "skills" | "workspaceSnapshots"> | null | undefined,
  cwd: string | null | undefined
): string[] {
  return [...new Set(workspaceSkills(provider, cwd).map((skill) => skill.name))];
}

/** `$` always lists skills; `/` lists them only when the setting is on. */
function skillsForSlashMenu(
  skills: readonly Skill[],
  showSkillsInSlashMenu: boolean
): Skill[] {
  return showSkillsInSlashMenu ? dedupeSkillsByName(skills.filter(isProviderSkillUserInvocable)) : [];
}

/** The `$` menu: every invocable skill, deduped by name. */
function skillsForSkillMenu(skills: readonly Skill[]): Skill[] {
  return dedupeSkillsByName(skills.filter(isProviderSkillUserInvocable));
}

/**
 * Drop any command whose name collides with a visible skill **or with
 * a host command**.
 *
 * The host collision is not hypothetical: the Codex and OpenCode snapshots
 * synthesise an `effort` entry, and `/effort` is client-only — picking the
 * provider row would insert the literal text `/effort ` and forward it to a
 * CLI that does not implement it. `/compact` is the one host command a
 * provider catalog legitimately carries (synthesised), and it is
 * deduped the same way: one row, which takes the host-native path rather than
 * being typed into the draft.
 */
function providerCommandsForSlashMenu(
  commands: readonly SlashCommand[],
  visibleSkills: readonly Skill[],
  hostCommandNames: readonly string[] = []
): SlashCommand[] {
  const taken = new Set([
    ...visibleSkills.map((skill) => skill.name.trim().toLowerCase()),
    ...hostCommandNames.map((name) => name.trim().toLowerCase())
  ]);
  return commands.filter((command) => !taken.has(command.name.trim().toLowerCase()));
}

// This module replaces
// `lib/agent-chat/slash-commands.logic.ts`.
/**
 * **Grok's `/always-approve` is refused** with a pointer at the permission
 * chip, because a provider-side permission change would desynchronise the
 * host's runtime mode.
 *
 * The daemon enforces it too; the composer checks first so the user gets the
 * pointer instead of a turn that fails after the message is already committed.
 * Must be called on the SEND path, not only in the menu — it can be typed.
 */
export function blockedProviderCommandMessage(
  adapterId: string | undefined,
  text: string
): string | null {
  if (adapterId !== "grok") {
    return null;
  }
  return /^\/always-approve(\s|$)/i.test(text.trim())
    ? "Change the permission mode with the composer's mode chip — a provider-side change would desynchronise this thread."
    : null;
}

function titleCaseWords(value: string): string {
  const words: string[] = [];
  for (const segment of value.split(/[\s:_-]+/)) {
    if (segment.length === 0) continue;
    words.push(segment.charAt(0).toUpperCase() + segment.slice(1));
  }
  return words.join(" ");
}

export function formatSkillDisplayName(skill: Skill): string {
  const displayName = skill.displayName?.trim();
  return displayName ? displayName : titleCaseWords(skill.name);
}

function skillDescription(skill: Skill): string {
  return (
    skill.shortDescription ?? skill.description ?? (skill.scope ? `${skill.scope} skill` : "Run provider skill")
  );
}

/**
 * The row's secondary line. **Argument hints render there when there is no
 * description** — there is no parameter form and no placeholder-stepping.
 *
 * *T3: `ChatComposer.tsx:2358` — `description ?? input.hint ?? "Run provider command"`.*
 */
function providerCommandDescription(command: SlashCommand): string {
  return command.description ?? command.input?.hint ?? "Run provider command";
}

// ---------------------------------------------------------------------------
// Ranking
// ---------------------------------------------------------------------------

function normalizeSearchQuery(input: string, trimLeadingPattern?: RegExp): string {
  const trimmed = input.trim();
  if (!trimmed) return "";
  return (trimLeadingPattern ? trimmed.replace(trimLeadingPattern, "") : trimmed).toLowerCase();
}

function lengthPenalty(value: string, query: string): number {
  return Math.min(64, Math.max(0, value.length - query.length));
}

function findBoundaryMatchIndex(
  value: string,
  query: string,
  boundaryMarkers: readonly string[]
): number | null {
  let best: number | null = null;
  for (const marker of boundaryMarkers) {
    const index = value.indexOf(`${marker}${query}`);
    if (index === -1) continue;
    const matchIndex = index + marker.length;
    if (best === null || matchIndex < best) best = matchIndex;
  }
  return best;
}

/** Subsequence ("fuzzy") distance: lower is better, `null` when it does not match. */
function scoreSubsequenceMatch(value: string, query: string): number | null {
  if (!query) return 0;
  let queryIndex = 0;
  let firstMatchIndex = -1;
  let previousMatchIndex = -1;
  let gapPenalty = 0;

  for (let valueIndex = 0; valueIndex < value.length; valueIndex += 1) {
    if (value[valueIndex] !== query[queryIndex]) continue;
    if (firstMatchIndex === -1) firstMatchIndex = valueIndex;
    if (previousMatchIndex !== -1) gapPenalty += valueIndex - previousMatchIndex - 1;
    previousMatchIndex = valueIndex;
    queryIndex += 1;
    if (queryIndex === query.length) {
      const spanPenalty = valueIndex - firstMatchIndex + 1 - query.length;
      return firstMatchIndex * 2 + gapPenalty * 3 + spanPenalty + lengthPenalty(value, query);
    }
  }
  return null;
}

/**
 * Tiered match score; **lower is better** and `null` means "no match".
 * Expects pre-normalised (trimmed, lowercased) inputs.
 *
 * *T3: `searchRanking.ts:81-135`.*
 */
function scoreQueryMatch(input: {
  value: string;
  query: string;
  exactBase: number;
  prefixBase?: number;
  boundaryBase?: number;
  includesBase?: number;
  fuzzyBase?: number;
  boundaryMarkers?: readonly string[];
}): number | null {
  const { value, query } = input;
  if (!value || !query) return null;
  if (value === query) return input.exactBase;

  if (input.prefixBase !== undefined && value.startsWith(query)) {
    return input.prefixBase + lengthPenalty(value, query);
  }
  if (input.boundaryBase !== undefined) {
    const boundaryIndex = findBoundaryMatchIndex(
      value,
      query,
      input.boundaryMarkers ?? [" ", "-", "_", "/"]
    );
    if (boundaryIndex !== null) {
      return input.boundaryBase + boundaryIndex * 2 + lengthPenalty(value, query);
    }
  }
  if (input.includesBase !== undefined) {
    const includesIndex = value.indexOf(query);
    if (includesIndex !== -1) {
      return input.includesBase + includesIndex * 2 + lengthPenalty(value, query);
    }
  }
  if (input.fuzzyBase !== undefined) {
    const fuzzy = scoreSubsequenceMatch(value, query);
    if (fuzzy !== null) return input.fuzzyBase + fuzzy;
  }
  return null;
}

const NAME_MATCH_BASES = {
  exactBase: 0,
  prefixBase: 2,
  boundaryBase: 4,
  includesBase: 6,
  boundaryMarkers: ["-", "_", "/"]
} as const;

interface SlashMenuRank {
  /** 0: the name contains the query; 1: the description does; 2: fuzzy name match. */
  tier: 0 | 1 | 2;
  /** Orders the rows of one tier; a score's position and length parts are unbounded across tiers. */
  score: number;
}

function rankSlashMenuItem(item: SlashMenuItem, query: string): SlashMenuRank | null {
  const name = (
    item.type === "host-command"
      ? item.command
      : item.type === "provider-command"
        ? item.command.name
        : item.skill.name
  ).toLowerCase();

  const nameScore = scoreQueryMatch({ value: name, query, ...NAME_MATCH_BASES });
  if (nameScore !== null) return { tier: 0, score: nameScore };

  const descriptionScore = scoreQueryMatch({
    value: item.description.toLowerCase(),
    query,
    exactBase: 0,
    prefixBase: 2,
    boundaryBase: 4,
    includesBase: 6
  });
  if (descriptionScore !== null) return { tier: 1, score: descriptionScore };

  const fuzzyScore = scoreSubsequenceMatch(name, query);
  return fuzzyScore === null ? null : { tier: 2, score: fuzzyScore };
}

function tieBreakerFor(item: SlashMenuItem): string {
  if (item.type === "host-command") return `0\u0000${item.command}`;
  if (item.type === "provider-command") return `1\u0000${item.command.name}`;
  return `2\u0000${item.skill.name}`;
}

/**
 * Away from offset 0 provider commands are removed; host commands
 * apply locally and skills insert a `$` mention the host dispatches from any
 * position, so both stay.
 *
 * *T3: `composerSlashCommandSearch.ts:15-29`.*
 */
function slashMenuItemsForPromptPosition(
  items: readonly SlashMenuItem[],
  isAtPromptStart: boolean
): SlashMenuItem[] {
  if (isAtPromptStart) return [...items];
  // The typed host `/goal` is positioned like a provider command: the host
  // recognises it only when it opens the message, and anywhere
  // else it would reach the model as text — the bug it exists to fix.
  return items.filter(
    (item) =>
      item.type !== "provider-command" && !(item.type === "host-command" && item.command === "goal")
  );
}

function searchSlashMenuItems(
  items: readonly SlashMenuItem[],
  query: string
): SlashMenuItem[] {
  const normalized = normalizeSearchQuery(query, /^\/+/);
  if (!normalized) return [...items];

  const ranked: Array<SlashMenuRank & { item: SlashMenuItem; tieBreaker: string }> = [];
  for (const item of items) {
    const rank = rankSlashMenuItem(item, normalized);
    if (rank === null) continue;
    ranked.push({ item, ...rank, tieBreaker: tieBreakerFor(item) });
  }
  ranked.sort(
    (left, right) =>
      left.tier - right.tier ||
      left.score - right.score ||
      left.tieBreaker.localeCompare(right.tieBreaker)
  );
  return ranked.map((entry) => entry.item);
}

function searchSkills(skills: readonly Skill[], query: string): Skill[] {
  const normalized = normalizeSearchQuery(query);
  if (!normalized) return [...skills];
  const ranked: Array<{ skill: Skill; score: number }> = [];
  for (const skill of skills) {
    const score = scoreQueryMatch({
      value: skill.name.toLowerCase(),
      query: normalized,
      ...NAME_MATCH_BASES,
      fuzzyBase: 100
    });
    if (score === null) continue;
    ranked.push({ skill, score });
  }
  ranked.sort((left, right) =>
    left.score !== right.score ? left.score - right.score : left.skill.name.localeCompare(right.skill.name)
  );
  return ranked.map((entry) => entry.skill);
}

// ---------------------------------------------------------------------------
// Building the menu
// ---------------------------------------------------------------------------

export interface SlashMenuInput {
  slashCommands: readonly SlashCommand[];
  skills: readonly Skill[];
  /** `/plan` and `/default` only where the toggle is shown. */
  showPlanModeToggle: boolean;
  /** `/effort` only when the selected model carries a reasoning descriptor. */
  hasEffortOption: boolean;
  /** Precondition list for `/compact` — see {@link compactCommandAvailable}. */
  compactAvailable: boolean;
  /** User setting, default on. `$` always lists skills regardless. */
  showSkillsInSlashMenu: boolean;
  isAtPromptStart: boolean;
  query: string;
  /**
   * The host parses `/goal` for this adapter (`capabilities.goals.command ===
   * "host"`, Codex), so the host advertises it. A provider that
   * parses its own (Claude, Grok) lists it in its catalog, used unchanged.
   */
  hostGoalCommand?: boolean;
}

const HOST_COMMAND_DESCRIPTIONS: Record<HostComposerCommand, string> = {
  model: "Switch the model for this thread",
  effort: "Change the reasoning effort for this thread",
  plan: "Switch this thread into plan mode",
  default: "Switch this thread back to normal build mode",
  goal: "Set, check, pause, resume or clear a goal"
};

/** The argument grammar of the host-parsed `/goal`. */
const HOST_COMMAND_HINTS: Partial<Record<HostComposerCommand, string>> = {
  goal: "<objective> | pause | resume | clear | edit <objective>"
};

/**
 * The `/compact` precondition, in full: the thread has something to
 * compact, and the draft is otherwise empty — no text after the trigger, no
 * text before it, no attachments and no context chips — because the
 * host-native path discards all of that.
 *
 * *T3: `ChatComposer.tsx:2234-2244`.*
 */
export function compactCommandAvailable(input: {
  threadHasContent: boolean;
  textBeforeTrigger: string;
  textAfterTrigger: string;
  attachmentCount: number;
  contextCount: number;
}): boolean {
  return (
    input.threadHasContent &&
    input.textBeforeTrigger.trim() === "" &&
    input.textAfterTrigger.trim() === "" &&
    input.attachmentCount === 0 &&
    input.contextCount === 0
  );
}

/** The `/` menu's rows, gated and ranked. */
export function buildSlashMenuItems(input: SlashMenuInput): SlashMenuItem[] {
  const hostCommands: HostComposerCommand[] = ["model"];
  if (input.hasEffortOption) hostCommands.push("effort");
  if (input.showPlanModeToggle) hostCommands.push("plan", "default");
  if (input.hostGoalCommand === true) hostCommands.push("goal");

  const hostItems: SlashMenuItem[] = hostCommands.map((command) => {
    const hint = HOST_COMMAND_HINTS[command];
    return {
      id: `host:${command}`,
      type: "host-command",
      command,
      label: `/${command}`,
      description: HOST_COMMAND_DESCRIPTIONS[command],
      ...(hint !== undefined ? { hint } : {})
    };
  });

  const visibleSkills = skillsForSlashMenu(input.skills, input.showSkillsInSlashMenu);
  const providerItems: SlashMenuItem[] = providerCommandsForSlashMenu(
    input.slashCommands,
    visibleSkills,
    // `/effort` is client-only, so a synthesised provider row for it is a
    // duplicate that would reach the CLI as literal text. `/compact` is
    // handled below: it stays a provider row, because the host-native path
    // recognises it from the sent text.
    hostCommands
  )
    .filter((command) => command.name !== "compact" || input.compactAvailable)
    .map((command) => ({
      id: `provider:${command.name}`,
      type: "provider-command",
      command,
      label: `/${command.name}`,
      description: providerCommandDescription(command)
    }));

  const skillItems: SlashMenuItem[] = visibleSkills.map((skill) => ({
    id: `skill:${skill.name}`,
    type: "skill",
    skill,
    label: `/${skill.name}`,
    description: skillDescription(skill)
  }));

  return searchSlashMenuItems(
    slashMenuItemsForPromptPosition(
      [...hostItems, ...providerItems, ...skillItems],
      input.isAtPromptStart
    ),
    input.query
  );
}

/** The `$` menu's rows. Skills only, always, regardless of the `/` setting. */
export function buildSkillMenuItems(skills: readonly Skill[], query: string): ComposerMenuItem[] {
  return searchSkills(skillsForSkillMenu(skills), query).map((skill) => ({
    id: `skill:${skill.name}`,
    type: "skill" as const,
    skill,
    label: formatSkillDisplayName(skill),
    description: skillDescription(skill)
  }));
}

// ---------------------------------------------------------------------------
// Insertion
// ---------------------------------------------------------------------------

/**
 * What a row does when it is picked.
 *
 *  - a provider command inserts `` `/name ` `` with a trailing space,
 *  - a skill inserts `` `$name ` ``,
 *  - a path inserts the canonical path with a trailing space,
 *  - **a host command inserts nothing** — it erases the trigger and acts —
 *    except the host `/goal`, which the host reads off the sent text and so
 *    inserts `` `/goal ` `` for the user to finish.
 *
 * *T3: `ChatComposer.tsx:3597-3643`.*
 */
export function menuItemReplacement(item: ComposerMenuItem): string {
  switch (item.type) {
    case "host-command":
      return item.command === "goal" ? "/goal " : "";
    case "provider-command":
      return `/${item.command.name} `;
    case "skill":
      return `$${item.skill.name} `;
    case "path":
      return `@${item.path} `;
  }
}

/**
 * What picking a row DOES beyond the text {@link menuItemReplacement} puts in
 * the draft: the host command to perform, or `null` when the insertion is the
 * whole pick — every provider command, skill and path, and the host `/goal`,
 * which the host parses from the sent text. No pick sends a
 * message.
 */
export function menuItemAction(
  item: ComposerMenuItem
): Exclude<HostComposerCommand, "goal"> | null {
  if (item.type !== "host-command" || item.command === "goal") return null;
  return item.command;
}
