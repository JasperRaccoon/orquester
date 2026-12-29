import { useCallback, useEffect, useRef, useState } from "react";
import { create } from "zustand";
import type { TodoListRecord } from "@orquester/api";
import { useAppStore, type AppState } from "../store/app";
import { parseTodoMarkdown, serializeTodoMarkdown, type TodoItem } from "../components/todo/todo-markdown";

const DEBOUNCE_MS = 400;

// Per to-do, not per open tab: a tab closed during a save and opened again goes on from the newest edit.
/** A serialized body waiting to be saved, and the server it was typed on. */
type PendingBody = { body: string } & Pick<AppState, "api" | "activeConnectionId">;
const pendingBodies = new Map<string, PendingBody>();
/** The to-dos with a save on its way. */
const useSaving = create<Record<string, boolean>>(() => ({}));

/**
 * Saves what is pending. One save at a time, so the last edit is the last to arrive: the save on
 * its way takes up what is pending when it is done.
 */
async function savePending(todoId: string): Promise<void> {
  if (!pendingBodies.has(todoId) || useSaving.getState()[todoId]) return;
  useSaving.setState({ [todoId]: true });
  try {
    for (let edit = pendingBodies.get(todoId); edit !== undefined; edit = pendingBodies.get(todoId)) {
      pendingBodies.delete(todoId);
      // A server switch closes the tab, whose edit still belongs to the server left; a reconnect only replaces the client.
      const { activeConnectionId, saveTodoBody } = useAppStore.getState();
      await saveTodoBody(todoId, edit.body, edit.activeConnectionId === activeConnectionId ? undefined : edit.api);
    }
  } finally {
    useSaving.setState({ [todoId]: false });
  }
}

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
  const saving = useSaving((s) => s[todoId] ?? false);

  // The body `items` stand for.
  const lastSynced = useRef<string>(pendingBodies.get(todoId)?.body ?? record?.body ?? "");
  const [items, setItemsState] = useState<TodoItem[]>(() => parseTodoMarkdown(lastSynced.current));

  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const flush = useCallback(() => {
    if (timer.current) {
      clearTimeout(timer.current);
      timer.current = null;
    }
    void savePending(todoId);
  }, [todoId]);

  const setItems = useCallback(
    (next: TodoItem[]) => {
      setItemsState(next);
      const body = serializeTodoMarkdown(next);
      // The store gets this very body: the reconcile effect must not re-parse it, which would
      // give the items new render-only ids.
      lastSynced.current = body;
      const { api, activeConnectionId } = useAppStore.getState();
      pendingBodies.set(todoId, { body, api, activeConnectionId });
      if (timer.current) clearTimeout(timer.current);
      timer.current = setTimeout(flush, DEBOUNCE_MS);
    },
    [flush, todoId]
  );

  // Reconcile an external body change (another client), but not over a local edit that is pending
  // or on its way: until that save is answered, a different body can be an earlier save's echo.
  useEffect(() => {
    const body = record?.body ?? "";
    if (!pendingBodies.has(todoId) && !saving && body !== lastSynced.current) {
      lastSynced.current = body;
      setItemsState(parseTodoMarkdown(body));
    }
  }, [todoId, record?.body, saving]);

  // Flush the pending save when this tab goes inactive (not just on unmount), so a debounced
  // edit isn't left hanging when you switch away. Tracks the previous `active` value.
  const wasActive = useRef(active);
  useEffect(() => {
    if (wasActive.current && !active) {
      flush();
    }
    wasActive.current = active;
  }, [active, flush]);

  // Flush any pending save on unmount.
  useEffect(() => flush, [flush]);

  return { record, items, setItems, saving };
}
