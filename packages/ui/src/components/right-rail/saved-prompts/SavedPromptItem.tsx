/**
 * One saved prompt in the list: a row — a click anywhere on it opens it in
 * place, and its one button inserts it straight away — or the open card: the
 * pin, the prompt itself with its variables marked, the chips, Insert / Send /
 * Edit, and the rest (a menu docked, inline buttons on a phone).
 *
 * Presentational: everything it shows and does arrives as props, so a static
 * render check can draw it without a store or a chat. Keeping focus and view
 * across LIST changes (a card moving, a card deleted) is the panel's
 * (`SavedPromptsPanel`); this keeps focus across its own changes only.
 */

import React, { useRef } from "react";
import {
  ArrowUpRight,
  Bot,
  Check,
  Copy,
  Folder,
  FolderInput,
  Globe,
  Loader2,
  MoreHorizontal,
  Pencil,
  Star,
  TextCursorInput,
  Trash2
} from "lucide-react";

import { isPromptVariableName, type SavedPrompt } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { promptContextLine, promptScopeLabel } from "../../../lib/saved-prompts/list.logic";
import { AdaptiveMenu } from "../../ui/adaptive-menu";
import { Button } from "../../ui/button";
import { DropdownItem, DropdownSeparator } from "../../ui/dropdown";
import { IconButton } from "../../ui/icon-button";
import { NO_CHAT_TARGET_REASON } from "../chat-target";
import { RailChip, railCardClass, RailUnfold } from "../primitives";
import type { SavedPromptDeliveryAction } from "./deliver";
import { useIsomorphicLayoutEffect } from "./layout-effect";

export type { SavedPromptDeliveryAction };

const CREATOR_AGENT_LABELS: Readonly<Record<string, string>> = {
  claude: "Claude",
  codex: "Codex",
  grok: "Grok",
  opencode: "OpenCode"
};

/**
 * The "by <agent>" badge of a prompt an agent created (unified MCP D-16), or null for the user's
 * own. Only `kind: "agent"` is an agent's; the label is the agent's name, the title says which chat.
 */
function promptCreatorBadge(prompt: Pick<SavedPrompt, "createdBy">): { label: string; title: string } | null {
  const createdBy = prompt.createdBy;
  if (createdBy?.kind !== "agent") return null;
  const agent = (createdBy.agent && CREATOR_AGENT_LABELS[createdBy.agent]) || "an agent";
  const chat = createdBy.title ? ` in the chat “${createdBy.title}”` : "";
  return { label: `by ${agent}`, title: `Created by ${agent}${chat}. Read it before you use it; pin it from Edit once you trust it.` };
}

/** Why an agent-created prompt has no one-click pin. */
const AGENT_PROMPT_PIN_NOTE = "Created by an agent: open Edit to read it, then pin it there";

/** The brief line under a prompt after an Insert / Send: it landed, or why not. */
export interface SavedPromptFeedback {
  tone: "ok" | "error";
  text: string;
}

interface SavedPromptItemProps {
  prompt: SavedPrompt;
  expanded: boolean;
  variant: "docked" | "sheet";
  /** A chat is the target. Without one, Insert and Send are disabled. */
  canDeliver: boolean;
  /**
   * This prompt's delivery is resolving its variables: a spinner on that
   * button, and both refuse clicks — `aria-disabled`, never `disabled`, which
   * would drop the focus of the button just pressed.
   */
  busy: SavedPromptDeliveryAction | null;
  feedback: SavedPromptFeedback | null;
  /** "Move to this project" needs an open project. */
  canMoveToProject: boolean;
  /**
   * Delete asked, confirmed on the card itself — a phone's way, within thumb
   * reach like its inline actions. (Docked, the panel asks in a
   * `ConfirmDialog` instead and this stays false.)
   */
  confirmingDelete?: boolean;
  onExpand: () => void;
  onCollapse: () => void;
  onDeliver: (action: SavedPromptDeliveryAction) => void;
  onTogglePin: () => void;
  onEdit: () => void;
  onDuplicate: () => void;
  onMove: (to: "global" | "project") => void;
  /** Ask to delete (the Delete action). */
  onDelete: () => void;
  onConfirmDelete?: () => void;
  onCancelDelete?: () => void;
}

/**
 * Marks the control that stands for a card when focus has to land on it from
 * outside — its header when open, its row when collapsed (the panel moves
 * focus there when the focused card next to it goes away).
 */
export const CARD_FOCUS_ATTRIBUTE = "data-card-focus";

