import { z } from "zod";
import type { ModelSelection, ProviderModel, RuntimeMode, SlashCommand } from "@orquester/api/agent-chat";
import type { AcpPeer } from "../grok/acp/peer.ts";
import type { NewSessionResponse, SessionUpdate } from "../grok/acp/_generated/schema.ts";
import { AGENT_HOST_DEADLINES } from "../../support/deadline.ts";

const choice = z.object({ value: z.string().min(1), name: z.string().min(1) });
const select = z.object({
  type: z.literal("select"),
  id: z.string().min(1),
  category: z.string().nullish(),
  currentValue: z.string(),
  options: z.array(z.union([choice, z.object({ options: z.array(choice) })]))
});

type Picker = { id: string; current: string; choices: z.infer<typeof choice>[] };

export const DEFAULT_MODEL: ProviderModel = {
  slug: "default", name: "Antigravity default", isDefault: true, capabilities: null, autoCompact: { key: "default" }
};

/** agy returns the thinking levels of the selected model only. Keep the choices per model. */
export class AntigravityConfig {
  private readonly pickers = new Map<string, Picker>();
  private readonly catalog = new Map<string, ProviderModel>();
  private revision = 0;
  slashCommands: SlashCommand[] = [];

  get model(): string | undefined { return this.pickers.get("model")?.current; }
  get models(): ProviderModel[] { return this.catalog.size ? [...this.catalog.values()] : [DEFAULT_MODEL]; }

  update(update: SessionUpdate): boolean {
    switch (update.sessionUpdate) {
      case "config_option_update":
        this.read(update.configOptions);
        return true;
      case "current_mode_update": {
        const mode = this.pickers.get("mode");
        if (mode) mode.current = update.currentModeId;
        return true;
      }
      case "available_commands_update":
        this.slashCommands = update.availableCommands.flatMap(command =>
          typeof command.name === "string" && command.name.trim()
            ? [{ name: command.name.replace(/^\//, ""), description: command.description,
                 ...(command.input?.hint ? { input: { hint: command.input.hint } } : {}) }]
            : []);
        return true;
      default:
        return false;
    }
  }

  private read(options: unknown) {
    if (!Array.isArray(options)) return;
    this.revision++;
    this.pickers.clear();
    for (const raw of options) {
      const parsed = select.safeParse(raw);
      if (!parsed.success) continue;
      const { id, category, currentValue, options } = parsed.data;
      this.pickers.set(category || id, {
        id, current: currentValue, choices: options.flatMap(row => "options" in row ? row.options : [row])
      });
    }
    const model = this.pickers.get("model");
    if (!model) return;
    const effort = this.pickers.get("thought_level");
    const defaults = this.catalog.size === 0;
    for (const { value, name } of model.choices) {
      const existing = this.catalog.get(value);
      this.catalog.set(value, {
        slug: value, name, autoCompact: { key: value }, isDefault: defaults ? value === model.current : existing?.isDefault,
        capabilities: value !== model.current ? existing?.capabilities ?? null : !effort ? null : {
          optionDescriptors: [{
            type: "select", id: "thought_level", label: "Thinking level", currentValue: effort.current,
            options: effort.choices.map(option => ({
              id: option.value, label: option.name, isDefault: option.value === effort.current
            }))
          }]
        }
      });
    }
  }

  load(response: Pick<NewSessionResponse, "configOptions">) {
    this.read(response?.configOptions);
  }

  private async set(peer: AcpPeer, sessionId: string, key: string, value: string) {
    const option = this.pickers.get(key);
    if (option?.current === value) return;
    // A cold session/resume may omit configOptions. In that case submit the
    // saved value under the documented ACP id for the CLI to validate.
    if (this.pickers.size > 0 && !option?.choices.some(row => row.value === value)) {
      throw new Error(`The selected Antigravity ${key} is unavailable. Refresh models or change the selection.`);
    }
    const before = this.revision;
    const response = await peer.request<{ configOptions?: unknown }>(
      "session/set_config_option", { sessionId, configId: option?.id ?? key, value },
      { timeoutMs: AGENT_HOST_DEADLINES.submitMs }
    );
    // A newer config_option_update on the same pipe takes precedence over this response.
    if (this.revision === before) {
      if (option) option.current = value;
      this.read(response?.configOptions);
    }
    if (this.pickers.size > 0 && this.pickers.get(key)?.current !== value) {
      throw new Error(`Antigravity did not apply the requested ${key}.`);
    }
  }

  async apply(peer: AcpPeer, sessionId: string, selection: ModelSelection, runtimeMode: RuntimeMode, plan: boolean) {
    if (selection.model !== DEFAULT_MODEL.slug) await this.set(peer, sessionId, "model", selection.model);
    const effort = selection.options?.find(option => option.id === "thought_level")?.value;
    if (typeof effort === "string") await this.set(peer, sessionId, "thought_level", effort);
    const mode = plan ? "plan" : runtimeMode === "auto-accept-edits" ? "accept-edits" :
      runtimeMode === "auto" && this.pickers.get("mode")?.choices.some(row => row.value === "auto") ? "auto" : "default";
    await this.set(peer, sessionId, "mode", mode);
  }

  /** Only on a disposable catalog session, never on a user's conversation. */
  async discoverLevels(peer: AcpPeer, sessionId: string) {
    const original = this.model;
    if (!original) return;
    try {
      for (const model of this.models) {
        if (model.slug !== original) await this.set(peer, sessionId, "model", model.slug);
      }
    } finally {
      await this.set(peer, sessionId, "model", original);
    }
  }
}
