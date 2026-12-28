/**
 * What the inspector's forms are laid out with: a section (a full-width row
 * when folded, that says what is set inside), a list of items the user adds,
 * orders and removes (`ItemList` / `Item`), the one look of messages and
 * hints, and the small actions beside a label. Everything here is layout; the
 * fields themselves are `ui/controls`, and which field holds which problem is
 * `inspector-context`.
 */

import React, { useCallback, useEffect, useId, useRef, useState } from "react";
import { ArrowDown, ArrowUp, Braces, ChevronDown, Maximize2, Trash2 } from "lucide-react";

import { useMediaQuery } from "../../../hooks/use-media-query";
import { cn } from "../../../lib/cn";
import { usePhoneLayout } from "../phone/phone-context";
import { FOCUS_RING, HelpTip, IconButton, ProblemBadge, SmallButton, useReadOnly, ViewButton, type ProblemCounts } from "../ui/controls";
import type { TemplateEditorHandle } from "./TemplateEditor";

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

/** One muted line that explains the control over it. */
export const Hint: React.FC<{ children: React.ReactNode; className?: string }> = ({ children, className }) => (
  <p className={cn("text-xs text-pretty text-neutral-400 [overflow-wrap:anywhere]", className)}>{children}</p>
);

/** The label of a group that is not one control (a `Field`'s label, without its wiring). */
export const GroupLabel: React.FC<{ children: React.ReactNode; id?: string; help?: React.ReactNode; helpLabel?: string; aside?: React.ReactNode }> = ({
  children,
  id,
  help,
  helpLabel,
  aside
}) => (
  <div className="flex min-h-5 flex-wrap items-center justify-between gap-x-2 gap-y-1">
    <span className="flex min-w-0 items-center gap-1.5">
      <span id={id} className="min-w-0 text-xs font-medium text-neutral-400">
        {children}
      </span>
      {help ? <HelpTip label={helpLabel ?? "this setting"}>{help}</HelpTip> : null}
    </span>
    {aside}
  </div>
);

/** What is wrong (and what may be) with the field over it, as a `Field` words it. */
export const Messages: React.FC<{ error?: string | null; warning?: string | null; className?: string }> = ({ error, warning, className }) =>
  error || warning ? (
    <div className={cn("space-y-0.5 text-xs [overflow-wrap:anywhere]", className)}>
      {error ? <p className="text-danger">{error}</p> : null}
      {warning ? <p className="text-warn">{warning}</p> : null}
    </div>
  ) : null;

// ---------------------------------------------------------------------------
// Actions beside a label
// ---------------------------------------------------------------------------

/** A ghost button in a label's row: no taller than the label with a mouse, a finger's size on touch. */
export const ASIDE_BUTTON =
  "-my-1 -mr-1.5 h-6 gap-1 px-1.5 text-micro coarse:my-0 coarse:min-h-9 coarse:px-2.5 [.wf-touch_&]:my-0 [.wf-touch_&]:h-9 [.wf-touch_&]:px-2.5";

/** "Insert data": types `{{  }}` into the editor and opens its completion list. */
export const InsertDataButton: React.FC<{ editor: React.RefObject<TemplateEditorHandle | null> }> = ({ editor }) =>
  useReadOnly() ? null : (
    <SmallButton
      variant="ghost"
      icon={<Braces size={12} aria-hidden />}
      onClick={() => editor.current?.insertData()}
      className={ASIDE_BUTTON}
      title="Insert data from earlier blocks, the trigger or the run"
    >
      Insert data
    </SmallButton>
  );

/** Opens the text over it in a large editor. Only a bigger view: a read-only form keeps it. */
export const OpenLargerButton: React.FC<{ onClick: () => void; label: string }> = ({ onClick, label }) => (
  <ViewButton
    onClick={onClick}
    aria-label={label}
    title={label}
    className={cn(
      "inline-flex shrink-0 items-center justify-center rounded-md font-medium text-neutral-400 transition-colors hover:bg-neutral-800 hover:text-neutral-100",
      FOCUS_RING,
      ASIDE_BUTTON,
      "coarse:min-w-10"
    )}
  >
    <Maximize2 size={12} aria-hidden />
  </ViewButton>
);

// ---------------------------------------------------------------------------
// Section
// ---------------------------------------------------------------------------

