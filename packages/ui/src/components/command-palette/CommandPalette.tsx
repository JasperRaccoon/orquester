import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Box, MessageSquareText, Search, X } from "lucide-react";
import { useBackClose } from "../../hooks/use-back-close";
import { useViewportHeight } from "../../hooks/use-viewport-height";
import { useOpenLayer } from "../../hooks/use-open-layer";
import { cn } from "../../lib/cn";
import { Button, Glide, Kbd, SkeletonRows } from "../ui";
import { LimitedMarker } from "../ui/limited-marker";
import { leave } from "../ui/leave";
import { SessionStatusDot } from "../ui/session-status-dot";
import { shortcutKeys } from "../agent-chat/primitives/shortcut";
import { cachedProjectIndex, refreshProjectIndex, type ProjectIndex } from "../../lib/project-index";
import { jumpToProject } from "../../lib/session-nav";
import { useApi } from "../../context/orquester-context";
import { useAppStore } from "../../store/app";
import { RegistryIcon } from "../../icons";
import type { ProjectSummary, SessionSummary } from "../../types";
import {
  CONVERSATION_SEARCH_DEBOUNCE_MS,
  CONVERSATION_SEARCH_LIMIT,
  conversationSearchFailure,
  conversationSearchNotice,
  conversationSearchQuery,
  paletteInputChange,
  shownSearchResponse,
  type ConversationSearchState,
  type PaletteMode,
  type SearchNotice
} from "./conversation-search";
import {
  ConversationSearchChip,
  ConversationSearchResults,
  type ConversationSearchRow
} from "./ConversationSearchResults";
import { revealConversationTurn } from "./reveal-turn";
import { createRecencySnapshot, matchRanges, paletteResults, sessionRecency } from "./command-palette.logic";

/** One selectable row: an open session tab, or a project to jump into. */
interface SessionRow {
  key: string;
  kind: "session";
  session: SessionSummary;
  project: ProjectSummary;
}
interface ProjectRow {
  key: string;
  kind: "project";
  project: ProjectSummary;
}
type PaletteItem = SessionRow | ProjectRow;

/** Stable empty map for "the index hasn't resolved yet" — a fresh one would re-memo every render. */
const EMPTY_PROJECTS: ReadonlyMap<string, ProjectSummary> = new Map();

const IDLE_SEARCH: ConversationSearchState = { status: "idle" };
const NO_SEARCH_ROWS: ConversationSearchRow[] = [];
/** Search hits wait for the project index like every other row: the archived curtain. */
const INDEX_LOADING_NOTICE: SearchNotice = { kind: "loading", text: "Loading…" };

/**
 * Mounted palettes, so a shortcut or a button can drive the open state from
 * outside React without routing it through the store hub. Both openers report
 * whether a palette actually took the request, which is what lets the global
 * shortcut leave the key alone when it didn't.
 */
interface PaletteController {
  open: () => boolean;
  toggle: () => boolean;
  isOpen: () => boolean;
}
const controllers = new Set<PaletteController>();

/** Whether a palette is currently up — other global shortcuts stand down while it is. */
export function isCommandPaletteOpen(): boolean {
  for (const controller of controllers) {
    if (controller.isOpen()) {
      return true;
    }
  }
  return false;
}

/** Open the palette (no-op when it is open, or when opening is not allowed). */
export function openCommandPalette(): boolean {
  for (const controller of controllers) {
    if (controller.open()) {
      return true;
    }
  }
  return false;
}

/** Open/close the palette — the `Ctrl/Cmd+K` behaviour. */
export function toggleCommandPalette(): boolean {
  for (const controller of controllers) {
    if (controller.toggle()) {
      return true;
    }
  }
  return false;
}

