import { ANTIGRAVITY_LOGIN } from "@orquester/api/agent-chat";
import React, { useCallback, useEffect, useRef, useState } from "react";
import { Bot, Download, Loader2, RefreshCw } from "lucide-react";
import type { RegistryEntry, SubagentCacheTtlStatus } from "@orquester/api";
import type { AgentPrefs } from "@orquester/config";
import { ActivityPulse, Button, Input, Segmented } from "../ui";
import { getRegistryIcon } from "../../icons";
import { useProviderSnapshot } from "../../lib/agent-chat/hooks";
import { refreshProvider } from "../../lib/agent-chat/providers";
import { useRegistry } from "../../hooks";
import { isComposingKey } from "../../lib/ime";
import { useAppStore } from "../../store/app";
import { describeSubagentCacheTtl } from "../../lib/subagent-cache-ttl";
import { Badge, EmptyState, SettingRow, SettingsPage, SettingsSection, useSave } from "./primitives";
import { useAgentPrefs } from "./use-agent-prefs";

const CACHE_TTL_OPTIONS: { value: AgentPrefs["claudeSubagentCacheTtl"]; label: string; title: string }[] = [
  { value: "auto", label: "Auto", title: "Pick the cheaper one from recent subagent usage, re-checked every week" },
  { value: "1h", label: "Always 1h", title: "Subagents always keep their prompt cache for an hour" },
  { value: "5m", label: "Always 5m", title: "Subagents always keep their prompt cache for 5 minutes" }
];

/** "2.1.354" out of "2.1.354 (Claude Code)" or "codex-cli 0.177.1"; a version with no such number stays whole. */
const shortVersion = (version: string) => version.match(/\d+(?:\.\d+)+(?:-[\w.]+)?/)?.[0] ?? version;

const firstLine = (text: string) => text.split("\n").find((l) => l.trim())?.trim().slice(0, 80) ?? "";

/**
 * Agent CLIs ("harnesses") the daemon can launch: installed ones first (with
 * their detected version and an update action), then the rest of the catalog
 * with an install action, then options that apply to the harnesses themselves.
 */
