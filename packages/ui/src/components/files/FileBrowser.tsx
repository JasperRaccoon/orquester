import React, { useCallback, useEffect, useRef, useState } from "react";
import {
  ChevronRight,
  ClipboardCopy,
  Copy,
  Download,
  File,
  FilePlus,
  Folder,
  FolderDown,
  FolderOpen,
  FolderPlus,
  Loader2,
  MoreVertical,
  Pencil,
  PenTool,
  RefreshCw,
  Trash2,
  Upload
} from "lucide-react";
import { EXCALIDRAW_PLUGIN_ID, type FsEntry } from "@orquester/api";
import { cn } from "../../lib/cn";
import {
  AdaptiveMenu,
  ConfirmDialog,
  ContextMenu,
  DropdownItem,
  IconButton,
  Input,
  ResizeHandle,
  type ContextMenuItem
} from "../ui";
import { UploadProgressBar } from "../ui/upload-progress";
import { LazyBoundary, lazyNamed } from "../ui/lazy";
import { SearchPanel } from "./SearchPanel";
import { useApi } from "../../context/orquester-context";
import { ApiError } from "../../lib/api-client";
import { usePollWhileActive, useIsDesktop, noteFileRenamed } from "../../hooks";
import { useAppStore, type FileReveal } from "../../store/app";
import { PANE_DEFAULTS, PANE_FLEX_RESERVE, clampPaneWidth } from "../../lib/panel-sizes";
import { gatherFromDataTransfer, gatherFromInput } from "../../lib/files";
import { downloadPath } from "../../lib/download";
import { copyText } from "../../lib/clipboard";
import { isGlobalPluginEnabled } from "../../lib/plugins-state";
import { isWhiteboardFile } from "../../lib/whiteboard";
import { useFileUpload } from "./use-file-upload";
import { FilePaneStackedContext } from "./FileHeader";
import { useElementWidth } from "../../hooks/use-element-width";
import { UploadConflictModal } from "./UploadConflictModal";

// Directory browsing does not need the editor or any of the file viewers.
const FilePreview = lazyNamed(() => import("./FilePreview"), "FilePreview");

const parentOf = (p: string) => p.slice(0, Math.max(0, p.lastIndexOf("/"))) || p;
const joinPath = (dir: string, name: string) => `${dir.replace(/\/$/, "")}/${name}`;
const baseName = (p: string) => p.slice(p.lastIndexOf("/") + 1);

