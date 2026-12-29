import React, { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Check, Eye, EyeOff, GripVertical, Plus, Trash2, X } from "lucide-react";
import { cn } from "../../lib/cn";
import { isComposingKey } from "../../lib/ime";
import { randomId } from "../../lib/random-id";
import { Button, ConfirmDialog, IconButton } from "../ui";
import { EmptyState } from "../main/EmptyState";
import { useTodoDoc } from "../../hooks/use-todo-doc";
import { shortcutKeys } from "../agent-chat/primitives/shortcut";
import type { TodoItem } from "./todo-markdown";

interface TodoViewProps {
  todoId: string;
  active: boolean;
}

/** Sentinel id for the trailing "add a to-do" line in the focus map. */
const ADD = "__add__";

/**
 * A Notion-style checklist. Every row is an always-editable input so the whole
 * list behaves like one text surface:
 *   - Enter splits the current item at the caret and starts a new one below.
 *   - Backspace at the start of a line merges it into the previous line (so
 *     backspacing an empty line deletes it and lands the caret on the one above).
 *   - Arrow Up/Down move the caret between lines.
 *   - Cmd/Ctrl+Enter toggles the checkbox.
 * Focus moves are queued in `pendingFocus` and applied after the relevant
 * render in a layout effect, since item mutations go through async state.
 */
