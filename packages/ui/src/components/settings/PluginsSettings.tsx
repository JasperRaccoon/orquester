import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ExternalLink,
  KeyRound,
  Loader2,
  PenTool,
  Puzzle,
  RefreshCw,
  RotateCcw,
  Search,
  Server,
  ImagePlus,
  Smartphone,
  Trash2,
  Waypoints,
  X
} from "lucide-react";
import { SECRET_FILES_PLUGIN_ID, type PluginId, type PluginInfo, type TsCheckerEngine } from "@orquester/api";
import { cn } from "../../lib/cn";
import { relativeTime } from "../../lib/relative-time";
import { ActivityPulse, Button, ConfirmDialog, Input, Switch } from "../ui";
import { useAppStore } from "../../store/app";
import {
  filterPlugins,
  firstEnableMessage,
  pluginControls,
  pluginEngineChange,
  pluginEngineLabel,
  pluginEngineOptions,
  pluginErrorText,
  pluginJobLabel,
  pluginSourceHref,
  pluginToggleDecision,
  secretVaultRows,
  type SecretVaultRow
} from "./plugins.logic";
import { useRepoIdentities } from "../../lib/repo-identities/hooks";
import { useSecretVaults } from "../../lib/secret-files/hooks";
import { SecretFilesDialog } from "../secret-files/SecretFilesDialog";
import {
  Badge,
  ChoiceCard,
  EmptyState,
  InfoRow,
  LinkRow,
  Notice,
  RadioGroup,
  RowsSkeleton,
  SettingRow,
  SettingsCard,
  SettingsPage,
  SettingsSection
} from "./primitives";
// boxes: the Ephemeral AI VMs plugin's section, and "Set up more…" asking for it.
import { EPHEMERAL_VMS_PLUGIN_ID } from "@orquester/api";
import { BoxesPluginSection } from "../boxes/settings/BoxesPluginSection";
import { takeBoxesSettingsFocus, useBoxesSettingsFocus } from "../../lib/boxes/hooks";
// boxes: a plugin's per-box tooling installs that failed (Status).
import { useBoxes } from "../../lib/boxes/store";
import { pluginBoxIssues, type PluginBoxIssue } from "./plugins.logic";
// knowledge: the Knowledge Graph plugin's Activity and indexing settings.
import { KNOWLEDGE_GRAPH_PLUGIN_ID } from "@orquester/api";
import { KnowledgePluginSection } from "../knowledge/KnowledgePluginSection";
// gpt-image: the GPT Image plugin's account, save location and quota.
import { GPT_IMAGE_PLUGIN_ID } from "@orquester/api";
import { GptImagePluginSection } from "../gpt-image/GptImagePluginSection";

/** What each built-in plugin's icon tile shows. */
const PLUGIN_GLYPH: Record<PluginId, React.ReactNode> = {
  "ts-rust": <span className="text-xs font-semibold tracking-tight">TS</span>,
  excalidraw: <PenTool size={18} />,
  "secret-files": <KeyRound size={18} />,
  "ephemeral-vms": <Server size={18} />,
  "knowledge-graph": <Waypoints size={18} />,
  devices: <Smartphone size={18} />,
  "gpt-image": <ImagePlus size={18} />
};

/** The daemon's error text for a failed request, else the error's own. */
const errorText = (err: unknown): string => {
  const server = (err as { serverMessage?: unknown } | null)?.serverMessage;
  if (typeof server === "string" && server) return server;
  return err instanceof Error && err.message ? err.message : "The request failed.";
};

type PluginAction = "toggle" | "engine" | "check" | "rollback" | "remove";

/** A failed action, shown on the plugin it was for. */
interface ActionError {
  pluginId: PluginId;
  title: string;
  detail: string;
}

const ACTION_FAILED: Record<PluginAction, string> = {
  toggle: "Could not change the plugin",
  engine: "Could not change the engine",
  check: "Could not start an update check",
  rollback: "Could not roll back",
  remove: "Could not remove the downloads"
};

