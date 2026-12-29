import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Info,
  ListFilter,
  Loader2,
  MoreHorizontal,
  Search,
  Skull,
  SlidersHorizontal,
  X
} from "lucide-react";
import type {
  KillProcessSignal,
  SystemPortsResponse,
  SystemProcessDetailsResponse,
  SystemProcessInfo,
  SystemProcessState,
  SystemProcessesResponse
} from "@orquester/api";
import { useApi } from "../../context/orquester-context";
import { useElementWidth } from "../../hooks/use-element-width";
import { useLongPress } from "../../hooks/use-long-press";
import { useAppStore } from "../../store/app";
import { copyText } from "../../lib/clipboard";
import { cn } from "../../lib/cn";
import {
  AdaptiveMenu,
  Badge,
  Button,
  ConfirmDialog,
  ContextMenu,
  DropdownItem,
  DropdownLabel,
  DropdownSeparator,
  IconButton,
  Input,
  Segmented,
  type ContextMenuItem
} from "../ui";
import { Notice } from "../settings/primitives";
import { ROLE_LABEL } from "./OrquesterCore";
import { ProcessIcon } from "./ProcessIcon";
import { SessionChip } from "./SessionChip";
import { resolveSessionOwner } from "./session-owner";
import {
  PROCESS_COLUMNS,
  ancestorsOf,
  buildRows,
  canStop,
  defaultDirection,
  descendantCount,
  filterProcesses,
  isManaged,
  parseColumns,
  processRowKey,
  processUsers,
  subtreeSummary,
  type ProcessColumn,
  type ProcessGrouping,
  type ProcessScope,
  type ProcessSort,
  type ProcessSortKey,
  type RowMetrics,
  type TableRow
} from "./process-table";
import {
  formatByteRate,
  formatBytes,
  formatCpu,
  formatDuration,
  killErrorCode,
  killErrorMessage,
  processLabel
} from "./system-format";

/** Row key → its place on screen. */
const placesOf = (rows: readonly TableRow[]): ReadonlyMap<string, number> =>
  new Map(rows.map((row, index) => [row.key, index]));

const COLUMNS_KEY = "orquester:host-status-columns";

function loadColumns(): ProcessColumn[] {
  try {
    return parseColumns(typeof localStorage === "undefined" ? null : localStorage.getItem(COLUMNS_KEY));
  } catch {
    return parseColumns(null);
  }
}

function saveColumns(columns: readonly ProcessColumn[]): void {
  try {
    localStorage.setItem(COLUMNS_KEY, JSON.stringify(columns));
  } catch {
    // Storage full or disabled: the choice lasts for this page view only.
  }
}

/** Column widths in rem; the Process column takes what is left, never under its own minimum. */
const COLUMN_META: Record<ProcessColumn, { label: string; rem: number; numeric: boolean }> = {
  status: { label: "Status", rem: 5.5, numeric: false },
  cpu: { label: "CPU", rem: 5, numeric: true },
  memory: { label: "Memory", rem: 5.5, numeric: true },
  disk: { label: "Disk", rem: 5.5, numeric: true },
  pid: { label: "PID", rem: 5, numeric: true },
  threads: { label: "Threads", rem: 4.5, numeric: true },
  user: { label: "User", rem: 6.5, numeric: false },
  uptime: { label: "Uptime", rem: 5, numeric: true }
};

/** The row actions (details toggle + menu); a finger needs the wider one. */
const ACTIONS_REM = 5;

/** A row action: 28px for a mouse, a finger-sized 36×40 on touch (two fit the actions column). */
const ROW_ACTION =
  "relative inline-flex h-7 w-7 items-center justify-center rounded-md text-neutral-500 active:bg-neutral-700 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-10 coarse:w-9";

/** Shown on hover where a pointer can hover; always there on touch. */
const REVEALED =
  "can-hover:opacity-0 can-hover:group-hover:opacity-100 can-hover:group-focus-within:opacity-100 can-hover:group-focus-visible:opacity-100";

/**
 * The Process column's floor: on a phone it stays pinned at the left while the
 * metrics scroll under it, so it may not eat the whole screen; from `sm` up it
 * has room for the name and some of the command line.
 */
const NAME_MIN = "min-w-[calc(var(--tm-cols)+10.5rem)] sm:min-w-[calc(var(--tm-cols)+14rem)]";
const NAME_COL = "w-[10.5rem] sm:w-auto";

/** The pinned Process cell: opaque, so the scrolled metrics pass under it. */
const STICKY_CELL = "sticky left-0 bg-neutral-950";

/**
 * From `sm` up the row actions are pinned at the right edge too, so a table wider than its
 * panel never scrolls them out of reach. (A phone keeps its width for the figures: a tap on
 * the row opens the same actions in its details.)
 */
const STICKY_ACTIONS = "sm:sticky sm:right-0 sm:bg-neutral-950";

/** Words, coloured only when the state itself is news: most rows sleep, and that is fine. */
const STATE_META: Record<SystemProcessState, { label: string; className: string }> = {
  running: { label: "Running", className: "text-neutral-200" },
  sleeping: { label: "Sleeping", className: "text-neutral-500" },
  idle: { label: "Idle", className: "text-neutral-500" },
  "disk-wait": { label: "Disk wait", className: "text-warn" },
  stopped: { label: "Stopped", className: "text-warn" },
  zombie: { label: "Zombie", className: "text-danger" },
  other: { label: "Other", className: "text-neutral-500" }
};

const STATES = Object.keys(STATE_META) as SystemProcessState[];

/** A row's ground: selected, or under the pointer. Repainted over the pinned cells, which are opaque. */
const ROW_SELECTED = "bg-neutral-900";
const ROW_HOVER = "can-hover:group-hover:bg-neutral-900/70 group-focus-visible:bg-neutral-900";

/**
 * Where a per-process share of the machine starts to matter: [warn, danger].
 * One pegged core of a 12-core box is 8% and shows by its bar alone.
 */
const CPU_SCALE = [25, 60] as const;
const MEMORY_SCALE = [20, 40] as const;