/** Whether something that folds has been folded since it appeared: only then does opening it move. */
function useUnfolds(open: boolean): boolean {
  const folded = useRef(false);
  if (!open) folded.current = true;
  return folded.current;
}

/**
 * A group of fields. Folded, the whole row opens it and its second line says
 * what is set inside; open, the row stays as the group's title. Without
 * `collapsible` it is a plain titled group (or, with no `title`, just the
 * group). `help` is an (i) by the title, `aside` an action at its end.
 */
export const FormSection: React.FC<{
  title?: React.ReactNode;
  help?: React.ReactNode;
  aside?: React.ReactNode;
  summary?: React.ReactNode;
  /** One sentence under the title, while open. */
  description?: React.ReactNode;
  problems?: ProblemCounts;
  collapsible?: boolean;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  /** The title stays at the top of the panel while its fields scroll. */
  sticky?: boolean;
  className?: string;
  children: React.ReactNode;
}> = ({ title, help, aside, summary, description, problems, collapsible = false, open = true, onOpenChange, sticky, className, children }) => {
  const bodyId = useId();
  const shown = !collapsible || open;
  const unfolds = useUnfolds(open);
  const name = typeof title === "string" ? title.toLowerCase() : "this section";
  const extras =
    help || (aside && shown) ? (
      <span className="relative z-10 flex shrink-0 items-center gap-2">
        {help && shown ? (
          <HelpTip label={name} align="end">
            {help}
          </HelpTip>
        ) : null}
        {shown ? aside : null}
      </span>
    ) : null;
  return (
    <section className={cn("border-t border-neutral-800/70 px-4 first:border-t-0", className)}>
      {title === undefined ? null : (
        <div
          className={cn(
            "group/section relative -mx-2 flex min-h-11 items-center gap-2 rounded-lg px-2 [.wf-touch_&]:min-h-[3.25rem]",
            sticky && shown && "sticky top-0 z-20 -mx-4 rounded-none bg-neutral-950 px-4"
          )}
        >
          {collapsible ? (
            <ViewButton
              aria-expanded={open}
              aria-controls={open ? bodyId : undefined}
              onClick={() => onOpenChange?.(!open)}
              className={cn(
                "min-w-0 flex-1 rounded-lg py-2.5 text-left focus:outline-none",
                // The whole row is the target; the (i) and the aside sit over it.
                "after:absolute after:inset-x-0 after:inset-y-0.5 after:rounded-lg after:transition-colors after:duration-150 after:content-['']",
                "can-hover:hover:after:bg-neutral-800/30 active:after:bg-neutral-800/50 focus-visible:after:ring-2 focus-visible:after:ring-inset focus-visible:after:ring-accent"
              )}
            >
              <span className="flex min-w-0 items-center gap-2">
                <span className="min-w-0 break-words text-ui font-medium text-neutral-100">{title}</span>
                {problems ? <ProblemBadge problems={problems} /> : null}
              </span>
              {!open && summary ? (
                <span className="mt-0.5 line-clamp-2 text-xs text-neutral-400 [overflow-wrap:anywhere]">{summary}</span>
              ) : null}
            </ViewButton>
          ) : (
            <h3 className="flex min-w-0 flex-1 items-center gap-2 break-words py-2.5 text-ui font-medium text-neutral-100">
              {title}
              {problems ? <ProblemBadge problems={problems} /> : null}
            </h3>
          )}
          {extras}
          {collapsible ? (
            <ChevronDown
              size={15}
              aria-hidden
              className={cn(
                "pointer-events-none shrink-0 text-neutral-500 transition-[transform,color] duration-200 ease-out-expo group-hover/section:text-neutral-300 motion-reduce:transition-none",
                open && "rotate-180"
              )}
            />
          ) : null}
        </div>
      )}
      {shown ? (
        <div
          id={bodyId}
          className={cn(
            "min-w-0 space-y-4 pb-5",
            title === undefined ? "pt-4" : "pt-0.5",
            collapsible && unfolds && "animate-menu-in motion-reduce:animate-none"
          )}
        >
          {description ? <p className="-mt-1 text-xs text-pretty text-neutral-400 [overflow-wrap:anywhere]">{description}</p> : null}
          {children}
        </div>
      ) : null}
    </section>
  );
};

// ---------------------------------------------------------------------------
// Lists of items
// ---------------------------------------------------------------------------