const PluginTile: React.FC<{ plugin: PluginInfo }> = ({ plugin }) => (
  <span
    aria-hidden
    className={cn(
      "flex h-9 w-9 shrink-0 items-center justify-center rounded-lg transition-colors duration-200",
      plugin.enabled ? "bg-accent-solid/15 text-accent" : "bg-neutral-800/70 text-neutral-400"
    )}
  >
    {PLUGIN_GLYPH[plugin.id] ?? <Puzzle size={18} />}
  </span>
);

/**
 * Settings → Plugins (spec §6): the built-in plugins, each turned on once for
 * the whole server, and one plugin's own view when it is opened. The daemon
 * owns the state, and every change comes back through `plugins.changed`.
 */
export const PluginsSettings: React.FC = () => {
  const api = useAppStore((s) => s.api);
  const connected = useAppStore((s) => s.connectionStatus === "connected");
  const plugins = useAppStore((s) => s.plugins);
  const loadPlugins = useAppStore((s) => s.loadPlugins);
  const upsertPlugin = useAppStore((s) => s.upsertPlugin);

  const [loadError, setLoadError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [openId, setOpenId] = useState<PluginId | null>(null);
  const [pending, setPending] = useState<{ pluginId: PluginId; action: PluginAction } | null>(null);
  const [actionError, setActionError] = useState<ActionError | null>(null);
  const [confirmEnable, setConfirmEnable] = useState<PluginInfo | null>(null);

  // boxes: the New project dialog's "Set up more…" opens this page on the plugin.
  const boxesFocus = useBoxesSettingsFocus();
  useEffect(() => {
    if (!boxesFocus) return;
    setQuery("");
    setOpenId(EPHEMERAL_VMS_PLUGIN_ID);
    takeBoxesSettingsFocus();
  }, [boxesFocus]);

  const load = useCallback(() => {
    setLoadError(null);
    loadPlugins().catch((err: unknown) => setLoadError(errorText(err)));
  }, [loadPlugins]);

  // On open, on a connection switch and after every reconnect: the broadcast
  // has no replay, so a change made while the stream was down is only seen by
  // reading the list again.
  useEffect(() => {
    if (api && connected) load();
  }, [api, connected, load]);

  const listed = useMemo(() => filterPlugins(plugins ?? [], query), [plugins, query]);
  const opened = plugins?.find((plugin) => plugin.id === openId) ?? null;

  const run = async (plugin: PluginInfo, action: PluginAction, request: () => Promise<PluginInfo | null | void>) => {
    const requestedOn = useAppStore.getState().api;
    setPending({ pluginId: plugin.id, action });
    setActionError(null);
    try {
      const next = await request();
      // An answer from the previous connection's daemon is not this one's state.
      if (next && useAppStore.getState().api === requestedOn) upsertPlugin(next);
    } catch (err) {
      if (useAppStore.getState().api !== requestedOn) return;
      setActionError({ pluginId: plugin.id, title: ACTION_FAILED[action], detail: errorText(err) });
    } finally {
      setPending(null);
    }
  };

  const setEnabled = (plugin: PluginInfo, enabled: boolean) => {
    if (!api) return;
    void run(plugin, "toggle", () => api.setPluginEnabled(plugin.id, enabled));
  };

  const chooseEngine = (plugin: PluginInfo, engine: TsCheckerEngine) => {
    if (!api || !pluginEngineChange(plugin, engine, pending?.pluginId === plugin.id)) return;
    void run(plugin, "engine", () => api.setPluginEngine(plugin.id, engine));
  };

  const toggle = (plugin: PluginInfo, enabled: boolean) => {
    const decision = pluginToggleDecision(plugin, enabled);
    if (decision === "blocked") return;
    if (decision === "confirm") {
      setConfirmEnable(plugin);
      return;
    }
    setEnabled(plugin, enabled);
  };

  const pendingFor = (plugin: PluginInfo) => (pending?.pluginId === plugin.id ? pending.action : null);

  const confirm = (
    <ConfirmDialog
      open={confirmEnable !== null}
      title={confirmEnable ? `Turn on ${confirmEnable.name}?` : ""}
      message={confirmEnable ? (firstEnableMessage(confirmEnable) ?? "") : ""}
      confirmLabel="Confirm"
      danger={false}
      onCancel={() => setConfirmEnable(null)}
      onConfirm={() => {
        if (confirmEnable) setEnabled(confirmEnable, true);
        setConfirmEnable(null);
      }}
    />
  );

  if (opened) {
    return (
      <SettingsPage title={opened.name} description={opened.description} onBack={() => setOpenId(null)} backLabel="Plugins">
        <PluginDetail
          plugin={opened}
          pending={pendingFor(opened)}
          error={actionError?.pluginId === opened.id ? actionError : null}
          onToggle={(enabled) => toggle(opened, enabled)}
          onEngine={(engine) => chooseEngine(opened, engine)}
          onCheck={() => api && void run(opened, "check", () => api.checkPluginUpdates(opened.id))}
          onRollback={() => api && void run(opened, "rollback", () => api.rollbackPlugin(opened.id))}
          onRemove={() => api && void run(opened, "remove", () => api.removePluginDownloads(opened.id))}
        />
        {confirm}
      </SettingsPage>
    );
  }

  return (
    <SettingsPage title="Plugins" description="Optional features, turned on for the whole server.">
      {/* A handful fits on one screen: the search earns its place only past that. */}
      {plugins !== null && (plugins.length > SEARCH_FROM || query !== "") && (
        <div className="relative">
          <Search size={14} aria-hidden className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-neutral-500" />
          <Input
            type="search"
            aria-label="Search plugins"
            placeholder="Search plugins"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              // Clear first; a second Escape falls through to the modal and closes it.
              if (e.key === "Escape" && query) {
                e.stopPropagation();
                e.nativeEvent.stopImmediatePropagation();
                setQuery("");
              }
            }}
            className="pl-8 pr-8 [&::-webkit-search-cancel-button]:hidden"
          />
          {query && (
            <button
              type="button"
              aria-label="Clear plugin search"
              onClick={() => setQuery("")}
              className="absolute right-1 top-1/2 flex h-6 w-6 -translate-y-1/2 items-center justify-center rounded text-neutral-500 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-200 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-9 coarse:w-9"
            >
              <X size={13} />
            </button>
          )}
        </div>
      )}

      {loadError && (
        <Notice
          tone="danger"
          title="Could not load plugins"
          action={
            <Button size="sm" variant="outline" onClick={load}>
              <RefreshCw size={13} /> Retry
            </Button>
          }
        >
          {loadError}
        </Notice>
      )}

      {plugins === null ? (
        !loadError && (
          <SettingsCard>
            <RowsSkeleton rows={6} icon label="Loading plugins" />
          </SettingsCard>
        )
      ) : listed.length === 0 ? (
        <EmptyState
          icon={<Puzzle size={22} />}
          title={plugins.length === 0 ? "No plugins" : `No plugins match “${query.trim()}”`}
          description={plugins.length === 0 ? "This server offers no built-in plugins." : undefined}
          className="py-14"
        />
      ) : (
        <ul aria-label="Plugins" className="-mx-3 space-y-0.5">
          {listed.map((plugin) => (
            <PluginRow
              key={plugin.id}
              plugin={plugin}
              pending={pendingFor(plugin)}
              error={actionError?.pluginId === plugin.id ? actionError : null}
              onOpen={() => setOpenId(plugin.id)}
              onToggle={(enabled) => toggle(plugin, enabled)}
            />
          ))}
        </ul>
      )}

      {confirm}
    </SettingsPage>
  );
};

