import React, { useEffect, useRef, useState } from "react";
import { ChevronRight, FolderPlus, MoreVertical } from "lucide-react";
import type { FsEntry } from "@orquester/api";
import { cn } from "../../lib/cn";
import { isComposingKey } from "../../lib/ime";
import { FileTypeIcon } from "../../icons/files";
import { StatusMark } from "../git/StatusMark";
import { Input, Skeleton } from "../ui";
import type { GitMarks } from "./use-git-marks";

export type MenuTarget = Pick<FsEntry, "path" | "name" | "kind" | "link">;

const LONG_PRESS_MS = 500;
const MOVE_SLOP_PX = 10;
/** How long a folder takes to unfold; its rows stay mounted that long while it folds. */
const UNFOLD_MS = 200;
/** A row's own inset, before any indentation: the chevron or icon starts here. */
const ROW_PAD = 8;
/** Folders nobody browses for: they stay, a step quieter. */
const QUIET = new Set([".git", "node_modules"]);

const parentOf = (p: string) => p.slice(0, Math.max(0, p.lastIndexOf("/"))) || p;

export interface FileTreeProps {
  root: string;
  /** Pixels of indentation per level. */
  indent: number;
  childrenByPath: Record<string, FsEntry[]>;
  expanded: ReadonlySet<string>;
  selectedFile: string | null;
  dropTarget: string | null;
  marks: GitMarks;
  onToggleDir: (path: string) => void;
  onSelectFile: (path: string, size: number) => void;
  onOpenMenu: (x: number, y: number, dir: string, target?: MenuTarget) => void;
  onDragTo: (dir: string | null) => void;
  onDropTo: (dir: string, dt: DataTransfer) => void;
  /** Where a new file or folder is being named. */
  creating: { dir: string; kind: "file" | "dir" } | null;
  onSubmitCreate: (name: string) => void;
  onCancelCreate: () => void;
  renaming: MenuTarget | null;
  renameError: string | null;
  onStartRename: (target: MenuTarget) => void;
  onSubmitRename: (target: MenuTarget, newName: string) => void;
  onCancelRename: () => void;
  /** Clears a stale conflict message as soon as the user edits the name. */
  onRenameEdit: () => void;
  onDelete: (target: MenuTarget) => void;
  /** "/" in the tree: search instead of walking. */
  onSearch: () => void;
  /**
   * Whether double-clicking a name starts a rename. Off when stacked: there a
   * double-tap has already opened the file and hidden the tree pane, which
   * would strand an invisible rename input (long-press → Rename covers touch).
   */
  renameOnDoubleClick: boolean;
}

interface LevelProps extends FileTreeProps {
  dir: string;
  depth: number;
  /** The one row Tab stops at; the arrows move from there. */
  tabStop: string | null;
}

/**
 * The file tree: a folder unfolds in place under a hairline that follows its
 * contents, names carry their type's icon, and what git sees as changed is
 * marked at the row's end. Arrow keys walk it (right opens, left closes or goes
 * up), F2 renames, Delete asks to delete, "/" searches.
 */