/** Whether the inspector is used with a finger: a phone's sheet, or a touch screen's column. */
export function useTouchForm(): boolean {
  const coarse = useMediaQuery("(pointer: coarse)");
  return usePhoneLayout() || coarse;
}

/** The items of a list as one panel with a hairline between them. */
export const ItemList: React.FC<{ label: string; children: React.ReactNode }> = ({ label, children }) => (
  <div
    role="group"
    aria-label={label}
    className="divide-y divide-neutral-800/70 rounded-lg border border-neutral-800 bg-neutral-900/40"
  >
    {children}
  </div>
);

export interface ItemActionsProps {
  /** What it is, inside a sentence: "input branch", "case 2". */
  name: string;
  index: number;
  count: number;
  onMove: (delta: -1 | 1) => void;
  /** Absent: the list can't lose this one, and `keepReason` says why. */
  onRemove?: (() => void) | null;
  keepReason?: string;
  removeLabel?: string;
}

/** Move up, move down, remove. With one item there is no order to change. */
const ItemActions: React.FC<ItemActionsProps & { touch: boolean }> = ({
  name,
  index,
  count,
  onMove,
  onRemove,
  keepReason,
  removeLabel,
  touch
}) => {
  const readOnly = useReadOnly();
  if (readOnly) return null;
  const icon = touch ? 15 : 13;
  const size = touch ? "h-10 w-10" : undefined;
  return (
    <>
      {count > 1 ? (
        <>
          <IconButton size="sm" className={size} data-item-move="up" label={`Move ${name} up`} disabled={index === 0} onClick={() => onMove(-1)}>
            <ArrowUp size={icon} aria-hidden />
          </IconButton>
          <IconButton size="sm" className={size} data-item-move="down" label={`Move ${name} down`} disabled={index === count - 1} onClick={() => onMove(1)}>
            <ArrowDown size={icon} aria-hidden />
          </IconButton>
        </>
      ) : null}
      {onRemove || keepReason ? (
        <IconButton
          size="sm"
          className={size}
          tone="danger"
          label={onRemove ? (removeLabel ?? `Remove ${name}`) : keepReason!}
          disabled={!onRemove}
          onClick={() => onRemove?.()}
        >
          <Trash2 size={icon} aria-hidden />
        </IconButton>
      ) : null}
    </>
  );
};

/** The number in front of an item whose place in the list counts. */
export const ItemIndex: React.FC<{ children: React.ReactNode; tone?: "neutral" | "danger" }> = ({ children, tone = "neutral" }) => (
  <span
    className={cn(
      "flex h-5 min-w-5 shrink-0 items-center justify-center rounded px-1 text-micro font-medium tabular-nums",
      tone === "danger" ? "bg-danger-soft/50 text-danger" : "bg-neutral-800 text-neutral-300"
    )}
  >
    {children}
  </span>
);

/**
 * One item of an `ItemList`: a row with what identifies it (`title`, a name
 * field or words) that opens into its settings; folded, `summary` says what is
 * set. Its order and remove buttons show under a pointer or focus and while it
 * is open; under a finger they are the last row of the open item.
 */