/** From this many plugins on, the list has a search. */
const SEARCH_FROM = 8;

/** One plugin in the list: what it is and its switch; the rest of the row opens it. */
const PluginRow: React.FC<{
  plugin: PluginInfo;
  pending: PluginAction | null;
  error: ActionError | null;
  onOpen: () => void;
  onToggle: (enabled: boolean) => void;
}> = ({ plugin, pending, error, onOpen, onToggle }) => {
  const controls = pluginControls(plugin, pending !== null);
  return (
    <li
      data-setting-row=""
      className="flex items-center gap-4 rounded-lg pr-3 transition-colors duration-150 can-hover:hover:bg-neutral-800/40 data-[found]:bg-accent-solid/15"
    >
      <button
        type="button"
        aria-label={`Show ${plugin.name}`}
        onClick={onOpen}
        className="flex min-w-0 flex-1 items-center gap-3.5 rounded-lg px-3 py-3 text-left focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent"
      >
        <PluginTile plugin={plugin} />
        <span className="min-w-0 flex-1">
          <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span data-setting="" className="min-w-0 text-ui font-medium text-neutral-50 [overflow-wrap:anywhere] max-sm:text-sm">
              {plugin.name}
            </span>
            {plugin.platform === "unsupported" ? (
              <Badge>Unavailable</Badge>
            ) : plugin.job === "installing" ? (
              <Badge tone="accent" icon={<ActivityPulse size={8} />}>
                Installing
              </Badge>
            ) : (
              plugin.lastError && <Badge tone="warn">Update failed</Badge>
            )}
          </span>
          <span className="mt-0.5 block max-w-[65ch] text-pretty text-xs leading-relaxed text-neutral-400">{plugin.description}</span>
          {error && (
            <span role="alert" className="mt-1 block text-xs text-danger">
              {error.title}: {error.detail}
            </span>
          )}
        </span>
      </button>
      {pending === "toggle" && <Loader2 size={13} aria-label="Saving" className="shrink-0 animate-spin text-neutral-500" />}
      <Switch label={`Enable ${plugin.name}`} checked={plugin.enabled} disabled={!controls.toggle} onChange={onToggle} />
    </li>
  );
};

