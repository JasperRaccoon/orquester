import { useCallback, useEffect, useRef, useState } from "react";
import type { TodoListRecord } from "@orquester/api";
import { useAppStore } from "../store/app";
import { parseTodoMarkdown, serializeTodoMarkdown, type TodoItem } from "../components/todo/todo-markdown";

const DEBOUNCE_MS = 400;

export function useTodoDoc(
  todoId: string,
  active: boolean
): {
  record: TodoListRecord | undefined;
  items: TodoItem[];
  setItems: (next: TodoItem[]) => void;
  saving: boolean;
} {
  const record = useAppStore((s) => s.todos.find((t) => t.id === todoId));
  const saveTodoBody = useAppStore((s) => s.saveTodoBody);

  const [items, setItemsState] = useState<TodoItem[]>(() => parseTodoMarkdown(record?.body ?? ""));
  const [saving, setSaving] = useState(false);

  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pending = useRef<string | null>(null); // serialized body waiting to be saved
  const inFlight = useRef(false);
  const lastSynced = useRef<string>(record?.body ?? "");

  const flush = useCallback(async () => {
    if (timer.current) {
      clearTimeout(timer.current);
      timer.current = null;
    }
    // One save at a time, so the last edit is the last to arrive: the save on its way takes
    // up what is pending when it is done.
    if (pending.current === null || inFlight.current) return;
    inFlight.current = true;
    setSaving(true);
    try {
      while (pending.current !== null) {
        const body: string = pending.current;
        pending.current = null;
        // The store gets this very body: the reconcile effect must not re-parse it, which
        // would give the items new render-only ids.
        lastSynced.current = body;
        await saveTodoBody(todoId, body);
      }
    } finally {
      inFlight.current = false;
      setSaving(false);
    }
  }, [saveTodoBody, todoId]);

  const setItems = useCallback(
    (next: TodoItem[]) => {
      setItemsState(next);
      const body = serializeTodoMarkdown(next);
      pending.current = body;
      if (timer.current) clearTimeout(timer.current);
      timer.current = setTimeout(() => void flush(), DEBOUNCE_MS);
    },
    [flush]
  );

  // Reconcile an external body change (another client), but not over a local edit that is pending
  // or on its way: until that save is answered, a different body can be an earlier save's echo.
  useEffect(() => {
    const body = record?.body ?? "";
    if (pending.current === null && !inFlight.current && body !== lastSynced.current) {
      lastSynced.current = body;
      setItemsState(parseTodoMarkdown(body));
    }
  }, [record?.body, saving]);

  // Flush the pending save when this tab goes inactive (not just on unmount), so a debounced
  // edit isn't left hanging when you switch away. Tracks the previous `active` value.
  const wasActive = useRef(active);
  useEffect(() => {
    if (wasActive.current && !active) {
      void flush();
    }
    wasActive.current = active;
  }, [active, flush]);

  // Flush any pending save on unmount.
  useEffect(() => () => void flush(), [flush]);

  return { record, items, setItems, saving };
}
