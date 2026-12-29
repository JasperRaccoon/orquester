/**
 * The Saved prompts panel as drawn: search, New and the All | Project switch
 * at the top, the Pinned and Prompts sections scrolling under them.
 *
 * Presentational — `SavedPromptsPanel` owns the store, the chat and the
 * editor — so a static render check draws every state from plain props.
 */

import React from "react";
import { Bookmark, Plus } from "lucide-react";

import type { SavedPrompt } from "@orquester/api";

import type {
  SavedPromptScopeFilter,
  SavedPromptSections,
  SavedPromptsEmptyState
} from "../../../lib/saved-prompts/list.logic";
import { Button } from "../../ui/button";
import { NO_CHAT_TARGET_REASON } from "../chat-target";
import {
  RailEmptyState,
  RailLoading,
  RailNotice,
  RailSearchInput,
  RailSectionLabel,
  RailSegmented,
  type RailSegmentOption
} from "../primitives";
import type { SavedPromptDeliveryAction } from "./deliver";
import { SavedPromptItem, type SavedPromptFeedback } from "./SavedPromptItem";

/** What the list does with a prompt; the container wires each to the store, the chat or the editor. */
export interface SavedPromptListActions {
  expand: (id: string | null) => void;
  deliver: (prompt: SavedPrompt, action: SavedPromptDeliveryAction) => void;
  togglePin: (prompt: SavedPrompt) => void;
  edit: (prompt: SavedPrompt) => void;
  duplicate: (prompt: SavedPrompt) => void;
  move: (prompt: SavedPrompt, to: "global" | "project") => void;
  /** Ask to delete: the confirm opens (a dialog docked, on the card in the sheet). */
  remove: (prompt: SavedPrompt) => void;
  /** The card's own confirm (the sheet): delete / keep. */
  confirmRemove: () => void;
  cancelRemove: () => void;
}

interface SavedPromptsPanelViewProps {
  variant: "docked" | "sheet";
  query: string;
  onQueryChange: (query: string) => void;
  scope: SavedPromptScopeFilter;
  onScopeChange: (scope: SavedPromptScopeFilter) => void;
  /** A project is open: the Project scope and "Move to this project" are offered. */
  projectAvailable: boolean;
  sections: SavedPromptSections;
  /** What the list shows instead of rows, or `null`. */
  empty: SavedPromptsEmptyState | null;
  /**
   * A load failure while rows are still shown, as the sentence to show — a
   * refresh over loaded rows, or a first load under rows that arrived by
   * event or with the global list.
   */
  loadError: string | null;
  onRetry: () => void;
  /** The last failed change (pin, move, delete). */
  notice: string | null;
  onDismissNotice: () => void;
  /** A chat is the target of Insert / Send. */
  canDeliver: boolean;
  expandedId: string | null;
  busy: { id: string; action: SavedPromptDeliveryAction } | null;
  feedback: ({ id: string } & SavedPromptFeedback) | null;
  /** The prompt whose delete is being confirmed on its card (the sheet variant only). */
  confirmingDeleteId?: string | null;
  actions: SavedPromptListActions;
  onNewPrompt: () => void;
  /**
   * The scrolling list — focusable by script only, where focus goes when the
   * focused card went away with no card left beside it.
   */
  listRef?: React.Ref<HTMLDivElement>;
}

const NONE_HINT = "Keep the prompts you reuse here. They can fill in {project}, {branch} or the current {diff}.";