/** boxes: one line per box whose copy of the plugin's tooling did not install; nothing when none failed. */
const PluginBoxIssues: React.FC<{ issues: readonly PluginBoxIssue[] }> = ({ issues }) => {
  if (issues.length === 0) return null;
  return (
    <div className="px-4 py-3" data-plugin-box-issues>
      <Notice tone="warn" title={issues.length === 1 ? "Not installed in 1 VM" : `Not installed in ${issues.length} VMs`}>
        <ul className="space-y-1">
          {issues.map((issue) => (
            <li key={issue.boxId} data-plugin-box-issue={issue.boxId} className="break-words">
              <span className="font-medium text-neutral-200">{issue.label}</span>
              {issue.state === "unsupported" ? " (unsupported)" : ""}: {issue.message}
            </li>
          ))}
        </ul>
      </Notice>
    </div>
  );
};

/** The opened plugin: its switch, what it does and its settings, then its version and the clean-up. */
const PluginDetail: React.FC<{
  plugin: PluginInfo;
  pending: PluginAction | null;
  error: ActionError | null;
  onToggle: (enabled: boolean) => void;
  onEngine: (engine: TsCheckerEngine) => void;
  onCheck: () => void;
  onRollback: () => void;
  onRemove: () => void;
}> = ({ plugin, pending, error, onToggle, onEngine, onCheck, onRollback, onRemove }) => {
  const controls = pluginControls(plugin, pending !== null);
  const engineOptions = pluginEngineOptions(plugin, pending !== null);
  const engineLabel = pluginEngineLabel(plugin);
  const jobLabel = pluginJobLabel(plugin.job);
  const sourceHref = pluginSourceHref(plugin.source.url);
  const unsupported = plugin.platform === "unsupported";
  // boxes: labelled from the boxes store (only the boxes still running while the Ephemeral AI VMs plugin is off).
  const boxes = useBoxes();
  const boxIssues = useMemo(() => pluginBoxIssues(plugin, boxes), [plugin, boxes]);
  const spinner = (action: PluginAction) =>
    pending === action ? <Loader2 size={13} className="animate-spin" /> : null;

  return (
    <>
      <SettingsCard>
        <SettingRow
          label="Turned on"
          description={
            unsupported
              ? "There is no build of this plugin for the server's system and processor."
              : plugin.updates
                ? "For every workspace and project. The server downloads it and keeps it up to date."
                : "For every workspace and project. It comes with Orquester, so there is nothing to download."
          }
        >
          {unsupported && <Badge tone="warn">Unavailable</Badge>}
          {pending === "toggle" && <Loader2 size={13} aria-label="Saving" className="animate-spin text-neutral-500" />}
          <Switch
            label={`Enable ${plugin.name}`}
            checked={plugin.enabled}
            disabled={!controls.toggle}
            onChange={onToggle}
          />
        </SettingRow>
        {engineOptions.length > 0 && (
          <SettingRow label="Engine" description="What runs in place of tsc. Switching downloads the other one if needed." stacked>
            <RadioGroup label="Engine" manual className="grid gap-2.5 sm:grid-cols-2">
              {engineOptions.map((option) => (
                <ChoiceCard
                  key={option.id}
                  selected={option.selected}
                  disabled={option.disabled}
                  title={option.hint ?? undefined}
                  onSelect={() => onEngine(option.id)}
                  className="flex flex-col items-start gap-0.5 px-3 py-2.5"
                >
                  <span className="flex items-center gap-1.5 text-ui font-medium text-neutral-50">
                    {option.label}
                    {pending === "engine" && option.selected && <Loader2 size={12} className="animate-spin text-neutral-500" />}
                  </span>
                  <span className="text-xs leading-relaxed text-neutral-400">{option.description}</span>
                  {option.hint && <span className="text-xs leading-relaxed text-warn">{option.hint}</span>}
                </ChoiceCard>
              ))}
            </RadioGroup>
          </SettingRow>
        )}
      </SettingsCard>

      {error && (
        <Notice tone="danger" title={error.title}>
          {error.detail}
        </Notice>
      )}

      {plugin.id === SECRET_FILES_PLUGIN_ID && <SecretFilesPluginSection enabled={plugin.enabled} />}
      {plugin.id === EPHEMERAL_VMS_PLUGIN_ID && <BoxesPluginSection enabled={plugin.enabled} />}
      {plugin.id === KNOWLEDGE_GRAPH_PLUGIN_ID && <KnowledgePluginSection enabled={plugin.enabled} />}
      {plugin.id === GPT_IMAGE_PLUGIN_ID && <GptImagePluginSection enabled={plugin.enabled} />}

      <SettingsSection title="About">
        {plugin.updates && (
          <>
            <InfoRow
              label="Version"
              value={
                plugin.current ? (
                  <span>
                    {engineLabel && <span className="text-neutral-400">{engineLabel} </span>}
                    <span className="font-mono text-xs">v{plugin.current.version}</span>
                    {relativeTime(plugin.current.installedAt) && (
                      <span className="text-neutral-400"> · installed {relativeTime(plugin.current.installedAt)}</span>
                    )}
                  </span>
                ) : (
                  <span className="text-neutral-400">Not installed</span>
                )
              }
            />
            {plugin.skippedVersion && (
              <InfoRow label="Skipped" value={<span className="font-mono text-xs">v{plugin.skippedVersion}</span>} />
            )}
          </>
        )}
        <InfoRow
          label="Made by"
          value={
            <>
              {plugin.provider}
              {" · "}
              {sourceHref ? (
                <a
                  href={sourceHref}
                  target="_blank"
                  rel="noreferrer"
                  className="inline-flex max-w-full items-center gap-1 rounded underline decoration-neutral-600 underline-offset-2 hover:text-neutral-50 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:-my-2.5 coarse:py-2.5"
                >
                  {plugin.source.label}
                  <ExternalLink size={11} aria-hidden />
                </a>
              ) : (
                plugin.source.label
              )}
            </>
          }
        />
        {plugin.updates && (
          <SettingRow
            label="Updates"
            description={
              jobLabel ? (
                <span role="status" className="inline-flex items-center gap-2 text-accent">
                  <ActivityPulse size={8} /> {jobLabel}
                </span>
              ) : plugin.lastCheckAt && relativeTime(plugin.lastCheckAt) ? (
                `Checked ${relativeTime(plugin.lastCheckAt)}.`
              ) : (
                "Never checked."
              )
            }
          >
            {controls.showRollback && plugin.previous && (
              <Button size="sm" variant="ghost" disabled={!controls.rollback} onClick={onRollback}>
                {spinner("rollback") ?? <RotateCcw size={13} />} Roll back to v{plugin.previous.version}
              </Button>
            )}
            <Button size="sm" variant="outline" disabled={!controls.checkForUpdates} onClick={onCheck}>
              {spinner("check") ?? <RefreshCw size={13} />} Check for updates
            </Button>
          </SettingRow>
        )}
        {plugin.lastError && (
          <div className="px-4 py-3">
            <Notice tone="warn" title={`The last update failed ${relativeTime(plugin.lastError.at)}`.trim()}>
              <span className="break-words">{pluginErrorText(plugin.lastError)}</span>
            </Notice>
          </div>
        )}
        {boxIssues.length > 0 && <PluginBoxIssues issues={boxIssues} />}
        {plugin.updates && plugin.current && (
          <SettingRow
            label="Remove downloads"
            description={plugin.enabled ? "Turn the plugin off first." : "Frees the space it takes. Turning it on downloads it again."}
          >
            <Button size="sm" variant="outline" className="text-danger" disabled={!controls.removeDownloads} onClick={onRemove}>
              {spinner("remove") ?? <Trash2 size={13} />} Remove
            </Button>
          </SettingRow>
        )}
      </SettingsSection>
    </>
  );
};