/** How much of a body the card draws (it scrolls inside): enough to know it, never a whole pasted log. */
const BODY_PREVIEW_CHARS = 4_000;

/** How much of a body stands in for a missing description on the row. */
const ROW_PREVIEW_CHARS = 160;

const FOCUS_RING = "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent";

/** Looks and acts disabled while a delivery resolves, yet keeps its focus (see `busy`). */
const BUSY_DISABLED = "aria-disabled:pointer-events-none aria-disabled:opacity-50";

/** A phone's inline actions: two to a row, 40px tall, a long label wrapping rather than cut. */
const SHEET_ACTION = "h-auto min-h-10 w-full justify-start whitespace-normal px-2.5 py-1.5 text-left text-xs";

const DANGER_ACTION =
  "text-danger hover:bg-danger-500/10 hover:text-danger can-hover:hover:bg-danger-500/10 can-hover:hover:text-danger";

/**
 * Which menu item a key moves focus to — ArrowDown / ArrowUp wrap around,
 * Home / End jump — or `null` for a key the menu leaves alone. `at` is the
 * focused item's index, -1 when none is (focus on the panel itself).
 */
export function menuFocusIndex(key: string, count: number, at: number): number | null {
  if (count === 0) return null;
  const last = count - 1;
  switch (key) {
    case "Home":
      return 0;
    case "End":
      return last;
    case "ArrowDown":
      return at < 0 || at >= last ? 0 : at + 1;
    case "ArrowUp":
      return at <= 0 || at > last ? last : at - 1;
    default:
      return null;
  }
}

/**
 * Arrow keys, Home and End move between the actions menu's items — the
 * dropdown focuses its first item when it opens (`focusOnOpen`), and a menu
 * promises the arrow keys.
 */
function moveMenuFocus(event: React.KeyboardEvent<HTMLElement>): void {
  const items = Array.from(
    event.currentTarget.querySelectorAll<HTMLElement>('[role="menuitem"]:not([disabled])')
  );
  const next = menuFocusIndex(event.key, items.length, items.indexOf(document.activeElement as HTMLElement));
  if (next === null) return;
  event.preventDefault();
  items[next]?.focus();
}

