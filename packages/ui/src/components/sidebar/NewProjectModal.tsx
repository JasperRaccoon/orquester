import React, { useEffect, useMemo, useState } from "react";
import {
  ArrowLeft,
  Check,
  FolderGit2,
  FolderPlus,
  GitBranch,
  LayoutTemplate,
  Loader2,
  Lock,
  Search,
  Settings2
} from "lucide-react";
import type { LucideIcon } from "lucide-react";
import type { AccountSummary, CreateProjectRequest, OwnerSummary, ProjectTemplateSummary, ProjectTemplateVariantSummary, RepoSummary } from "@orquester/api";
import { cn } from "../../lib/cn";
import {
  Button,
  Dropdown,
  DropdownEmpty,
  DropdownItem,
  DropdownLabel,
  Input,
  Modal,
  Segmented,
  Skeleton,
  Switch
} from "../ui";
import { useAppStore } from "../../store/app";
import { DialogHeader } from "../right-rail/workflows/dialog-parts";
import { CommandPreview, Field, SelectTrigger } from "./dialog-parts";
import { ApiError } from "../../lib/api-client";
import { isComposingKey } from "../../lib/ime";
import { ProjectSetupError } from "../../lib/project-setup-error";
// boxes: the "Runs on" row (hidden while the plugin is off).
import { RunsOnRow, useRunsOn } from "../boxes/location/RunsOnRow";
import { useOpenBoxesSettings } from "../../lib/boxes/hooks";

/**
 * Opens the modal on one flow with its subject fixed. `clone-repo`: a fresh
 * clone of a repo the workspace already has (a repo group's "+"), so only the
 * new folder's name is asked for.
 */
export interface NewProjectPreset {
  kind: "clone-repo";
  /** Credential-free clone URL (`ProjectSummary.cloneUrl`). */
  url: string;
  /** The repo as its group shows it, for the title. */
  repoLabel: string;
}

export interface NewProjectModalProps {
  open: boolean;
  onClose: () => void;
  preset?: NewProjectPreset | null;
}

type Mode = "empty" | "clone" | "create" | "template";
type TemplateStep = "browse" | "variant" | "review";
type Visibility = "private" | "public";

/** Paste-a-URL hints per provider — each provider parses its own URL forms. */
const CLONE_PLACEHOLDER: Record<string, string> = {
  github: "https://github.com/owner/repo, git@github.com:owner/repo.git, or owner/repo",
  "bitbucket-cloud":
    "https://bitbucket.org/workspace/repo, git@bitbucket.org:workspace/repo.git, or workspace/repo",
  "bitbucket-server":
    "https://host/scm/KEY/repo.git, ssh://git@host:7999/KEY/repo.git, a repo browse URL, or KEY/repo"
};

/**
 * Loose shape check for a URL that will be single-quoted into a typed
 * `git clone` line. Rejecting whitespace and `'` is the load-bearing part (the
 * quoting must stay intact); the scheme test only catches obvious typos —
 * anything else fails visibly in the terminal, which is the point of typing it.
 *
 * The printable-ASCII gate closes the residual: a pasted URL carrying ESC/BEL
 * (or any other control byte) would be typed straight into the PTY, where the
 * terminal — not git — interprets it.
 */
function isPlausibleCloneUrl(value: string): boolean {
  const url = value.trim();
  // eslint-disable-next-line no-control-regex -- the point is to reject controls
  if (!url || /\s/.test(url) || url.includes("'") || /[^\x21-\x7e]/.test(url)) {
    return false;
  }
  return /^(https?|git|ssh):\/\/\S+$/.test(url) || /^[\w.-]+@[\w.-]+:\S+$/.test(url);
}

/**
 * Why `url` cannot go into the typed `git clone '<url>' .` line, or null. A
 * repo group's preset URL comes from the daemon (the project's
 * credential-stripped `origin`), so any form git takes is fine — `host:owner/repo`
 * included — but the single quoting still has to hold: a quote, whitespace or a
 * control/format character is refused, never typed.
 */
