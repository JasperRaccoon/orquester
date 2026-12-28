import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  ClipboardCopy,
  Copy,
  Download,
  FilePlus,
  FileText,
  FolderDown,
  FolderPlus,
  FolderUp,
  Pencil,
  PenTool,
  Plus,
  RefreshCw,
  Trash2,
  Upload,
  X
} from "lucide-react";
import { EXCALIDRAW_PLUGIN_ID, type FsEntry } from "@orquester/api";
import { cn } from "../../lib/cn";
import {
  AdaptiveMenu,
  ConfirmDialog,
  ContextMenu,
  DropdownItem,
  DropdownSeparator,
  IconButton,
  Kbd,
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
import { FilePaneContext } from "./FileHeader";
import { FileTree, type MenuTarget } from "./FileTree";
import { useGitMarks } from "./use-git-marks";
import { viewerOf } from "./viewer-of";
import { baseName } from "./viewers/text-viewer";
import { useElementWidth } from "../../hooks/use-element-width";
import { UploadConflictModal } from "./UploadConflictModal";
import { EmptyState } from "../main/EmptyState";

// Directory browsing does not need the editor or any of the file viewers.
const FilePreview = lazyNamed(() => import("./FilePreview"), "FilePreview");

const parentOf = (p: string) => p.slice(0, Math.max(0, p.lastIndexOf("/"))) || p;
const joinPath = (dir: string, name: string) => `${dir.replace(/\/$/, "")}/${name}`;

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

/** Room the row needs for the tree beside a usable file pane (default tree + ~340px). */
const fitsSideBySide = (width: number) => width >= 600;
/** Tree indentation per level; tighter when stacked so deep paths keep their names. */
const INDENT_PX = 14;
const INDENT_PX_NARROW = 12;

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
  // Kept by the open file's header (see `FilePaneContext`).
  const unsavedRef = useRef(false);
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
  const [creating, setCreating] = useState<{ dir: string; kind: "file" | "dir" } | null>(null);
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
  const marks = useGitMarks(rootPath, active);
  // Focuses the search field (the tree's "/" key).
  const searchFieldRef = useRef<HTMLInputElement | null>(null);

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

  const startCreate = (dir: string, kind: "file" | "dir") => {
    setActiveDir(dir);
    setCreating({ dir, kind });
    // The name is typed where the new entry will be, so its folder opens.
    if (dir !== rootPath) {
      setExpanded((prev) => new Set(prev).add(dir));
      if (!childrenByPath[dir]) void loadDir(dir);
    }
  };

  const submitCreate = async (name: string) => {
    if (!creating) return;
    const { dir, kind } = creating;
    setCreating(null);
    setError(null);
    try {
      await api.createFsEntry(joinPath(dir, name), kind);
      await loadDir(dir);
      setExpanded((prev) => new Set(prev).add(dir));
      // Opening it takes the place of the open file, whose unsaved edits would be gone.
      if (kind === "file" && !unsavedRef.current) selectFromTree(joinPath(dir, name), 0);
    } catch (e) {
      const why = e instanceof ApiError ? e.serverMessage : null;
      setError(why ?? `Could not create the ${kind === "dir" ? "folder" : "file"} “${name}”.`);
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
      setError(`Could not delete “${deleting.name}”.`);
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
    // Another kind of file opens in another view, which reads it from disk.
    if (
      unsavedRef.current &&
      selectedFile === target.path &&
      viewerOf(newName, whiteboardsOn).viewer !== viewerOf(target.name, whiteboardsOn).viewer
    ) {
      cancelRename();
      setError(`Save “${target.name}” before renaming it to “${newName}”: its unsaved edits would be lost.`);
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
        setError(`Could not rename “${target.name}”.`);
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
        { label: "New file", icon: <FilePlus size={14} />, onClick: () => startCreate(menu.dir, "file") },
        { label: "New folder", icon: <FolderPlus size={14} />, onClick: () => startCreate(menu.dir, "dir") },
        { label: "Upload files…", icon: <Upload size={14} />, onClick: () => pickUpload(menu.dir, "files") },
        { label: "Upload folder…", icon: <FolderUp size={14} />, onClick: () => pickUpload(menu.dir, "folder") },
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
                label: menu.target.kind === "dir" ? "Download as zip" : "Download",
                icon: menu.target.kind === "dir" ? <FolderDown size={14} /> : <Download size={14} />,
                disabled: menu.target.kind === "dir" && !folderZip,
                onClick: () => void downloadPath(api, menu.target!)
              },
              {
                label: "Copy relative path",
                icon: <Copy size={14} />,
                onClick: () => void copyText(relativeTo(rootPath, menu.target!.path))
              },
              {
                label: "Copy full path",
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

  const uploadNote = upload.status && !upload.status.progress ? upload.status : null;
  const dropName = dropTarget && (relativeTo(rootPath, dropTarget) || baseName(rootPath));

  const paneContext = useMemo(() => ({ stacked: !split, root: rootPath, unsaved: unsavedRef }), [split, rootPath]);

  const treeActions = (
    <>
      <AdaptiveMenu
        title="Add to this project"
        ariaLabel="Add to this project"
        align="right"
        width="w-48"
        trigger={
          // A non-button element: AdaptiveMenu wraps its trigger in its OWN
          // <button>, so an IconButton here would nest one in another. The
          // span carries IconButton's look instead.
          <span
            role="img"
            aria-label="New file, folder or upload"
            title="New file, folder or upload"
            className="inline-flex h-7 w-7 items-center justify-center rounded-md text-neutral-400 transition-colors can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 coarse:h-10 coarse:w-10"
          >
            <Plus size={16} aria-hidden />
          </span>
        }
      >
        {/* Named in the tree, which the results cover while searching. */}
        <DropdownItem icon={<FilePlus size={14} />} disabled={searchActive} onClick={() => startCreate(rootPath, "file")}>
          New file
        </DropdownItem>
        <DropdownItem icon={<FolderPlus size={14} />} disabled={searchActive} onClick={() => startCreate(rootPath, "dir")}>
          New folder
        </DropdownItem>
        <DropdownSeparator />
        <DropdownItem icon={<Upload size={14} />} onClick={() => pickUpload(rootPath, "files")}>
          Upload files…
        </DropdownItem>
        <DropdownItem icon={<FolderUp size={14} />} onClick={() => pickUpload(rootPath, "folder")}>
          Upload folder…
        </DropdownItem>
      </AdaptiveMenu>
      <IconButton label="Refresh" onClick={refreshTree}>
        <RefreshCw size={13} />
      </IconButton>
    </>
  );

  return (
    <FilePaneContext.Provider value={paneContext}>
      <div ref={setRowRef} data-file-browser="" className="flex h-full min-h-0 bg-neutral-950">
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
            "min-h-0 flex-col",
            split ? "flex shrink-0 border-r border-neutral-800/80" : selectedFile ? "hidden" : "flex w-full"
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
          {/* Search / quick-open doubles as the tree's bar. When a query is
              active it grows to fill the pane (its results scroll) and the
              tree below is hidden. */}
          <div className={cn("flex min-h-0 flex-col", searchActive ? "flex-1" : "shrink-0")}>
            <SearchPanel
              root={rootPath}
              regexSearch={regexSearch}
              actions={treeActions}
              inputRef={searchFieldRef}
              onOpenFile={openFromSearch}
              onActiveChange={setSearchActive}
            />
          </div>

          {upload.status?.progress && (
            <div className="mx-2 mb-2 rounded-lg bg-neutral-900 px-3 py-2.5 animate-rise motion-reduce:animate-none">
              <UploadProgressBar progress={upload.status.progress} />
            </div>
          )}
          {uploadNote && (
            <p
              role={uploadNote.error ? "alert" : "status"}
              className={cn("px-4 pb-2 text-xs [overflow-wrap:anywhere]", uploadNote.error ? "text-danger" : "text-neutral-400")}
            >
              {uploadNote.text}
            </p>
          )}
          {error && (
            <div
              role="alert"
              className="mx-2 mb-2 flex items-start gap-2 rounded-lg bg-danger-soft/40 py-1.5 pl-2.5 pr-1.5 text-xs text-danger-300 animate-rise motion-reduce:animate-none"
            >
              <AlertCircle size={13} className="mt-[3px] shrink-0" aria-hidden />
              <span className="min-w-0 flex-1 pt-0.5 [overflow-wrap:anywhere]">{error}</span>
              <IconButton label="Dismiss" className="h-5 w-5 text-current coarse:-my-2 coarse:-mr-1.5" onClick={() => setError(null)}>
                <X size={12} />
              </IconButton>
            </div>
          )}

          <div className={cn("relative min-h-0 flex-1", searchActive && "hidden")}>
            <div
              className="h-full overflow-auto pb-10 pt-1"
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
              <FileTree
                root={rootPath}
                indent={split ? INDENT_PX : INDENT_PX_NARROW}
                childrenByPath={childrenByPath}
                expanded={expanded}
                selectedFile={selectedFile}
                dropTarget={dropTarget}
                marks={marks}
                onToggleDir={toggleDir}
                onSelectFile={selectFromTree}
                onOpenMenu={openMenu}
                onDragTo={setDropTarget}
                onDropTo={(dir, dt) => void onDropTo(dir, dt)}
                creating={creating}
                onSubmitCreate={(name) => void submitCreate(name)}
                onCancelCreate={() => setCreating(null)}
                renaming={renaming}
                renameError={renameError}
                renameOnDoubleClick={split}
                onStartRename={startRename}
                onSubmitRename={(target, name) => void submitRename(target, name)}
                onCancelRename={cancelRename}
                onRenameEdit={() => setRenameError(null)}
                onDelete={setDeleting}
                onSearch={() => searchFieldRef.current?.focus()}
              />
            </div>
            {/* Where the drop lands, said over the tree while files are held above it. */}
            {dropTarget && (
              <>
                {dropTarget === rootPath && (
                  <span aria-hidden className="pointer-events-none absolute inset-1 rounded-lg bg-accent-solid/10 ring-1 ring-inset ring-accent/60" />
                )}
                <p
                  role="status"
                  className="pointer-events-none absolute inset-x-3 bottom-3 flex items-center justify-center gap-1.5 rounded-lg bg-neutral-800 px-3 py-2 text-xs text-neutral-200 shadow-lg animate-rise motion-reduce:animate-none"
                >
                  <Upload size={13} className="shrink-0 text-accent" aria-hidden />
                  <span className="min-w-0 truncate">
                    Drop to upload into <span className="font-medium text-neutral-50">{dropName}</span>
                  </span>
                </p>
              </>
            )}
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
            <EmptyState
              icon={<FileText size={26} strokeWidth={1.5} aria-hidden />}
              title="No file open"
              description="Pick a file in the tree, search by name or text, or drop files on the tree to upload them."
              action={
                <p className="flex items-center gap-1.5 text-xs text-neutral-400 coarse:hidden">
                  <Kbd>/</Kbd> searches from the tree
                </p>
              }
            />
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
          confirmLabel={deleting?.kind === "dir" ? "Delete folder" : "Delete file"}
          message={
            deleting && (
              <>
                <code className="text-neutral-200">{deleting.name}</code>
                {deleting.kind === "dir" ? " and everything inside it" : ""} will be deleted from the project. This can&apos;t be undone.
              </>
            )
          }
          onConfirm={() => void confirmDelete()}
          onCancel={() => setDeleting(null)}
        />
      </div>
    </FilePaneContext.Provider>
  );
};