/** `text` with each query word emphasised where it matched (`matchRanges`). */
const Highlighted: React.FC<{ text: string; query: string }> = ({ text, query }) => {
  const ranges = query ? matchRanges(text, query) : [];
  if (ranges.length === 0) {
    return <>{text}</>;
  }
  const parts: React.ReactNode[] = [];
  let at = 0;
  for (const [start, end] of ranges) {
    if (start > at) parts.push(text.slice(at, start));
    parts.push(
      <span key={start} className="font-semibold text-neutral-50">
        {text.slice(start, end)}
      </span>
    );
    at = end;
  }
  if (at < text.length) parts.push(text.slice(at));
  return <>{parts}</>;
};

/**
 * Global "go to" palette (`Ctrl/Cmd+K`, or the topbar button on mobile): open
 * session tabs first, then projects. Empty query lists every open session plus
 * the projects that have one (the "active" set), most recent first; typing
 * searches session titles, project names and workspace names across every
 * workspace, best match first (`command-palette.logic.ts`).
 *
 * Every row — session rows included — comes out of the shared project index, so
 * nothing is ever listed before the daemon has confirmed its project is an
 * unarchived project of an unarchived workspace. Resolving sessions from the
 * store instead would show them one frame earlier and then retract the archived
 * ones, which is exactly the curtain leak this is here to avoid; the index is
 * cached across opens, so in practice only the very first open waits.
 *
 * **"Search conversations"** (design 2026-09-23 §C "Search") is a second mode
 * over the same input — entered by typing `?` first or by the chip beside the
 * input, left by the chip or by Backspace on an empty query. It searches the
 * text of every open chat on the host (debounced), lists one row per hit, and
 * a pick opens the tab and reveals the hit's turn, paging older history in if
 * it has to. Hits obey the same curtain: a hit whose tab or project this
 * client may not show is never listed.
 */