export const AgentsSettings: React.FC = () => {
  const registry = useRegistry();
  // Named `agentPrefs`, not `agents`: the registry entries are the agents here.
  const [agentPrefs, saveAgentPrefs] = useAgentPrefs();
  const timeoutSave = useSave();
  const cacheSave = useSave();
  const [timeoutDraft, setTimeoutDraft] = useState(String(agentPrefs.claudeTimeoutMinutes));

  // Re-sync when the value changes underneath us: it lives in the daemon's
  // app.json (shared by every client of that daemon) and is refetched on each
  // connect, so a switch of connection can bring in a different value.
  useEffect(
    () => setTimeoutDraft(String(agentPrefs.claudeTimeoutMinutes)),
    [agentPrefs.claudeTimeoutMinutes]
  );

  /** Persist the draft if it is in range; returns false when it is not. */
  const persistTimeout = () => {
    const next = Number.parseInt(timeoutDraft, 10);
    // Never persist something the daemon's zod schema would refuse.
    if (!Number.isInteger(next) || next < 1 || next > 30) {
      return false;
    }
    if (next !== agentPrefs.claudeTimeoutMinutes) {
      timeoutSave.run(() => saveAgentPrefs({ claudeTimeoutMinutes: next }));
    }
    return true;
  };

  const commitTimeout = () => {
    // Reject out-of-band values by snapping the field back.
    if (!persistTimeout()) setTimeoutDraft(String(agentPrefs.claudeTimeoutMinutes));
  };

  // Blur alone is not a reliable commit point: the modal closes on a
  // document-level Escape handler (and the panel switches tabs), which unmounts
  // the focused input without React ever firing onBlur — the edit would be
  // silently lost. Every other control here persists immediately, so commit on
  // unmount too (persist only — no setState on an unmounted component).
  const persistRef = useRef(persistTimeout);
  persistRef.current = persistTimeout;
  useEffect(() => () => void persistRef.current(), []);

  // What auto mode decided lives on the daemon. Asked on open and after each
  // change of the picker; only the latest answer is kept. An older daemon has
  // no such route and simply shows no status line.
  const api = useAppStore((s) => s.api);
  const [cacheTtlStatus, setCacheTtlStatus] = useState<SubagentCacheTtlStatus | null>(null);
  const cacheTtlAsk = useRef(0);
  const loadCacheTtlStatus = useCallback(async () => {
    const ask = ++cacheTtlAsk.current;
    const status = (await api?.getSubagentCacheTtlStatus().catch(() => null)) ?? null;
    if (ask === cacheTtlAsk.current) setCacheTtlStatus(status);
  }, [api]);
  useEffect(() => {
    void loadCacheTtlStatus();
    // Drop an answer that lands after the panel closed.
    return () => void cacheTtlAsk.current++;
  }, [loadCacheTtlStatus]);

  const setCacheTtl = async (mode: AgentPrefs["claudeSubagentCacheTtl"]) => {
    // The daemon answers for the mode it has stored, so ask once the save landed.
    await saveAgentPrefs({ claudeSubagentCacheTtl: mode });
    await loadCacheTtlStatus();
  };
  const cacheTtlAuto = agentPrefs.claudeSubagentCacheTtl === "auto";

  const installed = registry.agents.filter((a) => a.enabled);
  const available = registry.agents.filter((a) => !a.enabled);

  return (
    <SettingsPage title="Harnesses" description="The agent CLIs on this server.">
      <SettingsSection title="Installed">
        {installed.length === 0 ? (
          <EmptyState
            icon={<Bot size={20} />}
            title="No agent is installed"
            description="Install one below to start a chat."
          />
        ) : (
          installed.map((agent) => <HarnessRow key={agent.id} agent={agent} />)
        )}
      </SettingsSection>

      {available.length > 0 && (
        <SettingsSection title="Available" description="Install runs the command shown, on the server.">
          {available.map((agent) => (
            <HarnessRow key={agent.id} agent={agent} />
          ))}
        </SettingsSection>
      )}

      <SettingsSection title="Claude options" description="For sessions started from now on." scope="server">
        <SettingRow
          label="Claude stream timeout"
          htmlFor="claude-stream-timeout"
          description="Give up on a reply that stalls this long, from 1 to 30 minutes."
          details={<p>Applies to every Claude session started here and its subagents. Claude honours 30 minutes at most.</p>}
          save={timeoutSave.state}
        >
          <Input
            id="claude-stream-timeout"
            className="w-16 text-right tabular-nums"
            type="number"
            inputMode="numeric"
            min={1}
            max={30}
            value={timeoutDraft}
            onChange={(e) => setTimeoutDraft(e.target.value)}
            onBlur={commitTimeout}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !isComposingKey(e)) e.currentTarget.blur();
            }}
          />
          <span className="text-xs text-neutral-400">min</span>
        </SettingRow>
        <SettingRow
          label="Subagent cache lifetime"
          description={
            <>
              How long subagents keep their prompt cache. Auto picks the cheaper one each week.
              {cacheTtlAuto && cacheTtlStatus?.mode === "auto" && (
                <span className="text-neutral-300"> {describeSubagentCacheTtl(cacheTtlStatus)}</span>
              )}
            </>
          }
          details={
            <p>
              An hour costs more on every cache write, and pays off when subagents often wait over 5 minutes between requests,
              on long builds or tests. Auto compares both on the last 14 days of subagent usage.
            </p>
          }
          save={cacheSave.state}
        >
          <Segmented
            wrap
            label="Subagent cache lifetime"
            value={agentPrefs.claudeSubagentCacheTtl}
            onChange={(mode) => mode !== agentPrefs.claudeSubagentCacheTtl && cacheSave.run(() => setCacheTtl(mode))}
            options={CACHE_TTL_OPTIONS}
          />
        </SettingRow>
      </SettingsSection>
    </SettingsPage>
  );
};