export const TodoView: React.FC<TodoViewProps> = ({ todoId, active }) => {
  const { record, items, setItems, saving } = useTodoDoc(todoId, active);
  const [hideDone, setHideDone] = useState(false);
  const [confirmClear, setConfirmClear] = useState(false);
  const [dragId, setDragId] = useState<string | null>(null);
  const [adding, setAdding] = useState("");
  const addRef = useRef<HTMLInputElement>(null);

  // Live DOM inputs keyed by item id, plus a queued focus request applied after render.
  const inputs = useRef(new Map<string, HTMLTextAreaElement>());

  // Move the caret to a row that already exists in the DOM, right now. Used for pure
  // navigation (arrows, add-line backspace) that doesn't mutate the list — there's no
  // re-render to hang a deferred focus on, so anything queued would silently never fire.
  const focusNow = (id: string, caret: number | "end") => {
    const el = id === ADD ? addRef.current : inputs.current.get(id);
    if (!el) return;
    el.focus();
    const pos = caret === "end" ? el.value.length : caret;
    el.setSelectionRange(pos, pos);
  };

  // Focus that must wait for a setItems-driven re-render: the target row is created or
  // removed by the same edit, so it may not exist (or hold its final value) until after
  // the commit. Queue it; the layout effect applies it once the row is in the DOM.
  const pendingFocus = useRef<{ id: string; caret: number | "end" } | null>(null);
  const focusLater = (id: string, caret: number | "end") => {
    pendingFocus.current = { id, caret };
  };
  useLayoutEffect(() => {
    const req = pendingFocus.current;
    if (!req) return;
    pendingFocus.current = null;
    focusNow(req.id, req.caret);
  });

  // Focus the inline "add a to-do" line when this tab becomes the focused one.
  useEffect(() => {
    if (active) addRef.current?.focus();
  }, [active]);

  const completedCount = useMemo(() => items.filter((i) => i.checked).length, [items]);
  const visible = hideDone ? items.filter((i) => !i.checked) : items;

  if (!record) {
    return <EmptyState mascot="asleep" title="This list was deleted" description="Close this tab, or make a new list from the + menu." />;
  }

  const toggle = (id: string) =>
    setItems(items.map((i) => (i.id === id ? { ...i, checked: !i.checked } : i)));
  const remove = (id: string) => setItems(items.filter((i) => i.id !== id));
  const updateText = (id: string, text: string) =>
    setItems(items.map((i) => (i.id === id ? { ...i, text } : i)));
  // Move `sourceId` into `targetId`'s slot. Shared by drag-drop and Alt+↑/↓.
  const moveItemToSlot = (sourceId: string, targetId: string) => {
    if (sourceId === targetId) return;
    const next = [...items];
    const from = next.findIndex((i) => i.id === sourceId);
    const to = next.findIndex((i) => i.id === targetId);
    if (from < 0 || to < 0) return;
    const [moved] = next.splice(from, 1);
    next.splice(to, 0, moved);
    setItems(next);
  };
  const reorder = (targetId: string) => {
    if (dragId) moveItemToSlot(dragId, targetId);
  };

  // Touch has no HTML drag and drop: a finger on the grip drags the row with
  // pointer events instead, moving it into the slot of the row under the
  // finger as it goes. A mouse keeps the native drag above.
  const touchDrag = (item: TodoItem): React.HTMLAttributes<HTMLSpanElement> => ({
    onPointerDown: (event) => {
      if (event.pointerType === "mouse") return;
      event.preventDefault();
      event.currentTarget.setPointerCapture(event.pointerId);
      setDragId(item.id);
    },
    onPointerMove: (event) => {
      if (event.pointerType === "mouse" || dragId !== item.id) return;
      const under = document.elementFromPoint(event.clientX, event.clientY)?.closest("[data-todo-item]");
      const targetId = under?.getAttribute("data-todo-item");
      if (targetId && targetId !== item.id) moveItemToSlot(item.id, targetId);
    },
    onPointerUp: () => setDragId(null),
    onPointerCancel: () => setDragId(null)
  });

  const onItemKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>, item: TodoItem) => {
    if (isComposingKey(e)) return;
    const el = e.currentTarget;
    const start = el.selectionStart ?? 0;
    const end = el.selectionEnd ?? start;
    const visIdx = visible.findIndex((v) => v.id === item.id);

    // Esc → drop out of editing.
    if (e.key === "Escape") {
      el.blur();
      return;
    }

    // Cmd/Ctrl+Enter → toggle done (Notion's shortcut), keep the caret where it is.
    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
      e.preventDefault();
      toggle(item.id);
      return;
    }

    // Enter → split at the caret; the text after the caret becomes a new line below.
    if (e.key === "Enter" && !e.shiftKey && !e.metaKey && !e.ctrlKey) {
      e.preventDefault();
      const before = item.text.slice(0, start);
      const after = item.text.slice(end);
      const newItem: TodoItem = { id: randomId(), checked: false, text: after };
      const idx = items.findIndex((i) => i.id === item.id);
      const next = items.map((i) => (i.id === item.id ? { ...i, text: before } : i));
      next.splice(idx + 1, 0, newItem);
      setItems(next);
      focusLater(newItem.id, 0);
      return;
    }

    // Backspace at the very start → merge this line into the previous one (or, if it's the
    // first line and empty, just delete it and move to the next).
    if (e.key === "Backspace" && start === 0 && end === 0) {
      if (visIdx > 0) {
        e.preventDefault();
        const prev = visible[visIdx - 1];
        const caretPos = prev.text.length;
        const next = items
          .map((i) => (i.id === prev.id ? { ...i, text: prev.text + item.text } : i))
          .filter((i) => i.id !== item.id);
        setItems(next);
        focusLater(prev.id, caretPos);
      } else if (item.text === "") {
        e.preventDefault();
        const nextVisible = visible[visIdx + 1];
        setItems(items.filter((i) => i.id !== item.id));
        focusLater(nextVisible ? nextVisible.id : ADD, nextVisible ? 0 : "end");
      }
      return;
    }

    // Alt+↑/↓ → move the focused item up/down among the visible items; caret rides with it.
    if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
      e.preventDefault();
      const neighbor = visible[visIdx + (e.key === "ArrowUp" ? -1 : 1)];
      if (neighbor) {
        moveItemToSlot(item.id, neighbor.id);
        focusLater(item.id, start);
      }
      return;
    }

    // Cmd/Ctrl+↑/↓ → jump the caret to the first/last item.
    if ((e.metaKey || e.ctrlKey) && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
      e.preventDefault();
      const target = e.key === "ArrowUp" ? visible[0] : visible[visible.length - 1];
      if (target) focusNow(target.id, e.key === "ArrowUp" ? 0 : "end");
      return;
    }

    if (e.key === "ArrowUp" && visIdx > 0) {
      e.preventDefault();
      focusNow(visible[visIdx - 1].id, start);
      return;
    }
    if (e.key === "ArrowDown") {
      e.preventDefault();
      const nextVisible = visible[visIdx + 1];
      focusNow(nextVisible ? nextVisible.id : ADD, nextVisible ? start : "end");
    }
  };

  const onAddKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (isComposingKey(e)) return;
    if (e.key === "Escape") {
      e.currentTarget.blur();
      return;
    }
    if (e.key === "Enter" && adding.trim()) {
      e.preventDefault();
      const item: TodoItem = { id: randomId(), checked: false, text: adding.trim() };
      setItems([...items, item]);
      setAdding("");
      focusLater(item.id, "end"); // caret rides into the new to-do (Enter again splits from there)
      return;
    }
    // Empty add line: Backspace or ArrowUp steps back up into the last item.
    if ((e.key === "Backspace" && adding === "") || e.key === "ArrowUp") {
      if (visible.length > 0) {
        e.preventDefault();
        focusNow(visible[visible.length - 1].id, "end");
      }
    }
  };

  const [modKey] = shortcutKeys("mod");
  const allDone = items.length > 0 && completedCount === items.length;

  return (
    <div className="h-full min-h-0 overflow-y-auto overscroll-contain bg-neutral-950">
      <div className="mx-auto w-full max-w-2xl px-2 pb-16 pt-5 sm:px-6 sm:pt-10 short:!pt-3">
        <header className="mb-3 flex flex-wrap items-center gap-x-3 gap-y-1 pl-3 sm:pl-7">
          <h1 className="min-w-0 max-w-full text-title font-semibold text-neutral-50 [overflow-wrap:anywhere]">{record.name}</h1>
          {items.length > 0 ? (
            <span
              className={cn("shrink-0 text-xs tabular-nums transition-colors duration-200", allDone ? "text-ok" : "text-neutral-400")}
              title={`${completedCount} of ${items.length} done`}
            >
              {allDone ? "All done" : `${completedCount} of ${items.length} done`}
            </span>
          ) : null}
          <span
            aria-hidden={!saving}
            className={cn("shrink-0 text-xs text-neutral-500 transition-opacity duration-150", saving ? "opacity-100" : "opacity-0")}
          >
            Saving…
          </span>
          {/* Both act on ticked items: nothing to show before the first one. */}
          {completedCount > 0 || hideDone ? (
            <div className="ml-auto flex shrink-0 items-center gap-0.5">
              <Button
                variant="ghost"
                size="sm"
                aria-pressed={hideDone}
                aria-label={hideDone ? "Show done" : "Hide done"}
                title={hideDone ? "Show done" : "Hide done"}
                onClick={() => setHideDone((v) => !v)}
                className="text-neutral-400"
              >
                {hideDone ? <EyeOff size={13} aria-hidden /> : <Eye size={13} aria-hidden />}
                <span className="max-sm:hidden">{hideDone ? "Show done" : "Hide done"}</span>
              </Button>
              <Button
                variant="ghost"
                size="sm"
                disabled={completedCount === 0}
                aria-label="Clear completed"
                title="Clear completed"
                onClick={() => setConfirmClear(true)}
                className="text-neutral-400"
              >
                <Trash2 size={13} aria-hidden />
                <span className="max-sm:hidden">Clear completed</span>
              </Button>
            </div>
          ) : null}
        </header>

        <ul className="flex flex-col">
          {visible.map((item: TodoItem) => (
            <li
              key={item.id}
              data-todo-item={item.id}
              onDragOver={(e) => e.preventDefault()}
              onDrop={() => {
                reorder(item.id);
                setDragId(null);
              }}
              className={cn(
                "group flex items-start gap-2 rounded-md px-1 py-1 transition-colors duration-150 can-hover:hover:bg-neutral-900 focus-within:bg-neutral-900 coarse:py-0.5",
                dragId === item.id && "bg-neutral-800"
              )}
            >
              <span
                draggable
                aria-hidden
                title="Drag to reorder (Alt+↑/↓ from the keyboard)"
                onDragStart={() => setDragId(item.id)}
                onDragEnd={() => setDragId(null)}
                {...touchDrag(item)}
                className={cn(
                  "flex h-6 shrink-0 cursor-grab touch-none items-center justify-center text-neutral-500 transition-opacity active:cursor-grabbing",
                  "opacity-0 group-hover:opacity-100 no-hover:opacity-100 coarse:h-10 coarse:w-6 coarse:text-neutral-600"
                )}
              >
                <GripVertical size={13} />
              </span>
              <label className="relative flex h-6 shrink-0 cursor-pointer items-center justify-center coarse:h-10 coarse:w-8">
                <input
                  type="checkbox"
                  checked={item.checked}
                  aria-label={item.text ? `Done: ${item.text}` : "Done"}
                  onChange={() => toggle(item.id)}
                  className={cn(
                    "peer h-4 w-4 shrink-0 cursor-pointer appearance-none rounded-sm border border-neutral-600 transition-colors duration-150",
                    "can-hover:hover:border-neutral-400 checked:border-neutral-500 checked:bg-neutral-500 can-hover:checked:hover:border-neutral-400",
                    "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent focus-visible:ring-offset-2 focus-visible:ring-offset-neutral-950 coarse:h-5 coarse:w-5"
                  )}
                />
                <Check
                  size={12}
                  strokeWidth={3}
                  aria-hidden
                  className="pointer-events-none absolute scale-50 text-neutral-950 opacity-0 transition-[opacity,transform] duration-150 ease-out-expo peer-checked:scale-100 peer-checked:opacity-100 motion-reduce:transition-none"
                />
              </label>
              {/* A one-row textarea that grows with its text, so a long to-do wraps instead of
                  being cut off on a narrow screen. Line breaks are folded to spaces: an item is
                  one markdown line. */}
              <textarea
                ref={(el) => {
                  if (el) {
                    inputs.current.set(item.id, el);
                    el.style.height = "auto";
                    el.style.height = `${el.scrollHeight}px`;
                  } else inputs.current.delete(item.id);
                }}
                rows={1}
                value={item.text}
                placeholder="To-do"
                aria-label="To-do"
                onChange={(e) => updateText(item.id, e.target.value.replace(/\r?\n/g, " "))}
                onKeyDown={(e) => onItemKeyDown(e, item)}
                className={cn(
                  "block min-w-0 flex-1 resize-none overflow-hidden bg-transparent py-0 text-read outline-none transition-colors duration-200 [overflow-wrap:anywhere] placeholder:text-neutral-600 max-sm:text-base coarse:py-2",
                  item.checked ? "text-neutral-500 line-through decoration-neutral-600" : "text-neutral-100"
                )}
              />
              <IconButton
                label="Delete item"
                onClick={() => remove(item.id)}
                className={cn(
                  "h-6 w-6 text-neutral-500 can-hover:opacity-0",
                  "can-hover:focus-visible:opacity-100 can-hover:group-focus-within:opacity-100 can-hover:group-hover:opacity-100"
                )}
              >
                <X size={13} aria-hidden />
              </IconButton>
            </li>
          ))}
          <li className="group flex items-center gap-2 rounded-md px-1 py-1 transition-colors duration-150 focus-within:bg-neutral-900 coarse:py-0.5">
            <span className="w-[13px] shrink-0 coarse:w-6" aria-hidden />
            <span className="flex h-6 w-4 shrink-0 items-center justify-center coarse:h-10 coarse:w-8">
              <Plus size={15} className="text-neutral-500 transition-colors group-focus-within:text-neutral-300" aria-hidden />
            </span>
            <input
              ref={addRef}
              value={adding}
              placeholder="Add a to-do"
              aria-label="Add a to-do"
              enterKeyHint="enter"
              onChange={(e) => setAdding(e.target.value)}
              onKeyDown={onAddKeyDown}
              className="min-w-0 flex-1 bg-transparent text-read text-neutral-100 outline-none placeholder:text-neutral-500 max-sm:text-base coarse:h-10"
            />
          </li>
        </ul>
        {hideDone && items.length > 0 && visible.length === 0 ? (
          <p className="pl-[2.6rem] pt-2 text-xs text-neutral-500">
            {completedCount === 1 ? "The one done item is hidden." : `All ${completedCount} items are done and hidden.`}
          </p>
        ) : null}
        {/* Keys a touch keyboard does not have are not worth a line there. */}
        {items.length <= 2 ? (
          <p className="pl-[2.6rem] pt-2 text-xs text-neutral-500 coarse:hidden">
            Enter starts the next line, {modKey}+Enter ticks one off, Alt+↑/↓ moves it.
          </p>
        ) : null}
      </div>

      <ConfirmDialog
        open={confirmClear}
        title="Clear completed items"
        message={`Clear ${completedCount} completed ${completedCount === 1 ? "item" : "items"}?`}
        confirmLabel="Clear"
        onCancel={() => setConfirmClear(false)}
        onConfirm={() => {
          setItems(items.filter((i) => !i.checked));
          setConfirmClear(false);
        }}
      />
    </div>
  );
};