export const SavedPromptItem: React.FC<SavedPromptItemProps> = (props) => {
  const { prompt, expanded, variant } = props;
  const cancelDeleteRef = useRef<HTMLButtonElement>(null);
  const deleteActionRef = useRef<HTMLButtonElement>(null);
  const confirmingBefore = useRef(false);
  // A card that was already open when the list appeared does not unfold again.
  const openedHere = useRef(false);
  if (!expanded) openedHere.current = true;

  // The card's own delete confirmation (the sheet): its Cancel takes focus as
  // it appears; withdrawn, focus goes back to the Delete that asked, if the
  // Cancel took it along.
  const confirming = props.confirmingDelete === true;
  useIsomorphicLayoutEffect(() => {
    const was = confirmingBefore.current;
    confirmingBefore.current = confirming;
    if (confirming && !was) {
      cancelDeleteRef.current?.focus({ preventScroll: true });
    } else if (!confirming && was) {
      const active = document.activeElement;
      if (active === null || active === document.body) deleteActionRef.current?.focus({ preventScroll: true });
    }
  }, [confirming]);

  const sheet = variant === "sheet";
  const deliverTitle = props.canDeliver ? undefined : NO_CHAT_TARGET_REASON;
  const busy = props.busy !== null;

  const agentCreated = promptCreatorBadge(prompt) !== null;
  const summary = prompt.description || prompt.body.slice(0, ROW_PREVIEW_CHARS).trim();

  return (
    <div data-saved-prompt={prompt.id} className={cn("group/card", railCardClass(expanded))}>
      <div className="flex min-w-0 items-start">
        {/* The same button open and closed, so the keyboard stays on it. */}
        <button
          type="button"
          data-card-focus=""
          aria-expanded={expanded}
          aria-busy={!expanded && busy ? true : undefined}
          title={expanded ? "Collapse" : "Show details"}
          onClick={expanded ? props.onCollapse : props.onExpand}
          className={cn(
            "min-w-0 flex-1 rounded-lg pl-2.5 pr-1 text-left",
            sheet ? "min-h-12 py-2.5" : "py-2 coarse:py-2.5",
            FOCUS_RING,
            "focus-visible:ring-inset"
          )}
        >
          <span className="flex min-w-0 items-start gap-1.5">
            <span
              title={expanded ? undefined : prompt.title}
              className={cn(
                "min-w-0 text-ui font-medium text-neutral-100",
                expanded ? "[overflow-wrap:anywhere]" : "truncate"
              )}
            >
              {prompt.title}
            </span>
            {prompt.pinned && !expanded ? (
              <span className="mt-1 shrink-0" title="Pinned">
                <Star size={12} aria-hidden className="fill-neutral-400 text-neutral-400" />
                <span className="sr-only">(pinned)</span>
              </span>
            ) : null}
            <CreatorBadge prompt={prompt} className="mt-px" />
          </span>
          {summary && (prompt.description || !expanded) ? (
            <span
              title={expanded ? undefined : summary}
              className={cn(
                "mt-0.5 block text-xs",
                expanded ? "leading-5 [overflow-wrap:anywhere]" : "truncate",
                prompt.description ? "text-neutral-400" : "text-neutral-500"
              )}
            >
              {summary}
            </span>
          ) : null}
          {expanded ? null : <span className="sr-only">, show details</span>}
        </button>

        <div className={cn("flex shrink-0 items-center pr-1", sheet ? "pt-1" : "pt-1.5 coarse:pt-1")}>
          {expanded ? (
            <>
              {/* One label, "Pin"; whether it is pinned is `aria-pressed` (and the filled star).
                  An agent's prompt has no one-click pin (unified MCP D-16): pinning puts it first
                  everywhere, so it is done deliberately, from Edit, after reading it. An already
                  pinned one can still be unpinned here. */}
              <button
                type="button"
                aria-pressed={prompt.pinned}
                title={agentCreated && !prompt.pinned ? AGENT_PROMPT_PIN_NOTE : prompt.pinned ? "Unpin" : "Pin to the top"}
                disabled={agentCreated && !prompt.pinned}
                onClick={props.onTogglePin}
                className={cn(
                  "inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-md transition-[color,background-color,transform] duration-150 coarse:h-10 coarse:w-10",
                  "enabled:active:scale-90 motion-reduce:enabled:active:scale-100 can-hover:enabled:hover:bg-neutral-800 disabled:cursor-not-allowed disabled:opacity-40",
                  FOCUS_RING,
                  prompt.pinned ? "text-neutral-100" : "text-neutral-400 can-hover:enabled:hover:text-neutral-100"
                )}
              >
                <Star size={15} aria-hidden className={prompt.pinned ? "fill-current" : undefined} />
                <span className="sr-only">Pin</span>
              </button>
              {sheet ? null : <MoreMenu {...props} />}
            </>
          ) : props.canDeliver ? (
            <QuickInsert {...props} />
          ) : null}
        </div>
      </div>

      {expanded ? (
        <RailUnfold animate={openedHere.current} className="space-y-2.5 px-2.5 pb-2.5 pt-0.5">
          <PromptBody body={prompt.body} sheet={sheet} />

          <PromptMeta prompt={prompt} />

          {confirming ? (
            // In place of Insert / Send (and the actions) while it asks: one decision at a time.
            <div role="group" aria-label="Delete prompt" className="space-y-2.5 pt-0.5">
              <p className="text-ui text-neutral-200">
                Delete this prompt? It is removed for every device connected to this server.
              </p>
              <div className="grid grid-cols-2 gap-2">
                <Button
                  ref={cancelDeleteRef}
                  type="button"
                  variant="secondary"
                  onClick={props.onCancelDelete}
                  className={cn("w-full", sheet && "h-10")}
                >
                  Cancel
                </Button>
                <Button
                  type="button"
                  variant="danger"
                  onClick={props.onConfirmDelete}
                  className={cn("w-full", sheet && "h-10")}
                >
                  Delete
                </Button>
              </div>
            </div>
          ) : (
            <div className="flex items-center gap-2">
              <Button
                type="button"
                disabled={!props.canDeliver}
                aria-disabled={busy ? true : undefined}
                title={deliverTitle ?? "Insert into the chat's message box"}
                onClick={() => {
                  if (!busy) props.onDeliver("insert");
                }}
                className={cn("min-w-0 flex-1", BUSY_DISABLED, sheet && "h-10")}
              >
                {props.busy === "insert" ? <Loader2 size={14} aria-hidden className="animate-spin" /> : null}
                Insert
              </Button>
              <Button
                type="button"
                variant="secondary"
                disabled={!props.canDeliver}
                aria-disabled={busy ? true : undefined}
                title={deliverTitle ?? "Send to the chat as your message"}
                onClick={() => {
                  if (!busy) props.onDeliver("send");
                }}
                className={cn("min-w-0 flex-1", BUSY_DISABLED, sheet && "h-10")}
              >
                {props.busy === "send" ? <Loader2 size={14} aria-hidden className="animate-spin" /> : null}
                Send
                <ArrowUpRight size={14} aria-hidden />
              </Button>
              {sheet ? null : (
                <IconButton label={`Edit ${prompt.title}`} title="Edit" onClick={props.onEdit} className="h-8 w-8">
                  <Pencil size={14} aria-hidden />
                </IconButton>
              )}
            </div>
          )}

          {sheet && !confirming ? (
            // A phone shows its actions in place: finger-sized, one tap away,
            // rather than behind a menu.
            <div role="group" aria-label={`Actions for ${prompt.title}`} className="grid grid-cols-2 gap-x-1.5">
              <Button type="button" variant="ghost" onClick={props.onEdit} className={SHEET_ACTION}>
                <Pencil size={14} aria-hidden className="shrink-0" />
                Edit
              </Button>
              <Button type="button" variant="ghost" onClick={props.onDuplicate} className={SHEET_ACTION}>
                <Copy size={14} aria-hidden className="shrink-0" />
                Duplicate
              </Button>
              {prompt.projectPath === null ? (
                <Button
                  type="button"
                  variant="ghost"
                  disabled={!props.canMoveToProject}
                  onClick={() => props.onMove("project")}
                  className={SHEET_ACTION}
                >
                  <FolderInput size={14} aria-hidden className="shrink-0" />
                  Move to this project
                </Button>
              ) : (
                <Button type="button" variant="ghost" onClick={() => props.onMove("global")} className={SHEET_ACTION}>
                  <Globe size={14} aria-hidden className="shrink-0" />
                  Move to Global
                </Button>
              )}
              <Button
                ref={deleteActionRef}
                type="button"
                variant="ghost"
                onClick={props.onDelete}
                className={cn(SHEET_ACTION, DANGER_ACTION)}
              >
                <Trash2 size={14} aria-hidden className="shrink-0" />
                Delete
              </Button>
            </div>
          ) : null}

          {props.feedback ? <FeedbackLine feedback={props.feedback} /> : null}
        </RailUnfold>
      ) : props.feedback?.tone === "error" ? (
        // Beside the button, not inside it: it is not part of the row's name.
        // (A row whose prompt landed says so on its own button.)
        <FeedbackLine feedback={props.feedback} className="px-2.5 pb-2" />
      ) : null}
    </div>
  );
};