// Path of `path` relative to the explorer's project root `root` (e.g. "apps/daemon/src/index.ts").
// Falls back to the absolute path when there is no root or `path` sits outside it. The trailing
// "/" boundary check stops "/a/proj" from being treated as a child of root "/a/pro".
const relativeTo = (root: string, path: string) => {
  const r = root.replace(/\/$/, "");
  if (r && (path === r || path.startsWith(r + "/"))) {
    return path.slice(r.length).replace(/^\//, "") || baseName(path);
  }
  return path;
};

const LONG_PRESS_MS = 500;
const MOVE_SLOP_PX = 10;

/** The Upload trigger mirrors IconButton: 28px for a mouse, 40px under a finger. */
const TOOL_BUTTON = "coarse:h-10 coarse:w-10";
/** Room the row needs for the tree beside a usable file pane (default tree + ~340px). */
const fitsSideBySide = (width: number) => width >= 600;
/** Tree indentation per level; tighter when stacked so deep paths keep their names. */
const INDENT_PX = 12;
const INDENT_PX_NARROW = 10;

type MenuTarget = { path: string; name: string; kind: "dir" | "file" };

interface MenuState {
  x: number;
  y: number;
  dir: string;
  target?: MenuTarget;
}

/**
 * File browser: a lazy file tree on the left, the selected file's content on
 * the right. Create via the toolbar or right-click context menu. Responsive:
 * on narrow screens it's a master/detail (tree, then file with a back button).
 * `reveal` asks it to open a file from outside (e.g. a chat's changed-file row).
 */
export const FileBrowser: React.FC<{ rootPath: string; active?: boolean; reveal?: FileReveal }> = ({
  rootPath,
  active = true,
  reveal
}) => {
  const api = useApi();
  const whiteboardsOn = useAppStore((s) => isGlobalPluginEnabled(s.plugins, EXCALIDRAW_PLUGIN_ID));
  const openWhiteboard = useAppStore((s) => s.openWhiteboard);
  // Persisted tree-pane width, keyed by project path (rootPath). Applied inline
  // only in the side-by-side layout so the stacked w-full/hidden classes still win.
  const isDesktop = useIsDesktop();
  // The flex row containing the tree pane + seam + content, measured live at drag
  // time so the seam clamp bounds against the real available width.
  const rowRef = useRef<HTMLDivElement | null>(null);
  // Tree and file side by side only when the row has room for both — not on
  // the viewport alone: a tablet, a phone held sideways or a grid cell is md+
  // yet too narrow, so it gets the phone's tree-then-file stack instead.
  const [measureRow, roomy] = useElementWidth<HTMLDivElement, boolean>(fitsSideBySide);
  const split = roomy ?? isDesktop;
  const setRowRef = useCallback(
    (node: HTMLDivElement | null) => {
      rowRef.current = node;
      measureRow(node);
    },
    [measureRow]
  );
  const treeWidth = useAppStore((s) => s.paneSizesByProject[rootPath]?.fileTree) ?? PANE_DEFAULTS.fileTree;
  const setPaneSize = useAppStore((s) => s.setPaneSize);
  const resetPaneSize = useAppStore((s) => s.resetPaneSize);
  const [childrenByPath, setChildrenByPath] = useState<Record<string, FsEntry[]>>({});
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  const [selectedSize, setSelectedSize] = useState(0);
  // Line to jump to in the editor, set when a search result is opened and cleared
  // when the file is picked from the tree instead. Column/length carry a text-match
  // hit's exact offset so the editor selects it (absent for fuzzy file opens).
  const [pendingLine, setPendingLine] = useState<number | null>(null);
  const [pendingColumn, setPendingColumn] = useState<number | null>(null);
  const [pendingLength, setPendingLength] = useState<number | null>(null);
  // Bumped on every search-result open so re-clicking the SAME result (same file +
  // line) still re-triggers the editor's jump, which is otherwise keyed on the line.
  const [jumpNonce, setJumpNonce] = useState(0);
  const [searchActive, setSearchActive] = useState(false);
  const [activeDir, setActiveDir] = useState(rootPath);
  const [creating, setCreating] = useState<null | "file" | "dir">(null);
  const [menu, setMenu] = useState<MenuState | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [dropTarget, setDropTarget] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<{ path: string; name: string; kind: "dir" | "file" } | null>(null);
  const [renaming, setRenaming] = useState<MenuTarget | null>(null);
  // Conflict message shown under the inline rename input (the input stays open).
  const [renameError, setRenameError] = useState<string | null>(null);
  // Whether the server can zip a folder. Optimistic (true) until the probe
  // answers, so a fast right-click before it resolves still works on a capable
  // server; if the server has no tool the folder item disables itself.
  const [folderZip, setFolderZip] = useState(true);
  // boxes: whether regex search works where the root lives (a box without
  // ripgrep answers false); optimistic until the probe answers, like folderZip.
  const [regexSearch, setRegexSearch] = useState(true);
  // boxes: whether archives can be listed (a box without 7z/bsdtar answers archiveTool: null).
  const [archivePreview, setArchivePreview] = useState(true);

  const loadDir = useCallback(
    async (dir: string) => {
      try {
        const result = await api.listFiles(dir);
        setChildrenByPath((prev) => {
          const entries = prev[dir];
          // Active trees poll every three seconds. Keep unchanged listings out
          // of React so every visible row needn't reconcile on each response.
          if (
            entries?.length === result.entries.length &&
            entries.every((entry, index) => {
              const next = result.entries[index];
              return entry.name === next.name && entry.path === next.path && entry.kind === next.kind && entry.size === next.size;
            })
          ) {
            return prev;
          }
          return { ...prev, [dir]: result.entries };
        });
      } catch (error) {
        // A refused sign-in asks for a new one (and stops the poll); anything else is ignored.
        useAppStore.getState().credentialRefused(api, error);
      }
    },
    [api]
  );

  // Mirror the set of loaded dirs into a ref so refreshTree can re-fetch them
  // all without re-creating its callback on every children change.
  const loadedDirsRef = useRef<string[]>([rootPath]);
  useEffect(() => {
    loadedDirsRef.current = Object.keys(childrenByPath);
  }, [childrenByPath]);
  const refreshTree = useCallback(() => {
    const dirs = loadedDirsRef.current.length > 0 ? loadedDirsRef.current : [rootPath];
    for (const dir of dirs) void loadDir(dir);
  }, [loadDir, rootPath]);

  const upload = useFileUpload(api, (dir) => {
    void loadDir(dir);
    setExpanded((prev) => new Set(prev).add(dir));
  });
  const filesInputRef = useRef<HTMLInputElement>(null);
  const folderInputRef = useRef<HTMLInputElement | null>(null);
  // Destination for the *next* button-triggered pick (root, or a context dir).
  const uploadDestRef = useRef<string>(rootPath);

  const pickUpload = (dest: string, mode: "files" | "folder") => {
    uploadDestRef.current = dest;
    (mode === "folder" ? folderInputRef : filesInputRef).current?.click();
  };

  const onInputChange = (event: React.ChangeEvent<HTMLInputElement>) => {
    const list = event.target.files;
    if (list && list.length > 0) {
      void upload.start(uploadDestRef.current, gatherFromInput(list));
    }
    event.target.value = ""; // allow re-picking the same path
  };

  const onDropTo = async (dir: string, dt: DataTransfer) => {
    setDropTarget(null);
    const items = await gatherFromDataTransfer(dt);
    if (items.length > 0) {
      void upload.start(dir, items);
    }
  };

  useEffect(() => {
    setActiveDir(rootPath);
    // Keep the toolbar-upload destination pinned to the current root (defends
    // against a reused instance whose rootPath prop changes without remount).
    uploadDestRef.current = rootPath;
    void loadDir(rootPath);
  }, [rootPath, loadDir]);

  // Probed for the root path: in a box project the box answers with its own
  // tools; for a host project the host answers as it always did.
  useEffect(() => {
    let alive = true;
    const controller = new AbortController();
    setFolderZip(true);
    setRegexSearch(true);
    setArchivePreview(true);
    api
      .getFsCapabilities(controller.signal, rootPath)
      .then((caps) => {
        if (!alive) return;
        setFolderZip(caps.folderZip);
        // Only a box answers these; absent means the host, which always can.
        setRegexSearch(caps.regexSearch !== false);
        setArchivePreview(caps.archiveTool !== null);
      })
      .catch(() => {
        /* leave optimistic; a failed download or search surfaces its own error */
      });
    return () => {
      alive = false;
      controller.abort();
    };
  }, [api, rootPath]);

  // Refresh the whole tree when the tab goes inactive -> active again, so a
  // file created/deleted in another tab shows up the moment you return.
  const wasActive = useRef(active);
  useEffect(() => {
    if (active && !wasActive.current) refreshTree();
    wasActive.current = active;
  }, [active, refreshTree]);

  // Same idea when the window regains focus (e.g. after editing on the host).
  useEffect(() => {
    const onFocus = () => {
      if (active) refreshTree();
    };
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [active, refreshTree]);

  // Live polling while the tab is active+visible (auto-paused otherwise).
  usePollWhileActive(active, refreshTree);

  // Clear a stranded drop-target highlight when a drag is abandoned — dropped
  // outside any zone, ended, or the cursor left the window. None of the row /
  // container dragleave handlers fire in those cases, so the ring would stick.
  useEffect(() => {
    const clear = () => setDropTarget(null);
    const onWindowDragLeave = (e: DragEvent) => {
      if (!e.relatedTarget) {
        setDropTarget(null); // relatedTarget null == pointer left the window
      }
    };
    window.addEventListener("drop", clear);
    window.addEventListener("dragend", clear);
    window.addEventListener("dragleave", onWindowDragLeave);
    return () => {
      window.removeEventListener("drop", clear);
      window.removeEventListener("dragend", clear);
      window.removeEventListener("dragleave", onWindowDragLeave);
    };
  }, []);

  const toggleDir = (path: string) => {
    setActiveDir(path);
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(path)) {
        next.delete(path);
      } else {
        next.add(path);
        if (!childrenByPath[path]) {
          void loadDir(path);
        }
      }
      return next;
    });
  };

  const selectFile = (path: string, size: number) => {
    setSelectedFile(path);
    setSelectedSize(size);
    setActiveDir(parentOf(path));
  };

  // Tree clicks open a file with no line jump; a search hit carries the line.
  const selectFromTree = (path: string, size: number) => {
    setPendingLine(null);
    setPendingColumn(null);
    setPendingLength(null);
    selectFile(path, size);
  };

  const openFromSearch = useCallback(
    (path: string, size: number, line?: number, column?: number, matchLength?: number) => {
      setSelectedFile(path);
      setSelectedSize(size);
      setActiveDir(parentOf(path));
      setPendingLine(line ?? null);
      setPendingColumn(column ?? null);
      setPendingLength(matchLength ?? null);
      setJumpNonce((n) => n + 1);
    },
    []
  );

  // Open a file another surface asked for: expand the tree down to it and
  // select it. Keyed on the nonce so asking for the same file again re-opens it.
  const revealPath = reveal?.path;
  const revealNonce = reveal?.nonce;
  const revealLine = reveal?.line;
  const revealColumn = reveal?.column;
  useEffect(() => {
    if (!revealPath) return;
    let alive = true;
    const root = rootPath.replace(/\/$/, "");
    const dir = parentOf(revealPath);
    // The file's folder and its ancestors below the root, top-down; none for a
    // file at the root or outside it.
    const chain: string[] = [];
    if (root && dir.startsWith(root + "/")) {
      for (let d = dir; d !== root; d = parentOf(d)) chain.unshift(d);
    }
    void Promise.all(
      (chain.length > 0 ? chain : [dir]).map((d) =>
        api.listFiles(d).then(
          (result) => [d, result.entries] as const,
          () => null
        )
      )
    ).then((listings) => {
      if (!alive) return;
      const loaded = listings.filter((l) => l !== null);
      setChildrenByPath((prev) => ({ ...prev, ...Object.fromEntries(loaded) }));
      setExpanded((prev) => new Set([...prev, ...chain]));
      const entry = loaded.find(([d]) => d === dir)?.[1].find((e) => e.path === revealPath);
      if (entry?.kind === "dir") {
        // A folder (e.g. a path link in a terminal): expand it instead of opening it.
        setActiveDir(revealPath);
        setExpanded((prev) => new Set([...prev, revealPath]));
        void loadDir(revealPath);
        return;
      }
      openFromSearch(revealPath, entry?.size ?? 0, revealLine, revealColumn);
    });
    return () => {
      alive = false;
    };
  }, [api, rootPath, revealPath, revealNonce, revealLine, revealColumn, openFromSearch, loadDir]);

  const onSearchActiveChange = useCallback((value: boolean) => setSearchActive(value), []);

  const startCreate = (dir: string, kind: "file" | "dir") => {
    setActiveDir(dir);
    setCreating(kind);
  };

  const submitCreate = async (name: string) => {
    const kind = creating === "dir" ? "dir" : "file";
    setCreating(null);
    setError(null);
    try {
      await api.createFsEntry(joinPath(activeDir, name), kind);
      await loadDir(activeDir);
      setExpanded((prev) => new Set(prev).add(activeDir));
    } catch {
      setError(`Could not create ${kind}.`);
    }
  };

  const openMenu = (x: number, y: number, dir: string, target?: MenuTarget) => {
    setActiveDir(dir);
    setMenu({ x, y, dir, target });
  };

  const confirmDelete = async () => {
    if (!deleting) {
      return;
    }
    const { path } = deleting;
    setDeleting(null);
    setError(null);
    try {
      await api.deleteFsEntry(path);
      if (selectedFile && (selectedFile === path || selectedFile.startsWith(path + "/"))) {
        setSelectedFile(null);
      }
      setExpanded((prev) => {
        const next = new Set<string>();
        prev.forEach((d) => {
          if (d !== path && !d.startsWith(path + "/")) next.add(d);
        });
        return next;
      });
      // Drop the deleted subtree from the loaded-dir cache too, so the live poll
      // (which re-fetches every key of childrenByPath) stops issuing failing list
      // requests for paths that no longer exist.
      setChildrenByPath((prev) => {
        const next: Record<string, FsEntry[]> = {};
        for (const [d, entries] of Object.entries(prev)) {
          if (d !== path && !d.startsWith(path + "/")) next[d] = entries;
        }
        return next;
      });
      // If the active dir was inside the deleted tree, fall back to its parent so
      // New File/Folder/Refresh don't act on a now-deleted directory.
      if (activeDir === path || activeDir.startsWith(path + "/")) {
        setActiveDir(parentOf(path));
      }
      await loadDir(parentOf(path));
    } catch {
      setError("Could not delete.");
    }
  };

  // Mirrors `renaming` for async handlers: a 409 that lands after the input
  // already blurred away must fall back to the top error strip, not the (gone)
  // inline message. The busy ref swallows a second Enter while a rename is in
  // flight (the re-POST would 400 on the now-missing old path).
  const renamingRef = useRef<MenuTarget | null>(null);
  const renameBusyRef = useRef(false);

  const startRename = (target: MenuTarget) => {
    setRenameError(null);
    setRenaming(target);
    renamingRef.current = target;
  };

  const cancelRename = () => {
    setRenaming(null);
    setRenameError(null);
    renamingRef.current = null;
  };

  const submitRename = async (target: MenuTarget, rawName: string) => {
    if (renameBusyRef.current) return;
    const newName = rawName.trim();
    // The untrimmed comparison first: Enter on an untouched name is always a
    // cancel, even for a name with leading/trailing whitespace on disk.
    if (rawName === target.name || !newName || newName === target.name) {
      cancelRename();
      return;
    }
    setError(null);
    renameBusyRef.current = true;
    try {
      await api.renameFsEntry(target.path, newName);
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) {
        const message = e.serverMessage ?? "A file or folder with that name already exists.";
        if (renamingRef.current?.path === target.path) {
          // Name conflict: keep the editor open so the user can pick another name.
          setRenameError(message);
        } else {
          setError(message);
        }
      } else {
        cancelRename();
        setError("Could not rename.");
      }
      return;
    } finally {
      renameBusyRef.current = false;
    }
    const oldPath = target.path;
    const newPath = joinPath(parentOf(oldPath), newName);
    const rewrite = (p: string) =>
      p === oldPath ? newPath : p.startsWith(oldPath + "/") ? newPath + p.slice(oldPath.length) : p;
    cancelRename();
    setExpanded((prev) => {
      const next = new Set<string>();
      prev.forEach((d) => next.add(rewrite(d)));
      return next;
    });
    // Rewrite cache keys AND entry paths so an expanded subtree keeps rendering
    // (and the live poll re-fetches live paths) until the reload below lands.
    setChildrenByPath((prev) => {
      const next: Record<string, FsEntry[]> = {};
      for (const [d, entries] of Object.entries(prev)) {
        next[rewrite(d)] = entries.map((en) =>
          en.path === oldPath ? { ...en, path: newPath, name: newName } : { ...en, path: rewrite(en.path) }
        );
      }
      return next;
    });
    setSelectedFile((prev) => {
      if (!prev) return prev;
      const next = rewrite(prev);
      // Tell the editor hook this path change is a rename, not a navigation,
      // so an open (possibly dirty) buffer follows the file instead of being
      // re-read and discarded. Idempotent, so safe inside the updater.
      if (next !== prev) noteFileRenamed(prev, next);
      return next;
    });
    setActiveDir((prev) => rewrite(prev));
    await loadDir(parentOf(oldPath));
    // A list response for the old path issued before the rename may have raced
    // its key back in after the rewrite above; prune dead keys so the live poll
    // stops re-fetching a path that no longer exists (same concern the delete
    // flow handles).
    setChildrenByPath((prev) => {
      if (!(oldPath in prev) && !Object.keys(prev).some((d) => d.startsWith(oldPath + "/"))) return prev;
      const next: Record<string, FsEntry[]> = {};
      for (const [d, entries] of Object.entries(prev)) {
        if (d !== oldPath && !d.startsWith(oldPath + "/")) next[d] = entries;
      }
      return next;
    });
  };

  const menuItems: ContextMenuItem[] = menu
    ? [
        { label: "New File", icon: <FilePlus size={14} />, onClick: () => startCreate(menu.dir, "file") },
        { label: "New Folder", icon: <FolderPlus size={14} />, onClick: () => startCreate(menu.dir, "dir") },
        { label: "Upload Files…", icon: <Upload size={14} />, onClick: () => pickUpload(menu.dir, "files") },
        { label: "Upload Folder…", icon: <Upload size={14} />, onClick: () => pickUpload(menu.dir, "folder") },
        { label: "Refresh", icon: <RefreshCw size={14} />, onClick: () => void loadDir(menu.dir) },
        ...(menu.target
          ? [
              ...(whiteboardsOn && menu.target.kind === "file" && isWhiteboardFile(menu.target.name)
                ? [
                    {
                      label: "Open in Whiteboard",
                      icon: <PenTool size={14} />,
                      onClick: () => openWhiteboard(menu.target!.path)
                    }
                  ]
                : []),
              {
                label: menu.target.kind === "dir" ? "Download as Zip" : "Download",
                icon: menu.target.kind === "dir" ? <FolderDown size={14} /> : <Download size={14} />,
                disabled: menu.target.kind === "dir" && !folderZip,
                onClick: () => void downloadPath(api, menu.target!)
              },
              {
                label: "Copy Relative Path",
                icon: <Copy size={14} />,
                onClick: () => void copyText(relativeTo(rootPath, menu.target!.path))
              },
              {
                label: "Copy Full Path",
                icon: <ClipboardCopy size={14} />,
                onClick: () => void copyText(menu.target!.path)
              },
              {
                label: "Rename",
                icon: <Pencil size={14} />,
                onClick: () => startRename(menu.target!)
              },
              { label: "Delete", icon: <Trash2 size={14} />, danger: true, onClick: () => setDeleting(menu.target!) }
            ]
          : [])
      ]
    : [];

  return (
    <FilePaneStackedContext.Provider value={!split}>
      <div ref={setRowRef} className="flex h-full min-h-0 bg-neutral-950">
        <input ref={filesInputRef} type="file" multiple hidden onChange={onInputChange} />
        <input
          type="file"
          hidden
          onChange={onInputChange}
          // webkitdirectory isn't in React's input typings — set via ref attrs.
          ref={(el) => {
            folderInputRef.current = el;
            if (el) {
              el.setAttribute("webkitdirectory", "");
              el.setAttribute("directory", "");
            }
          }}
        />
        {/* Tree sub-sidebar (full width when stacked; hidden there while a file
            is open). Side by side its width is controlled inline (the
            ResizeHandle seam below replaces the border-r); stacked keeps w-full. */}
        <div
          className={cn(
            "min-h-0 flex-col border-r border-neutral-800",
            split ? "flex shrink-0" : selectedFile ? "hidden" : "flex w-full"
          )}
          // Inline style beats the stacked w-full class, so gate it to the split.
          // The maxWidth guard keeps the content pane (and its divider) from
          // collapsing out of view on a narrow row.
          style={
            split
              ? { width: treeWidth, maxWidth: `calc(100% - ${PANE_FLEX_RESERVE}px)` }
              : undefined
          }
        >
          <div className="flex h-9 shrink-0 items-center gap-0.5 border-b border-neutral-800 pl-2.5 pr-1.5 coarse:h-11 coarse:pr-1">
            <span className="min-w-0 flex-1 truncate text-xs font-medium text-neutral-500" title={rootPath}>
              {baseName(rootPath) || rootPath}
            </span>
            {/* Disabled while a search query is active: the create input + inline
                errors render inside the tree pane, which is hidden during search, so
                triggering them there would be an invisible dead-end. */}
            <IconButton
              label="New file"
              disabled={searchActive}
              className="disabled:pointer-events-none disabled:opacity-40"
              onClick={() => startCreate(rootPath, "file")}
            >
              <FilePlus size={14} />
            </IconButton>
            <IconButton
              label="New folder"
              disabled={searchActive}
              className="disabled:pointer-events-none disabled:opacity-40"
              onClick={() => startCreate(rootPath, "dir")}
            >
              <FolderPlus size={14} />
            </IconButton>
            <AdaptiveMenu
              title="Upload"
              align="right"
              width="w-44"
              trigger={
                // A non-button element: AdaptiveMenu/Dropdown wraps the trigger in
                // its OWN <button>, so an IconButton here would nest <button> in
                // <button> (invalid HTML + a React warning). Mirror IconButton's
                // styling on a span instead.
                <span
                  aria-label="Upload"
                  title="Upload"
                  className={cn(
                    "inline-flex h-7 w-7 items-center justify-center rounded-md text-neutral-400 transition-colors hover:bg-neutral-800 hover:text-neutral-100",
                    TOOL_BUTTON
                  )}
                >
                  <Upload size={14} />
                </span>
              }
            >
              <DropdownItem icon={<FilePlus size={14} />} onClick={() => pickUpload(rootPath, "files")}>
                Upload files…
              </DropdownItem>
              <DropdownItem icon={<FolderPlus size={14} />} onClick={() => pickUpload(rootPath, "folder")}>
                Upload folder…
              </DropdownItem>
            </AdaptiveMenu>
            <IconButton label="Refresh" onClick={() => void loadDir(activeDir)}>
              <RefreshCw size={13} />
            </IconButton>
          </div>

          {upload.status?.progress ? (
            <div className="border-b border-neutral-800 px-3 py-2">
              <UploadProgressBar progress={upload.status.progress} />
            </div>
          ) : upload.status ? (
            <p
              role={upload.status.error ? "alert" : "status"}
              className={cn(
                "border-b border-neutral-800 px-3 py-1 text-[11px] [overflow-wrap:anywhere]",
                upload.status.error ? "text-danger" : "text-neutral-400"
              )}
            >
              {upload.status.text}
            </p>
          ) : null}

          {/* Search / quick-open above the tree. When a query is active it grows to
              fill the pane (its results scroll) and the tree below is hidden. */}
          <div
            className={cn(
              "flex min-h-0 flex-col border-b border-neutral-800",
              searchActive ? "flex-1" : "shrink-0"
            )}
          >
            <SearchPanel
              root={rootPath}
              regexSearch={regexSearch}
              onOpenFile={openFromSearch}
              onActiveChange={onSearchActiveChange}
            />
          </div>

          <div
            className={cn(
              "min-h-0 flex-1 overflow-auto py-1",
              searchActive && "hidden",
              dropTarget === rootPath && "ring-1 ring-inset ring-neutral-600"
            )}
            onContextMenu={(e) => {
              e.preventDefault();
              e.stopPropagation();
              openMenu(e.clientX, e.clientY, rootPath);
            }}
            onDragOver={(e) => {
              if (Array.from(e.dataTransfer.types).includes("Files")) {
                e.preventDefault();
                setDropTarget(rootPath);
              }
            }}
            onDragLeave={(e) => {
              if (e.currentTarget === e.target) {
                setDropTarget(null);
              }
            }}
            onDrop={(e) => {
              e.preventDefault();
              void onDropTo(rootPath, e.dataTransfer);
            }}
          >
            {creating && (
              <div className="px-2 py-1">
                <Input
                  autoFocus
                  // 16px on mobile (text-base) prevents iOS from zooming on focus.
                  className="text-base md:text-sm"
                  placeholder={creating === "dir" ? "folder name" : "file name"}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      const value = e.currentTarget.value.trim();
                      if (value) void submitCreate(value);
                    } else if (e.key === "Escape") {
                      setCreating(null);
                    }
                  }}
                  onBlur={() => setCreating(null)}
                />
                <p className="truncate px-1 pt-1 text-[10px] text-neutral-600" title={activeDir}>
                  in {baseName(activeDir)}/ · Enter to create, Esc to cancel
                </p>
              </div>
            )}
            {error && (
              <p role="alert" className="px-3 py-1 text-xs text-danger [overflow-wrap:anywhere]">
                {error}
              </p>
            )}
            <TreeLevel
              dir={rootPath}
              depth={0}
              indent={split ? INDENT_PX : INDENT_PX_NARROW}
              childrenByPath={childrenByPath}
              expanded={expanded}
              selectedFile={selectedFile}
              activeDir={activeDir}
              dropTarget={dropTarget}
              onToggleDir={toggleDir}
              onSelectFile={selectFromTree}
              onOpenMenu={openMenu}
              onDragTo={setDropTarget}
              onDropTo={(dir, dt) => void onDropTo(dir, dt)}
              renaming={renaming}
              renameError={renameError}
              renameOnDoubleClick={split}
              onStartRename={startRename}
              onSubmitRename={(target, name) => void submitRename(target, name)}
              onCancelRename={cancelRename}
              onRenameEdit={() => setRenameError(null)}
            />
          </div>
        </div>

        {/* Draggable seam between tree and content (side by side only). */}
        <ResizeHandle
          orientation="vertical"
          className={split ? undefined : "hidden"}
          aria-label="Resize file tree"
          // Disabled when stacked (the handle is display:none there but stays
          // mounted) and when there is no project to key the size by.
          disabled={!split || !rootPath}
          getCurrent={() => useAppStore.getState().paneSizesByProject[rootPath]?.fileTree ?? PANE_DEFAULTS.fileTree}
          clamp={(px) => clampPaneWidth(px, rowRef.current)}
          onResize={(px) => setPaneSize(rootPath, "fileTree", px, false)}
          onCommit={(px) => setPaneSize(rootPath, "fileTree", px)}
          onReset={() => resetPaneSize(rootPath, "fileTree")}
        />

        {/* Content pane (full width when stacked and a file is selected) */}
        <div className={cn("min-w-0 flex-1 flex-col", split || selectedFile ? "flex" : "hidden")}>
          {selectedFile ? (
            <LazyBoundary>
              <FilePreview
                path={selectedFile}
                size={selectedSize}
                jumpToLine={pendingLine ?? undefined}
                jumpToColumn={pendingColumn ?? undefined}
                jumpLength={pendingLength ?? undefined}
                jumpNonce={jumpNonce}
                archivePreview={archivePreview}
                onBack={() => setSelectedFile(null)}
              />
            </LazyBoundary>
          ) : (
            <div className="flex flex-1 flex-col items-center justify-center gap-2 px-6 text-center">
              <FolderOpen size={28} strokeWidth={1.5} className="text-neutral-700" aria-hidden />
              <p className="text-sm text-neutral-500">Select a file to view its contents</p>
              <p className="max-w-xs text-xs text-neutral-600">
                Pick one in the tree, search by name or text, or drop files on the tree to upload them.
              </p>
            </div>
          )}
        </div>

        {menu && (
          <ContextMenu
            x={menu.x}
            y={menu.y}
            items={menuItems}
            title={menu.target?.name ?? (baseName(menu.dir) || menu.dir)}
            onClose={() => setMenu(null)}
          />
        )}
        <UploadConflictModal prompt={upload.conflict} />
        <ConfirmDialog
          open={upload.bigFolder !== null}
          danger={false}
          title="Upload a large folder?"
          confirmLabel="Upload"
          message={
            upload.bigFolder
              ? `This will upload ${upload.bigFolder.count.toLocaleString()} files (${Math.round(
                  upload.bigFolder.bytes / (1024 * 1024)
                ).toLocaleString()} MB). Folders like node_modules can be very large.`
              : ""
          }
          onConfirm={upload.confirmBigFolder}
          onCancel={upload.cancelBigFolder}
        />
        <ConfirmDialog
          open={deleting !== null}
          title={deleting?.kind === "dir" ? "Delete folder?" : "Delete file?"}
          confirmLabel="Delete"
          message={
            deleting ? (
              deleting.kind === "dir" ? (
                <>
                  Delete folder <code>{deleting.name}</code> and everything inside it? This can&apos;t be
                  undone.
                </>
              ) : (
                <>
                  Delete <code>{deleting.name}</code>? This can&apos;t be undone.
                </>
              )
            ) : (
              ""
            )
          }
          onConfirm={() => void confirmDelete()}
          onCancel={() => setDeleting(null)}
        />
      </div>
    </FilePaneStackedContext.Provider>
  );
};