export const FileTree: React.FC<FileTreeProps> = (props) => {
  const { root, childrenByPath, selectedFile, creating } = props;
  const ref = useRef<HTMLDivElement>(null);
  const [focused, setFocused] = useState<string | null>(null);

  // Bring a file opened from elsewhere (a search, a chat) into view; one already visible stays put.
  useEffect(() => {
    if (!selectedFile) return;
    rowsOf(ref.current)
      .find((row) => row.dataset.path === selectedFile)
      ?.scrollIntoView?.({ block: "nearest" });
  }, [selectedFile]);

  const onKeyDown = (event: React.KeyboardEvent) => {
    const row = event.target instanceof HTMLElement ? event.target.closest<HTMLElement>("[data-tree-row]") : null;
    if (!row || event.ctrlKey || event.metaKey || event.altKey) return;
    const rows = rowsOf(ref.current);
    const at = rows.indexOf(row);
    const { path = "", name = "", kind, link } = row.dataset;
    const target: MenuTarget = { path, name, kind: kind === "dir" ? "dir" : "file", ...(link ? { link: true } : {}) };
    const open = row.getAttribute("aria-expanded") === "true";
    const go = (to: HTMLElement | undefined) => to?.focus();
    const act: Record<string, () => void> = {
      ArrowDown: () => go(rows[at + 1]),
      ArrowUp: () => go(rows[at - 1]),
      Home: () => go(rows[0]),
      End: () => go(rows[rows.length - 1]),
      ArrowRight: () => (kind !== "dir" ? undefined : open ? go(rows[at + 1]) : props.onToggleDir(path)),
      ArrowLeft: () => (open ? props.onToggleDir(path) : go(rows.find((r) => r.dataset.path === parentOf(path)))),
      F2: () => props.onStartRename(target),
      Delete: () => props.onDelete(target),
      "/": props.onSearch
    };
    if (!Object.prototype.hasOwnProperty.call(act, event.key)) return;
    event.preventDefault();
    act[event.key]!();
  };

  const entries = childrenByPath[root];
  const visible = (path: string | null) =>
    path !== null && Object.values(childrenByPath).some((list) => list.some((e) => e.path === path)) && isShown(path, props);
  const tabStop = [focused, selectedFile].find(visible) ?? entries?.[0]?.path ?? null;

  return (
    <div
      ref={ref}
      onKeyDown={onKeyDown}
      onFocus={(event) => {
        const row = event.target.closest<HTMLElement>("[data-tree-row]");
        if (row?.dataset.path) setFocused(row.dataset.path);
      }}
    >
      {entries?.length === 0 && creating?.dir !== root ? (
        <div className="px-4 py-3 text-ui">
          <p className="text-neutral-200">This folder is empty</p>
          <p className="mt-0.5 text-xs text-neutral-400">Create a file with +, or drop files here to upload them.</p>
        </div>
      ) : (
        <Level {...props} dir={root} depth={0} tabStop={tabStop} />
      )}
    </div>
  );
};

const rowsOf = (host: HTMLElement | null) => (host ? [...host.querySelectorAll<HTMLElement>("[data-tree-row]")] : []);

/** Whether every folder above `path` is open. */
function isShown(path: string, { root, expanded }: FileTreeProps): boolean {
  for (let dir = parentOf(path); dir.length > root.replace(/\/$/, "").length; dir = parentOf(dir)) {
    if (!expanded.has(dir)) return false;
  }
  return true;
}

const Level: React.FC<LevelProps> = (props) => {
  const { dir, depth, indent, creating } = props;
  const entries = props.childrenByPath[dir];
  // Lines a placeholder up with the icons of the rows it stands for.
  const inset = { paddingLeft: ROW_PAD + depth * indent };
  return (
    <>
      {creating?.dir === dir && (
        <CreateRow kind={creating.kind} inset={inset} onSubmit={props.onSubmitCreate} onCancel={props.onCancelCreate} />
      )}
      {!entries ? (
        <div
          role="status"
          aria-label="Loading"
          className="mx-1.5 space-y-3 py-2 pr-6 animate-fade-in [animation-delay:200ms] motion-reduce:animate-none"
          style={inset}
        >
          <Skeleton className="h-2.5 w-3/5" />
          <Skeleton className="h-2.5 w-2/5" />
        </div>
      ) : (
        <>
          {entries.length === 0 && creating?.dir !== dir && (
            <p className="mx-1.5 flex h-7 items-center pr-3 text-xs text-neutral-500 coarse:h-10" style={inset}>
              <span className="pl-1">Empty folder</span>
            </p>
          )}
          {entries.map((entry) => (
            <React.Fragment key={entry.path}>
              {props.renaming?.path === entry.path ? (
                <RenameRow entry={entry} inset={inset} {...props} />
              ) : (
                <Row {...props} entry={entry} />
              )}
              {entry.kind === "dir" && <Unfold {...props} dir={entry.path} depth={depth + 1} />}
            </React.Fragment>
          ))}
        </>
      )}
    </>
  );
};