function typedCloneUrlProblem(url: string, preset: boolean): string | null {
  if (preset) {
    return url.trim().length === 0 || /[\s'\p{Cc}\p{Cf}]/u.test(url)
      ? "This repo's clone URL cannot be typed into a terminal safely (it contains a quote, a space or a control character)."
      : null;
  }
  return isPlausibleCloneUrl(url) ? null : "Enter a clone URL (https://…, ssh://… or git@host:owner/repo.git).";
}

/**
 * Directory-safe name from the last path segment of a git URL. Trailing slashes
 * come off FIRST: `…/repo.git/` must yield `repo`, not `repo.git`.
 */
function nameFromRepoUrl(url: string): string {
  const trimmed = url.trim().replace(/\/+$/, "").replace(/\.git$/, "").replace(/\/+$/, "");
  const last = trimmed.split(/[/:]/).pop() ?? "";
  return last.replace(/[^a-zA-Z0-9._-]/g, "-").replace(/^\.+/, "");
}

/**
 * Catalog commands are static data, so the Go template ships the literal module
 * path `project`. Swap in the chosen project name when it is a plain
 * `[A-Za-z0-9._-]` token (anything looser stays on the literal rather than
 * risking shell syntax in a line the user is about to run).
 */
function withProjectName(command: string, projectName: string): string {
  const name = projectName.trim();
  if (command === "go mod init project" && /^[A-Za-z0-9._-]+$/.test(name)) {
    return `go mod init ${name}`;
  }
  return command;
}

/**
 * Monogram stand-in for a template's brand mark. The catalog ships opaque icon
 * ids (`vite`, `rust`, …) and this package has no brand SVGs for them, so each
 * id gets a tinted two-letter tile instead of twelve invented marks.
 *
 * The tints are brand identity, not status, so they get their own `--brand-*`
 * ramp (styles/globals.css) rather than a semantic token — but they are still
 * text, and the shipped -300 shades measure ~1.3:1 on a light surface, so the
 * ramp is per-mode. `nextdotjs` is greyscale and already themed by `neutral`.
 */
const TEMPLATE_MARKS: Record<string, { text: string; className: string }> = {
  vite: { text: "Vt", className: "text-[color:var(--brand-vite)]" },
  react: { text: "Re", className: "text-[color:var(--brand-react)]" },
  typescript: { text: "TS", className: "text-[color:var(--brand-typescript)]" },
  javascript: { text: "JS", className: "text-[color:var(--brand-javascript)]" },
  vuejs: { text: "Vu", className: "text-[color:var(--brand-vuejs)]" },
  svelte: { text: "Sv", className: "text-[color:var(--brand-svelte)]" },
  astro: { text: "As", className: "text-[color:var(--brand-astro)]" },
  nextdotjs: { text: "Nx", className: "text-neutral-100" },
  nodedotjs: { text: "Nd", className: "text-[color:var(--brand-nodedotjs)]" },
  python: { text: "Py", className: "text-[color:var(--brand-python)]" },
  rust: { text: "Rs", className: "text-[color:var(--brand-rust)]" },
  go: { text: "Go", className: "text-[color:var(--brand-go)]" }
};

const TemplateMark: React.FC<{ icon: string; size?: "sm" | "md" }> = ({ icon, size = "md" }) => {
  const mark = TEMPLATE_MARKS[icon] ?? {
    text: icon.slice(0, 2).replace(/^./, (c) => c.toUpperCase()),
    className: "text-neutral-300"
  };
  return (
    <span
      aria-hidden
      className={cn(
        "flex shrink-0 items-center justify-center rounded-md font-semibold",
        size === "sm" ? "h-7 w-7 bg-neutral-800 text-micro" : "h-10 w-10 bg-neutral-900 text-sm",
        mark.className
      )}
    >
      {mark.text}
    </span>
  );
};

const TEMPLATE_GRID = "grid grid-cols-2 gap-2 min-[380px]:grid-cols-3 sm:grid-cols-4";

/** The way back from a step to the one before it. */
const BackButton: React.FC<{ onClick: () => void; children: React.ReactNode }> = ({ onClick, children }) => (
  <Button variant="ghost" size="sm" onClick={onClick} className="-ml-2.5 self-start">
    <ArrowLeft size={13} aria-hidden />
    {children}
  </Button>
);

const CategoryChip: React.FC<{ label: string; selected: boolean; onClick: () => void }> = ({
  label,
  selected,
  onClick
}) => (
  <button
    type="button"
    onClick={onClick}
    aria-pressed={selected}
    className={cn(
      "h-7 rounded-md px-2.5 text-xs font-medium transition-colors duration-150 coarse:h-9 coarse:px-3",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
      selected
        ? "bg-neutral-800 text-neutral-50"
        : "text-neutral-400 can-hover:hover:bg-neutral-800/50 can-hover:hover:text-neutral-100 active:bg-neutral-800/70"
    )}
  >
    {label}
  </button>
);

const TemplateCard: React.FC<{
  name: string;
  icon: string;
  subtitle?: string;
  disabled?: boolean;
  disabledReason?: string;
  onClick: () => void;
}> = ({ name, icon, subtitle, disabled, disabledReason, onClick }) => (
  <button
    type="button"
    disabled={disabled}
    onClick={onClick}
    title={disabledReason ?? name}
    className={cn(
      "flex min-w-0 flex-col items-center gap-2 rounded-lg bg-neutral-800/40 px-2 py-3.5 text-center transition-[background-color,transform] duration-150",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
      disabled
        ? "cursor-not-allowed opacity-50"
        : "can-hover:hover:bg-neutral-800 active:scale-[0.98] active:bg-neutral-800 motion-reduce:active:scale-100"
    )}
  >
    <TemplateMark icon={icon} />
    <span className="w-full truncate text-xs font-medium text-neutral-100">{name}</span>
    {subtitle && <span className="w-full text-micro text-neutral-500 [overflow-wrap:anywhere]">{subtitle}</span>}
  </button>
);

/**
 * Create-project modal. Four modes:
 * - **Empty** — a plain directory (always available).
 * - **Clone** — pick a repo the workspace's account can reach, or paste a URL.
 *   With a token-bearing account the daemon clones server-side (private repos,
 *   the account's own credentials). Without one, the fallback creates the
 *   directory and TYPES `git clone …` into a shell tab after a review step.
 * - **New repo** — make a repo on the bound account's provider (under the
 *   account itself or one of its orgs/workspaces/projects) and clone it.
 * - **Template** — pick a scaffolder from the daemon's catalog (unavailable ones
 *   stay visible, disabled, naming the missing tool), choose a variant and its
 *   boolean options, review the exact assembled command, then create.
 *
 * Template (and the fallback clone) are never EXECUTED daemon-side: the project
 * directory is created through the normal API, then the command is typed into a
 * fresh terminal tab (by the daemon, via `initialCommand`) so the user watches
 * it run and answers its interactive prompts.
 *
 * The "New repo" mode and the server-side clone require the current workspace to
 * be linked to a git account that has repo access (a persisted token). Repos and
 * owners load lazily when the modal opens; templates load when that tab is first
 * opened. The token is never read here — only `repoAccess` gates the UI.
 */
export const NewProjectModal: React.FC<NewProjectModalProps> = ({ open, onClose, preset }) => {
  const workspaces = useAppStore((s) => s.workspaces);
  const accounts = useAppStore((s) => s.accounts);
  const currentWorkspace = useAppStore((s) => s.currentWorkspace);
  const projects = useAppStore((s) => s.projects);
  const createProject = useAppStore((s) => s.createProject);
  const createProjectWithCommand = useAppStore((s) => s.createProjectWithCommand);
  const setNotice = useAppStore((s) => s.setNotice);
  const listRepos = useAppStore((s) => s.listRepos);
  const listOwners = useAppStore((s) => s.listOwners);
  const openSettings = useAppStore((s) => s.openSettings);
  const api = useAppStore((s) => s.api);
  // boxes: where the project runs. A box location sends every tab through the
  // server-side create (the daemon clones and scaffolds in the box).
  const runsOn = useRunsOn(open);
  const openBoxesSettings = useOpenBoxesSettings();
  const boxLocation = runsOn.location ? { location: runsOn.location } : {};

  // Resolve the workspace's linked account (the only one repo features use).
  const account = useMemo<AccountSummary | null>(() => {
    const ws = workspaces.find((w) => w.name === currentWorkspace);
    const id = ws?.gitAccountId;
    return (id && accounts.find((a) => a.id === id)) || null;
  }, [workspaces, accounts, currentWorkspace]);

  const repoAccess = account?.repoAccess ?? false;
  /** The daemon can only clone for us when it has the account's credentials. */
  const canServerClone = !!account && repoAccess;

  const [mode, setMode] = useState<Mode>("empty");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Empty / clone-override / create name.
  const [name, setName] = useState("");
  const [nameTouched, setNameTouched] = useState(false);

  // Clone mode.
  const [url, setUrl] = useState("");
  const [repos, setRepos] = useState<RepoSummary[] | null>(null);
  const [reposLoading, setReposLoading] = useState(false);
  const [reposError, setReposError] = useState<string | null>(null);
  const [repoQuery, setRepoQuery] = useState("");
  const [picked, setPicked] = useState<RepoSummary | null>(null);
  /** Review gate for the typed (no-account) clone — there is a command to show. */
  const [cloneReview, setCloneReview] = useState(false);
  /**
   * A preset's server-side clone failed (the account cannot reach that repo,
   * or it is on another host): offer the typed clone instead.
   */
  const [serverCloneFailed, setServerCloneFailed] = useState(false);
  /** The preset clone goes through the typed path although the account could clone. */
  const [typedFallback, setTypedFallback] = useState(false);
  /**
   * Arms the confirm button a beat after a review step appears. The review and
   * its trigger share the footer slot, so without this a double-click on
   * "Review" lands its second click on "Clone" and skips the review entirely.
   */
  const [reviewArmed, setReviewArmed] = useState(false);
  const confirmRef = React.useRef<HTMLButtonElement>(null);

  // Create mode.
  const [owners, setOwners] = useState<OwnerSummary[] | null>(null);
  const [ownersError, setOwnersError] = useState<string | null>(null);
  const [owner, setOwner] = useState<string | null>(null);
  const [visibility, setVisibility] = useState<Visibility>("private");
  const [description, setDescription] = useState("");

  // Template mode.
  const [templates, setTemplates] = useState<ProjectTemplateSummary[] | null>(null);
  const [templatesError, setTemplatesError] = useState<string | null>(null);
  /** Bumped by the retry button to re-run the fetch effect. */
  const [templatesAttempt, setTemplatesAttempt] = useState(0);
  const [templateStep, setTemplateStep] = useState<TemplateStep>("browse");
  const [templateQuery, setTemplateQuery] = useState("");
  const [category, setCategory] = useState("all");
  const [templateId, setTemplateId] = useState<string | null>(null);
  const [variantId, setVariantId] = useState<string | null>(null);
  const [optionOverrides, setOptionOverrides] = useState<Record<string, boolean>>({});

  const reset = () => {
    setMode("empty");
    setBusy(false);
    setError(null);
    setName("");
    setNameTouched(false);
    setUrl("");
    setRepos(null);
    setReposLoading(false);
    setReposError(null);
    setRepoQuery("");
    setPicked(null);
    setCloneReview(false);
    setServerCloneFailed(false);
    setTypedFallback(false);
    setReviewArmed(false);
    setOwners(null);
    setOwnersError(null);
    setOwner(null);
    setVisibility("private");
    setDescription("");
    // Dropped, not kept: `available` is host state, so a tool installed from a
    // terminal since the last open must be re-probed rather than served stale.
    setTemplates(null);
    setTemplatesError(null);
    setTemplatesAttempt(0);
    setTemplateStep("browse");
    setTemplateQuery("");
    setCategory("all");
    setTemplateId(null);
    setVariantId(null);
    setOptionOverrides({});
    // boxes: back to this host.
    runsOn.dispatch({ type: "reset" });
  };

  const close = () => {
    reset();
    onClose();
  };

  /**
   * User-initiated close (Escape, backdrop, the X, Cancel). Refused mid-flight:
   * the create is already running server-side, and dismissing the modal there
   * would hide both the outcome and the error. `close()` itself stays available
   * to the flows that finish the work.
   */
  const requestClose = () => {
    if (busy) {
      return;
    }
    close();
  };

  // Each opening starts on its flow; whatever loads later leaves the mode to the user.
  useEffect(() => {
    if (!open) {
      return;
    }
    if (preset) {
      setMode("clone");
      setUrl(preset.url);
    } else {
      setMode("empty");
    }
  }, [open, preset]);

  // Lazily load repos + owners when the modal opens with repo access, and again
  // after a reconnect (every connect installs new account objects). A clone
  // preset fixes the repo instead, so there is nothing to pick from.
  useEffect(() => {
    if (!open || preset || !account || !repoAccess) {
      return;
    }
    let active = true;
    setReposLoading(true);
    setReposError(null);
    setOwnersError(null);
    listRepos(account.id)
      .then((list) => {
        if (active) setRepos(list);
      })
      .catch((err) => {
        if (active) setReposError(err instanceof Error ? err.message : "Could not load repositories.");
      })
      .finally(() => {
        if (active) setReposLoading(false);
      });
    listOwners(account.id)
      .then((list) => {
        if (active) setOwners(list);
      })
      .catch((err) => {
        if (active) setOwnersError(err instanceof Error ? err.message : "Could not load owners.");
      });
    return () => {
      active = false;
    };
  }, [open, preset, account, repoAccess, listRepos, listOwners]);

  // Templates are host state (which scaffolders are on PATH), so fetch them the
  // first time the tab is opened rather than on every modal open. A daemon too
  // old to know the route answers with the SPA fallback, which `send` rejects —
  // surfaced as a message instead of an empty, unexplained grid.
  useEffect(() => {
    if (!open || mode !== "template" || !api || templates) {
      return;
    }
    let active = true;
    setTemplatesError(null);
    api
      .listProjectTemplates()
      .then((res) => {
        if (!active) return;
        // Wire data from a possibly-older daemon: never let a missing array
        // reach the render path.
        setTemplates(
          (res?.templates ?? []).map((t) => ({
            ...t,
            category: t.category || "Other",
            requires: t.requires ?? [],
            missing: t.missing ?? [],
            variants: (t.variants ?? []).map((v) => ({ ...v, options: v.options ?? [] }))
          }))
        );
      })
      .catch(() => {
        // Could equally be a blip as an older daemon, so the message stays
        // hedged and the panel offers a retry rather than a dead end.
        if (active) setTemplatesError("Could not load templates from this server.");
      });
    return () => {
      active = false;
    };
  }, [open, mode, api, templates, templatesAttempt]);

  // Owner choices for create mode. The daemon returns the account's own
  // namespace (GitHub user / DC personal project, `kind: "user"`) plus its
  // orgs/workspaces/projects. Bitbucket Cloud has no personal entry — repos
  // always live in a workspace — so fall back to the first owner there.
  const ownerList = owners ?? [];
  const defaultOwner = useMemo(() => {
    const list = owners ?? [];
    return list.find((o) => o.kind === "user")?.id ?? list[0]?.id ?? null;
  }, [owners]);
  const resolvedOwner = owner ?? defaultOwner;

  const filteredRepos = useMemo(() => {
    const list = repos ?? [];
    const q = repoQuery.trim().toLowerCase();
    return q ? list.filter((r) => r.fullName.toLowerCase().includes(q)) : list;
  }, [repos, repoQuery]);

  const categories = useMemo(
    () => Array.from(new Set((templates ?? []).map((t) => t.category))).sort(),
    [templates]
  );

  const filteredTemplates = useMemo(() => {
    const query = templateQuery.trim().toLowerCase();
    return (templates ?? []).filter((t) => {
      if (category !== "all" && t.category !== category) {
        return false;
      }
      if (!query) {
        return true;
      }
      return (
        t.name.toLowerCase().includes(query) ||
        t.category.toLowerCase().includes(query) ||
        t.variants.some((v) => v.name.toLowerCase().includes(query))
      );
    });
  }, [templates, templateQuery, category]);

  const selectedTemplate = (templates ?? []).find((t) => t.id === templateId) ?? null;
  const selectedVariant = selectedTemplate?.variants.find((v) => v.id === variantId) ?? null;

  /** A step that shows the exact command and asks for a deliberate confirm. */
  const inReview =
    (mode === "clone" && cloneReview) || (mode === "template" && templateStep === "review");
  /**
   * This clone is typed into a terminal: no account to clone with, or a preset's fallback.
   * boxes: never for a box, which the daemon clones into with host-forwarded credentials.
   */
  const typedClone = mode === "clone" && (!canServerClone || typedFallback) && !runsOn.inBox;

  // Arm the confirm a beat after a review appears, and move focus onto it. The
  // step that OPENS the review shares the footer slot with the confirm (Review →
  // Clone) or sits under the pointer (a single-variant template card), so the
  // second click of a double-click would otherwise sail straight through the
  // review it was meant to stop at.
  useEffect(() => {
    if (!inReview) {
      setReviewArmed(false);
      return;
    }
    setReviewArmed(false);
    const timer = setTimeout(() => {
      setReviewArmed(true);
      // Never steal focus from a field the user may already be typing in (the
      // template review autofocuses its name input).
      const active = document.activeElement;
      if (!(active instanceof HTMLInputElement) && !(active instanceof HTMLTextAreaElement)) {
        confirmRef.current?.focus();
      }
    }, 400);
    return () => clearTimeout(timer);
  }, [inReview]);

  const templateCommand = useMemo(() => {
    if (!selectedVariant) {
      return "";
    }
    const flags = selectedVariant.options
      .map((opt) => ((optionOverrides[opt.id] ?? opt.defaultOn) ? opt.flagOn : opt.flagOff))
      .filter(Boolean);
    return [withProjectName(selectedVariant.command, name), ...flags].join(" ");
  }, [selectedVariant, optionOverrides, name]);

  // Single-quoted so the URL can never break out of the typed line; the submit
  // refuses `'`, whitespace and control bytes first (`typedCloneUrlProblem`).
  const cloneCommand = `git clone '${url.trim()}' .`;

  /**
   * The directory name this submit would create. On the typed-clone path it is
   * derived from the URL when the folder field is left blank; the server-side
   * clone derives its own (better) name daemon-side, so only an explicit
   * override is knowable here.
   */
  const intendedName = useMemo(() => {
    // A preset clone never falls back to the repo's name: that folder is the one already here.
    if (mode === "clone" && !canServerClone && !preset) {
      return (name.trim() || nameFromRepoUrl(url)).trim();
    }
    return name.trim();
  }, [mode, canServerClone, preset, name, url]);

  /**
   * Pre-warn on a name the workspace already has. The daemon refuses to
   * scaffold into a non-empty directory (409), and the empty-directory case
   * would silently adopt someone else's folder — neither is what "new project"
   * means, so say it before the click rather than after.
   */
  const nameCollision = Boolean(intendedName) && projects.some((p) => p.name === intendedName);
  const collisionNote = nameCollision ? (
    <p className="text-warn">
      This workspace already has a project called{" "}
      <span className="font-medium text-warn-300">{intendedName}</span>. Pick another name.
    </p>
  ) : null;

  /** Message for a failed create — the daemon's own wording wins when it sent one. */
  const describeCreateError = (err: unknown): string => {
    if (err instanceof ApiError) {
      return (
        err.serverMessage ??
        (err.status === 409
          ? `A folder named "${intendedName}" is already here and is not empty.`
          : "Could not create the project.")
      );
    }
    return err instanceof Error ? err.message : "Could not create the project.";
  };

  /**
   * The project directory exists and is open; only its setup command failed.
   * Say so from the toast (the modal has closed onto the new project) instead
   * of leaving a "could not create" error over a modal whose retry would try to
   * create the same directory again.
   */
  const reportSetupFailure = (err: ProjectSetupError) => {
    setNotice({
      title: `${err.project.name} was created`,
      message: `Its setup command did not start (${err.message}). Open a terminal in the project and run it yourself.`
    });
    close();
  };

  const pickTemplate = (template: ProjectTemplateSummary) => {
    if (!template.available || template.variants.length === 0) {
      return;
    }
    setTemplateId(template.id);
    setOptionOverrides({});
    if (template.variants.length > 1) {
      setTemplateStep("variant");
      setVariantId(null);
    } else {
      setVariantId(template.variants[0]?.id ?? null);
      setTemplateStep("review");
    }
  };

  const pickVariant = (variant: ProjectTemplateVariantSummary) => {
    setVariantId(variant.id);
    setOptionOverrides({});
    setTemplateStep("review");
  };

  const templateBack = () => {
    if (templateStep === "review" && selectedTemplate && selectedTemplate.variants.length > 1) {
      setTemplateStep("variant");
      return;
    }
    setTemplateStep("browse");
    setTemplateId(null);
    setVariantId(null);
  };

  /** The typed clone: a mandatory review of the exact command, then create & type it. */
  const submitTypedClone = async () => {
    setError(null);
    setServerCloneFailed(false);
    const urlProblem = typedCloneUrlProblem(url, !!preset);
    if (urlProblem) {
      setError(urlProblem);
      return;
    }
    const dir = (name.trim() || nameFromRepoUrl(url)).trim();
    if (!dir || dir.startsWith(".") || dir.includes("/") || dir.includes("\\")) {
      setError("Enter a folder name (no slashes, not starting with a dot).");
      return;
    }
    if (!cloneReview) {
      setName(dir);
      setCloneReview(true);
      return;
    }
    setBusy(true);
    try {
      await createProjectWithCommand({ source: "empty", name: dir }, cloneCommand, { followClone: true });
      close();
    } catch (err) {
      if (err instanceof ProjectSetupError) {
        reportSetupFailure(err);
        return;
      }
      setError(describeCreateError(err));
    } finally {
      setBusy(false);
    }
  };

  /** A preset's failed server-side clone, retried as a typed clone (same URL, same name). */
  const cloneInTerminal = () => {
    setTypedFallback(true);
    void submitTypedClone();
  };

  const submit = async () => {
    if (typedClone) {
      await submitTypedClone();
      return;
    }
    setError(null);
    setServerCloneFailed(false);

    if (mode === "template") {
      const trimmed = name.trim();
      if (!selectedVariant || !trimmed) {
        return;
      }
      setBusy(true);
      try {
        if (runsOn.location) {
          // boxes: the daemon creates the box and types the command into its first terminal.
          await createProject({ source: "empty", name: trimmed, location: runsOn.location, templateCommand });
        } else {
          await createProjectWithCommand({ source: "empty", name: trimmed }, templateCommand);
        }
        close();
      } catch (err) {
        if (err instanceof ProjectSetupError) {
          reportSetupFailure(err);
          return;
        }
        setError(describeCreateError(err));
      } finally {
        setBusy(false);
      }
      return;
    }

    let req: CreateProjectRequest;

    if (mode === "empty") {
      const trimmed = name.trim();
      if (!trimmed) {
        return;
      }
      req = { source: "empty", name: trimmed };
    } else if (mode === "clone") {
      const override = name.trim();
      const cloneUrl = picked?.sshUrl ?? url.trim();
      if (!cloneUrl) {
        return;
      }
      req = { source: "clone", url: cloneUrl, ...(override ? { name: override } : {}) };
    } else {
      const trimmed = name.trim();
      if (!trimmed || !resolvedOwner) {
        return;
      }
      const trimmedDesc = description.trim();
      req = {
        source: "create",
        owner: resolvedOwner,
        name: trimmed,
        visibility,
        ...(trimmedDesc ? { description: trimmedDesc } : {})
      };
    }

    setBusy(true);
    try {
      await createProject({ ...req, ...boxLocation });
      close();
    } catch (err) {
      setError(describeCreateError(err));
      // A taken name fails the typed clone just the same; anything else (a repo
      // the account cannot reach, another host) may well clone with the
      // server's own git credentials. boxes: a box has no typed fallback.
      if (preset && mode === "clone" && !runsOn.inBox && !(err instanceof ApiError && err.status === 409)) {
        setServerCloneFailed(true);
      }
    } finally {
      setBusy(false);
    }
  };

  const canSubmit = (() => {
    if (busy || (inReview && !reviewArmed)) {
      return false;
    }
    // boxes: a box choice needs its provider, size and region first.
    if (!runsOn.ready) {
      return false;
    }
    if (mode === "empty") {
      return name.trim().length > 0;
    }
    if (mode === "clone" && preset) {
      // The name is the whole point of a fresh clone, and a taken one would 409.
      return name.trim().length > 0 && !nameCollision;
    }
    if (mode === "clone") {
      return canServerClone ? picked !== null || url.trim().length > 0 : url.trim().length > 0;
    }
    if (mode === "template") {
      return templateStep === "review" && !!selectedVariant && name.trim().length > 0;
    }
    return name.trim().length > 0 && resolvedOwner !== null;
  })();

  const onEnter = (e: React.KeyboardEvent) => {
    if (isComposingKey(e)) return;
    if (e.key === "Enter" && canSubmit) {
      e.preventDefault();
      void submit();
    }
  };

  const modeIcon = (Icon: LucideIcon) => <Icon size={14} aria-hidden className="shrink-0 max-sm:hidden" />;
  const modes: { value: Mode; label: string; icon: React.ReactNode }[] = [
    { value: "empty", label: "Empty", icon: modeIcon(FolderPlus) },
    { value: "clone", label: "Clone", icon: modeIcon(FolderGit2) },
    { value: "create", label: "New repo", icon: modeIcon(GitBranch) },
    { value: "template", label: "Template", icon: modeIcon(LayoutTemplate) }
  ];

  const title = preset ? `New clone of ${preset.repoLabel}` : "New project";
  const pickedRepoLabel = picked ? picked.fullName : "Select a repository…";
  const ownerLabel =
    ownerList.find((o) => o.id === resolvedOwner)?.label ?? resolvedOwner ?? "Select owner…";
  const browsing = mode === "template" && templateStep !== "review";
  // In a review step the confirm reads as its own act ("Create & run") rather
  // than repeating the label of the button that opened the review.
  const submitLabel = runsOn.inBox
    ? // boxes: the submit says where the project goes.
      mode === "clone"
      ? "Clone into a new VM"
      : "Create in a new VM"
    : typedClone && !cloneReview
      ? "Review"
      : inReview
        ? "Create & run"
        : mode === "clone"
          ? "Clone"
          : "Create";

  // boxes: the Runs on row, placed under each tab's fields (under Name in the preset dialog).
  const runsOnRow = (
    <RunsOnRow
      runsOn={runsOn}
      disabled={busy}
      onSetUpMore={() => {
        close();
        openBoxesSettings();
      }}
    />
  );

  return (
    <Modal
      open={open}
      onClose={requestClose}
      ariaLabel={title}
      className={cn(
        "transition-[max-width] duration-200 ease-out-expo motion-reduce:transition-none",
        browsing ? "max-h-[min(80dvh,100%)] max-w-2xl" : runsOn.enabled ? "max-w-lg" : "max-w-md"
      )}
    >
      <div className="flex min-h-0 w-full flex-col">
        <DialogHeader title={title} onClose={requestClose} />

        {/* Browsing owns its own scroll region (the card grid); every other
            step is short enough to scroll as one block. */}
        <div
          className={cn(
            "flex min-h-0 flex-1 flex-col gap-4 px-5 pb-1",
            browsing ? "overflow-hidden" : "overflow-y-auto"
          )}
        >
          {/* How the project starts. A preset fixes it. */}
          {!preset && (
            <Segmented
              label="Start from"
              fill
              // Four words side by side: on a phone the padding gives way before a word does.
              className="max-sm:[&>button]:px-1"
              value={mode}
              options={modes}
              onChange={(next) => {
                setMode(next);
                setError(null);
                setCloneReview(false);
              }}
            />
          )}

          {/* What the account-backed modes are missing, and where to get it. */}
          {mode === "create" && !account && (
            <p className="text-ui text-neutral-400">
              This workspace has no git account, so it cannot create repositories. An account is chosen when a workspace is
              created; empty, cloned and template projects work without one.
            </p>
          )}
          {(mode === "clone" || mode === "create") && account && !repoAccess && (
            <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg bg-neutral-800/50 p-3">
              <p className="min-w-0 flex-1 basis-48 text-xs text-neutral-300">
                <span className="font-medium text-neutral-100">{account.label}</span> has no repo access. Add a{" "}
                {account.provider === "github" ? "GitHub" : "Bitbucket"} token to browse and create repositories.
              </p>
              <Button size="sm" variant="secondary" className="shrink-0" onClick={() => { close(); openSettings("git-hosting"); }}>
                <Settings2 size={13} aria-hidden /> Enable repo access
              </Button>
            </div>
          )}

          {mode === "empty" && (
            <Field label="Name" hint={collisionNote}>
              {(id) => (
                <Input
                  id={id}
                  autoFocus
                  placeholder="project-name"
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  onKeyDown={onEnter}
                />
              )}
            </Field>
          )}
          {mode === "empty" && runsOnRow}

          {mode === "clone" && !cloneReview && preset && (
            <Field
              label="Name"
              id="new-clone-name"
              hint={
                collisionNote ??
                (runsOn.inBox
                  ? "A fresh clone of the repo's default branch, in a new VM."
                  : typedFallback
                    ? "The clone runs in a terminal tab with the server's own git credentials."
                    : canServerClone
                      ? "A fresh clone of the repo's default branch, in a new folder of this workspace."
                      : "This workspace has no git account with repo access, so the clone runs in a terminal tab with the server's own git credentials.")
              }
            >
              {(id) => (
                <Input
                  id={id}
                  autoFocus
                  required
                  placeholder="e.g. Shader optimization"
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  onKeyDown={onEnter}
                />
              )}
            </Field>
          )}
          {mode === "clone" && !cloneReview && preset && runsOnRow}

          {mode === "clone" && !cloneReview && !preset && (
            <div className="space-y-4">
              {canServerClone && (
                <Field label="Repository">
                  <Dropdown
                    width="w-[26rem]"
                    triggerClassName="w-full max-w-full"
                    trigger={<SelectTrigger>{pickedRepoLabel}</SelectTrigger>}
                  >
                    <div className="px-1 pb-1 pt-0.5">
                      <div className="flex items-center gap-1.5 rounded-md bg-neutral-800/60 px-2">
                        <Search size={13} className="shrink-0 text-neutral-500" />
                        <input
                          autoFocus
                          value={repoQuery}
                          placeholder="Search repositories…"
                          onChange={(e) => setRepoQuery(e.target.value)}
                          aria-label="Search repositories"
                          className="h-7 w-full bg-transparent text-ui text-neutral-100 placeholder:text-neutral-500 focus:outline-none coarse:h-9 max-sm:text-base"
                        />
                      </div>
                    </div>
                    {reposLoading && (
                      <DropdownEmpty>
                        <span className="inline-flex items-center gap-1.5">
                          <Loader2 size={12} className="animate-spin" /> Loading…
                        </span>
                      </DropdownEmpty>
                    )}
                    {!reposLoading && reposError && <DropdownEmpty>{reposError}</DropdownEmpty>}
                    {!reposLoading && !reposError && filteredRepos.length === 0 && (
                      <DropdownEmpty>No repositories found</DropdownEmpty>
                    )}
                    {!reposLoading &&
                      !reposError &&
                      filteredRepos.map((repo) => (
                        <DropdownItem
                          key={repo.fullName}
                          icon={
                            picked?.fullName === repo.fullName ? (
                              <Check size={14} />
                            ) : repo.private ? (
                              <Lock size={12} />
                            ) : (
                              <FolderGit2 size={12} />
                            )
                          }
                          onClick={() => {
                            setPicked(repo);
                            setUrl("");
                          }}
                        >
                          {repo.fullName}
                        </DropdownItem>
                      ))}
                  </Dropdown>
                </Field>
              )}

              <Field
                label={canServerClone ? "Or paste a URL" : "Repository URL"}
                hint={
                  !canServerClone && !runsOn.inBox
                    ? "This workspace has no git account, so the clone runs in a terminal tab with the server's own git credentials. Public repositories work as they are."
                    : null
                }
              >
                {(id) => (
                <Input
                  id={id}
                  autoFocus={!canServerClone}
                  placeholder={
                    canServerClone
                      ? CLONE_PLACEHOLDER[account?.provider ?? "github"]
                      : "https://github.com/owner/repo.git"
                  }
                  value={url}
                  onChange={(e) => {
                    setUrl(e.target.value);
                    if (e.target.value.trim()) setPicked(null);
                    // Only the typed path NEEDS a directory name up front. On the
                    // server-side path `name` is an override, and the daemon's
                    // provider parsers derive a better one than the last path
                    // segment does (a Bitbucket DC browse URL ends in "/browse").
                    if (!canServerClone && !nameTouched) setName(nameFromRepoUrl(e.target.value));
                  }}
                  onKeyDown={onEnter}
                />
                )}
              </Field>

              <Field label={`Folder name${canServerClone ? " (optional)" : ""}`} hint={collisionNote}>
                {(id) => (
                  <Input
                    id={id}
                    placeholder="defaults to the repo name"
                    value={name}
                    onChange={(e) => {
                      setNameTouched(true);
                      setName(e.target.value);
                    }}
                    onKeyDown={onEnter}
                  />
                )}
              </Field>
              {runsOnRow}
            </div>
          )}

          {mode === "clone" && cloneReview && (
            <div className="space-y-3">
              <BackButton onClick={() => setCloneReview(false)}>Back</BackButton>
              <p className="text-ui text-neutral-400">
                <span className="font-medium text-neutral-100">{name}</span> is created, then this runs in a terminal tab, where
                you can watch it and answer its prompts:
              </p>
              <CommandPreview>{cloneCommand}</CommandPreview>
            </div>
          )}

          {mode === "create" && canServerClone && (
            <div className="space-y-4">
              <Field
                label="Owner"
                hint={ownersError && ownerList.length === 0 ? <p role="alert" className="text-danger">{ownersError}</p> : null}
              >
                <Dropdown width="w-[26rem]" triggerClassName="w-full max-w-full" trigger={<SelectTrigger>{ownerLabel}</SelectTrigger>}>
                  <DropdownLabel>Owner</DropdownLabel>
                  {ownerList.map((o) => (
                    <DropdownItem
                      key={o.id}
                      icon={resolvedOwner === o.id ? <Check size={14} /> : <span className="h-2 w-2" />}
                      onClick={() => setOwner(o.id)}
                    >
                      {o.label}
                      {o.kind === "user" && <span className="ml-1 text-neutral-500">(you)</span>}
                    </DropdownItem>
                  ))}
                </Dropdown>
              </Field>

              <Field label="Name" hint={collisionNote}>
                {(id) => (
                  <Input id={id} placeholder="repo-name" value={name} onChange={(e) => setName(e.target.value)} onKeyDown={onEnter} />
                )}
              </Field>

              <Field label="Visibility">
                <Segmented
                  label="Visibility"
                  value={visibility}
                  options={[
                    { value: "private", label: "Private" },
                    { value: "public", label: "Public" }
                  ]}
                  onChange={setVisibility}
                />
              </Field>

              <Field label="Description (optional)">
                {(id) => (
                  <Input
                    id={id}
                    placeholder="A short description"
                    value={description}
                    onChange={(e) => setDescription(e.target.value)}
                    onKeyDown={onEnter}
                  />
                )}
              </Field>
              {runsOnRow}
            </div>
          )}

          {mode === "template" && templateStep === "browse" && (
            <div className="flex min-h-0 flex-1 flex-col gap-3">
              <div className="relative">
                <Search size={14} aria-hidden className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-neutral-500" />
                <Input
                  autoFocus
                  aria-label="Search templates"
                  placeholder="Search templates…"
                  value={templateQuery}
                  onChange={(e) => setTemplateQuery(e.target.value)}
                  className="pl-8"
                />
              </div>

              {categories.length > 1 && (
                <div className="flex flex-wrap gap-0.5">
                  <CategoryChip label="All" selected={category === "all"} onClick={() => setCategory("all")} />
                  {categories.map((c) => (
                    <CategoryChip key={c} label={c} selected={category === c} onClick={() => setCategory(c)} />
                  ))}
                </div>
              )}

              <div className="min-h-0 flex-1 overflow-y-auto">
                {templatesError && (
                  <div className="flex items-center gap-3 px-1 py-3">
                    <p className="text-xs text-danger">{templatesError}</p>
                    <Button
                      size="sm"
                      variant="outline"
                      onClick={() => {
                        setTemplatesError(null);
                        setTemplatesAttempt((n) => n + 1);
                      }}
                    >
                      Retry
                    </Button>
                  </div>
                )}
                {!templatesError && !templates && (
                  <div role="status" aria-label="Loading templates" className={cn(TEMPLATE_GRID, "animate-pulse motion-reduce:animate-none")}>
                    {Array.from({ length: 8 }, (_, index) => (
                      <Skeleton key={index} className="h-24 rounded-lg" />
                    ))}
                  </div>
                )}
                {templates && filteredTemplates.length === 0 && (
                  <div className="flex items-center gap-3 py-2">
                    <p className="text-ui text-neutral-400">No template matches.</p>
                    <Button
                      size="sm"
                      variant="secondary"
                      onClick={() => {
                        setTemplateQuery("");
                        setCategory("all");
                      }}
                    >
                      Show all
                    </Button>
                  </div>
                )}
                {filteredTemplates.length > 0 && (
                  <div className={TEMPLATE_GRID}>
                    {filteredTemplates.map((template) => (
                      <TemplateCard
                        key={template.id}
                        name={template.name}
                        icon={template.icon}
                        subtitle={
                          !template.available
                            ? `needs ${template.missing.join(", ")}`
                            : template.variants.length > 1
                              ? `${template.variants.length} variants`
                              : undefined
                        }
                        disabled={!template.available}
                        disabledReason={
                          !template.available
                            ? `${template.missing.join(", ")} not found on the server's PATH`
                            : undefined
                        }
                        onClick={() => pickTemplate(template)}
                      />
                    ))}
                  </div>
                )}
              </div>
            </div>
          )}

          {mode === "template" && templateStep === "variant" && selectedTemplate && (
            <div className="flex min-h-0 flex-1 flex-col gap-3">
              <BackButton onClick={templateBack}>Back to templates</BackButton>
              <div className="flex items-center gap-2">
                <TemplateMark icon={selectedTemplate.icon} size="sm" />
                <span className="min-w-0 text-sm font-medium text-neutral-100 [overflow-wrap:anywhere]">Choose a {selectedTemplate.name} variant</span>
              </div>
              <div className={cn(TEMPLATE_GRID, "min-h-0 flex-1 content-start overflow-y-auto")}>
                {selectedTemplate.variants.map((variant) => (
                  <TemplateCard
                    key={variant.id}
                    name={variant.name}
                    icon={variant.icon}
                    onClick={() => pickVariant(variant)}
                  />
                ))}
              </div>
            </div>
          )}

          {mode === "template" && templateStep === "review" && selectedTemplate && selectedVariant && (
            <div className="space-y-4">
              <BackButton onClick={templateBack}>Back</BackButton>

              <div className="flex items-center gap-2.5">
                <TemplateMark icon={selectedVariant.icon} size="sm" />
                <span className="min-w-0 flex-1 text-sm font-medium text-neutral-100 [overflow-wrap:anywhere]">
                  {selectedTemplate.name}
                  {selectedVariant.name !== "Default" && (
                    <span className="font-normal text-neutral-400"> · {selectedVariant.name}</span>
                  )}
                </span>
              </div>

              <Field label="Project name" hint={collisionNote}>
                {(id) => (
                  <Input
                    id={id}
                    autoFocus
                    placeholder="project-name"
                    value={name}
                    onChange={(e) => setName(e.target.value)}
                    onKeyDown={onEnter}
                  />
                )}
              </Field>

              {selectedVariant.options.length > 0 && (
                <div className="space-y-2">
                  {selectedVariant.options.map((opt) => (
                    <div key={opt.id} className="flex items-center justify-between gap-3 text-ui text-neutral-200 coarse:min-h-10">
                      <span className="min-w-0 flex-1">{opt.label}</span>
                      <Switch
                        checked={optionOverrides[opt.id] ?? opt.defaultOn}
                        onChange={(checked) => setOptionOverrides((prev) => ({ ...prev, [opt.id]: checked }))}
                        label={opt.label}
                      />
                    </div>
                  ))}
                </div>
              )}

              <Field label={runsOn.inBox ? "Runs in the VM's first terminal tab" : "Runs in a terminal tab"}>
                <CommandPreview>{templateCommand}</CommandPreview>
              </Field>
              {runsOnRow}
            </div>
          )}

          {error && <p role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">{error}</p>}
          {serverCloneFailed && !typedFallback && mode === "clone" && preset && (
            <Button size="sm" variant="outline" className="self-start" disabled={busy} onClick={cloneInTerminal}>
              Clone in a terminal instead
            </Button>
          )}
        </div>

        <div className="flex shrink-0 justify-end gap-2 px-5 pb-5 pt-4">
          <Button variant="ghost" disabled={busy} onClick={requestClose}>
            Cancel
          </Button>
          {!browsing && (
            <Button ref={confirmRef} disabled={!canSubmit} onClick={() => void submit()}>
              {busy ? (
                <>
                  <Loader2 size={13} aria-hidden className="animate-spin motion-reduce:animate-none" /> Creating…
                </>
              ) : (
                submitLabel
              )}
            </Button>
          )}
        </div>
      </div>
    </Modal>
  );
};