interface TreeLevelProps {
  dir: string;
  depth: number;
  /** Pixels of indentation per level. */
  indent: number;
  childrenByPath: Record<string, FsEntry[]>;
  expanded: Set<string>;
  selectedFile: string | null;
  activeDir: string;
  dropTarget: string | null;
  onToggleDir: (path: string) => void;
  onSelectFile: (path: string, size: number) => void;
  onOpenMenu: (x: number, y: number, dir: string, target?: MenuTarget) => void;
  onDragTo: (dir: string | null) => void;
  onDropTo: (dir: string, dt: DataTransfer) => void;
  renaming: MenuTarget | null;
  renameError: string | null;
  onStartRename: (target: MenuTarget) => void;
  onSubmitRename: (target: MenuTarget, newName: string) => void;
  onCancelRename: () => void;
  /** Clears a stale conflict message as soon as the user edits the name. */
  onRenameEdit: () => void;
  /**
   * Whether double-clicking a name starts a rename. Off when stacked: there a
   * double-tap has already opened the file and hidden the tree pane, which
   * would strand an invisible rename input (long-press → Rename covers touch).
   */
  renameOnDoubleClick: boolean;
}

const TreeLevel: React.FC<TreeLevelProps> = (props) => {
  const entries = props.childrenByPath[props.dir];
  const pressTimer = useRef<number | null>(null);
  const pressStart = useRef<{ x: number; y: number } | null>(null);
  const didLongPress = useRef(false);
  const clearPress = () => {
    if (pressTimer.current !== null) {
      window.clearTimeout(pressTimer.current);
      pressTimer.current = null;
    }
  };
  // Lines up a placeholder with the names one level down.
  const placeholderIndent = 8 + props.depth * props.indent + 13 + 6;
  if (!entries) {
    return (
      <p
        className="flex items-center gap-1.5 py-1.5 pr-3 text-xs text-neutral-600"
        style={{ paddingLeft: props.depth === 0 ? 12 : placeholderIndent }}
      >
        <Loader2 size={12} className="shrink-0 animate-spin motion-reduce:animate-none" aria-hidden />
        Loading…
      </p>
    );
  }
  if (entries.length === 0) {
    return props.depth === 0 ? (
      <div className="px-3 py-3 text-xs text-neutral-600">
        <p className="text-neutral-500">Empty directory</p>
        <p className="mt-0.5">Create a file or folder from the toolbar, or drop files here to upload.</p>
      </div>
    ) : (
      <p className="py-1 pr-3 text-xs italic text-neutral-600" style={{ paddingLeft: placeholderIndent }}>
        Empty folder
      </p>
    );
  }

  return (
    <>
      {entries.map((entry) => {
        const isDir = entry.kind === "dir";
        const isOpen = props.expanded.has(entry.path);
        const isActive =
          entry.path === props.selectedFile || (isDir && entry.path === props.activeDir);
        const target: MenuTarget = { path: entry.path, name: entry.name, kind: entry.kind };
        const menuDir = isDir ? entry.path : parentOf(entry.path);
        if (props.renaming?.path === entry.path) {
          return (
            <React.Fragment key={entry.path}>
              <div style={{ paddingLeft: 8 + props.depth * props.indent }} className="flex flex-col gap-1 py-1 pr-2">
                <div className="flex items-center gap-1.5">
                  <span className="w-[13px] shrink-0" />
                  {isDir ? (
                    <Folder size={14} className="shrink-0 text-neutral-500" />
                  ) : (
                    <File size={14} className="shrink-0 text-neutral-600" />
                  )}
                  <RenameInput
                    initial={entry.name}
                    onSubmit={(value) => props.onSubmitRename(entry, value)}
                    onCancel={props.onCancelRename}
                    onEdit={props.onRenameEdit}
                  />
                </div>
                {props.renameError && (
                  <p role="alert" className="pl-[27px] text-[11px] text-danger [overflow-wrap:anywhere]">{props.renameError}</p>
                )}
              </div>
              {isDir && isOpen && <TreeLevel {...props} dir={entry.path} depth={props.depth + 1} />}
            </React.Fragment>
          );
        }
        return (
          <React.Fragment key={entry.path}>
            {/* The row and its actions button sit side by side (a button can't
                hold another). The row tint lives on the wrapper so both share it. */}
            <div
              className={cn(
                "group flex items-center",
                isActive ? "bg-neutral-800 text-neutral-100" : "text-neutral-300 can-hover:hover:bg-neutral-900",
                isDir && props.dropTarget === entry.path && "bg-neutral-800 ring-1 ring-inset ring-neutral-600"
              )}
            >
              <button
                type="button"
                title={entry.name}
                onClick={() => {
                  if (didLongPress.current) {
                    didLongPress.current = false;
                    return;
                  }
                  if (isDir) props.onToggleDir(entry.path);
                  else props.onSelectFile(entry.path, entry.size);
                }}
                onContextMenu={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  props.onOpenMenu(e.clientX, e.clientY, menuDir, target);
                }}
                onTouchStart={(e) => {
                  const { clientX, clientY } = e.touches[0];
                  pressStart.current = { x: clientX, y: clientY };
                  didLongPress.current = false;
                  clearPress();
                  pressTimer.current = window.setTimeout(() => {
                    didLongPress.current = true;
                    props.onOpenMenu(clientX, clientY, menuDir, target);
                  }, LONG_PRESS_MS);
                }}
                onTouchMove={(e) => {
                  const s = pressStart.current;
                  if (!s) return;
                  const t = e.touches[0];
                  if (Math.abs(t.clientX - s.x) > MOVE_SLOP_PX || Math.abs(t.clientY - s.y) > MOVE_SLOP_PX) {
                    clearPress();
                  }
                }}
                onTouchEnd={(e) => {
                  clearPress();
                  if (didLongPress.current) e.preventDefault();
                }}
                onTouchCancel={clearPress}
                onDragOver={(e) => {
                  if (Array.from(e.dataTransfer.types).includes("Files")) {
                    e.preventDefault();
                    e.stopPropagation();
                    props.onDragTo(menuDir);
                  }
                }}
                onDrop={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  props.onDropTo(menuDir, e.dataTransfer);
                }}
                style={{ paddingLeft: 8 + props.depth * props.indent }}
                className={cn(
                  "flex min-w-0 flex-1 select-none items-center gap-1.5 py-1 pr-1 text-left text-sm [-webkit-touch-callout:none] coarse:py-2",
                  "focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500"
                )}
              >
                {isDir ? (
                  <span className="shrink-0 text-neutral-500">
                    <ChevronRight
                      size={13}
                      className={cn("transition-transform duration-150 motion-reduce:transition-none", isOpen && "rotate-90")}
                    />
                  </span>
                ) : (
                  <span className="w-[13px] shrink-0" />
                )}
                {isDir ? (
                  <Folder size={14} className="shrink-0 text-neutral-500" />
                ) : (
                  <File size={14} className="shrink-0 text-neutral-600" />
                )}
                <span
                  className="min-w-0 flex-1 truncate"
                  onDoubleClick={(e) => {
                    if (!props.renameOnDoubleClick) return;
                    // Rename on name double-click; stop it from also toggling the
                    // dir / reselecting the file via the row button.
                    e.preventDefault();
                    e.stopPropagation();
                    props.onStartRename(target);
                  }}
                >
                  {entry.name}
                </span>
              </button>
              {/* The same actions as a right click / long press, as a visible
                  button: always shown where nothing can hover, revealed on hover
                  or focus (or for the selected row) with a mouse. */}
              <button
                type="button"
                aria-label={`Actions for ${entry.name}`}
                title="More actions"
                onClick={(e) => {
                  const r = e.currentTarget.getBoundingClientRect();
                  props.onOpenMenu(r.right, r.bottom + 2, menuDir, target);
                }}
                className={cn(
                  "mr-1 flex h-6 w-6 shrink-0 items-center justify-center rounded text-neutral-500 transition-opacity",
                  "hover:bg-neutral-700/60 hover:text-neutral-100 focus:outline-none focus-visible:opacity-100 focus-visible:ring-1 focus-visible:ring-neutral-500",
                  "coarse:h-10 coarse:w-10 no-hover:opacity-100",
                  isActive ? "opacity-100" : "opacity-0 can-hover:group-hover:opacity-100"
                )}
              >
                <MoreVertical size={14} />
              </button>
            </div>
            {isDir && isOpen && <TreeLevel {...props} dir={entry.path} depth={props.depth + 1} />}
          </React.Fragment>
        );
      })}
    </>
  );
};

/** Inline editor shown in place of a tree row's name while renaming. */
const RenameInput: React.FC<{
  initial: string;
  onSubmit: (value: string) => void;
  onCancel: () => void;
  onEdit: () => void;
}> = ({ initial, onSubmit, onCancel, onEdit }) => {
  const [value, setValue] = useState(initial);
  return (
    <Input
      autoFocus
      value={value}
      // 16px on mobile (text-base) prevents iOS from zooming on focus.
      className="h-6 min-w-0 flex-1 px-1.5 text-base md:text-sm coarse:h-8"
      onFocus={(e) => e.currentTarget.select()}
      onChange={(e) => {
        setValue(e.target.value);
        onEdit();
      }}
      onClick={(e) => e.stopPropagation()}
      onDoubleClick={(e) => e.stopPropagation()}
      // Clicking elsewhere cancels. After a 409 the input keeps focus (Enter
      // doesn't blur), so the conflict flow never hits this.
      onBlur={onCancel}
      onKeyDown={(e) => {
        if (e.key === "Enter") {
          e.preventDefault();
          onSubmit(value);
        } else if (e.key === "Escape") {
          e.preventDefault();
          onCancel();
        }
      }}
    />
  );
};