/** The row's own Insert: shown with the pointer or the keyboard on the row, always on a touch screen. */
const QuickInsert: React.FC<SavedPromptItemProps> = ({ prompt, feedback, variant, busy: delivering, onDeliver }) => {
  const busy = delivering !== null;
  const landed = feedback?.tone === "ok";
  return (
    <IconButton
      label={`Insert ${prompt.title}`}
      title={landed ? feedback?.text : "Insert into the chat's message box"}
      aria-disabled={busy ? true : undefined}
      onClick={() => {
        if (!busy) onDeliver("insert");
      }}
      className={cn(
        variant === "sheet" && "h-10 w-10",
        "transition-[color,background-color,opacity,transform]",
        landed && "text-ok can-hover:enabled:hover:text-ok",
        !landed && !busy && "can-hover:opacity-0 can-hover:group-hover/card:opacity-100 can-hover:group-focus-within/card:opacity-100"
      )}
    >
      {busy ? (
        <Loader2 size={15} aria-hidden className="animate-spin" />
      ) : landed ? (
        <Check size={16} aria-hidden className="animate-fade-in motion-reduce:animate-none" />
      ) : (
        <TextCursorInput size={16} aria-hidden />
      )}
    </IconButton>
  );
};

const MoreMenu: React.FC<SavedPromptItemProps> = (props) => {
  const { prompt } = props;
  return (
    <AdaptiveMenu
      align="right"
      width="w-52"
      title={prompt.title}
      focusOnOpen
      trigger={
        // A span, not a button: the menu wraps its trigger in its own <button>.
        <span
          title="More actions"
          className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-neutral-400 transition-colors can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 coarse:h-10 coarse:w-10"
        >
          <MoreHorizontal size={16} aria-hidden />
          <span className="sr-only">More actions for {prompt.title}</span>
        </span>
      }
    >
      <div role="none" onKeyDown={moveMenuFocus}>
        <DropdownItem icon={<Pencil size={14} />} onClick={props.onEdit}>
          Edit
        </DropdownItem>
        <DropdownItem icon={<Copy size={14} />} onClick={props.onDuplicate}>
          Duplicate
        </DropdownItem>
        {prompt.projectPath === null ? (
          <DropdownItem
            icon={<FolderInput size={14} />}
            disabled={!props.canMoveToProject}
            onClick={() => props.onMove("project")}
          >
            Move to this project
          </DropdownItem>
        ) : (
          <DropdownItem icon={<Globe size={14} />} onClick={() => props.onMove("global")}>
            Move to Global
          </DropdownItem>
        )}
        <DropdownSeparator />
        <DropdownItem icon={<Trash2 size={14} />} onClick={props.onDelete} className={DANGER_ACTION}>
          Delete
        </DropdownItem>
      </div>
    </AdaptiveMenu>
  );
};