export const Item: React.FC<{
  lead?: React.ReactNode;
  title: React.ReactNode;
  /** `title` is words, not a field: a press anywhere on the row opens it. */
  rowOpens?: boolean;
  summary?: React.ReactNode;
  messages?: React.ReactNode;
  problems?: ProblemCounts;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** What the chevron opens, inside a sentence: "the rules of case 2". */
  contents: string;
  actions: ItemActionsProps;
  className?: string;
  children: React.ReactNode;
}> = ({ lead, title, rowOpens = false, summary, messages, problems, open, onOpenChange, contents, actions, className, children }) => {
  const bodyId = useId();
  const unfolds = useUnfolds(open);
  const touch = useTouchForm();
  const readOnly = useReadOnly();
  return (
    <div className={cn("group/item min-w-0", className)}>
      <div className="relative flex min-h-10 items-center gap-2 py-1 pl-2.5 pr-1.5 [.wf-touch_&]:min-h-12">
        {lead}
        <div className="min-w-0 flex-1">{title}</div>
        {problems && !open ? <ProblemBadge problems={problems} /> : null}
        {touch ? null : (
          <span
            className={cn(
              "relative z-10 flex shrink-0 items-center transition-opacity duration-150",
              !open && "opacity-0 focus-within:opacity-100 group-hover/item:opacity-100"
            )}
          >
            <ItemActions {...actions} touch={false} />
          </span>
        )}
        <ViewButton
          aria-expanded={open}
          aria-controls={open ? bodyId : undefined}
          aria-label={`${open ? "Hide" : "Show"} ${contents}`}
          onClick={() => onOpenChange(!open)}
          className={cn(
            "flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-neutral-500 transition-colors hover:text-neutral-200 [.wf-touch_&]:h-10 [.wf-touch_&]:w-10",
            rowOpens && "after:absolute after:inset-0 after:content-['']",
            FOCUS_RING
          )}
        >
          <ChevronDown
            size={14}
            aria-hidden
            className={cn("transition-transform duration-200 ease-out-expo motion-reduce:transition-none", open && "rotate-180")}
          />
        </ViewButton>
      </div>
      {messages ? <div className="px-2.5 pb-2 empty:hidden">{messages}</div> : null}
      {!open && summary ? (
        // Part of the same target: a press on what is set opens it.
        <div onClick={() => onOpenChange(true)} className="-mt-1 cursor-pointer px-2.5 pb-2.5 text-xs text-neutral-400 [overflow-wrap:anywhere]">
          <div className="line-clamp-2">{summary}</div>
        </div>
      ) : null}
      {open ? (
        <div id={bodyId} className={cn("min-w-0 space-y-3.5 px-2.5 pb-3.5 pt-1", unfolds && "animate-menu-in motion-reduce:animate-none")}>
          {children}
          {touch && !readOnly ? (
            <div className="-mb-1.5 flex items-center justify-end gap-1">
              <ItemActions {...actions} touch />
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
};

/** An item's name as a field that looks like text until it is pointed at or edited. */
export const ITEM_NAME_INPUT =
  "h-7 border-transparent bg-transparent px-1.5 -mx-1.5 w-[calc(100%+0.75rem)] font-medium can-hover:hover:border-neutral-700/80 focus:bg-neutral-950/60";

/**
 * A stable key per row, so a row's drafts, open state and focus follow its
 * entry when entries move or go. Rows added or removed elsewhere (undo, another
 * client) keep the first keys and mint the rest.
 */
export function useRowKeys(count: number): {
  keys: readonly number[];
  isNew: (key: number) => boolean;
  add: () => void;
  /** Takes the row at `from` out and puts it at `to`. */
  move: (from: number, to: number) => void;
  remove: (index: number) => void;
} {
  const nextKey = useRef(count);
  // Rows this form added: their settings start open.
  const added = useRef(new Set<number>());
  const [keys, setKeys] = useState<number[]>(() => Array.from({ length: count }, (_, index) => index));
  if (keys.length !== count) {
    const fitted = keys.slice(0, count);
    while (fitted.length < count) fitted.push((nextKey.current += 1));
    setKeys(fitted);
  }
  return {
    keys,
    isNew: (key) => added.current.has(key),
    add: () => {
      const key = (nextKey.current += 1);
      added.current.add(key);
      setKeys([...keys, key]);
    },
    move: (from, to) => {
      if (to < 0 || to >= keys.length) return;
      const moved = [...keys];
      const [key] = moved.splice(from, 1);
      moved.splice(to, 0, key!);
      setKeys(moved);
    },
    remove: (index) => setKeys(keys.filter((_, i) => i !== index))
  };
}

/**
 * Keeps the keyboard on the item that was moved: reordering moves its element,
 * which drops focus, so it goes back to the arrow that was used, or to the
 * other one when that arrow is now at an end of the list.
 */
export function useMoveFocus(order: unknown): { ref: React.RefObject<HTMLDivElement>; moved: (key: number, delta: number) => void } {
  const ref = useRef<HTMLDivElement>(null);
  const request = useRef<{ key: number; delta: number } | null>(null);
  useEffect(() => {
    const { current } = request;
    if (!current) return;
    request.current = null;
    const item = ref.current?.querySelector(`[data-item="${current.key}"]`);
    const used = item?.querySelector<HTMLButtonElement>(`[data-item-move="${current.delta < 0 ? "up" : "down"}"]`);
    const other = item?.querySelector<HTMLButtonElement>(`[data-item-move="${current.delta < 0 ? "down" : "up"}"]`);
    (used && !used.disabled ? used : other)?.focus();
  }, [order]);
  const moved = useCallback((key: number, delta: number) => {
    request.current = { key, delta };
  }, []);
  return { ref, moved };
}
