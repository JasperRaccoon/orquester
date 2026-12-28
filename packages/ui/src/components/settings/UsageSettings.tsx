import React from "react";
import { ChartNoAxesColumn, Gauge, Loader2, RefreshCw } from "lucide-react";
import type { UsagePrefs } from "@orquester/config";
import { cn } from "../../lib/cn";
import type { UsageResetFormat } from "../../lib/usage-display";
import { getRegistryIcon } from "../../icons";
import { useRegistry, useUsageResetFormat } from "../../hooks";
import { useAppStore } from "../../store/app";
import { Button, Segmented } from "../ui";
import { UsagePricesDialog } from "../usage/UsagePricesDialog";
import { LinkRow, SettingRow, SettingsPage, SettingsSection, ToggleRow, useSave } from "./primitives";
import { UsageOverview } from "./UsageOverview";

/** "Model prices": opens the editor for the connected daemon's per-model prices. */
const ModelPricesRow: React.FC = () => {
  const [open, setOpen] = React.useState(false);
  return (
    <>
      <LinkRow
        label="Model prices"
        description="What the cost estimates charge per model. Set your own, or map a model to another's price."
        onOpen={() => setOpen(true)}
      />
      <UsagePricesDialog open={open} onClose={() => setOpen(false)} />
    </>
  );
};

type UsageAgentId = "claude" | "codex" | "grok";

/** The agents that report usage, with the names the toggles show. */
const USAGE_AGENTS: { id: UsageAgentId; label: string }[] = [
  { id: "claude", label: "Claude Code" },
  { id: "codex", label: "Codex" },
  { id: "grok", label: "Grok Build" }
];

/** "Busiest" follows whichever agent is closest to a limit. */
const CHIP_OPTIONS: { value: UsagePrefs["chip"]; label: string }[] = [
  { value: "busiest", label: "Busiest" },
  { value: "claude", label: "Claude" },
  { value: "codex", label: "Codex" },
  { value: "grok", label: "Grok" }
];

export const RESET_OPTIONS: { value: UsageResetFormat; label: string; title: string }[] = [
  { value: "relative", label: "Countdown", title: "Show reset times as a countdown" },
  { value: "absolute", label: "Clock", title: "Show reset times as a clock time" },
  { value: "both", label: "Both", title: "Show reset times as a countdown and a clock time" }
];

export const UsageSettings: React.FC = () => {
  const prefs = useAppStore((s) => s.appConfig.usage);
  const usage = useAppStore((s) => s.usage);
  const updateAppConfig = useAppStore((s) => s.updateAppConfig);
  const loadUsage = useAppStore((s) => s.loadUsage);
  const registry = useRegistry();
  const [resetFormat, setResetFormat] = useUsageResetFormat();
  const chipSave = useSave();
  const [refreshing, setRefreshing] = React.useState(false);

  const setUsage = (patch: Partial<typeof prefs>) => updateAppConfig({ usage: { ...prefs, ...patch } });

  const refresh = async () => {
    setRefreshing(true);
    try {
      await loadUsage(true);
    } finally {
      setRefreshing(false);
    }
  };

  const agentHint = (id: UsageAgentId): string => {
    // Grok's credential can come from a managed account alone — the grok CLI
    // need not be installed for usage to report.
    if (id !== "grok" && !registry.agents.some((a) => a.id === id && a.enabled)) return "Not installed";
    const found = usage?.agents.find((a) => a.id === id);
    if (!found) return "Not signed in";
    return ["Signed in", found.plan, found.stale && "updating…"].filter(Boolean).join(" · ");
  };

  // With the chip off, "Chip shows" has nothing to drive: it stays changeable
  // (the choice is kept for when the chip returns) but reads as secondary.
  // The per-agent switches stay at full strength — they also decide which
  // agents the overview marks Hidden and which missing logins it lists.
  const chipOff = !prefs.enabled;

  return (
    <SettingsPage
      title="Usage"
      description="How much of each agent's plan is used, and when it resets."
      actions={
        <>
          <Button
            size="sm"
            variant="ghost"
            onClick={() => {
              const state = useAppStore.getState();
              state.setSettingsOpen(false);
              state.openUsageView("cost");
            }}
          >
            <ChartNoAxesColumn size={13} />
            View usage history
          </Button>
          <Button size="sm" variant="outline" disabled={refreshing} onClick={() => void refresh()}>
            {refreshing ? <Loader2 size={13} className="animate-spin" /> : <RefreshCw size={13} />}
            Refresh
          </Button>
        </>
      }
    >
      <SettingsSection
        title="Quotas"
        bare
        actions={
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-xs text-neutral-400">Resets as</span>
            <Segmented
              size="sm"
              wrap
              label="Show reset times as"
              value={resetFormat}
              onChange={setResetFormat}
              options={RESET_OPTIONS}
            />
          </div>
        }
      >
        <UsageOverview refreshing={refreshing} onRefresh={() => void refresh()} />
      </SettingsSection>

      <SettingsSection title="Top-bar chip" scope="device">
        <ToggleRow
          label="Show usage in the top bar"
          description="A small quota reading that opens the details."
          checked={prefs.enabled}
          onChange={(enabled) => setUsage({ enabled })}
        />
        <SettingRow
          save={chipSave.state}
          label="Chip shows"
          description={chipOff ? "Applies once the chip is shown." : "Busiest is the agent closest to a limit."}
          className={cn("transition-opacity duration-150", chipOff && "opacity-50")}
        >
          <Segmented
            wrap
            label="Chip shows"
            value={prefs.chip}
            onChange={(chip) => void chipSave.run(() => setUsage({ chip }))}
            options={CHIP_OPTIONS.map((o) => ({
              ...o,
              icon: o.value === "busiest" ? <Gauge size={12} /> : getRegistryIcon("agent", o.value, 12)
            }))}
          />
        </SettingRow>
      </SettingsSection>

      <SettingsSection title="Agents shown" description="In the chip and its panel. One turned off stays above, marked Hidden." scope="device">
        {USAGE_AGENTS.map(({ id, label }) => (
          <ToggleRow
            key={id}
            label={label}
            name={`Show ${label} usage`}
            icon={getRegistryIcon("agent", id, 16)}
            description={agentHint(id)}
            checked={prefs.agents[id] ?? true}
            onChange={(shown) => setUsage({ agents: { ...prefs.agents, [id]: shown } })}
          />
        ))}
      </SettingsSection>

      <SettingsSection title="Cost" scope="server">
        <ModelPricesRow />
      </SettingsSection>
    </SettingsPage>
  );
};
