/**
 * The skill and command editor's other sources (agent profile spec §6):
 * Git URL and Upload scan into a checklist of candidates; Copy from agent
 * lists another agent's own items of the same kind.
 */

import {
  AGENT_PROFILE_AGENTS,
  PROFILE_COPYABLE_KINDS,
  PROFILE_ITEM_KIND_LABELS,
  PROFILE_ITEM_KINDS,
  type AgentProfileAgentId,
  type AgentProfileSnapshot,
  type ProfileImportCandidate,
  type ProfileItem,
  type ProfileItemKind
} from "@orquester/api";

export type MarkdownSource = "write" | "git" | "upload" | "copy";

export const MARKDOWN_SOURCES: readonly { id: MarkdownSource; label: string }[] = [
  { id: "write", label: "Write" },
  { id: "git", label: "Git URL" },
  { id: "upload", label: "Upload" },
  { id: "copy", label: "Copy from agent" }
];

/** What a new scan starts with ticked: every candidate that would not collide. */
export function defaultPicks(candidates: readonly ProfileImportCandidate[]): string[] {
  return candidates.filter((candidate) => !candidate.exists).map((candidate) => candidate.ref);
}

export function togglePick(picks: readonly string[], ref: string): string[] {
  return picks.includes(ref) ? picks.filter((entry) => entry !== ref) : [...picks, ref];
}

/** Picked candidates that already exist: importing them needs Replace or Keep both. */
export function pickedCollisions(candidates: readonly ProfileImportCandidate[], picks: readonly string[]): ProfileImportCandidate[] {
  return candidates.filter((candidate) => candidate.exists && picks.includes(candidate.ref));
}

/** Tick all, or untick all when every one is ticked. */
export function toggleAllPicks(candidates: readonly ProfileImportCandidate[], picks: readonly string[]): string[] {
  const all = candidates.map((candidate) => candidate.ref);
  return all.every((ref) => picks.includes(ref)) ? [] : all;
}

const GIT_URL = /^(https?|ssh|git):\/\/\S+$|^[\w.-]+@[\w.-]+:\S+$/;

export function gitUrlError(url: string): string | undefined {
  const trimmed = url.trim();
  if (trimmed === "") return "Enter a repository URL";
  if (!GIT_URL.test(trimmed)) return "Use an https://, ssh:// or git@host:path URL";
  return undefined;
}

export const UPLOAD_ACCEPT = ".zip,.md";

export function uploadFileError(name: string): string | undefined {
  return /\.(zip|md)$/i.test(name) ? undefined : "Choose a .zip or a .md file";
}

/** The agents "Copy from agent" can copy from: every other one. */
export function copySourceAgents(agent: AgentProfileAgentId): AgentProfileAgentId[] {
  return AGENT_PROFILE_AGENTS.filter((other) => other !== agent);
}

/**
 * The agent "Copy from agent" starts on: the first other one not known to be
 * missing (`installed` answers `null` while the overview has not said).
 */
export function defaultCopySource(
  agent: AgentProfileAgentId,
  installed: (agent: AgentProfileAgentId) => boolean | null
): AgentProfileAgentId {
  const choices = copySourceAgents(agent);
  return choices.find((choice) => installed(choice) !== false) ?? choices[0]!;
}

/** The other agent's own items of this kind — the only ones a copy takes. */
export function copyableItems(snapshot: AgentProfileSnapshot | null, kind: ProfileItemKind): ProfileItem[] {
  if (!snapshot || !PROFILE_COPYABLE_KINDS.includes(kind)) return [];
  return snapshot.items
    .filter((item) => item.kind === kind && item.source.type === "user")
    .sort((a, b) => a.name.localeCompare(b.name));
}

/** The upload's progress as a whole percentage (0 while the size is unknown). */
export function uploadPercent(sent: number, total: number): number {
  if (!(total > 0)) return 0;
  return Math.max(0, Math.min(100, Math.round((sent / total) * 100)));
}

/**
 * What an import is about to add, in words: "Adds 2 skills and 1 MCP server." —
 * and how many of them exist already, which is asked before anything is sent.
 * `null` with nothing picked.
 */
export function importSummary(picked: readonly { kind: ProfileItemKind; exists?: boolean }[]): string | null {
  const parts = PROFILE_ITEM_KINDS.flatMap((kind) => {
    const count = picked.filter((item) => item.kind === kind).length;
    if (count === 0) return [];
    const label = PROFILE_ITEM_KIND_LABELS[kind][count === 1 ? "one" : "many"];
    return [`${count} ${kind === "mcp" ? label : label.toLowerCase()}`];
  });
  if (parts.length === 0) return null;
  const list = parts.length === 1 ? parts[0] : `${parts.slice(0, -1).join(", ")} and ${parts[parts.length - 1]}`;
  const exist = picked.filter((item) => item.exists).length;
  return `Adds ${list}.${exist === 0 ? "" : ` ${exist} already there: you choose what happens next.`}`;
}
