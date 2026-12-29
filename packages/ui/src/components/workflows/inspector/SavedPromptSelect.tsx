/**
 * Picking a saved prompt, as the agent block's prompt and a gate's reviewer
 * both do: the list, pinned first, and what the prompt becomes when it changes
 * between written here and saved.
 */

import React, { useMemo } from "react";

import type { AgentPrompt, SavedPrompt } from "@orquester/api";

import { useSavedPrompts } from "../../../lib/saved-prompts/hooks";
import { SelectInput } from "../ui/controls";

type SavedPromptRef = Extract<AgentPrompt, { kind: "saved" }>;

/** The id a prompt has until a saved one is picked. */
export const UNPICKED_PROMPT_ID = "unset";

interface SavedPromptChoices {
  /** Pinned first, then by title. */
  prompts: readonly SavedPrompt[];
  loading: boolean;
}

/** The saved prompts a block of `projectPath` can use. */
export function useSavedPromptChoices(projectPath: string): SavedPromptChoices {
  const { prompts, status } = useSavedPrompts(projectPath);
  const sorted = useMemo(
    () => [...prompts].sort((a, b) => Number(b.pinned) - Number(a.pinned) || a.title.localeCompare(b.title)),
    [prompts]
  );
  return { prompts: sorted, loading: status === "loading" };
}

/**
 * `prompt` changed to `kind`. Written text starts from what the saved prompt sends — the daemon's
 * `promptSource`: its body, then a blank line and the addition when that has any text.
 */
export function promptAs(kind: AgentPrompt["kind"], prompt: AgentPrompt, prompts: readonly SavedPrompt[]): AgentPrompt {
  if (kind === prompt.kind) return prompt;
  if (prompt.kind === "text") return { kind: "saved", promptId: prompts[0]?.id ?? UNPICKED_PROMPT_ID };
  const body = prompts.find((candidate) => candidate.id === prompt.promptId)?.body ?? "";
  return { kind: "text", text: prompt.append?.trim() ? `${body}\n\n${prompt.append}` : body };
}

export const SavedPromptSelect: React.FC<{ prompt: SavedPromptRef; choices: SavedPromptChoices; onPick: (promptId: string) => void }> = ({
  prompt: { promptId },
  choices: { prompts, loading },
  onPick
}) => (
  <SelectInput value={promptId} onValue={onPick}>
    {prompts.some((candidate) => candidate.id === promptId) ? null : (
      <option value={promptId}>{loading ? "Loading…" : promptId === UNPICKED_PROMPT_ID ? "Pick a saved prompt" : "A deleted saved prompt"}</option>
    )}
    {prompts.map((candidate) => (
      <option key={candidate.id} value={candidate.id}>
        {candidate.pinned ? "★ " : ""}
        {candidate.title}
        {candidate.projectPath ? " · this project" : ""}
      </option>
    ))}
  </SelectInput>
);