/** A folder's contents, opening under it and closing back into it. */
const Unfold: React.FC<LevelProps> = (props) => {
  const open = props.expanded.has(props.dir);
  const [mounted, setMounted] = useState(open);
  // A level first shown already open (a revealed file's folders) is simply there.
  const [spread, setSpread] = useState(open);
  if (open && !mounted) setMounted(true);
  useEffect(() => {
    if (open) {
      const frame = window.requestAnimationFrame?.(() => setSpread(true));
      return () => {
        if (frame !== undefined) window.cancelAnimationFrame(frame);
      };
    }
    setSpread(false);
    const timer = window.setTimeout(() => setMounted(false), UNFOLD_MS);
    return () => window.clearTimeout(timer);
  }, [open]);
  if (!mounted) return null;
  return (
    <div
      className={cn(
        "grid transition-[grid-template-rows,opacity] duration-200 ease-out-expo motion-reduce:transition-none",
        open && spread ? "grid-rows-[1fr] opacity-100" : "grid-rows-[0fr] opacity-0"
      )}
      {...(open ? {} : { inert: "" })}
    >
      <div className="relative min-h-0 overflow-hidden">
        <span
          aria-hidden
          className="pointer-events-none absolute inset-y-0 w-px bg-neutral-800"
          // The middle of the parent's chevron: its row's margin and padding, then half the glyph.
          style={{ left: 6 + ROW_PAD + (props.depth - 1) * props.indent + 7.5 }}
        />
        <Level {...props} />
      </div>
    </div>
  );
};

const Row: React.FC<LevelProps & { entry: FsEntry }> = ({ entry, ...props }) => {
  const pressTimer = useRef<number | null>(null);
  const pressStart = useRef<{ x: number; y: number } | null>(null);
  const didLongPress = useRef(false);
  const clearPress = () => {
    if (pressTimer.current !== null) window.clearTimeout(pressTimer.current);
    pressTimer.current = null;
  };

  const isDir = entry.kind === "dir";
  const isOpen = isDir && props.expanded.has(entry.path);
  const isSelected = entry.path === props.selectedFile;
  const target: MenuTarget = { path: entry.path, name: entry.name, kind: entry.kind, link: entry.link };
  const menuDir = isDir ? entry.path : parentOf(entry.path);
  const status = props.marks.status.get(entry.path);
  const inside = isDir && !isOpen ? props.marks.inside.get(entry.path) : undefined;
  const tabIndex = entry.path === props.tabStop ? 0 : -1;

  return (
    // The row and its actions button sit side by side (a button can't hold
    // another). The row tint lives on the wrapper so both share it.
    <div
      className={cn(
        "group mx-1.5 flex h-7 items-center rounded-md transition-colors duration-100 coarse:h-10",
        isSelected ? "bg-neutral-800 text-neutral-50" : "text-neutral-300 can-hover:hover:bg-neutral-900 can-hover:hover:text-neutral-100",
        isDir && props.dropTarget === entry.path && "bg-accent-solid/15 text-neutral-50 ring-1 ring-inset ring-accent/60"
      )}
    >
      <button
        type="button"
        data-tree-row=""
        data-path={entry.path}
        data-name={entry.name}
        data-kind={entry.kind}
        data-link={entry.link}
        tabIndex={tabIndex}
        title={entry.name}
        aria-expanded={isDir ? isOpen : undefined}
        aria-current={isSelected || undefined}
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
          const { clientX, clientY } = e.touches[0]!;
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
          const t = e.touches[0]!;
          if (Math.abs(t.clientX - s.x) > MOVE_SLOP_PX || Math.abs(t.clientY - s.y) > MOVE_SLOP_PX) clearPress();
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
        style={{ paddingLeft: ROW_PAD + props.depth * props.indent }}
        className={cn(
          "flex h-full min-w-0 flex-1 select-none items-center gap-1.5 rounded-md pr-1 text-left text-ui [-webkit-touch-callout:none]",
          "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent"
        )}
      >
        {isDir ? (
          <ChevronRight
            size={15}
            aria-hidden
            className={cn(
              "shrink-0 text-neutral-500 transition-transform duration-200 ease-out-expo motion-reduce:transition-none",
              isOpen && "rotate-90"
            )}
          />
        ) : (
          <FileTypeIcon name={entry.name} size={15} className="shrink-0" />
        )}
        <span
          className={cn(
            "min-w-0 flex-1 truncate",
            isDir && "font-medium",
            QUIET.has(entry.name) && "font-normal text-neutral-500",
            status === "deleted" && "line-through"
          )}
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
      {status ? (
        <StatusMark status={status} size={13} className="mr-1.5 opacity-80" />
      ) : (
        inside !== undefined && (
          <span className="mr-2 shrink-0 text-micro tabular-nums text-neutral-500" title={`${inside} changed ${inside === 1 ? "file" : "files"} inside`}>
            {inside}
          </span>
        )
      )}
      {/* The same actions as a right click / long press, as a visible button:
          always there where nothing can hover, on hover, focus or for the
          selected row with a mouse. */}
      <button
        type="button"
        aria-label={`Actions for ${entry.name}`}
        title="More actions"
        tabIndex={tabIndex}
        onClick={(e) => {
          const r = e.currentTarget.getBoundingClientRect();
          props.onOpenMenu(r.right, r.bottom + 2, menuDir, target);
        }}
        className={cn(
          "mr-0.5 h-6 w-6 shrink-0 items-center justify-center rounded text-neutral-400 transition-colors coarse:h-10 coarse:w-9",
          "can-hover:hover:bg-neutral-700/70 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
          isSelected ? "flex" : "flex can-hover:hidden can-hover:group-focus-within:flex can-hover:group-hover:flex"
        )}
      >
        <MoreVertical size={14} aria-hidden />
      </button>
    </div>
  );
};