/**
 * The Secrets management plugin's part of its detail panel (spec §1): what it
 * does — the named secrets of the right sidebar's Secrets panel and the synced
 * secret files — and, while it is on, every repo with a vault and its sync
 * status, each opening that repo's "Secret files…" dialog.
 */
const SecretFilesPluginSection: React.FC<{ enabled: boolean }> = ({ enabled }) => {
  const vaults = useSecretVaults();
  const identities = useRepoIdentities();
  const rows = useMemo(() => secretVaultRows(vaults.values(), identities), [vaults, identities]);
  const [open, setOpen] = useState<SecretVaultRow | null>(null);

  return (
    <>
      <SettingsSection title="How it works" bare>
        <div className="grid gap-x-8 gap-y-4 text-pretty text-xs leading-relaxed text-neutral-400 sm:grid-cols-2">
          <div>
            <p className="pb-1 text-ui font-medium text-neutral-100">Secrets</p>
            <p>
              Save a password, token or key once, in the Secrets panel of the right sidebar. Agents run commands with it and
              never read it: Orquester puts it in the command's environment and masks it in everything they see. A command
              you haven't allowed asks you first.
            </p>
          </div>
          <div>
            <p className="pb-1 text-ui font-medium text-neutral-100">Secret files</p>
            <p>
              Each repo keeps one vault per workspace with its <code className="font-mono text-neutral-300">.env</code> files and
              any you add. Every clone gets them and stays in sync; one that differs is flagged, to push or reset. Set it up
              from the repo's ⋯ menu in the sidebar.
            </p>
          </div>
        </div>
        <p className="mt-4 max-w-[65ch] text-pretty text-xs leading-relaxed text-neutral-400">
          Values never leave the server: Orquester shows only file names, variable names and what changed. Files that git
          tracks are skipped.
        </p>
      </SettingsSection>

      {enabled && (
        <SettingsSection title="Vaults">
          {rows.length === 0 ? (
            <EmptyState
              icon={<KeyRound size={20} />}
              title="No vaults yet"
              description="Open a repo's ⋯ menu in the sidebar and choose Secret files… to set one up."
            />
          ) : (
            rows.map((row) => (
              <LinkRow
                key={`${row.workspace}\u0000${row.repoKey}`}
                ariaLabel={`Open secret files of ${row.label}`}
                label={<span title={row.repoKey}>{row.label}</span>}
                description={`${row.workspace} · ${row.fileCount} ${row.fileCount === 1 ? "file" : "files"}`}
                onOpen={() => setOpen(row)}
              >
                {row.clonesNeedingAttention > 0 ? (
                  <Badge tone="warn">
                    {row.clonesNeedingAttention} {row.clonesNeedingAttention === 1 ? "clone needs" : "clones need"} attention
                  </Badge>
                ) : (
                  <span className="shrink-0 text-xs text-neutral-400">In sync</span>
                )}
              </LinkRow>
            ))
          )}
        </SettingsSection>
      )}

      {open && (
        <SecretFilesDialog
          open
          workspace={open.workspace}
          repoKey={open.repoKey}
          repoLabel={open.label}
          onClose={() => setOpen(null)}
        />
      )}
    </>
  );
};
