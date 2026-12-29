import { useCallback, useEffect, useRef, useState } from "react";
import { useApi } from "../context/orquester-context";

// A successful tree rename records oldPath → newPath here so an open editor
// "follows" its file instead of re-reading it — the bytes on disk are unchanged
// by a rename, and a reload would silently discard unsaved edits. Consumed (and
// cleared) by the hook instance that observes the matching path change.
const renameCarry = new Map<string, string>(); // newPath -> oldPath

export function noteFileRenamed(oldPath: string, newPath: string): void {
  renameCarry.set(newPath, oldPath);
}

/** The same number for as long as one file stays open, renames included; another file gets a new one. */
export function useOpenFileId(path: string): number {
  const open = useRef({ path, id: 0 });
  if (open.current.path !== path) {
    const renamed = renameCarry.get(path) === open.current.path;
    open.current = { path, id: open.current.id + (renamed ? 0 : 1) };
  }
  // A viewer that reads no text leaves the note behind; it must not match a later navigation.
  useEffect(() => void renameCarry.delete(path), [path]);
  return open.current.id;
}

export interface FileTextState {
  content: string;
  setContent: (value: string) => void;
  /** Last-saved content (for the dirty comparison). */
  original: string;
  /** True when the file exceeded the read cap and `content` is partial. */
  truncated: boolean;
  state: "idle" | "loading" | "error";
  saving: boolean;
  /**
   * Why the last save failed (the server's message), until the next edit or
   * successful save; null otherwise. The file stays dirty meanwhile.
   */
  saveError: string | null;
  /** Persist the current content; no-op when unchanged. Updates `original` on success. */
  save: () => Promise<void>;
}

/**
 * Load a file's text via `/api/fs/read` (1 MB cap) and expose edit/save state.
 * Shared by the text editor and the HTML viewer's Source mode so the read/save
 * plumbing lives in one place.
 */
export function useFileText(path: string): FileTextState {
  const api = useApi();
  const [content, setContent] = useState("");
  const [original, setOriginal] = useState("");
  const [state, setState] = useState<"idle" | "loading" | "error">("idle");
  const [truncated, setTruncated] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  // Path whose content the buffer currently holds, for the rename carry-over.
  const loadedPathRef = useRef<string | null>(null);
  const unsavedRef = useRef(false);
  unsavedRef.current = content !== original;

  useEffect(() => {
    // A pure rename of the loaded file: keep the buffer (and its dirty state)
    // instead of re-reading — the content on disk is identical.
    if (renameCarry.get(path) === loadedPathRef.current && loadedPathRef.current !== null) {
      renameCarry.delete(path);
      loadedPathRef.current = path;
      return;
    }
    // The client is replaced on every reconnect: unsaved edits are not read over.
    if (unsavedRef.current && loadedPathRef.current === path) {
      setState("idle");
      return;
    }
    let active = true;
    setState("loading");
    setSaveError(null);
    api
      .readFile(path)
      .then((res) => {
        if (!active) return;
        loadedPathRef.current = path;
        setContent(res.content);
        setOriginal(res.content);
        setTruncated(res.truncated);
        setState("idle");
      })
      .catch(() => active && setState("error"));
    return () => {
      active = false;
    };
  }, [api, path]);

  const save = async () => {
    if (saving || content === original) return;
    setSaving(true);
    try {
      await api.saveFile(path, content);
      setOriginal(content);
      setSaveError(null);
    } catch (error) {
      // Still dirty, and now says why: a lingering dot alone read as "saved".
      setSaveError(error instanceof Error && error.message ? error.message : "The file could not be saved.");
    } finally {
      setSaving(false);
    }
  };

  const edit = useCallback((value: string) => {
    setContent(value);
    setSaveError(null);
  }, []);

  return { content, setContent: edit, original, truncated, state, saving, saveError, save };
}