/** The icon column of a row being named, so the field sits where the name will. */
const NameField: React.FC<{
  icon: React.ReactNode;
  inset: React.CSSProperties;
  error?: string | null;
  children: React.ReactNode;
}> = ({ icon, inset, error, children }) => (
  <div className="mx-1.5 py-0.5 pr-1" style={inset}>
    <div className="flex items-center gap-1.5">
      <span className="flex w-[15px] shrink-0 justify-center text-neutral-500">{icon}</span>
      {children}
    </div>
    {error && (
      <p role="alert" className="pl-[21px] pt-1 text-xs text-danger [overflow-wrap:anywhere]">
        {error}
      </p>
    )}
  </div>
);

/** 16px on a phone (`max-sm:text-base` in Input): iOS zooms into smaller fields. */
const FIELD = "h-7 min-w-0 flex-1 px-2 coarse:h-9";

const CreateRow: React.FC<{
  kind: "file" | "dir";
  inset: React.CSSProperties;
  onSubmit: (name: string) => void;
  onCancel: () => void;
}> = ({ kind, inset, onSubmit, onCancel }) => {
  const [name, setName] = useState("");
  return (
    <NameField inset={inset} icon={kind === "dir" ? <FolderPlus size={14} /> : <FileTypeIcon name={name || "file"} size={15} />}>
      <Input
        autoFocus
        value={name}
        onChange={(e) => setName(e.target.value)}
        className={FIELD}
        aria-label={kind === "dir" ? "New folder name" : "New file name"}
        placeholder={kind === "dir" ? "New folder" : "New file"}
        autoCorrect="off"
        autoCapitalize="off"
        spellCheck={false}
        onKeyDown={(e) => {
          if (isComposingKey(e)) return;
          if (e.key === "Enter" && name.trim()) onSubmit(name.trim());
          else if (e.key === "Escape") onCancel();
        }}
        onBlur={onCancel}
      />
    </NameField>
  );
};

const RenameRow: React.FC<LevelProps & { entry: FsEntry; inset: React.CSSProperties }> = ({ entry, inset, ...props }) => {
  const [value, setValue] = useState(entry.name);
  return (
    <NameField
      inset={inset}
      error={props.renameError}
      icon={entry.kind === "dir" ? <ChevronRight size={15} /> : <FileTypeIcon name={value} size={15} />}
    >
      <Input
        autoFocus
        value={value}
        aria-label={`New name for ${entry.name}`}
        aria-invalid={props.renameError ? true : undefined}
        className={FIELD}
        // The name without its extension: what a rename usually changes.
        onFocus={(e) => {
          const dot = entry.kind === "file" ? entry.name.lastIndexOf(".") : -1;
          e.currentTarget.setSelectionRange(0, dot > 0 ? dot : entry.name.length);
        }}
        onChange={(e) => {
          setValue(e.target.value);
          props.onRenameEdit();
        }}
        // Clicking elsewhere cancels. After a 409 the input keeps focus (Enter
        // doesn't blur), so the conflict flow never hits this.
        onBlur={props.onCancelRename}
        onKeyDown={(e) => {
          if (isComposingKey(e)) return;
          if (e.key === "Enter") {
            e.preventDefault();
            props.onSubmitRename(entry, value);
          } else if (e.key === "Escape") {
            e.preventDefault();
            props.onCancelRename();
          }
        }}
      />
    </NameField>
  );
};