export const CommandPalette: React.FC = () => {
  const api = useApi();
  const sessions = useAppStore((s) => s.sessions);
  const threadVisits = useAppStore((s) => s.threadVisits);
  const recentProjects = useAppStore((s) => s.recentProjects);

  const [open, setOpen] = useState(false);
  // An open layer like any other (`useOpenLayer`); `isCommandPaletteOpen`
  // answers the same question from `openRef`, a commit sooner.
  useOpenLayer(open);
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState<ProjectIndex | null>(null);
  const [highlight, setHighlight] = useState(0);
  const [mode, setMode] = useState<PaletteMode>("go");
  const [search, setSearch] = useState<ConversationSearchState>(IDLE_SEARCH);
  /** Bumped by "Try again": re-runs the same query after a failed request. */
  const [searchAttempt, setSearchAttempt] = useState(0);

  const inputRef = useRef<HTMLInputElement>(null);
  const highlightedRef = useRef<HTMLButtonElement>(null);
  const layerRef = useRef<HTMLDivElement | null>(null);
  // `open` for the always-mounted controller, which must not re-bind per state.
  const openRef = useRef(false);
  // Where focus came from, so Esc/backdrop hands it back (and a jump that left
  // the visible tab unchanged, which mounts nothing new to claim focus).
  const restoreFocusRef = useRef<HTMLElement | null>(null);
  // Scrolling the highlighted row into view is a keyboard affordance; doing it
  // for a hover would fight the pointer that caused it.
  const navSourceRef = useRef<"keyboard" | "pointer">("keyboard");
  // Recency as of this opening: live turn activity must not reorder the rows
  // under the highlight. Replaced on every open.
  const recencyRef = useRef(createRecencySnapshot());

  /** The layer coming and going: it fades out as a picture of itself, so a pick acts at once. */
  const attachLayer = useCallback((node: HTMLDivElement | null) => {
    if (!node) leave(layerRef.current, 100, [[layerRef.current, { opacity: 0 }]]);
    layerRef.current = node;
  }, []);

  const close = useCallback((restoreFocus: boolean) => {
    openRef.current = false;
    setOpen(false);
    const previous = restoreFocusRef.current;
    restoreFocusRef.current = null;
    if (restoreFocus && previous?.isConnected) {
      previous.focus();
    }
  }, []);

  const requestOpen = useCallback(() => {
    if (openRef.current) {
      return true;
    }
    const state = useAppStore.getState();
    // Nothing to jump to before the daemon answers; and a blocking modal owns
    // both the screen and the Escape key while it is up.
    if (
      state.connectionStatus !== "connected" ||
      state.authPrompt ||
      state.settingsOpen ||
      state.pendingCloseTabId
    ) {
      return false;
    }
    restoreFocusRef.current = document.activeElement as HTMLElement | null;
    recencyRef.current = createRecencySnapshot();
    openRef.current = true;
    setOpen(true);
    return true;
  }, []);

  // The open shortcut itself lives in GlobalShortcutListener (one listener, one
  // bail zone); this only publishes the handle it calls.
  useEffect(() => {
    const controller: PaletteController = {
      open: requestOpen,
      isOpen: () => openRef.current,
      toggle: () => {
        if (openRef.current) {
          close(true);
          return true;
        }
        return requestOpen();
      }
    };
    controllers.add(controller);
    return () => {
      controllers.delete(controller);
    };
  }, [requestOpen, close]);

  // The phone's Back closes it too, without handing focus back: on a phone
  // that would raise the keyboard over a composer the user just left.
  useBackClose(open, () => close(false));

  // Escape closes. Capture phase + stopPropagation: modals underneath listen
  // for Escape on `document` too, and one press must close only the top layer.
  useEffect(() => {
    if (!open) {
      return;
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      close(true);
    };
    document.addEventListener("keydown", onKey, true);
    return () => document.removeEventListener("keydown", onKey, true);
  }, [open, close]);

  // Fresh index on every open, seeded from the last published one so a reopen
  // is instant. The workspace list is read imperatively so a background refresh
  // of it can't re-run this and wipe what the user typed; the AbortController
  // drops the in-flight listings when the palette closes first.
  useEffect(() => {
    if (!open) {
      return;
    }
    setQuery("");
    setHighlight(0);
    setMode("go");
    setSearch(IDLE_SEARCH);
    setIndex(cachedProjectIndex());
    let cancelled = false;
    const controller = new AbortController();
    void refreshProjectIndex(api, useAppStore.getState().workspaces, controller.signal).then(
      (fresh) => {
        if (!cancelled) {
          setIndex(fresh);
        }
      }
    );
    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [open, api]);

  // Focus the input once the portal is in the document (autoFocus alone loses
  // races with the portal mount on some engines).
  useEffect(() => {
    if (!open) {
      return;
    }
    const frame = requestAnimationFrame(() => inputRef.current?.focus());
    return () => cancelAnimationFrame(frame);
  }, [open]);

  /**
   * Openable projects by path. The index already folds in both halves of the
   * archived curtain (the project's own flag and its workspace's), so
   * membership is the only check any row needs.
   */
  const projectsByPath = index?.visible ?? EMPTY_PROJECTS;

  const sessionRows = useMemo(() => {
    const rows: SessionRow[] = [];
    for (const session of sessions) {
      const project = projectsByPath.get(session.projectPath);
      if (!project) {
        continue;
      }
      rows.push({ key: `session:${session.id}`, kind: "session", session, project });
    }
    // Same order the tab strip uses, grouped by project: the order ties fall back to.
    return rows.sort(
      (a, b) =>
        a.project.path.localeCompare(b.project.path) ||
        a.session.order - b.session.order ||
        a.session.createdAt.localeCompare(b.session.createdAt)
    );
  }, [sessions, projectsByPath]);

  const sessionRowById = useMemo(() => new Map(sessionRows.map((row) => [row.session.id, row])), [sessionRows]);

  const results = useMemo(() => {
    const projects = [...projectsByPath.values()].sort(
      (a, b) => a.workspace.localeCompare(b.workspace) || a.name.localeCompare(b.name)
    );
    const interactedAt = new Map(recentProjects.map((recent) => [recent.path, Date.parse(recent.lastInteractedAt) || 0]));
    const recency = recencyRef.current;
    const ranked = paletteResults({
      query,
      sessions: sessionRows,
      projects,
      sessionRecency: (session) =>
        recency.get(`session:${session.id}`, () => sessionRecency(session, threadVisits[session.id])),
      projectRecency: (project) => recency.get(`project:${project.path}`, () => interactedAt.get(project.path) ?? 0)
    });
    return {
      sessions: ranked.sessions.map((row) => sessionRowById.get(row.session.id)!),
      projects: ranked.projects.map<ProjectRow>((project) => ({ key: `project:${project.path}`, kind: "project", project })),
      projectsLabel: ranked.projectsLabel,
      projectsFirst: ranked.projectsFirst
    };
    // `open` is a dependency because a reopening brings a fresh recency snapshot.
  }, [open, query, projectsByPath, sessionRows, sessionRowById, threadVisits, recentProjects]);

  // Keyboard order is display order: the group with the best match leads.
  const flat = useMemo<PaletteItem[]>(
    () =>
      results.projectsFirst
        ? [...results.projects, ...results.sessions]
        : [...results.sessions, ...results.projects],
    [results]
  );

  // --- "Search conversations" ------------------------------------------------

  /** What is sent: "" while there is nothing to search (or not in the mode). */
  const searchText = mode === "search" ? conversationSearchQuery(query) : "";

  // One request per pause in typing. The previous answer stays on screen while
  // the next one runs; an answer that lands after the query moved on (or the
  // palette closed) is aborted and never shown.
  useEffect(() => {
    if (!open || mode !== "search") {
      return;
    }
    if (searchText === "") {
      setSearch(IDLE_SEARCH);
      return;
    }
    setSearch((current) => ({
      status: "loading",
      query: searchText,
      previous: shownSearchResponse(current)
    }));
    const controller = new AbortController();
    const timer = setTimeout(() => {
      api.agentChat.search({ q: searchText, limit: CONVERSATION_SEARCH_LIMIT }, controller.signal).then(
        (response) => {
          if (!controller.signal.aborted) {
            setSearch({ status: "done", query: searchText, response });
          }
        },
        (error: unknown) => {
          if (!controller.signal.aborted) {
            setSearch(conversationSearchFailure(searchText, error));
          }
        }
      );
    }, CONVERSATION_SEARCH_DEBOUNCE_MS);
    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [open, mode, searchText, searchAttempt, api]);

  const sessionsById = useMemo(
    () => new Map(sessions.map((session) => [session.id, session])),
    [sessions]
  );
  const searchResponse = mode === "search" ? shownSearchResponse(search) : null;
  const searchRows = useMemo(() => {
    if (searchResponse === null) {
      return NO_SEARCH_ROWS;
    }
    const rows: ConversationSearchRow[] = [];
    for (const hit of searchResponse.hits) {
      // Only an open tab of a visible project: a hit behind the archived
      // curtain, or for a tab this client no longer has, is never listed.
      const session = sessionsById.get(hit.threadId);
      const project = session ? projectsByPath.get(session.projectPath) : undefined;
      if (!session || !project) {
        continue;
      }
      rows.push({
        key: `search:${hit.threadId}:${hit.kind}:${hit.id}`,
        hit,
        title: session.title || hit.title,
        project,
        icon: { kind: session.kind, refId: session.refId }
      });
    }
    return rows;
  }, [searchResponse, sessionsById, projectsByPath]);
  const searchNotice: SearchNotice | null =
    index === null && search.status !== "idle"
      ? INDEX_LOADING_NOTICE
      : conversationSearchNotice(search, searchRows.length);

  const optionCount = mode === "search" ? searchRows.length : flat.length;

  // Only a new query (or mode) restarts at the top. Resetting on `flat.length`
  // too would yank the selection back whenever a live session event reshuffles
  // the list under the user's arrow keys; an out-of-range highlight is clamped
  // instead.
  useEffect(() => setHighlight(0), [query, mode]);
  const highlighted = optionCount === 0 ? 0 : Math.min(highlight, optionCount - 1);

  useEffect(() => {
    if (navSourceRef.current === "keyboard") {
      highlightedRef.current?.scrollIntoView({ block: "nearest" });
    }
  }, [highlighted]);

  // The visual viewport: on a phone the palette's own field raises the
  // keyboard, and the dialog must fit above it rather than run under it.
  const viewportHeight = useViewportHeight();

  const select = (item: PaletteItem) => {
    const changed = jumpToProject({
      project: item.project,
      sessionId: item.kind === "session" ? item.session.id : undefined
    });
    // A changed tab mounts a view that grabs focus itself; an unchanged one
    // (a project row for the open project, an already-active session) would
    // otherwise leave focus stranded on <body>.
    close(!changed);
  };

  /**
   * A search hit: open its tab (in its own project and workspace — the same
   * navigation a session row takes), then reveal the hit's turn in it.
   */
  const selectHit = (row: ConversationSearchRow) => {
    const changed = jumpToProject({ project: row.project, sessionId: row.hit.threadId });
    close(!changed);
    const turnId = row.hit.turnId;
    if (turnId !== null) {
      void revealConversationTurn(api.agentChat, row.hit.threadId, turnId).catch(() => false);
    }
  };

  const retrySearch = () => {
    setSearchAttempt((attempt) => attempt + 1);
    inputRef.current?.focus();
  };

  const toggleMode = () => {
    setMode((current) => (current === "search" ? "go" : "search"));
    inputRef.current?.focus();
  };

  const onInputChange = (event: React.ChangeEvent<HTMLInputElement>) => {
    const next = paletteInputChange(mode, event.target.value);
    if (next.mode !== mode) {
      setMode(next.mode);
    }
    setQuery(next.query);
  };

  const onInputKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "ArrowDown") {
      event.preventDefault();
      navSourceRef.current = "keyboard";
      setHighlight(Math.min(highlighted + 1, Math.max(optionCount - 1, 0)));
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      navSourceRef.current = "keyboard";
      setHighlight(Math.max(highlighted - 1, 0));
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (mode === "search") {
        const hit = searchRows[highlighted];
        if (hit) {
          selectHit(hit);
        } else if (search.status === "error") {
          // Nothing to open: Enter retries what failed, as the button does.
          retrySearch();
        }
        return;
      }
      const picked = flat[highlighted];
      if (picked) {
        select(picked);
      } else if (index !== null && query.trim() !== "") {
        // No name matches: what was typed goes on as a search of what was said.
        toggleMode();
      }
    } else if (event.key === "Backspace" && mode === "search" && query === "") {
      // Backspace past the start of an empty search leaves the mode, as
      // deleting the `?` that entered it would.
      event.preventDefault();
      setMode("go");
    }
  };

  // Tab is trapped. Rows are tabIndex=-1 (arrow keys navigate them), so the
  // input is the only tab stop and focus can never escape.
  const onDialogKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Tab") {
      event.preventDefault();
      inputRef.current?.focus();
    }
  };

  if (!open) {
    return null;
  }

  const trimmedQuery = query.trim();
  const searchOptionId = (row: ConversationSearchRow) => `command-palette-${row.key}`;
  const activeId =
    mode === "search"
      ? searchRows[highlighted]
        ? searchOptionId(searchRows[highlighted])
        : undefined
      : flat[highlighted]
        ? `command-palette-${flat[highlighted].key}`
        : undefined;

  const renderRow = (item: PaletteItem, index: number) => {
    const selected = index === highlighted;
    return (
      <button
        key={item.key}
        id={`command-palette-${item.key}`}
        ref={selected ? highlightedRef : null}
        type="button"
        role="option"
        aria-selected={selected}
        tabIndex={-1}
        onMouseEnter={() => {
          navSourceRef.current = "pointer";
          setHighlight(index);
        }}
        onClick={() => select(item)}
        data-glide={selected ? "" : undefined}
        className={cn(
          "relative flex h-9 w-full min-w-0 items-center gap-3 rounded-md px-2.5 text-left text-ui transition-colors duration-100 active:bg-neutral-800 coarse:h-12 coarse:text-read",
          selected || trimmedQuery === "" ? "text-neutral-100" : "text-neutral-300"
        )}
      >
        <span className="flex w-4 shrink-0 items-center justify-center text-neutral-400">
          {item.kind === "session" ? (
            <RegistryIcon kind={item.session.kind} refId={item.session.refId} size={16} />
          ) : (
            <Box size={15} />
          )}
        </span>
        <span className="min-w-0 flex-1 truncate">
          <Highlighted text={item.kind === "session" ? item.session.title : item.project.name} query={trimmedQuery} />
        </span>
        {item.kind === "session" && <LimitedMarker session={item.session} />}
        <span className="min-w-0 max-w-[45%] shrink-0 truncate text-xs text-neutral-400">
          <Highlighted text={item.kind === "session" ? item.project.name : item.project.workspace} query={trimmedQuery} />
        </span>
        {/* The same place on every row, so the names before it end on one line. */}
        <span className="flex w-4 shrink-0 items-center justify-center">
          {item.kind === "session" && (
            <SessionStatusDot
              sessionId={item.session.id}
              status={item.session.status}
              backgroundLiveness={item.session.backgroundLiveness}
            />
          )}
        </span>
      </button>
    );
  };

  const group = (key: string, label: string, items: PaletteItem[], from: number) =>
    items.length > 0 && (
      <div key={key} role="group" aria-label={label} className="[&:not(:first-of-type)]:mt-3">
        <p className="px-2.5 pb-1 pt-1.5 text-xs font-medium text-neutral-400">{label}</p>
        {items.map((item, at) => renderRow(item, from + at))}
      </div>
    );
  const enter = shortcutKeys("enter").join("");

  return createPortal(
    <div
      ref={attachLayer}
      className="app-no-drag fixed inset-x-0 top-0 z-[100] flex animate-fade-in items-start justify-center bg-black/60 p-3 motion-reduce:animate-none [[data-mode=light]_&]:bg-black/30 pt-[max(0.75rem,env(safe-area-inset-top),10vh)] sm:p-6 sm:pt-[14vh] short:!pt-3"
      style={{ height: viewportHeight > 0 ? viewportHeight : "100dvh" }}
      onMouseDown={() => close(true)}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Command palette"
        onMouseDown={(event) => event.stopPropagation()}
        onKeyDown={onDialogKeyDown}
        className="flex max-h-[min(70dvh,100%)] w-full max-w-[38rem] animate-pop-in flex-col overflow-hidden rounded-2xl border border-neutral-800 bg-neutral-900 shadow-2xl motion-reduce:animate-none short:max-h-full"
      >
        <div className="flex h-[3.25rem] shrink-0 items-center gap-3 border-b border-neutral-800 px-4">
          {mode === "search" ? (
            <MessageSquareText size={16} aria-hidden className="shrink-0 text-neutral-400" />
          ) : (
            <Search size={16} aria-hidden className="shrink-0 text-neutral-500" />
          )}
          <input
            ref={inputRef}
            value={query}
            onChange={onInputChange}
            onKeyDown={onInputKeyDown}
            placeholder={mode === "search" ? "Search conversations…" : "Go to a session or project…"}
            aria-label={mode === "search" ? "Search conversations" : "Go to session or project"}
            role="combobox"
            aria-expanded
            aria-controls="command-palette-results"
            aria-activedescendant={activeId}
            autoComplete="off"
            autoCorrect="off"
            autoCapitalize="off"
            spellCheck={false}
            // 16px on mobile (text-base) prevents iOS from zooming on focus.
            className="min-w-0 flex-1 bg-transparent text-base text-neutral-100 placeholder:text-neutral-500 focus:outline-none md:text-read"
          />
          <ConversationSearchChip active={mode === "search"} onToggle={toggleMode} />
          {/* A touch screen has no Escape key: a visible way out. */}
          <button
            type="button"
            tabIndex={-1}
            aria-label="Close"
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => close(true)}
            className="-mr-2.5 hidden h-10 w-10 shrink-0 items-center justify-center rounded-md text-neutral-400 transition-colors active:bg-neutral-800 active:text-neutral-100 coarse:flex"
          >
            <X size={17} aria-hidden />
          </button>
        </div>

        <div
          id="command-palette-results"
          role="listbox"
          aria-label="Results"
          className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-2"
        >
          <div className="relative">
          <Glide
            active={optionCount === 0 ? null : `${activeId} ${highlighted} ${optionCount}`}
            className="duration-150"
          />
          {mode === "search" ? (
            <ConversationSearchResults
              rows={searchRows}
              notice={searchNotice}
              highlighted={highlighted}
              optionId={searchOptionId}
              highlightedRef={highlightedRef}
              onHover={(position) => {
                navSourceRef.current = "pointer";
                setHighlight(position);
              }}
              onSelect={selectHit}
              onRetry={retrySearch}
            />
          ) : (
            <>
              {flat.length === 0 &&
                (index === null ? (
                  <SkeletonRows rows={5} label="Loading sessions and projects" />
                ) : trimmedQuery ? (
                  <div className="flex animate-rise flex-col items-center gap-3 px-4 py-9 text-center motion-reduce:animate-none">
                    <p className="text-ui text-neutral-300 [overflow-wrap:anywhere]">No session or project matches “{trimmedQuery}”.</p>
                    {/* Enter does the same: what was typed goes on as a search. */}
                    <Button size="sm" variant="secondary" tabIndex={-1} onMouseDown={(event) => event.preventDefault()} onClick={toggleMode}>
                      <MessageSquareText size={13} aria-hidden />
                      Search inside conversations
                      <Kbd className="border-neutral-600">{enter}</Kbd>
                    </Button>
                  </div>
                ) : (
                  <p className="px-3 py-9 text-center text-ui text-neutral-400">No projects yet. Create one from the sidebar.</p>
                ))}
              {results.projectsFirst
                ? [
                    group("projects", results.projectsLabel, results.projects, 0),
                    group("sessions", "Sessions", results.sessions, results.projects.length)
                  ]
                : [
                    group("sessions", "Sessions", results.sessions, 0),
                    group("projects", results.projectsLabel, results.projects, results.sessions.length)
                  ]}
              {/* One dead workspace shouldn't blank the palette, but silently
                  dropping its projects would look like they don't exist. */}
              {index?.incomplete && (
                <p className="px-2.5 pb-1 pt-2 text-xs text-warn">Some workspaces failed to load.</p>
              )}
            </>
          )}
          </div>
        </div>
        {/* What the keys do. A touch screen has none of them. */}
        <div aria-hidden className="flex h-9 shrink-0 items-center gap-4 border-t border-neutral-800 px-4 text-xs text-neutral-400 coarse:hidden short:hidden">
          <span className="flex items-center gap-1.5">
            <Kbd>↑</Kbd>
            <Kbd>↓</Kbd>
            Move
          </span>
          <span className="flex items-center gap-1.5">
            <Kbd>{enter}</Kbd>
            Open
          </span>
          {mode === "search" && query === "" && (
            <span className="flex items-center gap-1.5">
              <Kbd>{shortcutKeys("backspace").join("")}</Kbd>
              Back to sessions
            </span>
          )}
          <span className="ml-auto flex items-center gap-1.5">
            <Kbd>Esc</Kbd>
            Close
          </span>
        </div>
      </div>
    </div>,
    document.body
  );
};