export const SavedPromptsPanelView: React.FC<SavedPromptsPanelViewProps> = (props) => {
  const { sections, actions } = props;
  const scopeOptions: RailSegmentOption<SavedPromptScopeFilter>[] = [
    { id: "all", label: "All", title: "Global prompts and this project's shared prompts" },
    {
      id: "project",
      label: "Project",
      title: props.projectAvailable ? "Prompts shared by this repository's checkouts" : "Open a project to list its prompts",
      disabled: !props.projectAvailable
    }
  ];

  const renderItem = (prompt: SavedPrompt) => (
    <SavedPromptItem
      key={`prompt:${prompt.id}`}
      prompt={prompt}
      expanded={props.expandedId === prompt.id}
      variant={props.variant}
      canDeliver={props.canDeliver}
      busy={props.busy?.id === prompt.id ? props.busy.action : null}
      feedback={props.feedback?.id === prompt.id ? props.feedback : null}
      canMoveToProject={props.projectAvailable}
      confirmingDelete={props.confirmingDeleteId === prompt.id}
      onExpand={() => actions.expand(prompt.id)}
      onCollapse={() => actions.expand(null)}
      onDeliver={(action) => actions.deliver(prompt, action)}
      onTogglePin={() => actions.togglePin(prompt)}
      onEdit={() => actions.edit(prompt)}
      onDuplicate={() => actions.duplicate(prompt)}
      onMove={(to) => actions.move(prompt, to)}
      onDelete={() => actions.remove(prompt)}
      onConfirmDelete={actions.confirmRemove}
      onCancelDelete={actions.cancelRemove}
    />
  );

  // Both sections as ONE keyed list, labels included: a card that pins or
  // unpins changes place among its siblings rather than parents, so React
  // keeps its node — and with it the focus (`SavedPromptsPanel` covers a
  // browser that drops it on a move).
  const rows: React.ReactElement[] = [];
  if (sections.pinned.length > 0) {
    rows.push(
      <RailSectionLabel key="section:pinned" count={sections.pinned.length} className="px-2.5 pb-1 pt-1">
        Pinned
      </RailSectionLabel>
    );
    for (const prompt of sections.pinned) rows.push(renderItem(prompt));
  }
  if (sections.others.length > 0) {
    rows.push(
      <RailSectionLabel
        key="section:others"
        count={sections.others.length}
        className={sections.pinned.length > 0 ? "px-2.5 pb-1 pt-4" : "px-2.5 pb-1 pt-1"}
      >
        Prompts
      </RailSectionLabel>
    );
    for (const prompt of sections.others) rows.push(renderItem(prompt));
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="shrink-0 space-y-2 px-3 pb-3 pt-0.5 short:space-y-1.5 short:pb-1.5">
        <div className="flex items-center gap-2">
          <RailSearchInput
            value={props.query}
            onChange={props.onQueryChange}
            placeholder="Search prompts…"
            label="Search saved prompts"
          />
          <Button type="button" variant="secondary" title="New prompt" onClick={props.onNewPrompt} className="shrink-0 gap-1.5 px-2.5">
            <Plus size={15} aria-hidden />
            New<span className="sr-only"> prompt</span>
          </Button>
        </div>
        <RailSegmented
          label="Which prompts to list"
          options={scopeOptions}
          value={props.scope}
          onChange={props.onScopeChange}
        />
      </div>

      <div
        ref={props.listRef}
        tabIndex={-1}
        aria-label="Saved prompts"
        // The rows' own padding lines their text up with the controls' above.
        className="min-h-0 flex-1 space-y-0.5 overflow-y-auto overscroll-contain px-1.5 pb-3 focus:outline-none"
      >
        {!props.canDeliver || props.notice !== null || (props.loadError !== null && props.empty === null) ? (
          <div className="space-y-1.5 px-1.5 pb-2">
            {props.notice !== null ? <RailNotice onDismiss={props.onDismissNotice}>{props.notice}</RailNotice> : null}
            {props.loadError !== null && props.empty === null ? (
              <RailNotice tone="neutral" onRetry={props.onRetry}>
                {props.loadError}
              </RailNotice>
            ) : null}
            {!props.canDeliver ? <p className="px-1 text-xs text-neutral-400">{NO_CHAT_TARGET_REASON}</p> : null}
          </div>
        ) : null}

        {props.empty !== null ? (
          <EmptyState
            empty={props.empty}
            onRetry={props.onRetry}
            onNewPrompt={props.onNewPrompt}
            onClearSearch={() => props.onQueryChange("")}
          />
        ) : (
          rows
        )}
      </div>

      {/* The Insert / Send outcome, read out: always mounted, so a new text is
          announced (the card shows the same words). */}
      <div role="status" className="sr-only">
        {props.feedback?.tone === "ok" ? props.feedback.text : ""}
      </div>
      <div role="alert" className="sr-only">
        {props.feedback?.tone === "error" ? props.feedback.text : ""}
      </div>
    </div>
  );
};

const EmptyState: React.FC<{
  empty: SavedPromptsEmptyState;
  onRetry: () => void;
  onNewPrompt: () => void;
  onClearSearch: () => void;
}> = ({ empty, onRetry, onNewPrompt, onClearSearch }) => {
  switch (empty.kind) {
    case "loading":
      return <RailLoading label="Loading prompts" />;
    case "error":
      return (
        <RailEmptyState
          title="Couldn't load saved prompts"
          hint={empty.message}
          action={
            <Button type="button" size="sm" variant="secondary" onClick={onRetry}>
              Retry
            </Button>
          }
        />
      );
    case "none":
      return (
        <RailEmptyState
          icon={<Bookmark size={22} strokeWidth={1.5} />}
          title="No saved prompts yet"
          hint={NONE_HINT}
          action={
            <Button type="button" onClick={onNewPrompt}>
              <Plus size={14} aria-hidden />
              New prompt
            </Button>
          }
        />
      );
    case "no-project-prompts":
      return (
        <RailEmptyState
          icon={<Bookmark size={22} strokeWidth={1.5} />}
          title="No project prompts yet"
          hint="Project prompts are shared across checkouts of the same Git repository."
          action={
            <Button type="button" onClick={onNewPrompt}>
              <Plus size={14} aria-hidden />
              New project prompt
            </Button>
          }
        />
      );
    case "no-matches":
      return (
        <RailEmptyState
          title={`No prompts match “${empty.query}”`}
          action={
            <Button type="button" size="sm" variant="secondary" onClick={onClearSearch}>
              Clear search
            </Button>
          }
        />
      );
  }
};
