/**
 * "Install a plugin". Claude, Codex and Grok: pick
 * one of the agent's marketplaces, then a plugin from its catalogue (searchable,
 * the installed ones marked); with no marketplace yet it says so and offers to
 * add one. OpenCode: an npm package or a file path. Plugins are installed and
 * removed, never edited. Rules: `plugin.logic.ts`.
 */

import React, { useEffect, useId, useRef, useState } from "react";

import type { AgentProfileSnapshot, MarketplacePluginEntry } from "@orquester/api";

import { sanitizeAgentProfileSnapshot } from "../../../../lib/agent-profile/sanitize";
import { Badge } from "../../../ui/badge";
import { useEditorEnv, useReportDirty, useTouch } from "./env";
import { EditorShell } from "./EditorShell";
import { isAbort, profileError } from "./errors";
import { Banner, ChoiceList, ChoiceRow, Field, SelectInput, SmallButton, TextInput, describedBy } from "./fields";
import { RailSearchInput } from "../../primitives";
import { ListLoading } from "./ImportSources";
import { agentLabel, kindTitle } from "./layout.logic";
import {
  filterMarketplacePlugins,
  marketplaceNames,
  OPENCODE_PLUGIN_EXAMPLES,
  pluginInstallMode,
  pluginSpecError,
  specPluginDraft
} from "./plugin.logic";
import { SubmitStatus, useProfileSubmit } from "./use-submit";

export const PluginEditor: React.FC = () => {
  const { agent } = useEditorEnv();
  return pluginInstallMode(agent) === "spec" ? <SpecInstall /> : <MarketplaceInstall />;
};

// ---------------------------------------------------------------------------
// OpenCode: a spec
// ---------------------------------------------------------------------------

const SpecInstall: React.FC = () => {
  const { agent, api } = useEditorEnv();
  const ids = useId();
  const touch = useTouch();
  const [spec, setSpec] = useState("");
  const [showErrors, setShowErrors] = useState(false);
  const submit = useProfileSubmit();
  const problem = pluginSpecError(spec);
  const message = showErrors ? problem : undefined;
  useReportDirty(spec.trim() !== "");

  const install = () => {
    if (problem) {
      setShowErrors(true);
      return;
    }
    const plugin = specPluginDraft(spec);
    void submit.run((onConflict) => api.createAgentProfileItem(agent, { draft: { kind: "plugin", plugin }, onConflict }));
  };

  return (
    <EditorShell
      title={kindTitle("create", "plugin")}
      status={<SubmitStatus state={submit} onResolveConflict={submit.resolveConflict} onDismiss={submit.clear} keepBoth={false} />}
      primary={{ label: "Install", busyLabel: "Installing…", busy: submit.busy, onClick: install }}
    >
      <Field
        id={`${ids}-spec`}
        label="npm package or file path"
        required
        error={message}
        hint="OpenCode installs npm packages at its next start; a .js or .ts file loads as it is."
      >
        <TextInput
          id={`${ids}-spec`}
          mono
          value={spec}
          placeholder="opencode-wakatime"
          autoFocus={!touch}
          invalid={Boolean(message)}
          aria-required
          aria-describedby={describedBy(`${ids}-spec`, message, true)}
          onChange={(event) => {
            setSpec(event.target.value);
            submit.clear();
          }}
        />
      </Field>
      <div className="flex min-w-0 flex-wrap items-center gap-1.5 text-xs text-neutral-500">
        For example
        {OPENCODE_PLUGIN_EXAMPLES.map((example) => (
          <SmallButton key={example} onClick={() => setSpec(example)} className="min-w-0 max-w-full font-mono font-normal">
            <span className="truncate">{example}</span>
          </SmallButton>
        ))}
      </div>
    </EditorShell>
  );
};

// ---------------------------------------------------------------------------
// Claude, Codex, Grok: a marketplace, then a plugin
// ---------------------------------------------------------------------------

type Load<T> = { status: "loading" } | { status: "error"; message: string } | { status: "loaded"; value: T };