/** A figure over a hairline as long as its share of the machine; coloured only once it is a lot. */
const ShareCell: React.FC<{ text: string; percent: number | null; scale: readonly [number, number]; title?: string }> = ({
  text,
  percent,
  scale: [warn, danger],
  title
}) => {
  const level = percent == null ? 0 : percent >= danger ? 2 : percent >= warn ? 1 : 0;
  return (
    <td className="relative px-2 py-1.5 text-right align-middle" title={title}>
      <span
        className={cn(
          "text-xs tabular-nums",
          percent == null ? "text-neutral-600" : level === 2 ? "text-danger" : level === 1 ? "text-warn" : percent < 0.5 ? "text-neutral-500" : "text-neutral-200"
        )}
      >
        {text}
      </span>
      {percent != null && percent >= 3 && (
        <span aria-hidden className="absolute inset-x-2 bottom-1 flex h-0.5 justify-end">
          <span
            className={cn("rounded-full", level === 2 ? "bg-danger" : level === 1 ? "bg-warn" : "bg-neutral-600")}
            style={{ width: `${Math.min(100, percent)}%` }}
          />
        </span>
      )}
    </td>
  );
};

// The state is the instant of the scan; CPU is the average since the previous
// one — a busy process that waits on I/O or a lock reads "Sleeping" at 30% CPU.
const StateText: React.FC<{ state: SystemProcessState | undefined }> = ({ state }) =>
  state ? (
    <span
      title="State at the moment of the scan. CPU is the average since the previous scan, so a busy process can read Sleeping."
      className={cn("text-xs", STATE_META[state].className)}
    >
      {STATE_META[state].label}
    </span>
  ) : (
    <span className="text-xs text-neutral-600">—</span>
  );

const INDENT_PX = 16;

interface RowCallbacks {
  onSelect: (pid: number | null) => void;
  onToggle: (key: string) => void;
  onMenu: (proc: SystemProcessInfo, x: number, y: number) => void;
}

/** Metric cells shared by process rows and name-group rows, in column order. */
function metricCells(
  metrics: RowMetrics,
  columns: readonly ProcessColumn[],
  memoryTotal: number,
  now: number,
  diskTitle?: string
): React.ReactNode[] {
  return columns.map((column) => {
    switch (column) {
      case "status":
        return (
          <td key={column} className="px-2 py-1.5">
            <StateText state={metrics.state} />
          </td>
        );
      case "cpu":
        return <ShareCell key={column} text={formatCpu(metrics.cpuPercent)} percent={metrics.cpuPercent} scale={CPU_SCALE} />;
      case "memory":
        return (
          <ShareCell
            key={column}
            text={formatBytes(metrics.rssBytes)}
            percent={memoryTotal > 0 ? (metrics.rssBytes / memoryTotal) * 100 : null}
            scale={MEMORY_SCALE}
            title={memoryTotal > 0 ? `${((metrics.rssBytes / memoryTotal) * 100).toFixed(1)}% of memory` : undefined}
          />
        );
      case "disk":
        return (
          <td
            key={column}
            title={metrics.diskBps == null ? diskTitle : undefined}
            className={cn("px-2 py-1.5 text-right text-xs tabular-nums", metrics.diskBps ? "text-neutral-200" : "text-neutral-600")}
          >
            {formatByteRate(metrics.diskBps)}
          </td>
        );
      case "pid":
        return (
          <td key={column} className="px-2 py-1.5 text-right text-xs tabular-nums text-neutral-400">
            {metrics.pid}
          </td>
        );
      case "threads":
        return (
          <td key={column} className="px-2 py-1.5 text-right text-xs tabular-nums text-neutral-400">
            {metrics.threads ?? "—"}
          </td>
        );
      case "user":
        return (
          <td key={column} className="truncate px-2 py-1.5 text-xs text-neutral-400" title={metrics.user}>
            {metrics.user ?? "—"}
          </td>
        );
      case "uptime":
        return (
          <td key={column} className="px-2 py-1.5 text-right text-xs tabular-nums text-neutral-400">
            {metrics.startedAt === undefined ? "—" : formatDuration((now - metrics.startedAt) / 1000)}
          </td>
        );
    }
  });
}

const ProcessRow: React.FC<
  RowCallbacks & {
    row: Extract<TableRow, { kind: "process" }>;
    columns: readonly ProcessColumn[];
    memoryTotal: number;
    now: number;
    selected: boolean;
    busy: boolean;
    /** The table folds rows: every row keeps room for the arrow, so names line up. */
    foldable: boolean;
  }