const VARIABLE_TOKEN = /(\{\{\w+\}\}|\{\w+\})/;

/** A body as it is saved, each variable it fills in marked (a `{{name}}` written out is not one). */
export function markPromptVariables(body: string): React.ReactNode[] {
  return body.split(VARIABLE_TOKEN).map((part, index) =>
    index % 2 === 1 && !part.startsWith("{{") && isPromptVariableName(part.slice(1, -1)) ? (
      <code key={index} className="rounded bg-neutral-700/60 px-1 py-px font-mono text-micro text-neutral-100">
        {part}
      </code>
    ) : (
      part
    )
  );
}

/** What the prompt says: the reason to open the card before using it. */
function PromptBody({ body, sheet }: { body: string; sheet: boolean }): React.ReactElement {
  return (
    <div
      // Focusable, so a keyboard can scroll a long one.
      tabIndex={0}
      aria-label="Prompt"
      className={cn(
        "select-text overflow-y-auto whitespace-pre-wrap rounded-md bg-neutral-950/70 px-2.5 py-2 text-xs leading-5 text-neutral-300 [overflow-wrap:anywhere]",
        sheet ? "max-h-[40dvh] text-ui" : "max-h-52 coarse:max-h-[40dvh]",
        FOCUS_RING
      )}
    >
      {markPromptVariables(body.length > BODY_PREVIEW_CHARS ? `${body.slice(0, BODY_PREVIEW_CHARS)}…` : body)}
    </div>
  );
}

/** Where it is available, its tags, and the git context it reads when used. */
function PromptMeta({ prompt }: { prompt: SavedPrompt }): React.ReactElement {
  const context = promptContextLine(prompt.body);
  const scope = promptScopeLabel(prompt);
  return (
    <div className="flex flex-wrap items-center gap-x-1.5 gap-y-1 text-xs text-neutral-400">
      <RailChip title={scope === "Global" ? "Available in every project" : "Saved to this project"}>
        {scope === "Global" ? <Globe size={10} aria-hidden /> : <Folder size={10} aria-hidden />}
        {scope}
      </RailChip>
      {prompt.tags.map((tag, index) => (
        <RailChip key={`${index}:${tag}`}>{tag}</RailChip>
      ))}
      {context !== null ? <span className="min-w-0 text-micro [overflow-wrap:anywhere]">{context}</span> : null}
    </div>
  );
}

/**
 * What the card shows after an Insert / Send. Visual only: the panel reads the
 * same words out through its own live regions, which are always mounted — a
 * region that appears together with its text is not reliably announced.
 */
const FeedbackLine: React.FC<{ feedback: SavedPromptFeedback; className?: string }> = ({
  feedback,
  className
}) =>
  feedback.tone === "error" ? (
    <span className={cn("block break-words text-xs text-danger", className)}>{feedback.text}</span>
  ) : (
    <span className={cn("flex animate-fade-in items-center gap-1 text-xs text-neutral-300 motion-reduce:animate-none", className)}>
      <Check size={13} aria-hidden className="shrink-0 text-ok" />
      {feedback.text}
    </span>
  );

/** The "by <agent>" pill, or nothing for the user's own prompt. */
function CreatorBadge({ prompt, className }: { prompt: SavedPrompt; className?: string }): React.ReactElement | null {
  const badge = promptCreatorBadge(prompt);
  if (badge === null) return null;
  return (
    <span
      title={badge.title}
      className={cn(
        "inline-flex h-[1.125rem] shrink-0 items-center gap-1 rounded bg-info-soft/50 px-1.5 text-micro font-medium text-info",
        className
      )}
    >
      <Bot size={10} aria-hidden />
      {badge.label}
    </span>
  );
}