const MarketplaceInstall: React.FC = () => {
  const env = useEditorEnv();
  const { agent, api } = env;
  const ids = useId();
  const [snapshot, setSnapshot] = useState<Load<AgentProfileSnapshot>>({ status: "loading" });
  const [marketplace, setMarketplace] = useState<string | null>(null);
  const [plugins, setPlugins] = useState<Load<MarketplacePluginEntry[]>>({ status: "loading" });
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const loadedAgentRef = useRef<string | null>(null);
  const loadedPluginsRef = useRef<string | null>(null);
  const submit = useProfileSubmit();
  useReportDirty(false);

  useEffect(() => {
    // The client is replaced on every reconnect: a loaded list stays on screen.
    const wanted = `${api.connection.id} ${agent} ${attempt}`;
    if (loadedAgentRef.current === wanted) return undefined;
    loadedAgentRef.current = null;
    const controller = new AbortController();
    setSnapshot({ status: "loading" });
    api.getAgentProfile(agent, controller.signal).then(
      (raw) => {
        if (controller.signal.aborted) return;
        const value = sanitizeAgentProfileSnapshot(raw);
        if (value === null) {
          setSnapshot({ status: "error", message: "The daemon's answer could not be read." });
          return;
        }
        loadedAgentRef.current = wanted;
        setSnapshot({ status: "loaded", value });
        setMarketplace((current) => current ?? marketplaceNames(value)[0] ?? null);
      },
      (error) => {
        if (!controller.signal.aborted && !isAbort(error)) setSnapshot({ status: "error", message: profileError(error).message });
      }
    );
    return () => controller.abort();
  }, [api, agent, attempt]);

  useEffect(() => {
    if (marketplace === null) return undefined;
    const wanted = `${api.connection.id} ${agent} ${marketplace} ${attempt}`;
    if (loadedPluginsRef.current === wanted) return undefined;
    loadedPluginsRef.current = null;
    const controller = new AbortController();
    setPlugins({ status: "loading" });
    api.listAgentProfileMarketplacePlugins(agent, marketplace, controller.signal).then(
      (response) => {
        if (controller.signal.aborted) return;
        loadedPluginsRef.current = wanted;
        setPlugins({ status: "loaded", value: response.plugins });
      },
      (error) => {
        if (!controller.signal.aborted && !isAbort(error)) setPlugins({ status: "error", message: profileError(error).message });
      }
    );
    return () => controller.abort();
  }, [api, agent, marketplace, attempt]);

  const names = snapshot.status === "loaded" ? marketplaceNames(snapshot.value) : [];
  const install = () => {
    if (!selected || !marketplace) return;
    const plugin = { plugin: selected, marketplace };
    void submit.run((onConflict) => api.createAgentProfileItem(agent, { draft: { kind: "plugin", plugin }, onConflict }));
  };
  const retry = () => setAttempt((n) => n + 1);

  let body: React.ReactNode;
  if (snapshot.status === "loading") {
    body = <ListLoading label={`Reading ${agentLabel(agent)}'s marketplaces…`} />;
  } else if (snapshot.status === "error") {
    body = (
      <Banner tone="error" title="Couldn't list the marketplaces" actions={<SmallButton onClick={retry}>Retry</SmallButton>}>
        {snapshot.message}
      </Banner>
    );
  } else if (names.length === 0) {
    body = (
      <Banner
        tone="info"
        title="No marketplaces yet"
        actions={<SmallButton tone="primary" onClick={() => env.switchKind("marketplace")}>Add a marketplace</SmallButton>}
      >
        {agentLabel(agent)} installs plugins from a marketplace: a repository that lists them. Add one first.
      </Banner>
    );
  } else {
    body = (
      <>
        <Field id={`${ids}-marketplace`} label="Marketplace">
          <SelectInput
            id={`${ids}-marketplace`}
            value={marketplace ?? ""}
            options={names.map((name) => ({ value: name, label: name }))}
            onChange={(value) => {
              setMarketplace(value);
              setSelected(null);
              submit.clear();
            }}
          />
        </Field>
        <PluginPicker
          idPrefix={`${ids}-plugin`}
          plugins={plugins}
          query={query}
          onQueryChange={setQuery}
          selected={selected}
          onSelect={(name) => {
            setSelected(name);
            submit.clear();
          }}
          onRetry={retry}
        />
      </>
    );
  }

  return (
    <EditorShell
      title={kindTitle("create", "plugin")}
      status={<SubmitStatus state={submit} onResolveConflict={submit.resolveConflict} onDismiss={submit.clear} keepBoth={false} />}
      secondary={names.length > 0 ? <SmallButton tone="ghost" onClick={() => env.switchKind("marketplace")}>Add a marketplace</SmallButton> : undefined}
      primary={
        snapshot.status === "loaded" && names.length === 0
          ? null
          : {
              label: selected ? `Install ${selected}` : "Install",
              busyLabel: "Installing…",
              busy: submit.busy,
              disabled: selected === null,
              title: selected === null ? "Pick a plugin" : undefined,
              onClick: install
            }
      }
    >
      {body}
    </EditorShell>
  );
};

const PluginPicker: React.FC<{
  idPrefix: string;
  plugins: Load<MarketplacePluginEntry[]>;
  query: string;
  onQueryChange: (query: string) => void;
  selected: string | null;
  onSelect: (name: string) => void;
  onRetry: () => void;
}> = ({ idPrefix, plugins, query, onQueryChange, selected, onSelect, onRetry }) => {
  if (plugins.status === "loading") return <ListLoading label="Reading the catalogue…" />;
  if (plugins.status === "error") {
    return (
      <Banner tone="error" title="Couldn't read the catalogue" actions={<SmallButton onClick={onRetry}>Retry</SmallButton>}>
        {plugins.message}
      </Banner>
    );
  }
  const shown = filterMarketplacePlugins(plugins.value, query);
  return (
    <div className="min-w-0 space-y-2">
      <RailSearchInput
        id={`${idPrefix}-search`}
        label="Search plugins"
        placeholder={`Search ${plugins.value.length} plugins`}
        value={query}
        onChange={onQueryChange}
      />
      {plugins.value.length === 0 ? (
        <Banner tone="info">This marketplace lists no plugins.</Banner>
      ) : shown.length === 0 ? (
        <p className="py-8 text-center text-ui text-neutral-400 [overflow-wrap:anywhere]">No plugin matches “{query}”.</p>
      ) : (
        <div role="radiogroup" aria-label="Plugins">
          <ChoiceList>
            {shown.map((plugin, index) => (
              <ChoiceRow
                key={plugin.name}
                type="radio"
                id={`${idPrefix}-${index}`}
                group={`${idPrefix}-choice`}
                name={plugin.name}
                checked={selected === plugin.name}
                disabled={plugin.installed ? "" : undefined}
                onPick={() => onSelect(plugin.name)}
                badge={
                  plugin.version || plugin.installed ? (
                    <>
                      {plugin.version ? <span className="text-micro text-neutral-500">{plugin.version}</span> : null}
                      {plugin.installed ? <Badge>Installed</Badge> : null}
                    </>
                  ) : undefined
                }
                description={plugin.description}
              />
            ))}
          </ChoiceList>
        </div>
      )}
    </div>
  );
};