function AntigravityLogin() {
  const api = useAppStore(s => s.api);
  const provider = useProviderSnapshot("agy");
  const [checking, setChecking] = useState(false);
  const [checked, setChecked] = useState(false);
  const [error, setError] = useState(false);
  const signedIn = provider?.auth.status === "authenticated";
  const check = async () => {
    if (!api) return;
    setChecking(true);
    setError(false);
    try {
      await refreshProvider(api.agentChat, "antigravity");
      setChecked(true);
    } catch {
      setError(true);
    } finally {
      setChecking(false);
    }
  };
  const note = error
    ? "Could not check Antigravity. Try again."
    : signedIn
      ? provider.models[0]?.slug === "default"
        ? "Refresh to load your models."
        : `${provider.models.length} models available`
      : provider?.auth.status === "unauthenticated"
        ? checked && !checking
          ? "No CLI login found. Finish signing in and try again."
          : null
        : provider?.status === "error"
          ? provider.message
          : null;
  return (
    <span className="mt-2 flex flex-col items-start gap-1.5">
      {!signedIn && (
        <>
          <span>Sign in once in a terminal on this host. Enter the Google code only in the CLI.</span>
          <code className="select-all break-all rounded bg-neutral-800/70 px-1.5 py-0.5 font-mono text-neutral-200">{ANTIGRAVITY_LOGIN}</code>
        </>
      )}
      <span className="flex flex-wrap items-center gap-x-2.5 gap-y-1">
        <Button size="sm" variant="secondary" disabled={!api || checking} onClick={() => void check()}>
          {checking && <Loader2 size={13} className="animate-spin" />}
          {checking ? "Checking…" : signedIn ? "Refresh models" : "Check sign-in and load models"}
        </Button>
        <span role="status" className={error ? "text-danger" : undefined}>
          {signedIn && !error ? `Signed in. ${note ?? ""}` : note}
        </span>
      </span>
    </span>
  );
}

/** One agent CLI: what it is, its version and place on the server, and its install or update. */
const HarnessRow: React.FC<{ agent: RegistryEntry }> = ({ agent }) => {
  const installAgent = useAppStore((s) => s.installAgent);
  const updateAgent = useAppStore((s) => s.updateAgent);
  const busy = agent.installState === "installing";
  const failed = agent.installState === "error";
  // `installState` covers both commands: an installed agent's failure is its update's.
  const retry = agent.updateCmd && (agent.enabled || !agent.installCmd) ? updateAgent : installAgent;

  const label = (
    <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
      <span className="min-w-0 [overflow-wrap:anywhere]">{agent.name}</span>
      {agent.enabled && agent.version && (
        <span className="font-mono text-xs font-normal text-neutral-400" title={agent.version}>
          {shortVersion(agent.version)}
        </span>
      )}
      {agent.enabled && !agent.chat && <Badge title="Opens in a terminal tab, not as a chat">Terminal only</Badge>}
      {busy ? (
        <Badge tone="accent" icon={<ActivityPulse size={8} />}>
          {agent.enabled ? "Updating" : "Installing"}
        </Badge>
      ) : (
        failed && (
          <Badge tone="danger" title={agent.installError}>
            Failed
          </Badge>
        )
      )}
    </span>
  );

  const path = (text: string) => (
    <span className="block break-all font-mono text-micro sm:truncate" title={text}>
      {text}
    </span>
  );
  const description = failed ? (
    <span className="block text-danger [overflow-wrap:anywhere] sm:truncate" title={agent.installError}>
      {agent.installError ? firstLine(agent.installError) : "The last install or update did not finish."}
    </span>
  ) : agent.enabled ? (
    agent.resolvedBin && (
      <>
        {path(agent.resolvedBin)}
        {agent.id === "agy" && <AntigravityLogin />}
      </>
    )
  ) : agent.installCmd ? (
    path(agent.installCmd)
  ) : (
    "No installer. Install it on the server by hand."
  );

  return (
    <SettingRow icon={getRegistryIcon("agent", agent.id, 18)} label={label} description={description} className="items-start sm:items-center">
      {busy ? null : failed ? (
        <Button size="sm" variant="outline" onClick={() => void retry(agent.id)}>
          <RefreshCw size={13} /> Retry
        </Button>
      ) : agent.enabled ? (
        <Button
          size="sm"
          variant="outline"
          disabled={!agent.updateCmd}
          title={agent.updateCmd}
          onClick={() => void updateAgent(agent.id)}
        >
          <RefreshCw size={13} /> Update
        </Button>
      ) : (
        agent.installCmd && (
          <Button size="sm" variant="secondary" onClick={() => void installAgent(agent.id)}>
            <Download size={13} /> Install
          </Button>
        )
      )}
    </SettingRow>
  );
};