> = ({ row, foldable, columns, memoryTotal, now, selected, busy, onSelect, onToggle, onMenu }) => {
  const { proc } = row;
  // A long press opens the same menu a right click does (touch has no right button).
  const press = useLongPress((point) => onMenu(proc, point.x, point.y));
  return (
    <tr
      data-pid={proc.pid}
      tabIndex={0}
      aria-selected={selected}
      aria-expanded={selected}
      {...press}
      // The selected row is the expanded one: a click opens its details, a
      // second click folds them away.
      onClick={() => onSelect(selected ? null : proc.pid)}
      className={cn(
        "group relative scroll-mt-9 cursor-default border-b border-neutral-800/60 outline-none transition-colors duration-150 last:border-b-0",
        "focus-visible:bg-neutral-900 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
        "coarse:select-none coarse:[-webkit-touch-callout:none]",
        selected ? ROW_SELECTED : "active:bg-neutral-900 can-hover:hover:bg-neutral-900/70"
      )}
    >
      {/* Clipped: in a fixed layout anything wider than the column would paint
          over the Status and CPU cells beside it. Pinned while the metrics scroll. */}
      <td className={cn(STICKY_CELL, "z-[1] overflow-hidden py-1.5 pl-2 pr-2 coarse:py-2.5")}>
        {/* The row's own tint, repainted over the pinned cell's opaque ground. */}
        <span
          aria-hidden
          className={cn(
            "pointer-events-none absolute inset-0 transition-colors duration-150",
            selected ? ROW_SELECTED : ROW_HOVER
          )}
        />
        <div className="relative flex min-w-0 items-center gap-1.5" style={{ paddingLeft: row.depth * INDENT_PX }}>
          {foldable && (
            <button
              type="button"
              tabIndex={-1}
              disabled={row.childCount === 0}
              onClick={(event) => {
                event.stopPropagation();
                onToggle(processRowKey(proc.pid));
              }}
              aria-label={row.expanded ? `Collapse ${proc.name}` : `Expand ${proc.name}`}
              className="flex h-4 w-4 shrink-0 items-center justify-center rounded text-neutral-500 can-hover:hover:text-neutral-200 disabled:invisible coarse:-my-1.5 coarse:h-7 coarse:w-7"
            >
              {row.expanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
            </button>
          )}
          <ProcessIcon proc={proc} />
          {/* The name keeps its width (up to most of the cell); the command line gets what is left. */}
          <span
            className={cn(
              "min-w-[2.5rem] truncate text-xs font-medium sm:max-w-[65%] sm:shrink-0",
              isManaged(proc) ? "text-neutral-50" : "text-neutral-400"
            )}
            title={proc.name}
          >
            {proc.name}
          </span>
          {row.childCount > 0 && !row.expanded && (
            <span className="shrink-0 text-micro tabular-nums text-neutral-500">+{row.childCount}</span>
          )}
          {proc.role && (
            <Badge className="hidden sm:inline-flex">
              {ROLE_LABEL[proc.role]}
            </Badge>
          )}
          <span className="hidden min-w-0 flex-1 truncate font-mono text-micro text-neutral-500 sm:inline" title={proc.cmdline}>
            {proc.cmdline}
          </span>
          {/* The chip gives way before the name does; the expanded row names the session in full. */}
          {proc.sessionId && (
            <span
              className="ml-auto hidden min-w-[1.75rem] max-w-[10rem] shrink sm:flex"
              onClick={(event) => event.stopPropagation()}
            >
              <SessionChip sessionId={proc.sessionId} className="min-w-0 max-w-full" />
            </span>
          )}
        </div>
      </td>
      {metricCells(
        row.metrics,
        columns,
        memoryTotal,
        now,
        isManaged(proc) ? "Not measured yet" : "Only readable for processes owned by the daemon's user"
      )}
      <td className={cn(STICKY_ACTIONS, "z-[1] whitespace-nowrap px-1 py-1 text-right")}>
        <span
          aria-hidden
          className={cn(
            "pointer-events-none absolute inset-0 hidden transition-colors duration-150 sm:block",
            selected ? ROW_SELECTED : ROW_HOVER
          )}
        />
        <button
          type="button"
          tabIndex={-1}
          aria-label={selected ? `Hide details of ${processLabel(proc)}` : `Show details of ${processLabel(proc)}`}
          title={selected ? "Hide details" : "Show details"}
          onClick={(event) => {
            event.stopPropagation();
            onSelect(selected ? null : proc.pid);
          }}
          className={cn(ROW_ACTION, "transition-opacity", !selected && REVEALED)}
        >
          <ChevronDown
            size={13}
            className={cn("transition-transform duration-200 motion-reduce:transition-none", selected && "rotate-180")}
          />
        </button>
        <button
          type="button"
          tabIndex={-1}
          aria-label={`Actions for ${processLabel(proc)}`}
          onClick={(event) => {
            event.stopPropagation();
            const rect = event.currentTarget.getBoundingClientRect();
            onMenu(proc, rect.right - 192, rect.bottom + 4);
          }}
          className={cn(
            ROW_ACTION,
            "transition-opacity",
            !(selected || busy) && REVEALED
          )}
        >
          {busy ? <Loader2 size={13} className="animate-spin motion-reduce:animate-none" /> : <MoreHorizontal size={13} />}
        </button>
      </td>
    </tr>
  );
};

const GroupRow: React.FC<{
  row: Extract<TableRow, { kind: "group" }>;
  columns: readonly ProcessColumn[];
  memoryTotal: number;
  now: number;
  onToggle: (key: string) => void;
}> = ({ row, columns, memoryTotal, now, onToggle }) => (
  <tr
    tabIndex={0}
    aria-expanded={row.expanded}
    onClick={() => onToggle(row.key)}
    onKeyDown={(event) => {
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        onToggle(row.key);
      }
    }}
    className="group cursor-pointer border-b border-neutral-800/60 outline-none transition-colors duration-150 focus-visible:bg-neutral-900 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent active:bg-neutral-900 can-hover:hover:bg-neutral-900/70"
  >
    <td className={cn(STICKY_CELL, "z-[1] overflow-hidden py-1.5 pl-2 pr-2 coarse:py-2.5")}>
      <span
        aria-hidden
        className={cn("pointer-events-none absolute inset-0 transition-colors duration-150", ROW_HOVER)}
      />
      <div className="relative flex min-w-0 items-center gap-1.5">
        <span className="flex h-4 w-4 shrink-0 items-center justify-center text-neutral-500">
          {row.expanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
        </span>
        {/* A group shares a name, so its first member's logo is everyone's — without
            the role icon one Orquester member would lend the whole group. */}
        <ProcessIcon proc={{ ...row.procs[0], role: undefined }} />
        <span className="truncate text-xs font-medium text-neutral-100" title={row.name}>
          {row.name}
        </span>
        <Badge>{row.procs.length}</Badge>
      </div>
    </td>
    {metricCells(row.metrics, columns, memoryTotal, now).map((cell, index) =>
      // A group has many pids; its lowest one would read as the group's own.
      columns[index] === "pid" ? (
        <td key="pid" className="px-2 py-1.5 text-right text-xs tabular-nums text-neutral-500">
          {row.procs.length} PIDs
        </td>
      ) : (
        cell
      )
    )}
    <td className={STICKY_ACTIONS} />
  </tr>
);

const SortHeader: React.FC<{
  column: ProcessSortKey;
  label: string;
  numeric: boolean;
  sort: ProcessSort;
  onSort: (key: ProcessSortKey) => void;
  className?: string;
}> = ({ column, label, numeric, sort, onSort, className }) => {
  const active = sort.key === column;
  return (
    <th
      scope="col"
      aria-sort={active ? (sort.direction === "asc" ? "ascending" : "descending") : undefined}
      className={cn("sticky top-0 z-10 bg-neutral-950 p-0 font-normal", className)}
    >
      <button
        type="button"
        onClick={() => onSort(column)}
        className={cn(
          "flex w-full min-w-0 items-center gap-1 whitespace-nowrap px-2 py-2 text-xs transition-colors coarse:py-3",
          "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
          numeric ? "justify-end" : "justify-start",
          active ? "font-medium text-neutral-100" : "text-neutral-500 can-hover:hover:text-neutral-200"
        )}
      >
        <span className="truncate">{label}</span>
        {active ? (
          sort.direction === "asc" ? (
            <ArrowUp size={11} className="shrink-0" />
          ) : (
            <ArrowDown size={11} className="shrink-0" />
          )
        ) : (
          <ArrowDown size={11} className="shrink-0 opacity-0" />
        )}
      </button>
    </th>
  );
};

const Detail: React.FC<{ label: string; title?: string; children: React.ReactNode }> = ({ label, title, children }) => (
  <div className="min-w-0">
    <dt className="text-xs text-neutral-500">{label}</dt>
    <dd className="truncate text-xs tabular-nums text-neutral-200" title={title}>
      {children}
    </dd>
  </div>
);

const KIND_LABEL: Partial<Record<string, string>> = {
  "agent-chat": "Agent chat",
  agent: "Agent terminal",
  shell: "Terminal"
};

/** A full-width value — a path or the command line — with a copy button. */
const CopyLine: React.FC<{ label: string; value: string | null; placeholder: React.ReactNode }> = ({ label, value, placeholder }) => {
  const [copied, setCopied] = useState(false);
  useEffect(() => setCopied(false), [value]);
  return (
    <div className="min-w-0">
      <div className="text-xs text-neutral-500">{label}</div>
      <div className="mt-0.5 flex items-start gap-2 rounded-md bg-neutral-950 px-2.5 py-1.5">
        {value === null ? (
          <span className="min-w-0 flex-1 text-xs text-neutral-500">{placeholder}</span>
        ) : (
          <code className="min-w-0 flex-1 whitespace-pre-wrap break-all font-mono text-micro leading-relaxed text-neutral-300">
            {value}
          </code>
        )}
        {value !== null && (
          <button
            type="button"
            onClick={() => {
              void copyText(value).then(setCopied);
            }}
            aria-label={`Copy ${label.toLowerCase()}`}
            title={`Copy ${label.toLowerCase()}`}
            className="-my-0.5 flex shrink-0 items-center justify-center rounded p-1 text-neutral-500 hover:bg-neutral-800 hover:text-neutral-200 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:-my-2 coarse:-mr-1.5 coarse:h-10 coarse:w-10 coarse:p-0"
          >
            {copied ? <Check size={12} className="text-ok" /> : <Copy size={12} />}
          </button>
        )}
      </div>
    </div>
  );
};

type DetailsState =
  | { status: "loading" }
  | { status: "ready"; details: SystemProcessDetailsResponse }
  | { status: "error" };

/**
 * The on-demand half of a process' details (exe, cwd, open files, cgroup),
 * fetched once per opened pid. A reply about a different process than the row
 * — the pid was recycled in between — reads as gone.
 */
function useProcessDetails(proc: SystemProcessInfo): DetailsState {
  const api = useApi();
  const [state, setState] = useState<DetailsState>({ status: "loading" });
  useEffect(() => {
    const controller = new AbortController();
    setState({ status: "loading" });
    api.systemProcessDetails(proc.pid, controller.signal).then(
      (details) => {
        const recycled =
          details.startedAt !== null && proc.startedAt !== undefined && Math.abs(details.startedAt - proc.startedAt) > 1000;
        setState({ status: "ready", details: recycled ? { ...details, found: false } : details });
      },
      () => {
        if (!controller.signal.aborted) setState({ status: "error" });
      }
    );
    return () => controller.abort();
  }, [api, proc.pid, proc.startedAt]);
  return state;
}

const MENU_TRIGGER = cn(
  "h-8 shrink-0 items-center gap-1.5 px-2.5 text-ui text-neutral-300 transition-colors coarse:h-10 coarse:px-3",
  "active:bg-neutral-800 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100"
);

const GROUPINGS: ReadonlyArray<{ value: ProcessGrouping; label: string }> = [
  { value: "none", label: "Flat list" },
  { value: "tree", label: "Parent and child tree" },
  { value: "name", label: "Grouped by name" }
];

/** One option of a menu that stays open: ticked when on. */
const Choice: React.FC<{
  checked: boolean;
  onSelect: () => void;
  role?: "menuitemradio" | "menuitemcheckbox";
  children: React.ReactNode;
}> = ({ checked, onSelect, role = "menuitemradio", children }) => (
  <DropdownItem
    keepOpen
    role={role}
    aria-checked={checked}
    icon={<Check size={14} className={cn(!checked && "invisible")} />}
    onClick={onSelect}
  >
    {children}
  </DropdownItem>
);

const CHILDREN_SHOWN = 12;

/**
 * Everything about one process: what it belongs to, where it sits in the
 * tree, its paths, its numbers and what runs under it. Renders inside the
 * table under the expanded row, or as a panel below the table when that row is
 * not on screen (filtered out, or folded inside a group).
 */
const ProcessDetails: React.FC<{
  proc: SystemProcessInfo;
  processes: readonly SystemProcessInfo[];
  daemonPid: number;
  ports: SystemPortsResponse | null;
  now: number;
  busy: boolean;
  /** Inline under its row, which already shows the name, state and PID. */
  inline: boolean;
  /**
   * Inline: the table's visible width. The panel is pinned to it, so a table
   * wider than the screen scrolls its columns, never the details.
   */
  viewportWidth?: number | null;
  onSelect: (pid: number) => void;
  onStop: (proc: SystemProcessInfo, signal?: KillProcessSignal) => void;
  onClose: () => void;
}> = ({ proc, processes, daemonPid, ports, now, busy, inline, viewportWidth, onSelect, onStop, onClose }) => {
  const sessions = useAppStore((s) => s.sessions);
  const workspaces = useAppStore((s) => s.workspaces);
  const projects = useAppStore((s) => s.projects);
  const extra = useProcessDetails(proc);
  const listening = ports?.ports.filter((entry) => entry.pid === proc.pid) ?? [];
  const stoppable = canStop(proc, daemonPid);
  const ancestors = useMemo(() => ancestorsOf(processes, proc.pid), [processes, proc.pid]);
  const subtree = useMemo(() => subtreeSummary(processes, proc.pid), [processes, proc.pid]);
  const owner = proc.sessionId ? resolveSessionOwner(proc.sessionId, sessions, workspaces, projects) : null;
  const details = extra.status === "ready" && extra.details.found ? extra.details : null;
  const unread: React.ReactNode =
    extra.status === "loading"
      ? "Reading…"
      : extra.status === "error"
        ? "This server can't report it yet"
        : !extra.details.found
          ? "The process has exited"
          : "Only the process' owner may see it";

  return (
    <section
      aria-label={`Details for ${processLabel(proc)}`}
      style={inline && viewportWidth ? { width: viewportWidth } : undefined}
      className={cn(
        "min-w-0 animate-fade-in space-y-3 motion-reduce:animate-none",
        inline
          ? "sticky left-0 bg-neutral-900 px-3 pb-4 pt-2 sm:px-4"
          : "rounded-lg bg-neutral-900 px-3 py-3 sm:px-4"
      )}
    >
      <div className="flex flex-wrap items-center gap-2">
        {!inline && (
          <>
            <ProcessIcon proc={proc} size={16} />
            <h4 className="min-w-0 truncate text-sm font-medium text-neutral-100" title={proc.name}>
              {proc.name}
            </h4>
            <span className="text-xs tabular-nums text-neutral-500">PID {proc.pid}</span>
            {proc.role && <Badge>{ROLE_LABEL[proc.role]}</Badge>}
            <StateText state={proc.state} />
          </>
        )}
        {/* A phone's row has no room for the role badge; its details name it instead. */}
        {inline && proc.role && (
          <Badge className="sm:hidden">
            {ROLE_LABEL[proc.role]}
          </Badge>
        )}
        {ancestors.length > 0 && (
          <nav aria-label="Parent processes" className="flex min-w-0 flex-wrap items-center gap-0.5 text-xs text-neutral-500">
            {ancestors.map((ancestor) => (
              <React.Fragment key={ancestor.pid}>
                <button
                  type="button"
                  onClick={() => onSelect(ancestor.pid)}
                  title={ancestor.cmdline}
                  className="rounded px-1 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-200 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:px-1.5 coarse:py-2.5"
                >
                  {ancestor.name} <span className="tabular-nums text-neutral-600">{ancestor.pid}</span>
                </button>
                <ChevronRight size={11} className="shrink-0 text-neutral-700" />
              </React.Fragment>
            ))}
            <span className="px-1 text-neutral-200">
              {proc.name} <span className="tabular-nums text-neutral-500">{proc.pid}</span>
            </span>
          </nav>
        )}
        <div className="ml-auto flex shrink-0 items-center gap-1.5">
          {stoppable && (
            <Button size="sm" variant="outline" className="text-danger can-hover:hover:text-danger" disabled={busy} onClick={() => onStop(proc)}>
              {busy ? <Loader2 size={13} className="animate-spin motion-reduce:animate-none" /> : <X size={13} />}
              Stop process
            </Button>
          )}
          {stoppable && (
            <Button
              size="sm"
              variant="ghost"
              className="text-danger can-hover:hover:text-danger"
              disabled={busy}
              onClick={() => onStop(proc, "SIGKILL")}
              title="SIGKILL: for a process that ignores Stop"
            >
              Force kill
            </Button>
          )}
          <IconButton label="Close details" onClick={onClose}>
            <X size={14} />
          </IconButton>
        </div>
      </div>

      {owner && proc.sessionId && (
        <div className="flex min-w-0 flex-wrap items-center gap-2 text-xs">
          <span className="text-neutral-500">Belongs to</span>
          <SessionChip sessionId={proc.sessionId} className="max-w-full text-micro sm:max-w-[24rem] coarse:py-1.5" />
          <span className="min-w-0 text-neutral-500 [overflow-wrap:anywhere]">
            {KIND_LABEL[owner.kind] ?? owner.kind} in {owner.project.workspace ? `${owner.project.workspace}/` : ""}
            {owner.project.name}
          </span>
        </div>
      )}

      <dl className="grid grid-cols-2 gap-x-4 gap-y-2.5 sm:grid-cols-4 lg:grid-cols-6">
        <Detail label="CPU">{formatCpu(proc.cpuPercent)}</Detail>
        <Detail label="Memory">{formatBytes(proc.rssBytes)}</Detail>
        <Detail label="Disk read">{formatByteRate(proc.diskReadBps)}</Detail>
        <Detail label="Disk write">{formatByteRate(proc.diskWriteBps)}</Detail>
        <Detail label="Threads">{proc.threads ?? "—"}</Detail>
        <Detail label="Open files">{details?.openFiles ?? "—"}</Detail>
        <Detail label="User">{proc.user ?? "—"}</Detail>
        <Detail label="Started" title={proc.startedAt ? new Date(proc.startedAt).toLocaleString() : undefined}>
          {proc.startedAt ? `${formatDuration((now - proc.startedAt) / 1000)} ago` : "—"}
        </Detail>
        <Detail label="Listening on">
          {listening.length > 0 ? listening.map((entry) => `${entry.address}:${entry.port}`).join(", ") : "—"}
        </Detail>
        <Detail label="Started by Orquester">{isManaged(proc) ? "Yes" : "No, view only"}</Detail>
        <Detail label="With subprocesses" title="This process plus everything under it">
          {subtree.descendants > 0
            ? `${formatCpu(subtree.cpuPercent)} · ${formatBytes(subtree.rssBytes)}`
            : "—"}
        </Detail>
        <Detail label="cgroup" title={details?.cgroup ?? undefined}>
          {details?.cgroup ?? "—"}
        </Detail>
      </dl>

      <div className="grid gap-2 lg:grid-cols-2">
        <CopyLine label="Executable" value={details?.exe ?? null} placeholder={unread} />
        <CopyLine label="Working directory" value={details?.cwd ?? null} placeholder={unread} />
      </div>
      <CopyLine label="Command line" value={proc.cmdline} placeholder="—" />

      {subtree.children.length > 0 && (
        <div className="min-w-0">
          <div className="text-xs text-neutral-500">
            Subprocesses · {subtree.children.length} direct
            {subtree.descendants > subtree.children.length ? `, ${subtree.descendants} in all` : ""}
          </div>
          <ul className="mt-1 divide-y divide-neutral-800/80">
            {subtree.children.slice(0, CHILDREN_SHOWN).map((child) => {
              const under = subtreeSummary(processes, child.pid).descendants;
              return (
                <li key={child.pid}>
                  <button
                    type="button"
                    onClick={() => onSelect(child.pid)}
                    title={child.cmdline}
                    className="flex w-full min-w-0 items-center gap-2 rounded-md px-1.5 py-1 text-left transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent active:bg-neutral-800 can-hover:hover:bg-neutral-800/60 coarse:py-2.5"
                  >
                    <ProcessIcon proc={child} />
                    <span className="min-w-[2.5rem] max-w-[65%] shrink-0 truncate text-xs font-medium text-neutral-200">{child.name}</span>
                    {under > 0 && <span className="shrink-0 text-micro tabular-nums text-neutral-500">+{under}</span>}
                    <span className="hidden min-w-0 flex-1 truncate font-mono text-micro text-neutral-500 sm:inline">
                      {child.cmdline}
                    </span>
                    <span className="ml-auto w-12 shrink-0 text-right text-xs tabular-nums text-neutral-300 sm:ml-0 sm:w-14">
                      {formatCpu(child.cpuPercent)}
                    </span>
                    <span className="w-14 shrink-0 text-right text-xs tabular-nums text-neutral-300 sm:w-16">
                      {formatBytes(child.rssBytes)}
                    </span>
                    <span className="hidden w-16 shrink-0 text-right text-xs tabular-nums text-neutral-500 sm:inline">
                      {child.pid}
                    </span>
                  </button>
                </li>
              );
            })}
          </ul>
          {subtree.children.length > CHILDREN_SHOWN && (
            <p className="mt-1 text-xs text-neutral-500">
              and {subtree.children.length - CHILDREN_SHOWN} more. View them all with the parent and child tree.
            </p>
          )}
        </div>
      )}
    </section>
  );
};

/**
 * Settings → Host status' process table: every process on the host, sortable
 * by any column, filterable, flat / as a tree / grouped by name, with a details
 * panel and a guarded Stop for the processes the daemon's user owns. Stop is a
 * SIGTERM of the whole subtree, Force kill a SIGKILL of it; both are always
 * confirmed first.
 */
export const TaskManager: React.FC<{
  snapshot: SystemProcessesResponse;
  ports: SystemPortsResponse | null;
  memoryTotal: number;
  selectedPid: number | null;
  onSelect: (pid: number | null) => void;
  onChanged: () => void;
}> = ({ snapshot, ports, memoryTotal, selectedPid, onSelect, onChanged }) => {
  const api = useApi();
  const [query, setQuery] = useState("");
  const [scope, setScope] = useState<ProcessScope>("all");
  const [user, setUser] = useState<string | null>(null);
  const [state, setState] = useState<SystemProcessState | null>(null);
  const [grouping, setGrouping] = useState<ProcessGrouping>("none");
  const [sort, setSort] = useState<ProcessSort>({ key: "cpu", direction: "desc" });
  const [toggled, setToggled] = useState<ReadonlySet<string>>(() => new Set());
  const [columns, setColumns] = useState<ProcessColumn[]>(loadColumns);
  const [menu, setMenu] = useState<{ proc: SystemProcessInfo; x: number; y: number } | null>(null);
  const [pending, setPending] = useState<{ proc: SystemProcessInfo; signal: KillProcessSignal } | null>(null);
  const [busyPid, setBusyPid] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const bodyRef = useRef<HTMLTableSectionElement>(null);
  // The scroller's width, which a details panel inside a wider-than-screen table is pinned to.
  const [scrollerRef, scrollerWidth] = useElementWidth<HTMLDivElement>();

  const users = useMemo(() => processUsers(snapshot.processes), [snapshot.processes]);
  const visible = useMemo(
    () => filterProcesses(snapshot.processes, { query, scope, user, state }),
    [snapshot.processes, query, scope, user, state]
  );
  // While a mouse is over the rows they keep their places: a figure may change
  // under it, the row about to be clicked (or stopped) may not.
  const [held, setHeld] = useState<ReadonlyMap<string, number> | undefined>();
  const rows = useMemo(() => buildRows(visible, grouping, sort, toggled, held), [visible, grouping, sort, toggled, held]);
  // Rows that appear while the pointer is there (a node or group was opened) are held from then on too.
  useEffect(() => {
    if (held && rows.some((row) => !held.has(row.key))) setHeld(placesOf(rows));
  }, [held, rows]);
  const byPid = useMemo(() => new Map(snapshot.processes.map((proc) => [proc.pid, proc])), [snapshot.processes]);
  const selected = selectedPid === null ? undefined : byPid.get(selectedPid);
  // The selected row expands in place; one that is not on screen (filtered out,
  // folded in a group) shows its details in a panel under the table instead.
  const selectedInline = selected !== undefined && rows.some((row) => row.kind === "process" && row.proc.pid === selected.pid);
  const now = Date.now();
  const filtered = visible.length !== snapshot.processes.length;
  const filters = Number(user !== null) + Number(state !== null);

  // Opening a row brings its details into view, then the row itself, so a tall
  // panel never pushes the row it belongs to out of sight.
  useEffect(() => {
    if (selectedPid === null) return;
    const body = bodyRef.current;
    body?.querySelector<HTMLElement>(`tr[data-details-for="${selectedPid}"]`)?.scrollIntoView({ block: "nearest" });
    body?.querySelector<HTMLElement>(`tr[data-pid="${selectedPid}"]`)?.scrollIntoView({ block: "nearest" });
  }, [selectedPid]);

  const toggle = (key: string) =>
    setToggled((previous) => {
      const next = new Set(previous);
      if (!next.delete(key)) next.add(key);
      return next;
    });

  const changeGrouping = (next: ProcessGrouping) => {
    setGrouping(next);
    setToggled(new Set());
  };

  const sortBy = (key: ProcessSortKey) =>
    setSort((previous) =>
      previous.key === key
        ? { key, direction: previous.direction === "asc" ? "desc" : "asc" }
        : { key, direction: defaultDirection(key) }
    );

  const setColumn = (column: ProcessColumn, on: boolean) => {
    const wanted = new Set(columns);
    if (on) wanted.add(column);
    else wanted.delete(column);
    const next = PROCESS_COLUMNS.filter((candidate) => wanted.has(candidate));
    setColumns(next);
    saveColumns(next);
  };

  const askStop = (proc: SystemProcessInfo, signal: KillProcessSignal = "SIGTERM") => {
    if (canStop(proc, snapshot.daemonPid)) setPending({ proc, signal });
  };

  const confirmStop = async (proc: SystemProcessInfo, signal: KillProcessSignal) => {
    const label = processLabel(proc);
    setPending(null);
    setBusyPid(proc.pid);
    setError(null);
    try {
      const result = await api.killSystemProcess(proc.pid, signal);
      // `killed` counts the signals actually sent; zero means every target had
      // already exited between the snapshot and the signal.
      if (result.killed === 0) {
        setError(`${label} had already exited — nothing was signalled.`);
      } else if (signal === "SIGKILL" && result.signal !== "SIGKILL") {
        // A daemon that predates the choice ignores it and echoes no signal.
        setError(`This server can't force kill yet — ${label} was sent SIGTERM instead.`);
      }
    } catch (err) {
      setError(killErrorMessage(killErrorCode(err), label));
    } finally {
      setBusyPid(null);
      onChanged();
    }
  };

  // Why a row without a role is not a target. Only a daemon that sends
  // `stoppable` offers our user's processes outside the tree.
  const refusalReason = (proc: SystemProcessInfo): string => {
    if (proc.stoppable === undefined) return "Stop — not started by Orquester";
    const daemonUser = snapshot.processes.find((candidate) => candidate.pid === snapshot.daemonPid)?.user;
    return proc.user !== undefined && proc.user !== daemonUser
      ? `Stop — runs as ${proc.user}`
      : "Stop — Orquester runs under it";
  };

  const menuItems = (proc: SystemProcessInfo): ContextMenuItem[] => {
    const stoppable = canStop(proc, snapshot.daemonPid);
    return [
      { label: "Show details", icon: <Info size={13} />, onClick: () => onSelect(proc.pid) },
      { label: "Copy PID", icon: <Copy size={13} />, onClick: () => void copyText(String(proc.pid)) },
      { label: "Copy command line", icon: <Copy size={13} />, onClick: () => void copyText(proc.cmdline) },
      {
        label: stoppable
          ? "Stop process… (SIGTERM)"
          : proc.role
            ? `Stop — ${ROLE_LABEL[proc.role].toLowerCase()} is protected`
            : refusalReason(proc),
        icon: <X size={13} />,
        danger: true,
        disabled: !stoppable,
        onClick: () => askStop(proc)
      },
      // The refusal above already says why; a second greyed row adds nothing.
      ...(stoppable
        ? [
            {
              label: "Force kill… (SIGKILL)",
              icon: <Skull size={13} />,
              danger: true,
              onClick: () => askStop(proc, "SIGKILL")
            }
          ]
        : [])
    ];
  };

  /**
   * Arrow keys walk the rows, Enter opens or folds a row's details,
   * Left/Right fold a tree node, Delete asks to stop and Shift+Delete to
   * force kill.
   */
  const onBodyKeyDown = (event: React.KeyboardEvent<HTMLTableSectionElement>) => {
    const row = (event.target as HTMLElement).closest("tr");
    // Keys typed inside an expanded details panel belong to its own controls.
    if (!row || row.dataset.detailsFor !== undefined) return;
    const pid = Number(row.dataset.pid);
    const proc = Number.isInteger(pid) ? byPid.get(pid) : undefined;
    const rowModel = proc ? rows.find((candidate) => candidate.kind === "process" && candidate.proc.pid === pid) : undefined;
    // The next focusable row, stepping over an expanded details row.
    const step = (from: Element | null, next: (element: Element) => Element | null): HTMLElement | null => {
      let cursor = from ? next(from) : null;
      while (cursor && (cursor as HTMLElement).dataset.detailsFor !== undefined) cursor = next(cursor);
      return cursor as HTMLElement | null;
    };
    switch (event.key) {
      case "ArrowDown":
        event.preventDefault();
        step(row, (element) => element.nextElementSibling)?.focus();
        break;
      case "ArrowUp":
        event.preventDefault();
        step(row, (element) => element.previousElementSibling)?.focus();
        break;
      case "Enter":
        if (proc && event.target === row) {
          event.preventDefault();
          onSelect(proc.pid === selectedPid ? null : proc.pid);
        }
        break;
      case "ArrowRight":
      case "ArrowLeft":
        if (rowModel?.kind === "process" && rowModel.childCount > 0 && rowModel.expanded === (event.key === "ArrowLeft")) {
          event.preventDefault();
          toggle(rowModel.key);
        }
        break;
      case "Delete":
        if (proc) {
          event.preventDefault();
          askStop(proc, event.shiftKey ? "SIGKILL" : "SIGTERM");
        }
        break;
    }
  };

  const shownColumns = PROCESS_COLUMNS.filter((column) => columns.includes(column));
  const fixedRem = shownColumns.reduce((sum, column) => sum + COLUMN_META[column].rem, ACTIONS_REM);
  const clearFilters = () => {
    setQuery("");
    setScope("all");
    setUser(null);
    setState(null);
  };

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center gap-2">
        <label className="relative w-full min-w-0 sm:w-auto sm:min-w-[12rem] sm:flex-1">
          <span className="sr-only">Search processes</span>
          <Search size={14} aria-hidden className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-neutral-500" />
          <Input
            type="search"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder="Search name, command, user or PID"
            className="pl-8"
          />
        </label>
        <Segmented<ProcessScope>
          wrap
          label="Which processes"
          value={scope}
          onChange={setScope}
          options={[
            { value: "all", label: "All" },
            { value: "orquester", label: "Orquester", title: "Only what the daemon runs: sessions, agents and their children" }
          ]}
        />
        {/* Both open as a bottom sheet on a phone. */}
        <AdaptiveMenu
          align="right"
          width="w-52"
          title="Filter processes"
          ariaLabel="Filter processes"
          triggerClassName={cn(MENU_TRIGGER, "max-sm:ml-auto", filters > 0 && "text-neutral-50")}
          trigger={
            <>
              <ListFilter size={14} aria-hidden /> Filter
              {filters > 0 && <Badge tone="accent">{filters}</Badge>}
            </>
          }
        >
          <DropdownLabel>Status</DropdownLabel>
          <Choice checked={state === null} onSelect={() => setState(null)}>
            Any status
          </Choice>
          {STATES.map((value) => (
            <Choice key={value} checked={state === value} onSelect={() => setState(value)}>
              {STATE_META[value].label}
            </Choice>
          ))}
          <DropdownSeparator />
          <DropdownLabel>User</DropdownLabel>
          <Choice checked={user === null} onSelect={() => setUser(null)}>
            Any user
          </Choice>
          {users.map((name) => (
            <Choice key={name} checked={user === name} onSelect={() => setUser(name)}>
              {name}
            </Choice>
          ))}
        </AdaptiveMenu>
        <AdaptiveMenu
          align="right"
          width="w-52"
          title="Table view"
          ariaLabel="Table view"
          triggerClassName={cn(MENU_TRIGGER, grouping !== "none" && "text-neutral-50")}
          trigger={
            <>
              <SlidersHorizontal size={14} aria-hidden /> View
            </>
          }
        >
          <DropdownLabel>Arrange as</DropdownLabel>
          {GROUPINGS.map(({ value, label }) => (
            <Choice key={value} checked={grouping === value} onSelect={() => changeGrouping(value)}>
              {label}
            </Choice>
          ))}
          <DropdownSeparator />
          <DropdownLabel>Columns</DropdownLabel>
          {PROCESS_COLUMNS.map((column) => (
            <Choice
              key={column}
              role="menuitemcheckbox"
              checked={columns.includes(column)}
              onSelect={() => setColumn(column, !columns.includes(column))}
            >
              {COLUMN_META[column].label}
            </Choice>
          ))}
        </AdaptiveMenu>
      </div>

      {error && (
        <Notice
          tone="danger"
          action={
            <Button size="sm" variant="ghost" onClick={() => setError(null)}>
              Dismiss
            </Button>
          }
        >
          {error}
        </Notice>
      )}

      {/* Wider than a phone: the Process column stays pinned while the figures scroll under it. */}
      <div
        ref={scrollerRef}
        className="max-h-[min(36rem,60dvh)] overflow-auto overscroll-x-contain border-y border-neutral-800 short:max-h-[80dvh]"
      >
        <table
          className={cn("w-full table-fixed border-collapse text-left", NAME_MIN)}
          style={{ "--tm-cols": `${fixedRem}rem` } as React.CSSProperties}
        >
          <colgroup>
            <col className={NAME_COL} />
            {shownColumns.map((column) => (
              <col key={column} style={{ width: `${COLUMN_META[column].rem}rem` }} />
            ))}
            <col style={{ width: `${ACTIONS_REM}rem` }} />
          </colgroup>
          <thead>
            <tr className="border-b border-neutral-800">
              <SortHeader
                column="name"
                label="Process"
                numeric={false}
                sort={sort}
                onSort={sortBy}
                className={cn(STICKY_CELL, "left-0 z-20")}
              />
              {shownColumns.map((column) => (
                <SortHeader
                  key={column}
                  column={column}
                  label={COLUMN_META[column].label}
                  numeric={COLUMN_META[column].numeric}
                  sort={sort}
                  onSort={sortBy}
                />
              ))}
              <th className={cn(STICKY_ACTIONS, "sticky top-0 z-20 bg-neutral-950")}>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody
            ref={bodyRef}
            onKeyDown={onBodyKeyDown}
            onPointerEnter={(event) => {
              if (event.pointerType === "mouse") setHeld(placesOf(rows));
            }}
            onPointerLeave={() => setHeld(undefined)}
          >
            {rows.map((row) =>
              row.kind === "group" ? (
                <GroupRow key={row.key} row={row} columns={shownColumns} memoryTotal={memoryTotal} now={now} onToggle={toggle} />
              ) : (
                <React.Fragment key={row.key}>
                  <ProcessRow
                    row={row}
                    foldable={grouping !== "none"}
                    columns={shownColumns}
                    memoryTotal={memoryTotal}
                    now={now}
                    selected={row.proc.pid === selectedPid}
                    busy={row.proc.pid === busyPid}
                    onSelect={onSelect}
                    onToggle={toggle}
                    onMenu={(proc, x, y) => setMenu({ proc, x, y })}
                  />
                  {row.proc.pid === selectedPid && (
                    <tr data-details-for={row.proc.pid} className="border-b border-neutral-800/60">
                      <td colSpan={shownColumns.length + 2} className="p-0">
                        <ProcessDetails
                          proc={row.proc}
                          processes={snapshot.processes}
                          daemonPid={snapshot.daemonPid}
                          ports={ports}
                          now={now}
                          busy={busyPid === row.proc.pid}
                          inline
                          viewportWidth={scrollerWidth}
                          onSelect={onSelect}
                          onStop={askStop}
                          onClose={() => onSelect(null)}
                        />
                      </td>
                    </tr>
                  )}
                </React.Fragment>
              )
            )}
          </tbody>
        </table>
        {rows.length === 0 && (
          // Pinned to the scroller's width, so the message stays centred on screen however wide the table is.
          <p
            className="sticky left-0 px-3 py-8 text-center text-xs text-neutral-500"
            style={scrollerWidth === null ? undefined : { width: scrollerWidth }}
          >
            No process matches these filters.
            <Button size="sm" variant="secondary" className="ml-3" onClick={clearFilters}>
              Clear filters
            </Button>
          </p>
        )}
      </div>

      {/* Sits in the gap below the section: empty most of the time, and it must not move the page. */}
      <p className="-mb-4 flex h-4 justify-between gap-4 text-xs tabular-nums text-neutral-500">
        <span>{filtered ? `${visible.length} of ${snapshot.processes.length} processes` : null}</span>
        <span
          aria-hidden={held === undefined}
          className={cn("truncate transition-opacity duration-200 motion-reduce:transition-none", held === undefined && "opacity-0")}
        >
          Order held while you point at the list
        </span>
      </p>

      {selected && !selectedInline && (
        <ProcessDetails
          proc={selected}
          processes={snapshot.processes}
          daemonPid={snapshot.daemonPid}
          ports={ports}
          now={now}
          busy={busyPid === selected.pid}
          inline={false}
          onSelect={onSelect}
          onStop={askStop}
          onClose={() => onSelect(null)}
        />
      )}

      {menu && <ContextMenu x={menu.x} y={menu.y} items={menuItems(menu.proc)} onClose={() => setMenu(null)} />}

      <ConfirmDialog
        open={pending !== null}
        title={pending?.signal === "SIGKILL" ? "Force kill process" : "Stop process"}
        confirmLabel={pending?.signal === "SIGKILL" ? "Force kill" : "Stop"}
        message={
          pending && (
            <>
              <p>
                {pending.signal} <span className="text-neutral-200">{pending.proc.name}</span> (PID {pending.proc.pid})
                {(() => {
                  const under = descendantCount(snapshot.processes, pending.proc.pid);
                  return under > 0 ? ` and the ${under} process${under === 1 ? "" : "es"} under it` : "";
                })()}
                ?
              </p>
              <p className="mt-2 break-all text-xs text-neutral-500">{pending.proc.cmdline}</p>
              {pending.signal === "SIGKILL" && (
                <p className="mt-2 text-xs text-warn/90">
                  SIGKILL can't be caught: the process gets no chance to save or clean up. Try Stop first.
                </p>
              )}
              {!isManaged(pending.proc) && (
                <p className="mt-2 text-xs text-warn/90">
                  Orquester didn't start this process. Make sure nothing else depends on it.
                </p>
              )}
              {pending.proc.sessionId && (
                <p className="mt-2 text-xs text-warn/90">
                  This process belongs to a session tab. Stopping it ends what that tab is running.
                </p>
              )}
            </>
          )
        }
        onConfirm={() => {
          if (pending) void confirmStop(pending.proc, pending.signal);
        }}
        onCancel={() => setPending(null)}
      />
    </div>
  );
};
