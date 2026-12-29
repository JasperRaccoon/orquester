import React, { useEffect, useRef, useState } from "react";
import { RotateCcw } from "lucide-react";
import {
  autoCompactAgents,
  autoCompactText,
  parseAutoCompactText,
  withAutoCompactLimit,
  type AutoCompactAgent,
  type AutoCompactModel
} from "../../lib/agent-chat/auto-compact";
import { cn } from "../../lib/cn";
import { isComposingKey } from "../../lib/ime";
import { useProviderSnapshots } from "../../lib/agent-chat/hooks";
import { useAppStore } from "../../store/app";
import { formatContextTokens } from "../agent-chat/status/context-meter";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { SettingRow, SettingsFold, SettingsSection, useSave } from "./primitives";
import { useAgentPrefs } from "./use-agent-prefs";

/** More models than this (OpenCode lists hundreds) get a filter, and only so many rows at once. */
const MANY_MODELS = 12;

const LimitRow: React.FC<{
  model: AutoCompactModel;
  value: number | undefined;
  onChange: (value: number | null) => Promise<void>;
}> = ({ model, value, onChange }) => {
  const save = useSave();
  const shown = autoCompactText(value);
  const [draft, setDraft] = useState(shown);
  // The value is the server's: another device, or a refused save, may change it here.
  useEffect(() => setDraft(shown), [shown]);

  const set = (next: number | null) => {
    if (next !== (value ?? null)) save.run(() => onChange(next));
  };
  const commit = () => {
    if (draft === shown) return;
    const next = parseAutoCompactText(draft, model.maxTokens);
    setDraft(next === undefined ? shown : autoCompactText(next ?? undefined));
    if (next !== undefined) set(next);
  };
  // Closing Settings with Escape unmounts the field without a blur: the edit is kept then too.
  const keepRef = useRef<() => void>(() => undefined);
  keepRef.current = () => {
    const next = draft === shown ? undefined : parseAutoCompactText(draft, model.maxTokens);
    if (next !== undefined && next !== (value ?? null)) onChange(next).catch(() => undefined);
  };
  useEffect(() => () => keepRef.current(), []);

  const facts = [
    model.detail,
    model.defaultTokens !== undefined ? `Automatic: ${formatContextTokens(model.defaultTokens)}` : undefined,
    model.maxTokens !== undefined ? `Up to ${formatContextTokens(model.maxTokens)}` : undefined
  ].filter(Boolean);
  return (
    <SettingRow label={model.name} description={facts.join(" · ")} save={save.state}>
      <Button
        size="sm"
        variant="ghost"
        className={value === undefined ? "invisible px-2 max-sm:hidden" : "px-2"}
        aria-label={`Back to automatic for ${model.name}`}
        title="Back to automatic"
        onClick={() => set(null)}
      >
        <RotateCcw size={13} aria-hidden />
      </Button>
      {model.maxTokens !== undefined && (
        <Button
          size="sm"
          variant="ghost"
          aria-label={`Use the most ${model.name} takes`}
          disabled={value === model.maxTokens}
          onClick={() => set(model.maxTokens!)}
        >
          Max
        </Button>
      )}
      <span className="relative inline-flex">
        <Input
          aria-label={`Autocompact limit for ${model.name}, in thousands of tokens`}
          inputMode="decimal"
          autoComplete="off"
          placeholder="Automatic"
          className={cn("w-28 tabular-nums", draft !== "" && "pr-7")}
          value={draft}
          onChange={(event) => setDraft(event.target.value)}
          onBlur={commit}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !isComposingKey(event)) commit();
          }}
        />
        {draft !== "" && (
          <span aria-hidden className="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 text-xs text-neutral-500">
            k
          </span>
        )}
      </span>
    </SettingRow>
  );
};

const AgentLimits: React.FC<{
  agent: AutoCompactAgent;
  limits: Readonly<Record<string, number>>;
  onChange: (key: string, value: number | null) => Promise<void>;
}> = ({ agent, limits, onChange }) => {
  const [filter, setFilter] = useState("");
  // The ones already set come first, as they were when the page opened: a row never moves while it is edited.
  const [first] = useState(() => new Set(Object.keys(limits)));
  const words = filter.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const matching = agent.models
    .filter((model) => {
      const text = `${model.name} ${model.detail ?? ""} ${model.key}`.toLowerCase();
      return words.every((word) => text.includes(word));
    })
    .sort((a, b) => Number(first.has(b.key)) - Number(first.has(a.key)));
  const rows = matching.slice(0, Math.max(MANY_MODELS, first.size));
  const count = Object.keys(limits).length;
  return (
    <SettingsFold
      label={agent.label}
      description={count === 0 ? "Every model is automatic." : `${count} ${count === 1 ? "model has" : "models have"} a limit of its own.`}
      defaultOpen={count > 0}
    >
      {agent.models.length > MANY_MODELS && (
        <div className="px-4 py-3">
          <Input
            type="search"
            aria-label={`Find a ${agent.label} model`}
            placeholder="Find a model"
            value={filter}
            onChange={(event) => setFilter(event.target.value)}
          />
        </div>
      )}
      {rows.map((model) => (
        <LimitRow key={model.key} model={model} value={limits[model.key]} onChange={(value) => onChange(model.key, value)} />
      ))}
      {rows.length < matching.length && (
        <p className="px-4 py-3 text-xs text-neutral-400">{matching.length - rows.length} more. Type a name to find one.</p>
      )}
      {matching.length === 0 && <p className="px-4 py-3 text-xs text-neutral-400">No model matches.</p>}
    </SettingsFold>
  );
};

/** How much context each model fills before its CLI compacts; nothing to show on a server whose agents offer no choice. */
export const AutoCompactSettings: React.FC = () => {
  const [{ autoCompactLimits }, saveAgentPrefs] = useAgentPrefs();
  const agents = autoCompactAgents(useProviderSnapshots(), autoCompactLimits);
  if (agents.length === 0) return null;
  return (
    <SettingsSection
      title="Autocompact"
      description="How much context a model fills before the chat is compacted, in thousands of tokens. A long context spends more quota on every message. An open chat takes a change at its next message."
      scope="server"
    >
      {agents.map((agent) => (
        <AgentLimits
          key={agent.adapter}
          agent={agent}
          limits={Object.hasOwn(autoCompactLimits, agent.adapter) ? autoCompactLimits[agent.adapter]! : {}}
          onChange={(key, value) =>
            // From the store, not this render: two fields may save one right after the other.
            saveAgentPrefs({
              autoCompactLimits: withAutoCompactLimit(useAppStore.getState().appConfig.agents.autoCompactLimits, agent.adapter, key, value)
            })
          }
        />
      ))}
    </SettingsSection>
  );
};
